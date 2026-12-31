// SPDX-License-Identifier: MPL-2.0

use super::{
    *, extent_trees::{check_crash_states, check_file, fragmented, room, soil_with_newer_blocks},
    preallocations::{layout, preallocate, range, soil_free_space}, resizes::resize, trees::random, writes::{pattern, write},
};

const BLOCK: u64 = 4096;

/// Returns the number of transactions.
pub(super) fn punch(journal: &mut Journal, device: &mut Device, inode: u64, offset: u64, length: u64) -> usize {
    let mut calls = 1;
    while journal.punch(device, range(inode, offset, length)).unwrap() { calls += 1; }
    calls
}

#[test]
fn frees_whole_blocks_and_clears_the_rest_of_the_range() {
    let mut device = Device::clean();
    soil_free_space(&mut device);
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    let mut expected = pattern(8 * 4096 + 100);
    write(&mut journal, &mut device, inode, 0, &expected);
    preallocate(&mut journal, &mut device, inode, 9 * BLOCK, 3 * BLOCK);
    let steps: [(u64, u64, u64, &[(u64, u32, bool)]); 9] = [
        // Within a sector, across sectors and across blocks, without a whole block.
        (10, 20, 0, &[(0, 9, false), (9, 3, true)]),
        (BLOCK + 500, 1000, 0, &[(0, 9, false), (9, 3, true)]),
        (2 * BLOCK - 7, 14, 0, &[(0, 9, false), (9, 3, true)]),
        (3 * BLOCK, BLOCK, 1, &[(0, 3, false), (4, 5, false), (9, 3, true)]),
        // The range starts and ends in blocks that stay.
        (5 * BLOCK - 1, 2 * BLOCK + 2, 2, &[(0, 3, false), (4, 1, false), (7, 2, false), (9, 3, true)]),
        // Only the hole and its neighbors' blocks are in the range.
        (3 * BLOCK - 600, BLOCK + 1200, 0, &[(0, 3, false), (4, 1, false), (7, 2, false), (9, 3, true)]),
        // The end of the file is in a block that stays, and unwritten blocks need no zeroes.
        (8 * BLOCK + 50, 2 * BLOCK, 1, &[(0, 3, false), (4, 1, false), (7, 2, false), (10, 2, true)]),
        (11 * BLOCK, 1 << 50, 1, &[(0, 3, false), (4, 1, false), (7, 2, false), (10, 1, true)]),
        (0, 1 << 60, 7, &[]),
    ];
    for (offset, length, freed, extents) in steps {
        let free = device.free_blocks();
        let pieces = device.mappings(inode).iter()
            .filter(|extent| extent.logical < (offset + length) / BLOCK && extent.logical + u64::from(extent.blocks) > offset.div_ceil(BLOCK)).count();
        assert_eq!(punch(&mut journal, &mut device, inode, offset, length), pieces.max(1));
        let end = (offset + length).min(expected.len() as u64);
        expected[offset.min(end) as usize..end as usize].fill(0);
        assert!(device.contents(inode) == expected, "{offset}");
        assert_eq!(layout(&device, inode), extents);
        assert_eq!((device.free_blocks(), journal.free_blocks()), (free + freed, free + freed));
        check_file(&device, inode);
    }
}

#[test]
fn random_changes_match_a_model() {
    const BLOCKS: u64 = 48;
    let mut device = Device::clean();
    device.keeps_cuts = false;
    soil_free_space(&mut device);
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    resize(&mut journal, &mut device, inode, BLOCKS * BLOCK);
    let free = device.free_blocks();
    let mut expected = vec![0; (BLOCKS * BLOCK) as usize];
    let (mut state, mut trees) = (0x9e37_79b9_7f4a_7c15, 0);
    for step in 0..600 {
        let offset = random(&mut state) % expected.len();
        let length = (random(&mut state) % (3 * 4096) + 1).min(expected.len() - offset);
        let (offset, length) = if step % 3 == 0 { (offset, length) } else { (offset / 4096 * 4096, length.next_multiple_of(4096)) };
        let (start, bytes) = (offset as u64, length as u64);
        match random(&mut state) % 5 {
            0 | 1 => {
                write(&mut journal, &mut device, inode, start, &pattern(length));
                expected[offset..][..length].copy_from_slice(&pattern(length));
            }
            2 => { preallocate(&mut journal, &mut device, inode, start, bytes); }
            _ => {
                punch(&mut journal, &mut device, inode, start, bytes);
                expected[offset..][..length].fill(0);
            }
        }
        assert!(device.contents(inode) == expected, "step {step}");
        trees += check_file(&device, inode).len();
        let owned = be64(&device.inode_bytes(inode), 64).unwrap();
        assert_eq!((device.free_blocks(), journal.free_blocks()), (free - owned, free - owned));
    }
    assert!(trees > 100, "{trees}");
    punch(&mut journal, &mut device, inode, 0, BLOCKS * BLOCK);
    assert_eq!((device.mappings(inode), device.free_blocks()), (vec![], free));
}

#[test]
fn every_crash_state_leaves_freed_extents_or_old_ones() {
    let mut device = Device::clean();
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    resize(&mut journal, &mut device, inode, 0);
    for index in 0..3 { write(&mut journal, &mut device, inode, index * 4 * BLOCK, &pattern(2 * 4096)); }
    let (old, free) = (device.contents(inode), device.free_blocks());
    let (offset, end) = (BLOCK + 100, 9 * BLOCK + 700);
    device.cuts = vec![device.durable.clone()];
    assert_eq!(punch(&mut journal, &mut device, inode, offset, end - offset), 2);
    let new = device.contents(inode);
    journal.close(&mut device).unwrap();
    let mut seen = std::collections::BTreeSet::new();
    for (state, mut crashed) in device.crash_states() {
        crashed.recover();
        let contents = crashed.contents(inode);
        let zeroed = |block: usize| contents[block * 4096..][..4096].iter().all(|byte| *byte == 0);
        let freed = crashed.free_blocks() - free;
        assert_eq!((zeroed(4), zeroed(8)), (freed >= 2, freed == 3), "{state}");
        for (index, sector) in contents.chunks(SECTOR).enumerate() {
            let place = index * SECTOR..index * SECTOR + sector.len();
            assert!(sector == &old[place.clone()] || sector == &new[place], "{state}, sector {index}");
        }
        assert!(freed < 3 || contents == new, "{state}");
        check_file(&crashed, inode);
        seen.insert(freed);
        let mut journal = Journal::open(&crashed).unwrap();
        punch(&mut journal, &mut crashed, inode, offset, end - offset);
        assert!(crashed.contents(inode) == new && crashed.free_blocks() == free + 3, "{state}");
    }
    assert_eq!(Vec::from_iter(seen), [0, 2, 3]);
}

/// Returns a device with a file whose first extent has three blocks and whose inode has no room for another extent.
fn full_inode() -> (Device, u64) {
    let clean = Device::clean();
    let extents = room(&clean, clean.marker()).0 as u64;
    let (mut device, inode) = fragmented(extents);
    device.keeps_cuts = false;
    let mut journal = Journal::open(&device).unwrap();
    preallocate(&mut journal, &mut device, inode, extents * 2 * BLOCK, 3 * BLOCK);
    punch(&mut journal, &mut device, inode, 0, BLOCK);
    resize(&mut journal, &mut device, inode, (extents * 2 + 3) * BLOCK);
    journal.close(&mut device).unwrap();
    assert_eq!(check_file(&device, inode), []);
    (Device::with(device.durable), inode)
}

#[test]
fn every_crash_state_of_a_split_that_needs_a_tree_recovers() {
    let (mut device, inode) = full_inode();
    soil_with_newer_blocks(&mut device, inode);
    let old = device.mappings(inode);
    let last = *old.last().unwrap();
    let mut journal = Journal::open(&device).unwrap();
    assert_eq!(punch(&mut journal, &mut device, inode, (last.logical + 1) * BLOCK, BLOCK), 1);
    check_crash_states(&device, inode, &old, &[1]);
}

#[test]
fn a_new_tree_block_never_replaces_the_punched_data() {
    let (mut device, inode) = full_inode();
    let superblock = device.superblock();
    // Without other free blocks, a tree could only grow into the ones that the punch frees.
    for agno in 0..superblock.ag_count() {
        device.fill_group(agno, inode + 1, u64::from(agno) << 30);
        let mut space = Space::new(&superblock, &device);
        while space.allocate_tree_block(inode + 1).unwrap().is_some() {}
        let mut buffers = space.into_update().unwrap().buffers;
        buffers.retain(|buffer| buffer.kind != crate::space::AGFL_BUFFER);
        for buffer in buffers {
            let checksum = if buffer.kind == crate::space::AGF_BUFFER { 216 } else { 52 };
            device.patch(buffer.offset, buffer.image.len(), checksum, |image| image.copy_from_slice(&buffer.image));
        }
    }
    let old = device.mappings(inode);
    let mut journal = Journal::open(&device).unwrap();
    let writes = device.writes;
    let middle = range(inode, (old.last().unwrap().logical + 1) * BLOCK, BLOCK);
    assert_eq!(journal.punch(&mut device, middle), Err(JournalError::NoSpace));
    assert_eq!((device.mappings(inode), device.writes), (old, writes));
}

#[test]
fn a_refused_or_failed_punch_changes_no_metadata() {
    let mut device = Device::clean();
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    write(&mut journal, &mut device, inode, 0, &pattern(3 * 4096));
    let (extents, writes) = (device.mappings(inode), device.writes);
    for (offset, length) in [(i64::MAX as u64, 1), (u64::MAX, 1)] {
        assert_eq!(journal.punch(&mut device, range(inode, offset, length)), Err(JournalError::Refused(Error::Unsupported)));
    }
    assert_eq!((device.mappings(inode), device.writes), (extents.clone(), writes));
    device.fault = Fault::Write(device.writes + 1);
    assert_eq!(journal.punch(&mut device, range(inode, 100, 2 * BLOCK)), Err(JournalError::DataFailed));
    device.fault = Fault::None;
    assert_eq!(device.mappings(inode), extents);
    assert_eq!(journal.punch(&mut device, range(inode, 100, 2 * BLOCK)), Ok(false));
}
