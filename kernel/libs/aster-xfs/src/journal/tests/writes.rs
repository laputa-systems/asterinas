// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::Extent;

const TIME: Timestamp = Timestamp { seconds: 1_800_000_100, nanoseconds: 5 };

impl Device {
    fn contents(&self, inode: u64) -> Vec<u8> {
        let superblock = self.superblock();
        let inode = superblock.read_inode(self, inode).unwrap();
        superblock.read_file(self, &inode, 0, inode.size as usize).unwrap()
    }

    fn mappings(&self, inode: u64) -> Vec<Extent> {
        let superblock = self.superblock();
        superblock.extents(self, &superblock.read_inode(self, inode).unwrap()).unwrap()
    }

    /// Changes metadata at `offset` and corrects its checksum.
    fn patch(&mut self, offset: u64, length: usize, checksum: usize, change: impl FnOnce(&mut [u8])) {
        let mut image = self.read_at(offset, length).unwrap();
        change(&mut image);
        image[checksum..checksum + 4].fill(0);
        let crc = crc32c(0, &image);
        image[checksum..checksum + 4].copy_from_slice(&crc.to_le_bytes());
        for (index, sector) in image.as_chunks::<SECTOR>().0.iter().enumerate() {
            self.durable.insert(offset + (index * SECTOR) as u64, *sector);
        }
    }

    /// Returns the free blocks of all groups. The write transaction must keep its checks valid.
    fn free_blocks(&self) -> u64 {
        let superblock = self.superblock();
        crate::recovery::validate_recovery_state(&superblock, self).unwrap();
        (0..superblock.ag_count()).map(|agno| {
            let base = u64::from(agno) * u64::from(superblock.ag_blocks()) * u64::from(superblock.block_size());
            let agf = self.read_at(base + SECTOR as u64, SECTOR).unwrap();
            [48, 52, 60].iter().map(|&at| u64::from(be32(&agf, at).unwrap())).sum::<u64>()
        }).sum()
    }
}

fn write(journal: &mut Journal, device: &mut Device, inode: u64, mut offset: u64, mut data: &[u8]) {
    while !data.is_empty() {
        let request = FileWrite { inode, offset, data, permissions: 0o644, time: TIME };
        let length = journal.write(device, request).unwrap();
        assert!(length > 0);
        offset += length as u64;
        data = &data[length..];
    }
}

fn pattern(length: usize) -> Vec<u8> { (0..length).map(|index| (index % 251) as u8 + 1).collect() }

#[test]
fn appends_across_blocks_and_updates_the_counters_at_unmount() {
    let mut device = Device::clean();
    let inode = device.marker();
    let old = device.contents(inode);
    let old_extents = device.mappings(inode);
    let free = device.free_blocks();
    assert_eq!(free, device.superblock().free_blocks());
    let data = pattern(3 * 4096 + 17);
    let mut journal = Journal::open(&device).unwrap();
    write(&mut journal, &mut device, inode, old.len() as u64, &data);

    let expected = [old.as_slice(), &data].concat();
    assert_eq!(device.contents(inode), expected);
    let allocated = expected.len().div_ceil(4096) as u64 - old_extents.iter().map(|extent| u64::from(extent.blocks)).sum::<u64>();
    assert!(allocated >= 3);
    assert_eq!(device.free_blocks(), free - allocated);
    assert_eq!(journal.free_blocks(), free - allocated);
    assert_eq!(device.superblock().free_blocks(), free);
    journal.close(&mut device).unwrap();
    assert_eq!(device.superblock().free_blocks(), free - allocated);
    let node = device.superblock().read_inode(&device, inode).unwrap();
    for time in [node.mtime, node.ctime] {
        assert_eq!((time.seconds, time.nanoseconds), (TIME.seconds, TIME.nanoseconds));
    }
    assert_eq!(node.mode, 0o100644);
    Journal::open(&device).unwrap();
}

#[test]
fn extends_the_last_extent_instead_of_adding_one() {
    let mut device = Device::clean();
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    write(&mut journal, &mut device, inode, 4096, &pattern(4096));
    let count = device.mappings(inode).len();
    let blocks = device.mappings(inode).last().unwrap().blocks;
    write(&mut journal, &mut device, inode, 8192, &pattern(8192));
    let extents = device.mappings(inode);
    assert_eq!((extents.len(), extents.last().unwrap().blocks), (count, blocks + 2));
}

#[test]
fn fills_holes_and_clears_bytes_after_the_old_end() {
    let mut device = Device::clean();
    let inode = device.marker();
    let old = device.contents(inode);
    let superblock = device.superblock();
    let home = superblock.fsb_offset(device.mappings(inode)[0].physical).unwrap();
    let mut sector: [u8; SECTOR] = device.read_at(home, SECTOR).unwrap().try_into().unwrap();
    sector[old.len()..].fill(0xee);
    device.durable.insert(home, sector);
    device.durable.insert(home + 1024, [0xee; SECTOR]);

    let mut journal = Journal::open(&device).unwrap();
    write(&mut journal, &mut device, inode, 5 * 4096 + 100, b"end");
    let mut expected = old.clone();
    expected.resize(5 * 4096 + 100, 0);
    expected.extend_from_slice(b"end");
    assert_eq!(device.contents(inode), expected);

    write(&mut journal, &mut device, inode, 2 * 4096 + 1, &pattern(4096));
    expected[2 * 4096 + 1..3 * 4096 + 1].copy_from_slice(&pattern(4096));
    write(&mut journal, &mut device, inode, 3, b"overwrite");
    expected[3..12].copy_from_slice(b"overwrite");
    assert_eq!(device.contents(inode), expected);
    assert_eq!(device.mappings(inode).iter().map(|extent| extent.logical).collect::<Vec<_>>(), [0, 2, 5]);
}

#[test]
fn every_crash_state_recovers_to_the_old_or_the_new_file() {
    let mut device = Device::clean();
    let inode = device.marker();
    let old = device.contents(inode);
    let free = device.free_blocks();
    let data = pattern(2 * 4096);
    let mut journal = Journal::open(&device).unwrap();
    write(&mut journal, &mut device, inode, 4096, &data);
    journal.close(&mut device).unwrap();
    let new = device.contents(inode);
    assert_ne!(new, old);

    let mut seen = [0; 2];
    for cut in 0..device.cuts.len() {
        let next = device.cuts.get(cut + 1).unwrap_or(&device.cuts[cut]);
        let written: Vec<u64> = next.iter().filter(|(offset, bytes)| device.cuts[cut].get(offset) != Some(*bytes))
            .map(|(&offset, _)| offset).collect();
        let alone = written.iter().map(|offset| vec![*offset]);
        let missing = written.iter().map(|gone| written.iter().copied().filter(|offset| offset != gone).collect());
        let odd = written.iter().copied().step_by(2).collect();
        for kept in alone.chain(missing).chain([Vec::new(), odd]).collect::<Vec<Vec<u64>>>() {
            let mut crashed = device.crash(cut);
            for offset in &kept { crashed.durable.insert(*offset, next[offset]); }
            crashed.recover();
            let is_new = crashed.contents(inode) == new;
            assert!(is_new || crashed.contents(inode) == old, "cut {cut}, kept {kept:?}");
            seen[usize::from(is_new)] += 1;
            assert_eq!(crashed.free_blocks(), if is_new { free - 2 } else { free }, "cut {cut}, kept {kept:?}");
            assert_eq!(crashed.superblock().free_blocks(), crashed.free_blocks());
            Journal::open(&crashed).unwrap();
        }
    }
    assert!(seen.iter().all(|count| *count > 0));
}

#[test]
fn a_block_whose_lsn_is_current_is_complete() {
    let mut device = Device::clean();
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    write(&mut journal, &mut device, inode, 4096, &pattern(4096));
    let committed = device.cuts.len() - 1;
    let headers: Vec<u64> = device.cuts[committed].iter()
        .filter(|(offset, bytes)| device.cuts[committed - 1].get(offset) != Some(*bytes)).map(|(&offset, _)| offset).collect();
    let final_image = device.crash(committed);
    let before = device.crash(committed - 1);
    for offset in headers.iter().filter(|offset| *offset % 4096 == 0) {
        assert_eq!(before.read_at(offset + 512, 3584), final_image.read_at(offset + 512, 3584));
    }
    assert!(headers.iter().filter(|offset| *offset % 4096 == 0).count() >= 2);
}

#[test]
fn reports_a_failed_data_write_without_changing_metadata() {
    let mut device = Device::clean();
    let inode = device.marker();
    let old = device.inode_bytes(inode);
    let mut journal = Journal::open(&device).unwrap();
    device.fault = Fault::Write(1);
    let data = pattern(4096);
    let request = FileWrite { inode, offset: 4096, data: &data, permissions: 0o644, time: TIME };
    assert_eq!(journal.write(&mut device, request), Err(JournalError::DataFailed));
    device.fault = Fault::None;
    assert_eq!(device.inode_bytes(inode), old);
    assert_eq!(journal.write(&mut device, request), Ok(4096));
}

#[test]
fn reports_a_full_volume_and_still_overwrites() {
    let mut device = Device::clean();
    let inode = device.marker();
    let superblock = device.superblock();
    // Take the space through the allocator alone, as file data would be too large for this device.
    let mut logical = 1 << 20;
    for agno in 0..superblock.ag_count() {
        let mut request = crate::space::Request { inode, logical, blocks: u32::MAX, goal: None };
        while let Some(allocation) = crate::space::allocate(&superblock, &device, agno, &request).unwrap() {
            request.logical += u64::from(allocation.blocks);
            for buffer in allocation.buffers {
                let checksum = if buffer.kind == crate::space::AGF_BUFFER { 216 } else { 52 };
                device.patch(buffer.offset, buffer.image.len(), checksum, |image| image.copy_from_slice(&buffer.image));
            }
        }
        logical = request.logical;
    }
    assert!(device.free_blocks() > 0);

    let mut journal = Journal::open(&device).unwrap();
    let data = pattern(4096);
    let request = FileWrite { inode, offset: 4096, data: &data, permissions: 0o644, time: TIME };
    assert_eq!(journal.write(&mut device, request), Err(JournalError::NoSpace));
    assert_eq!(device.writes, 0);
    write(&mut journal, &mut device, inode, 0, b"kept");
    assert_eq!(&device.contents(inode)[..4], b"kept");
    journal.close(&mut device).unwrap();
}

#[test]
fn refuses_directories_and_offsets_past_the_largest_file() {
    let mut device = Device::clean();
    let root = device.superblock().read_root(&device).unwrap().number;
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    for (inode, offset) in [(root, 0), (inode, i64::MAX as u64)] {
        let request = FileWrite { inode, offset, data: b"x", permissions: 0o644, time: TIME };
        assert_eq!(journal.write(&mut device, request), Err(JournalError::Refused(Error::Unsupported)));
    }
    assert_eq!(device.writes, 0);
}

#[test]
fn refuses_to_expose_old_blocks_after_the_end() {
    let mut device = Device::clean();
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    write(&mut journal, &mut device, inode, 0, &pattern(4 * 4096));
    let superblock = device.superblock();
    let home = superblock.inode_offset(inode).unwrap();
    device.patch(home, usize::from(superblock.inode_size), 100, |node| node[56..64].copy_from_slice(&100u64.to_be_bytes()));

    let request = FileWrite { inode, offset: 2 * 4096, data: b"x", permissions: 0o644, time: TIME };
    assert_eq!(journal.write(&mut device, request), Err(JournalError::Refused(Error::Unsupported)));
    write(&mut journal, &mut device, inode, 4096, b"next");
    let expected = [&pattern(100)[..], &[0; 3996], b"next"].concat();
    assert_eq!(device.contents(inode), expected);
}

#[test]
fn refuses_untrustworthy_space_metadata_without_writing() {
    let agf = SECTOR as u64;
    let cases: [(u64, usize, fn(&mut [u8])); 3] = [
        // Newer than the log, so replay would not update it.
        (agf, 216, |agf| agf[208..216].copy_from_slice(&(9u64 << 32).to_be_bytes())),
        // Longer than the group.
        (agf, 216, |agf| { let blocks = be32(agf, 12).unwrap() + 1; agf[12..16].copy_from_slice(&blocks.to_be_bytes()); }),
        // Fewer free blocks than the groups hold.
        (0, 224, |superblock| superblock[144..152].fill(0)),
    ];
    for (index, (offset, checksum, change)) in cases.into_iter().enumerate() {
        let mut device = Device::clean();
        let inode = device.marker();
        device.patch(offset, SECTOR, checksum, change);
        let mut journal = Journal::open(&device).unwrap();
        let request = FileWrite { inode, offset: 4096, data: b"x", permissions: 0o644, time: TIME };
        assert_eq!(journal.write(&mut device, request), Err(JournalError::Refused(Error::Corrupt)), "case {index}");
        assert_eq!(device.writes, 0, "case {index}");
    }
}

#[test]
fn refuses_free_space_that_overlaps_the_log_or_a_tree() {
    let clean = Device::clean();
    let superblock = clean.superblock();
    let base = |agno: u32| u64::from(agno) * u64::from(superblock.ag_blocks()) * 4096;
    let log_agno = (superblock.log_start >> superblock.ag_block_log) as u32;
    let log_block = (superblock.log_start - (u64::from(log_agno) << superblock.ag_block_log)) as u32;
    let agf = clean.read_at(base(0) + SECTOR as u64, SECTOR).unwrap();
    let agi = clean.read_at(base(0) + 2 * SECTOR as u64, SECTOR).unwrap();
    let mut cases = vec![(log_agno, log_block + superblock.log_blocks - 1)];
    cases.extend([16, 20, 24, 88].map(|at| (0, be32(&agf, at).unwrap())));
    cases.extend([20, 328].map(|at| (0, be32(&agi, at).unwrap())));
    for (agno, block) in cases {
        assert_ne!(block, 0);
        let mut device = Device::clean();
        let header = base(agno) + SECTOR as u64;
        let agf = device.read_at(header, SECTOR).unwrap();
        // Both trees agree that the block is free, after or before all other free blocks.
        let mut free = 0;
        let mut longest = 0;
        for (root, by_size) in [(16, false), (20, true)] {
            let leaf = base(agno) + u64::from(be32(&agf, root).unwrap()) * 4096;
            device.patch(leaf, 4096, 52, |leaf| {
                let count = usize::from(be16(leaf, 6).unwrap());
                let mut records: Vec<(u32, u32)> = leaf[56..56 + count * 8].chunks(8)
                    .map(|record| (be32(record, 0).unwrap(), be32(record, 4).unwrap())).collect();
                records.push((block, 1));
                if by_size { records.sort_by_key(|&(start, blocks)| (blocks, start)); } else { records.sort(); }
                leaf[6..8].copy_from_slice(&(records.len() as u16).to_be_bytes());
                for (slot, (start, blocks)) in leaf[56..].chunks_mut(8).zip(&records) {
                    slot[..4].copy_from_slice(&start.to_be_bytes());
                    slot[4..].copy_from_slice(&blocks.to_be_bytes());
                }
                free = records.iter().map(|record| record.1).sum();
                longest = records.iter().map(|record| record.1).max().unwrap();
            });
        }
        device.patch(header, SECTOR, 216, |agf| {
            agf[52..56].copy_from_slice(&free.to_be_bytes());
            agf[56..60].copy_from_slice(&longest.to_be_bytes());
        });
        // Two blocks, so that the allocator would not take the bad extent itself.
        let request = crate::space::Request { inode: device.marker(), logical: 1 << 20, blocks: 2, goal: None };
        assert_eq!(crate::space::allocate(&superblock, &device, agno, &request).err(), Some(Error::Corrupt), "block {block}");
    }
}

#[test]
fn a_shut_down_journal_refuses_writes_and_leaves_the_log_for_recovery() {
    let mut device = Device::clean();
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    write(&mut journal, &mut device, inode, 4096, &pattern(4096));
    journal.shut_down();
    let writes = device.writes;
    let request = FileWrite { inode, offset: 0, data: b"x", permissions: 0o644, time: TIME };
    assert_eq!(journal.write(&mut device, request), Err(JournalError::ShutDown));
    assert_eq!(journal.close(&mut device), Err(JournalError::ShutDown));
    assert_eq!(device.writes, writes);
    device.recover();
    assert_eq!(device.contents(inode)[4096..], pattern(4096));
}

#[test]
fn refuses_volumes_with_quota_accounting() {
    let mut device = Device::clean();
    device.patch(0, SECTOR, 224, |superblock| superblock[176..178].copy_from_slice(&1u16.to_be_bytes()));
    assert_eq!(Journal::admit(&device), Err(Error::Unsupported));
}

#[test]
#[ignore = "writes images for xfs_repair to XFS_WRITE_OUTPUT"]
fn exports_images_for_xfs_repair() {
    let output = PathBuf::from(std::env::var("XFS_WRITE_OUTPUT").unwrap());
    let mut device = Device::clean();
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    write(&mut journal, &mut device, inode, 13, &pattern(3_000_000));
    write(&mut journal, &mut device, inode, 5_000_000, &pattern(9000));
    write(&mut journal, &mut device, inode, 4_000_000, &pattern(5000));
    let dirty = device.durable.clone();
    journal.close(&mut device).unwrap();
    for (name, sectors) in [("clean.img", &device.durable), ("dirty.img", &dirty)] {
        use std::{fs, io::Write};
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target/qualification/inputs/xfs/clean.xfs");
        let path = output.join(name);
        fs::copy(source, &path).unwrap();
        let mut file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        for (offset, sector) in sectors {
            file.seek(SeekFrom::Start(*offset)).unwrap();
            file.write_all(sector).unwrap();
        }
    }
}
