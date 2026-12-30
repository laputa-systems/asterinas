// SPDX-License-Identifier: MPL-2.0

use super::{*, writes::{TIME, pattern, write}};
use crate::{Extent, space};

/// Returns the number of transactions.
pub(super) fn resize(journal: &mut Journal, device: &mut Device, inode: u64, size: u64) -> usize {
    let mut calls = 1;
    while journal.resize(device, request(inode, size)).unwrap() { calls += 1; }
    calls
}

fn request(inode: u64, size: u64) -> FileResize { FileResize { inode, size, permissions: 0o644, time: TIME } }

/// Gives the marker file three extents of 4 blocks with holes of 4 blocks between them.
fn fragment(journal: &mut Journal, device: &mut Device) -> u64 {
    let inode = device.marker();
    // Its first block is not beside the space that the writes take.
    resize(journal, device, inode, 0);
    for index in 0..3 { write(journal, device, inode, index * 8 * 4096, &pattern(4 * 4096)); }
    assert_eq!(device.mappings(inode).len(), 3);
    inode
}

#[test]
fn shrinking_frees_the_blocks_after_the_end() {
    let mut device = Device::clean();
    let free = device.free_blocks();
    let mut journal = Journal::open(&device).unwrap();
    let inode = fragment(&mut journal, &mut device);
    let owned = u64::from(device.mappings(inode).iter().map(|extent| extent.blocks).sum::<u32>());
    let extents = device.mappings(inode);
    let full = device.free_blocks();
    let mut expected = device.contents(inode);

    // One block of the first extent goes, after the two other extents.
    let size = 2 * 4096 + 5;
    assert_eq!(resize(&mut journal, &mut device, inode, size), 3);
    expected.truncate(size as usize);
    assert_eq!(device.contents(inode), expected);
    assert_eq!(device.mappings(inode), [Extent { blocks: 3, ..extents[0] }]);
    assert_eq!((device.free_blocks(), journal.free_blocks()), (full + 9, full + 9));
    let node = device.superblock().read_inode(&device, inode).unwrap();
    assert_eq!((node.blocks, node.mtime.seconds, node.ctime.seconds), (3, TIME.seconds, TIME.seconds));

    assert_eq!(resize(&mut journal, &mut device, inode, 0), 1);
    assert_eq!((device.contents(inode), device.mappings(inode)), (Vec::new(), Vec::new()));
    assert_eq!(device.free_blocks(), full + owned);
    journal.close(&mut device).unwrap();
    assert_eq!(device.superblock().free_blocks(), full + owned);
    // The file owned one block to begin with.
    assert_eq!(full + owned, free + 1);

    // The freed blocks are one extent again, so the same file fits in the same place.
    let mut journal = Journal::open(&device).unwrap();
    write(&mut journal, &mut device, inode, 0, &pattern(12 * 4096));
    assert_eq!(device.mappings(inode).len(), 1);
}

#[test]
fn growing_reads_zeroes_after_the_old_end() {
    let mut device = Device::clean();
    let mut journal = Journal::open(&device).unwrap();
    let inode = fragment(&mut journal, &mut device);
    let mut expected = device.contents(inode);
    for (small, large) in [(8 * 4096 + 100, 8 * 4096 + 700), (100, 200), (90, 1 << 40)] {
        assert_ne!(resize(&mut journal, &mut device, inode, small), 0);
        let free = device.free_blocks();
        assert_eq!(resize(&mut journal, &mut device, inode, large), 1);
        assert_eq!(device.free_blocks(), free);
        expected.resize(small as usize, 0);
        if large < 1 << 30 {
            expected.resize(large as usize, 0);
            assert_eq!(device.contents(inode), expected);
        }
    }
    let superblock = device.superblock();
    let node = superblock.read_inode(&device, inode).unwrap();
    assert_eq!(node.size, 1 << 40);
    assert_eq!(superblock.read_file(&device, &node, 0, 8192).unwrap(), [&pattern(90)[..], &[0; 8102]].concat());
}

#[test]
fn every_crash_state_of_a_shrink_recovers_and_can_be_finished() {
    let mut device = Device::clean();
    let mut journal = Journal::open(&device).unwrap();
    let inode = fragment(&mut journal, &mut device);
    let old = device.contents(inode);
    let (size, free) = (5000, device.free_blocks());
    device.cuts = vec![device.durable.clone()];
    resize(&mut journal, &mut device, inode, size as u64);
    journal.close(&mut device).unwrap();

    // A durable log record commits its transaction. The last record is for the unmount.
    let mut records = 0;
    for cut in 0..device.cuts.len() {
        let mut crashed = device.crash(cut);
        if cut > 0 && crashed.log() != device.crash(cut - 1).log() { records += 1; }
        crashed.recover();
        assert_eq!(crashed.free_blocks() - free, [0, 4, 8, 10, 10][records], "cut {cut}");
    }
    assert_eq!(records, 4);
    let mut seen = std::collections::BTreeSet::new();
    for (state, mut crashed) in device.crash_states() {
        crashed.recover();
        let contents = crashed.contents(inode);
        assert!(contents == old || contents == old[..size], "{state}");
        let freed = crashed.free_blocks() - free;
        assert_eq!(contents == old, freed == 0, "{state}");
        seen.insert(freed);
        let mut journal = Journal::open(&crashed).unwrap();
        resize(&mut journal, &mut crashed, inode, size as u64);
        assert_eq!((crashed.free_blocks(), crashed.contents(inode)), (free + 10, old[..size].to_vec()), "{state}");
    }
    assert_eq!(Vec::from_iter(seen), [0, 4, 8, 10]);
}

#[test]
fn frees_unwritten_blocks() {
    let mut device = Device::clean();
    let mut journal = Journal::open(&device).unwrap();
    let inode = fragment(&mut journal, &mut device);
    journal.close(&mut device).unwrap();
    let superblock = device.superblock();
    let free = device.free_blocks();
    let last = device.mappings(inode)[2];
    let home = superblock.inode_offset(inode).unwrap();
    device.patch(home, usize::from(superblock.inode_size), 100, |node| node[176 + 2 * 16] |= 0x80);
    let agno = last.physical >> superblock.ag_block_log;
    let base = agno * u64::from(superblock.ag_blocks()) * 4096;
    let start = (last.physical & ((1 << superblock.ag_block_log) - 1)) as u32;
    let agf = device.read_at(base + SECTOR as u64, SECTOR).unwrap();
    device.patch(base + u64::from(be32(&agf, 24).unwrap()) * 4096, 4096, 52, |leaf| {
        let record = leaf[56..].chunks_mut(24).find(|record| record[..4] == start.to_be_bytes()).unwrap();
        record[16] |= 0x20;
    });

    let mut journal = Journal::open(&device).unwrap();
    resize(&mut journal, &mut device, inode, 8 * 4096);
    assert_eq!((device.mappings(inode).len(), device.free_blocks()), (1, free + 8));
}

#[test]
fn refuses_to_free_blocks_that_the_metadata_does_not_give_to_the_file() {
    let mut device = Device::clean();
    let inode = device.marker();
    let superblock = device.superblock();
    let owned = device.mappings(inode)[0];
    let free = |extent: &Extent, inode| space::free(&superblock, &device, inode, extent).err();
    assert_eq!(free(&owned, inode), None);
    assert_eq!(free(&owned, inode + 1), Some(Error::Unsupported));
    assert_eq!(free(&Extent { logical: 1, ..owned }, inode), Some(Error::Unsupported));
    assert_eq!(free(&Extent { unwritten: true, ..owned }, inode), Some(Error::Unsupported));
    // The headers of a group, the log, and blocks past the end of a group.
    let end = u64::from(superblock.ag_blocks()) - 1;
    for (physical, blocks) in [(0, 1), (superblock.log_start, 1), (end, 2)] {
        assert_eq!(free(&Extent { physical, blocks, ..owned }, inode), Some(Error::Corrupt), "block {physical}");
    }
    // Blocks that are free already.
    let mut journal = Journal::open(&device).unwrap();
    resize(&mut journal, &mut device, inode, 0);
    assert_eq!(space::free(&superblock, &device, inode, &owned).err(), Some(Error::Corrupt));
}

#[test]
fn refuses_to_split_a_full_leaf_without_writing() {
    let mut device = Device::clean();
    let mut journal = Journal::open(&device).unwrap();
    let inode = fragment(&mut journal, &mut device);
    journal.close(&mut device).unwrap();
    let superblock = device.superblock();
    let last = device.mappings(inode)[2];
    let agno = (last.physical >> superblock.ag_block_log) as u32;
    device.set_free_extents(agno, |records| {
        // As many single blocks as a leaf can hold, none of them beside the file.
        let (start, blocks) = *records.iter().max_by_key(|record| record.1).unwrap();
        assert!(blocks > 2 * 505 + 2);
        records.clear();
        records.extend((0..505).map(|index| (start + 2 + index * 2, 1)));
    });
    let writes = device.writes;
    let mut journal = Journal::open(&device).unwrap();
    assert_eq!(journal.resize(&mut device, request(inode, 0)), Err(JournalError::Refused(Error::Unsupported)));
    assert_eq!(device.writes, writes);
    assert!(!journal.is_shut_down());
}

#[test]
fn checks_every_extent_before_the_size_changes() {
    let mut device = Device::clean();
    let mut journal = Journal::open(&device).unwrap();
    let inode = fragment(&mut journal, &mut device);
    let superblock = device.superblock();
    let first = device.mappings(inode)[0];
    let base = (first.physical >> superblock.ag_block_log) * u64::from(superblock.ag_blocks()) * 4096;
    let start = (first.physical & ((1 << superblock.ag_block_log) - 1)) as u32;
    let agf = device.read_at(base + SECTOR as u64, SECTOR).unwrap();
    // Another inode owns the extent that a truncate frees last.
    device.patch(base + u64::from(be32(&agf, 24).unwrap()) * 4096, 4096, 52, |leaf| {
        leaf[56..].chunks_mut(24).find(|record| record[..4] == start.to_be_bytes()).unwrap()[15] ^= 1;
    });
    let refused = Err(JournalError::Refused(Error::Unsupported));
    assert_eq!(journal.check_resize(&device, request(inode, 0)), refused);
    assert_eq!(journal.check_resize(&device, request(inode, 4096)), refused);
    assert_eq!(journal.check_resize(&device, request(inode, 4 * 4096)), Ok(()));
    assert_eq!(journal.check_resize(&device, request(inode, 1 << 30)), Ok(()));
    // Without the check, the size changes before the refusal.
    assert_eq!(journal.resize(&mut device, request(inode, 0)), Ok(true));
}

#[test]
fn refuses_directories_and_growth_over_old_blocks() {
    let mut device = Device::clean();
    let mut journal = Journal::open(&device).unwrap();
    let inode = fragment(&mut journal, &mut device);
    let superblock = device.superblock();
    let home = superblock.inode_offset(inode).unwrap();
    device.patch(home, usize::from(superblock.inode_size), 100, |node| node[56..64].copy_from_slice(&100u64.to_be_bytes()));
    let root = superblock.read_root(&device).unwrap().number;
    let writes = device.writes;
    for (inode, size) in [(root, 0), (inode, 5000), (inode, u64::MAX)] {
        assert_eq!(journal.resize(&mut device, request(inode, size)), Err(JournalError::Refused(Error::Unsupported)));
    }
    assert_eq!(device.writes, writes);
    // Growth inside the last block exposes nothing, and then frees the blocks after it.
    assert_eq!(resize(&mut journal, &mut device, inode, 4096), 4);
    assert_eq!((device.mappings(inode).len(), device.mappings(inode)[0].blocks), (1, 1));
    resize(&mut journal, &mut device, inode, 5000);
    assert_eq!(device.contents(inode), [&pattern(100)[..], &[0; 4900]].concat());
}
