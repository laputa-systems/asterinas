// SPDX-License-Identifier: MPL-2.0

//! Files whose extents do not fit in the inode.

use super::{*, preallocations::preallocate, resizes::resize, trees::random, writes::{TIME, pattern, write}};

const BLOCK: u64 = 4096;
const MAX: usize = (4096 - 72) / 16;
const BMAP_BLOCK: u64 = 1 << 62;

/// Checks a file's extent list as Linux and xfs_repair do, and its blocks against the reverse map.
///
/// Returns the number of tree blocks at each level, from the leaves up.
pub(super) fn check_file(device: &Device, inode: u64) -> Vec<usize> {
    let superblock = device.superblock();
    let raw = device.inode_bytes(inode);
    let extents = device.mappings(inode);
    let fork_end = if raw[82] == 0 { raw.len() } else { 176 + usize::from(raw[82]) * 8 };
    let fork = &raw[176..fork_end];
    let large_counts = be64(&raw, 120).unwrap() & 16 != 0;
    let count = if large_counts { be64(&raw, 24).unwrap() } else { u64::from(be32(&raw, 76).unwrap()) };
    assert_eq!(count, extents.len() as u64);
    assert_eq!(raw[5], if extents.len() * 16 <= fork.len() { 2 } else { 3 });
    for pair in extents.windows(2) {
        let continues = pair[0].logical + u64::from(pair[0].blocks) == pair[1].logical
            && pair[0].physical + u64::from(pair[0].blocks) == pair[1].physical && pair[0].unwritten == pair[1].unwritten;
        assert!(!continues, "{pair:?}");
    }

    let mut levels = Vec::new();
    let mut tree = Vec::new();
    if raw[5] == 3 {
        let (level, count, max) = (usize::from(be16(fork, 0).unwrap()), usize::from(be16(fork, 2).unwrap()), (fork.len() - 4) / 16);
        assert!(level > 0 && (1..=max).contains(&count));
        let mut nodes: Vec<(u64, u64)> =
            (0..count).map(|index| (be64(fork, 4 + index * 8).unwrap(), be64(fork, 4 + max * 8 + index * 8).unwrap())).collect();
        let mut root = max;
        for level in (0..level).rev() {
            levels.insert(0, nodes.len());
            let mut below = Vec::new();
            for (index, &(key, block)) in nodes.iter().enumerate() {
                let offset = superblock.fsb_offset(block).unwrap();
                let image = device.read_at(offset, 4096).unwrap();
                crate::checksum(&image, 64).unwrap();
                let entries = usize::from(be16(&image, 6).unwrap());
                assert_eq!((be32(&image, 0).unwrap(), usize::from(be16(&image, 4).unwrap())), (0x424d_4133, level));
                assert_eq!((be64(&image, 24).unwrap(), be64(&image, 56).unwrap()), (offset / 512, inode));
                // The only child of the root can be smaller, but must not fit in the inode.
                let min = if nodes.len() == 1 { root + 1 } else { MAX / 2 };
                assert!((min..=MAX).contains(&entries), "{entries} entries at level {level}");
                let sibling = |index: Option<usize>| index.and_then(|index| nodes.get(index)).map_or(u64::MAX, |node| node.1);
                assert_eq!(be64(&image, 8).unwrap(), sibling(index.checked_sub(1)));
                assert_eq!(be64(&image, 16).unwrap(), sibling(Some(index + 1)));
                let first = be64(&image, 72).unwrap();
                assert_eq!(key, if level == 0 { first << 1 >> 10 } else { first });
                if level > 0 {
                    below.extend((0..entries).map(|index| {
                        (be64(&image, 72 + index * 8).unwrap(), be64(&image, 72 + MAX * 8 + index * 8).unwrap())
                    }));
                }
                tree.push(block);
            }
            root = if nodes.len() == 1 { 0 } else { root };
            nodes = below;
        }
    }
    let data: u64 = extents.iter().map(|extent| u64::from(extent.blocks)).sum();
    assert_eq!(be64(&raw, 64).unwrap(), data + tree.len() as u64);

    let (mut data, mut owned_tree) = (Vec::new(), Vec::new());
    for agno in 0..superblock.ag_count {
        device.check_group(agno);
        for (_, start, blocks, offset) in device.owners(agno).into_iter().filter(|(owner, ..)| *owner == inode) {
            let physical = u64::from(agno) << superblock.ag_block_log | u64::from(start);
            if offset & BMAP_BLOCK != 0 {
                assert_eq!(offset, BMAP_BLOCK);
                owned_tree.extend(physical..physical + u64::from(blocks));
            } else {
                data.push(Extent { logical: offset & !(1 << 61), physical, blocks, unwritten: offset >> 61 & 1 != 0 });
            }
        }
    }
    data.sort_by_key(|extent| extent.logical);
    // A reverse-map record can cover several extents at the limit of an extent's length.
    assert_eq!(data, extents);
    tree.sort_unstable();
    owned_tree.sort_unstable();
    assert_eq!(tree, owned_tree);
    levels
}

#[test]
fn trees_grow_and_shrink_by_several_levels() {
    const BLOCKS: u64 = 5200;
    let mut device = Device::clean();
    device.keeps_cuts = false;
    let inode = device.marker();
    let free = device.free_blocks();
    let mut journal = Journal::open(&device).unwrap();
    resize(&mut journal, &mut device, inode, 0);
    assert_eq!(preallocate(&mut journal, &mut device, inode, 0, BLOCKS * BLOCK), 1);
    let mut shapes = Vec::new();
    for block in (1..BLOCKS).step_by(2) {
        write(&mut journal, &mut device, inode, block * BLOCK, &[1]);
        if block % 64 == 1 { shapes.push(check_file(&device, inode)); }
    }
    assert_eq!(device.mappings(inode).len() as u64, BLOCKS);
    shapes.dedup();
    assert_eq!(shapes[..3], [vec![], vec![1], vec![2]]);
    assert_eq!(shapes.last().unwrap().len(), 2, "{shapes:?}");
    assert_eq!(shapes.last().unwrap()[1], 1);
    let highest = device.durable.clone();

    // Each write joins three extents.
    let mut rest: Vec<u64> = (0..BLOCKS).step_by(2).collect();
    let mut state = 0x9e37_79b9_7f4a_7c15;
    while !rest.is_empty() {
        let block = rest.swap_remove(random(&mut state) % rest.len());
        write(&mut journal, &mut device, inode, block * BLOCK, &[2]);
        if rest.len() % 200 == 0 { check_file(&device, inode); }
    }
    assert_eq!(check_file(&device, inode), []);
    assert_eq!(device.mappings(inode).len(), 1);
    let contents = device.contents(inode);
    assert!(contents.chunks(4096).enumerate().all(|(block, bytes)| {
        bytes[0] == 2 - (block % 2) as u8 && bytes[1..].iter().all(|byte| *byte == 0)
    }));

    let mut device = Device::with(highest);
    device.keeps_cuts = false;
    device.recover();
    let mut journal = Journal::open(&device).unwrap();
    for size in [5000, 4999, 2500, 1300, 1290, 700, 300, 251, 250, 30, 21, 3, 0] {
        resize(&mut journal, &mut device, inode, size * BLOCK - size.min(1) * 100);
        check_file(&device, inode);
        assert_eq!(device.mappings(inode).len() as u64, size);
    }
    assert_eq!(device.free_blocks(), free + 1);
}

/// Returns how many extents an inode has room for, and how many entries its root can have.
pub(super) fn room(device: &Device, inode: u64) -> (usize, usize) {
    let raw = device.inode_bytes(inode);
    let fork = if raw[82] == 0 { raw.len() - 176 } else { usize::from(raw[82]) * 8 };
    (fork / 16, (fork - 4) / 16)
}

/// Returns a device with a file of `extents` extents of one block with a hole after each.
pub(super) fn fragmented(extents: u64) -> (Device, u64) {
    let mut device = Device::clean();
    device.keeps_cuts = false;
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    resize(&mut journal, &mut device, inode, 0);
    for index in 0..extents { preallocate(&mut journal, &mut device, inode, index * 2 * BLOCK, BLOCK); }
    resize(&mut journal, &mut device, inode, extents * 2 * BLOCK);
    journal.close(&mut device).unwrap();
    (Device::with(device.durable), inode)
}

/// Fills the free blocks of the inode's group with tree blocks of the inode that claim to be newer than the log.
pub(super) fn soil_with_newer_blocks(device: &mut Device, inode: u64) {
    let superblock = device.superblock();
    let agno = (inode >> superblock.inodes_per_block_log >> superblock.ag_block_log) as u32;
    let first = u64::from(agno) << superblock.ag_block_log;
    let blocks = device.check_group(agno).0.into_iter().flat_map(|(start, blocks)| start..start + blocks.min(40));
    for block in blocks {
        let offset = superblock.fsb_offset(first | u64::from(block)).unwrap();
        device.patch(offset, 4096, 64, |image| {
            image.fill(0);
            image[..4].copy_from_slice(&0x424d_4133u32.to_be_bytes());
            image[24..32].copy_from_slice(&(offset / 512).to_be_bytes());
            image[32..40].copy_from_slice(&(1u64 << 32 | 9999).to_be_bytes());
            image[40..56].copy_from_slice(&superblock.uuid);
            image[56..64].copy_from_slice(&inode.to_be_bytes());
        });
    }
    device.cuts = vec![device.durable.clone()];
}

/// Checks that a crash at any point of a change leaves the old or the new file.
pub(super) fn check_crash_states(device: &Device, inode: u64, old: &[Extent], shape: &[usize]) {
    let new = device.mappings(inode);
    assert_ne!(old, new);
    assert_eq!(check_file(device, inode), shape);
    let states = device.crash_states().count();
    let mut committed = 0;
    for (state, mut crashed) in device.crash_states().step_by(states.div_ceil(60)) {
        crashed.recover();
        let extents = crashed.mappings(inode);
        assert!(extents == old || extents == new, "{state}");
        committed += usize::from(extents == new);
        check_file(&crashed, inode);
    }
    assert!(committed > 0 && committed < states);
}

#[test]
fn every_crash_state_of_a_growing_tree_recovers() {
    let device = Device::clean();
    let (extents, entries) = room(&device, device.marker());
    // A leaf that overflows gives half of its extents to a new one, which takes those that follow.
    for (extents, shape) in [(extents, vec![1]), (MAX, vec![2]), (126 * (entries + 1) - 1, vec![entries + 1, 1])] {
        let extents = extents as u64;
        let (mut device, inode) = fragmented(extents);
        soil_with_newer_blocks(&mut device, inode);
        let old = device.mappings(inode);
        let mut journal = Journal::open(&device).unwrap();
        write(&mut journal, &mut device, inode, extents * 2 * BLOCK, &pattern(4096));
        check_crash_states(&device, inode, &old, &shape);
    }
}

#[test]
fn every_crash_state_of_a_shrinking_tree_recovers() {
    let device = Device::clean();
    let (extents, entries) = room(&device, device.marker());
    // The inode gets room for all extents, or the last leaf has less than half of those that fit.
    for (extents, shape) in [(extents, vec![]), (250, vec![1]), (126 * (entries + 1) - 2, vec![entries])] {
        let extents = extents as u64;
        let (mut device, inode) = fragmented(extents + 2);
        let mut journal = Journal::open(&device).unwrap();
        device.keeps_cuts = false;
        resize(&mut journal, &mut device, inode, (extents + 1) * 2 * BLOCK);
        device.keeps_cuts = true;
        device.cuts = vec![device.durable.clone()];
        let old = device.mappings(inode);
        resize(&mut journal, &mut device, inode, extents * 2 * BLOCK);
        check_crash_states(&device, inode, &old, &shape);
    }
}

#[test]
fn one_transaction_can_take_blocks_from_two_groups() {
    let clean = Device::clean();
    let extents = room(&clean, clean.marker()).0 as u64;
    let (mut device, inode) = fragmented(extents);
    let superblock = device.superblock();
    let group = |block: u64| (block >> superblock.ag_block_log) as u32;
    let agno = group(inode >> superblock.inodes_per_block_log);
    device.fill_group(agno, inode + 1, 0);
    soil_with_newer_blocks(&mut device, inode);
    let old = device.mappings(inode);
    let mut journal = Journal::open(&device).unwrap();
    write(&mut journal, &mut device, inode, extents * 2 * BLOCK, &pattern(4096));

    let raw = device.inode_bytes(inode);
    let leaf = be64(&raw, 176 + 4 + room(&device, inode).1 * 8).unwrap();
    assert_eq!(group(leaf), agno);
    assert_ne!(group(device.mappings(inode).last().unwrap().physical), agno);
    check_crash_states(&device, inode, &old, &[1]);

    // The shrink gives them back in one transaction too.
    assert_eq!(resize(&mut journal, &mut device, inode, extents * 2 * BLOCK), 1);
    assert_eq!(device.mappings(inode), old);
    check_file(&device, inode);
}

#[test]
fn refuses_trees_in_inodes_of_several_sectors() {
    let (mut device, inode) = fragmented(300);
    let mut journal = Journal::open(&device).unwrap();
    let raw = device.inode_bytes(inode);
    journal.superblock.inode_size = 1024;
    let home = journal.superblock.inode_offset(inode).unwrap();
    device.patch(home, 1024, 100, |image| image[..512].copy_from_slice(&raw));
    let size = FileResize { inode, size: 0, permissions: 0o644, time: TIME };
    assert_eq!(journal.check_resize(&device, size), Err(JournalError::Refused(Error::Unsupported)));
}

#[test]
fn edits_a_tree_that_linux_wrote() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target/qualification/inputs/xfs/fragmented.xfs");
    let mut device = Device::clean();
    device.keeps_cuts = false;
    device.image = Mutex::new(File::open(path).unwrap());
    let superblock = device.superblock();
    let root = superblock.read_root(&device).unwrap();
    let inode = superblock.read_dir(&device, &root).unwrap().into_iter().find(|entry| entry.name == b"extents").unwrap().inode;
    let shape = check_file(&device, inode);
    assert!(shape[0] > 1);
    let mut journal = Journal::open(&device).unwrap();
    for index in 0..300 {
        write(&mut journal, &mut device, inode, (index * 4 + 1) * BLOCK, &pattern(4096));
        if index % 50 == 0 { check_file(&device, inode); }
    }
    let contents = device.contents(inode);
    for index in 0..1200 {
        assert_eq!(contents[index * 8192..][..4096], [65 + (index % 26) as u8; 4096], "block {index}");
        if index % 2 == 0 && index < 600 { assert_eq!(contents[index * 8192 + 4096..][..4096], pattern(4096)); }
    }
    for size in [2000, 1000, 500, 40, 0] {
        resize(&mut journal, &mut device, inode, size * BLOCK);
        check_file(&device, inode);
    }
}

#[test]
fn refuses_a_tree_that_contradicts_itself_or_the_reverse_map() {
    let (device, inode) = fragmented(300);
    let superblock = device.superblock();
    let raw = device.inode_bytes(inode);
    let blocks = [0, 1].map(|index| be64(&raw, 176 + 4 + (room(&device, inode).1 + index) * 8).unwrap());
    let [left, right] = blocks.map(|block| superblock.fsb_offset(block).unwrap());
    let size = FileResize { inode, size: 0, permissions: 0o644, time: TIME };
    let first_block = FileWrite { inode, offset: BLOCK, data: b"x", permissions: 0o644, time: TIME };
    for (offset, at) in [(left, 16), (right, 8), (right, 16)] {
        let mut device = Device::with(device.durable.clone());
        device.patch(offset, 4096, 64, |image| image[at..at + 8].copy_from_slice(&blocks[0].wrapping_add(7).to_be_bytes()));
        let mut journal = Journal::open(&device).unwrap();
        assert_eq!(journal.write(&mut device, first_block), Err(JournalError::Refused(Error::Corrupt)));
        assert_eq!(device.writes, 0);
    }

    // Another inode owns the first leaf, which only the end of the shrink frees.
    let mut device = Device::with(device.durable.clone());
    let agno = (blocks[0] >> superblock.ag_block_log) as u32;
    let start = (blocks[0] & ((1 << superblock.ag_block_log) - 1)) as u32;
    let agf = device.read_at(device.group_block(agno, 0) + SECTOR as u64, SECTOR).unwrap();
    let mut leaf = be32(&agf, 24).unwrap();
    for _ in 1..be32(&agf, 36).unwrap() {
        let image = device.read_at(device.group_block(agno, leaf), 4096).unwrap();
        let count = usize::from(be16(&image, 6).unwrap());
        let max = 4040 / 44;
        let index = (0..count).rposition(|index| be32(&image, 56 + index * 40).unwrap() <= start).unwrap();
        leaf = be32(&image, 56 + max * 40 + index * 4).unwrap();
    }
    device.patch(device.group_block(agno, leaf), 4096, 52, |image| {
        let record = image[56..].chunks_mut(24).rfind(|record| (1..=start).contains(&be32(record, 0).unwrap())).unwrap();
        record[8..16].copy_from_slice(&(inode + 1).to_be_bytes());
    });
    let journal = Journal::open(&device).unwrap();
    assert_eq!(journal.check_resize(&device, size), Err(JournalError::Refused(Error::Unsupported)));
    assert_eq!(journal.check_resize(&device, FileResize { size: 600 * BLOCK, ..size }), Ok(()));
}
