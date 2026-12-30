// SPDX-License-Identifier: MPL-2.0

use std::{format, string::String};

use super::*;

pub(super) const TIME: Timestamp = Timestamp { seconds: 1_800_000_100, nanoseconds: 5 };

impl Device {
    pub(super) fn contents(&self, inode: u64) -> Vec<u8> {
        let superblock = self.superblock();
        let inode = superblock.read_inode(self, inode).unwrap();
        superblock.read_file(self, &inode, 0, inode.size as usize).unwrap()
    }

    pub(super) fn mappings(&self, inode: u64) -> Vec<Extent> {
        let superblock = self.superblock();
        superblock.extents(self, &superblock.read_inode(self, inode).unwrap()).unwrap()
    }

    /// Changes metadata at `offset` and corrects its checksum.
    pub(super) fn patch(&mut self, offset: u64, length: usize, checksum: usize, change: impl FnOnce(&mut [u8])) {
        let mut image = self.read_at(offset, length).unwrap();
        change(&mut image);
        image[checksum..checksum + 4].fill(0);
        let crc = crc32c(0, &image);
        image[checksum..checksum + 4].copy_from_slice(&crc.to_le_bytes());
        for (index, sector) in image.as_chunks::<SECTOR>().0.iter().enumerate() {
            self.durable.insert(offset + (index * SECTOR) as u64, *sector);
        }
    }

    /// Returns what a crash between a flush and the next can leave: each unflushed sector
    /// alone, all but one, none, and every other one, with a description of the state.
    pub(super) fn crash_states(&self) -> impl Iterator<Item = (String, Self)> {
        (0..self.cuts.len()).flat_map(move |cut| {
            let next = self.cuts.get(cut + 1).unwrap_or(&self.cuts[cut]);
            let written: Vec<u64> = next.iter().filter(|(offset, bytes)| self.cuts[cut].get(offset) != Some(*bytes))
                .map(|(&offset, _)| offset).collect();
            let alone = written.iter().map(|offset| vec![*offset]);
            let missing = written.iter().map(|gone| written.iter().copied().filter(|offset| offset != gone).collect());
            let odd = written.iter().copied().step_by(2).collect();
            let kept: Vec<Vec<u64>> = alone.chain(missing).chain([Vec::new(), odd]).collect();
            kept.into_iter().map(move |kept| {
                let mut crashed = self.crash(cut);
                for offset in &kept { crashed.durable.insert(*offset, next[offset]); }
                (format!("cut {cut}, kept {kept:?}"), crashed)
            })
        })
    }

    /// Replaces the free extents of a group in both trees and the AGF.
    pub(super) fn set_free_extents(&mut self, agno: u32, change: impl FnOnce(&mut Vec<(u32, u32)>)) {
        let superblock = self.superblock();
        let base = u64::from(agno) * u64::from(superblock.ag_blocks()) * 4096;
        let agf = self.read_at(base + SECTOR as u64, SECTOR).unwrap();
        let leaf = |root| base + u64::from(be32(&agf, root).unwrap()) * 4096;
        let old = self.read_at(leaf(16), 4096).unwrap();
        let mut records: Vec<(u32, u32)> = old[56..56 + usize::from(be16(&old, 6).unwrap()) * 8].chunks(8)
            .map(|record| (be32(record, 0).unwrap(), be32(record, 4).unwrap())).collect();
        change(&mut records);
        let free: u32 = records.iter().map(|record| record.1).sum();
        let longest = records.iter().map(|record| record.1).max().unwrap();
        for by_size in [false, true] {
            if by_size { records.sort_by_key(|&(start, blocks)| (blocks, start)); } else { records.sort(); }
            self.patch(leaf(if by_size { 20 } else { 16 }), 4096, 52, |leaf| {
                leaf[6..8].copy_from_slice(&(records.len() as u16).to_be_bytes());
                for (slot, (start, blocks)) in leaf[56..].chunks_mut(8).zip(&records) {
                    slot[..4].copy_from_slice(&start.to_be_bytes());
                    slot[4..].copy_from_slice(&blocks.to_be_bytes());
                }
            });
        }
        self.patch(base + SECTOR as u64, SECTOR, 216, |agf| {
            agf[52..56].copy_from_slice(&free.to_be_bytes());
            agf[56..60].copy_from_slice(&longest.to_be_bytes());
        });
    }

    /// Gives the blocks of a group that file data can have to a file, from `logical` on, and returns where they end.
    pub(super) fn fill_group(&mut self, agno: u32, inode: u64, logical: u64) -> u64 {
        let superblock = self.superblock();
        let mut request = Request { inode, logical, blocks: u32::MAX, unwritten: false, goal: None };
        while let Some(allocation) = allocate(&superblock, self, agno, &request).unwrap() {
            request.logical += u64::from(allocation.extent.blocks);
            for buffer in allocation.buffers {
                let checksum = if buffer.kind == crate::space::AGF_BUFFER { 216 } else { 52 };
                self.patch(buffer.offset, buffer.image.len(), checksum, |image| image.copy_from_slice(&buffer.image));
            }
        }
        request.logical
    }

    /// Returns the free blocks of all groups. The write transaction must keep its checks valid.
    pub(super) fn free_blocks(&self) -> u64 {
        let superblock = self.superblock();
        crate::recovery::validate_recovery_state(&superblock, self).unwrap();
        (0..superblock.ag_count()).map(|agno| {
            let base = u64::from(agno) * u64::from(superblock.ag_blocks()) * u64::from(superblock.block_size());
            let agf = self.read_at(base + SECTOR as u64, SECTOR).unwrap();
            [48, 52, 60].iter().map(|&at| u64::from(be32(&agf, at).unwrap())).sum::<u64>()
        }).sum()
    }
}

pub(super) fn write(journal: &mut Journal, device: &mut Device, inode: u64, mut offset: u64, mut data: &[u8]) {
    while !data.is_empty() {
        let request = FileWrite { inode, offset, data, permissions: 0o644, time: TIME };
        let length = journal.write(device, request).unwrap();
        assert!(length > 0);
        offset += length as u64;
        data = &data[length..];
    }
}

pub(super) fn pattern(length: usize) -> Vec<u8> { (0..length).map(|index| (index % 251) as u8 + 1).collect() }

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
    for (state, mut crashed) in device.crash_states() {
        crashed.recover();
        let is_new = crashed.contents(inode) == new;
        assert!(is_new || crashed.contents(inode) == old, "{state}");
        seen[usize::from(is_new)] += 1;
        assert_eq!(crashed.free_blocks(), if is_new { free - 2 } else { free }, "{state}");
        assert_eq!(crashed.superblock().free_blocks(), crashed.free_blocks());
        Journal::open(&crashed).unwrap();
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
    for agno in 0..superblock.ag_count() { logical = device.fill_group(agno, inode, logical); }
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
        // Both trees agree that the block is free, after or before all other free blocks.
        device.set_free_extents(agno, |records| records.push((block, 1)));
        // The allocator takes the bad extent for one block, but not for two. Without a reverse map, no owner contradicts it.
        for (blocks, rmapbt) in [(1, true), (1, false), (2, true)] {
            if !rmapbt && block == be32(&agf, 24).unwrap() { continue; }
            let superblock = Superblock { rmapbt, ..device.superblock() };
            let request = Request { inode: device.marker(), logical: 1 << 20, blocks, unwritten: false, goal: None };
            let result = allocate(&superblock, &device, agno, &request);
            assert_eq!(result.err(), Some(Error::Corrupt), "{blocks} at block {block}, reverse map {rmapbt}");
        }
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
    resizes::resize(&mut journal, &mut device, inode, 1_500_001);
    let shrunk = device.durable.clone();
    resizes::resize(&mut journal, &mut device, inode, 0);
    resizes::resize(&mut journal, &mut device, inode, 10_000);
    journal.close(&mut device).unwrap();
    for (name, sectors) in [("clean.img", &device.durable), ("dirty.img", &dirty), ("shrunk.img", &shrunk)] {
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
