// SPDX-License-Identifier: MPL-2.0

use super::{*, resizes::resize, writes::{TIME, pattern, write}};
use crate::Extent;

const BLOCK: u64 = 4096;

fn range(inode: u64, offset: u64, length: u64) -> FilePreallocation {
    FilePreallocation { inode, offset, length, permissions: 0o644, time: TIME }
}

/// Returns the number of transactions.
fn preallocate(journal: &mut Journal, device: &mut Device, inode: u64, offset: u64, length: u64) -> usize {
    let mut calls = 1;
    while journal.preallocate(device, range(inode, offset, length)).unwrap() { calls += 1; }
    calls
}

/// Returns the logical start, the length and the unwritten state of each extent.
fn layout(device: &Device, inode: u64) -> Vec<(u64, u32, bool)> {
    device.mappings(inode).iter().map(|extent| (extent.logical, extent.blocks, extent.unwritten)).collect()
}

/// Checks that the reverse map describes the extents of a file and nothing else that it owns.
fn check_owner(device: &Device, inode: u64) {
    let superblock = device.superblock();
    let mut recorded = Vec::new();
    for agno in 0..superblock.ag_count {
        device.check_group(agno);
        let first = u64::from(agno) << superblock.ag_block_log;
        recorded.extend(device.owners(agno).into_iter().filter(|(owner, ..)| *owner == inode).map(|(_, start, blocks, offset)| Extent {
            logical: offset & !(1 << 61), physical: first + u64::from(start), blocks, unwritten: offset >> 61 & 1 != 0,
        }));
    }
    recorded.sort_by_key(|extent| extent.logical);
    assert_eq!(recorded, device.mappings(inode));
}

/// Fills the free space with bytes that no file should show.
fn soil_free_space(device: &mut Device) {
    let superblock = device.superblock();
    let inode = device.marker();
    let mut journal = Journal::open(device).unwrap();
    write(&mut journal, device, inode, BLOCK, &[0xee; 64 * BLOCK as usize]);
    resize(&mut journal, device, inode, 0);
    journal.close(device).unwrap();
    assert_eq!(superblock.free_blocks() + 1, device.free_blocks());
}

#[test]
fn fills_the_holes_of_a_range_without_a_new_size() {
    let mut device = Device::clean();
    soil_free_space(&mut device);
    let inode = device.marker();
    // The fixture's files have the flag that a preallocation sets.
    let superblock = device.superblock();
    let home = superblock.inode_offset(inode).unwrap();
    device.patch(home, usize::from(superblock.inode_size), 100, |node| node[90..92].fill(0));
    let mut journal = Journal::open(&device).unwrap();
    write(&mut journal, &mut device, inode, 2 * BLOCK, &pattern(4096));
    let (old, free) = (device.contents(inode), device.free_blocks());

    // The range starts and ends within blocks.
    assert_eq!(preallocate(&mut journal, &mut device, inode, 100, 4 * BLOCK), 2);
    assert_eq!(layout(&device, inode), [(0, 2, true), (2, 1, false), (3, 2, true)]);
    assert_eq!(device.contents(inode), old);
    assert_eq!((device.free_blocks(), journal.free_blocks()), (free - 4, free - 4));
    let raw = device.inode_bytes(inode);
    assert_eq!((be64(&raw, 64), be16(&raw, 90)), (Ok(5), Ok(2)));
    check_owner(&device, inode);

    // Nothing is left to allocate, so only the times change.
    let later = FilePreallocation { time: CTIME, ..range(inode, 0, 5 * BLOCK) };
    assert_eq!(journal.preallocate(&mut device, later), Ok(false));
    assert_eq!(device.free_blocks(), free - 4);
    assert_eq!(device.superblock().read_inode(&device, inode).unwrap().mtime.seconds, CTIME.seconds);

    // A file that grows inside the range keeps the other blocks. The new ones read as zeroes.
    assert_eq!(resize(&mut journal, &mut device, inode, 3 * BLOCK + 1), 1);
    assert_eq!((layout(&device, inode).len(), device.free_blocks()), (3, free - 4));
    resize(&mut journal, &mut device, inode, 5 * BLOCK);
    assert_eq!(device.contents(inode), [&old[..], &[0; 2 * BLOCK as usize]].concat());
    resize(&mut journal, &mut device, inode, 0);
    assert_eq!(device.free_blocks(), free + 1);
    check_owner(&device, inode);
}

#[test]
fn writes_mark_only_their_own_blocks_as_written() {
    let mut device = Device::clean();
    soil_free_space(&mut device);
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    preallocate(&mut journal, &mut device, inode, 0, 8 * BLOCK);
    resize(&mut journal, &mut device, inode, 8 * BLOCK);
    let free = device.free_blocks();
    let mut expected = vec![0; 8 * BLOCK as usize];
    let steps: [(u64, usize, &[(u64, u32, bool)]); 6] = [
        (3 * BLOCK + 10, 20, &[(0, 3, true), (3, 1, false), (4, 4, true)]),
        (4 * BLOCK, 4096, &[(0, 3, true), (3, 2, false), (5, 3, true)]),
        (7 * BLOCK + 4000, 96, &[(0, 3, true), (3, 2, false), (5, 2, true), (7, 1, false)]),
        (0, 5000, &[(0, 2, false), (2, 1, true), (3, 2, false), (5, 2, true), (7, 1, false)]),
        (2 * BLOCK + 1, 1, &[(0, 5, false), (5, 2, true), (7, 1, false)]),
        (4 * BLOCK, 4 * 4096, &[(0, 8, false)]),
    ];
    for (offset, length, extents) in steps {
        let data = pattern(length);
        write(&mut journal, &mut device, inode, offset, &data);
        expected[offset as usize..][..length].copy_from_slice(&data);
        assert_eq!(layout(&device, inode), extents);
        assert_eq!(device.contents(inode), expected);
        assert_eq!(device.free_blocks(), free);
        check_owner(&device, inode);
    }
}

#[test]
fn every_crash_state_of_a_write_to_unwritten_blocks_recovers() {
    let mut device = Device::clean();
    soil_free_space(&mut device);
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    device.cuts = vec![device.durable.clone()];
    preallocate(&mut journal, &mut device, inode, 0, 4 * BLOCK);
    for (state, mut crashed) in device.crash_states() {
        crashed.recover();
        assert!([0, 1].contains(&crashed.mappings(inode).len()), "{state}");
        assert_eq!(crashed.contents(inode), [], "{state}");
        check_owner(&crashed, inode);
    }
    resize(&mut journal, &mut device, inode, 4 * BLOCK);
    device.cuts = vec![device.durable.clone()];
    let old = device.contents(inode);
    write(&mut journal, &mut device, inode, BLOCK + 7, &pattern(100));
    let new = device.contents(inode);
    let mut committed = 0;
    for (state, mut crashed) in device.crash_states() {
        crashed.recover();
        let contents = crashed.contents(inode);
        assert!(contents == old || contents == new, "{state}");
        assert_eq!(crashed.mappings(inode).len(), if contents == new { 3 } else { 1 }, "{state}");
        check_owner(&crashed, inode);
        committed += usize::from(contents == new);
    }
    assert!(committed > 0);
}

#[test]
fn a_refused_range_or_write_changes_nothing() {
    let mut device = Device::clean();
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    preallocate(&mut journal, &mut device, inode, 0, 64 * BLOCK);
    // Each write to a block between unwritten ones adds two extents, until the inode is full.
    let mut offset = BLOCK;
    let refused = loop {
        let request = FileWrite { inode, offset, data: &[1], permissions: 0o644, time: TIME };
        let writes = device.writes;
        match journal.write(&mut device, request) {
            Ok(1) => offset += 2 * BLOCK,
            result => break (result, device.writes - writes),
        }
    };
    assert_eq!(refused, (Err(JournalError::Refused(Error::Unsupported)), 0));
    // There is room for one extent.
    assert_eq!(journal.preallocate(&mut device, range(inode, 100 * BLOCK, BLOCK)), Ok(false));
    let (extents, writes) = (device.mappings(inode), device.writes);
    for (offset, length) in [(200 * BLOCK, BLOCK), (i64::MAX as u64, 1), (u64::MAX, 1)] {
        assert_eq!(journal.preallocate(&mut device, range(inode, offset, length)), Err(JournalError::Refused(Error::Unsupported)));
    }
    assert_eq!((device.mappings(inode), device.writes), (extents, writes));
    check_owner(&device, inode);
}

#[test]
fn a_range_larger_than_the_free_space_keeps_what_it_got() {
    let mut device = Device::clean();
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    let length = 2 * device.superblock().data_blocks() * BLOCK;
    let error = loop {
        match journal.preallocate(&mut device, range(inode, BLOCK, length)) {
            Ok(more) => assert!(more),
            Err(error) => break error,
        }
    };
    assert_eq!(error, JournalError::NoSpace);
    assert!(!journal.is_shut_down());
    check_owner(&device, inode);
    resize(&mut journal, &mut device, inode, 0);
    assert_eq!(device.mappings(inode), []);
}
