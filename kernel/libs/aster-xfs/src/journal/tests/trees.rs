// SPDX-License-Identifier: MPL-2.0

//! Edits of free-space and reverse-map trees that have several blocks.

use super::{*, writes::{TIME, pattern, write}};
use crate::space::{AGF_BUFFER, AGFL_BUFFER};

const AGI_BUFFER: u8 = 7;

const GROUP_OWNER: u64 = u64::MAX - 4;
const INODE_TREE_OWNER: u64 = u64::MAX - 5;
const INODE_OWNER: u64 = u64::MAX - 6;
const SHARED_TREE_OWNER: u64 = u64::MAX - 7;
pub(super) const UNFINISHED_COPY_OWNER: u64 = u64::MAX - 8;
const NO_BLOCK: u32 = u32::MAX;

/// A tree as it is on disk: its leaf records, its blocks and the entries of its smallest block.
struct Walk {
    records: Vec<Vec<u8>>,
    blocks: Vec<u32>,
    levels: u32,
}

type Key = (u64, u64, u64);

/// The shape of one kind of tree, written independently of the code under test.
struct Shape {
    magic: u32,
    record: usize,
    key: usize,
    low: fn(&[u8]) -> Key,
    /// Only trees whose records can overlap store the highest key.
    high: Option<fn(&[u8]) -> Key>,
    stored: fn(&[u8]) -> Key,
}

fn number(bytes: &[u8], at: usize) -> u64 { u64::from(be32(bytes, at).unwrap()) }

const BY_BLOCK: Shape = Shape {
    magic: 0x4142_3342, record: 8, key: 8, low: |record| (number(record, 0), 0, 0), high: None, stored: |key| (number(key, 0), 0, 0),
};
const BY_SIZE: Shape = Shape {
    magic: 0x4142_3343, record: 8, key: 8, low: |record| (number(record, 4), number(record, 0), 0), high: None,
    stored: |key| (number(key, 4), number(key, 0), 0),
};
const REVERSE_MAP: Shape = Shape {
    magic: 0x524d_4233, record: 24, key: 20,
    low: |record| (number(record, 0), be64(record, 8).unwrap(), be64(record, 16).unwrap() & !(1 << 61)),
    high: Some(|record| {
        let last = number(record, 4) - 1;
        let (owner, offset) = (be64(record, 8).unwrap(), be64(record, 16).unwrap() & !(1 << 61));
        let is_data = owner >> 63 == 0 && offset & (1 << 62) == 0;
        (number(record, 0) + last, owner, if is_data { offset + last } else { offset })
    }),
    stored: |key| (number(key, 0), be64(key, 4).unwrap(), be64(key, 12).unwrap()),
};

const SHARED: Shape = Shape {
    magic: 0x5233_4643, record: 12, key: 4, low: |record| (number(record, 0), 0, 0), high: None, stored: |key| (number(key, 0), 0, 0),
};

const fn chunks(magic: u32) -> Shape {
    Shape { magic, record: 16, key: 4, low: |record| (number(record, 0), 0, 0), high: None, stored: |key| (number(key, 0), 0, 0) }
}

impl Device {
    pub(super) fn group_block(&self, agno: u32, block: u32) -> u64 {
        let superblock = self.superblock();
        (u64::from(agno) * u64::from(superblock.ag_blocks()) + u64::from(block)) * 4096
    }

    /// Reads a whole tree and checks what Linux and xfs_repair require of it.
    fn walk(&self, agno: u32, shape: &Shape, root: u32, levels: u32) -> Walk {
        let mut walk = Walk { records: Vec::new(), blocks: Vec::new(), levels };
        let mut last = vec![NO_BLOCK; levels as usize];
        let mut next = vec![NO_BLOCK; levels as usize];
        self.descend(agno, shape, root, levels - 1, root, &mut walk, &mut last, &mut next);
        assert!(next.iter().all(|&block| block == NO_BLOCK));
        assert!(walk.records.is_sorted_by(|left, right| (shape.low)(left) < (shape.low)(right)));
        walk
    }

    #[expect(clippy::too_many_arguments, reason = "a recursive walk carries its position")]
    fn descend(
        &self, agno: u32, shape: &Shape, block: u32, level: u32, root: u32, walk: &mut Walk, last: &mut [u32], next: &mut [u32],
    ) -> (Key, Key) {
        let image = self.read_at(self.group_block(agno, block), 4096).unwrap();
        crate::checksum(&image, 52).unwrap();
        assert_eq!((be32(&image, 0).unwrap(), u32::from(be16(&image, 4).unwrap())), (shape.magic, level));
        let entry = if shape.high.is_some() { 2 * shape.key } else { shape.key };
        let max = 4040 / if level == 0 { shape.record } else { entry + 4 };
        let count = usize::from(be16(&image, 6).unwrap());
        let min = if block != root { max / 2 } else if level == 0 { 0 } else { 2 };
        assert!((min..=max).contains(&count), "{count} entries in block {block} of level {level}");
        assert_eq!(be32(&image, 8).unwrap(), last[level as usize]);
        if last[level as usize] != NO_BLOCK { assert_eq!(next[level as usize], block); }
        last[level as usize] = block;
        next[level as usize] = be32(&image, 12).unwrap();
        walk.blocks.push(block);
        let entries = &image[56..];
        let (mut low, mut high) = (None, None);
        for index in 0..count {
            let (first, highest) = if level == 0 {
                let record = &entries[index * shape.record..][..shape.record];
                walk.records.push(record.to_vec());
                ((shape.low)(record), shape.high.map_or((shape.low)(record), |high| high(record)))
            } else {
                let key = &entries[index * entry..][..entry];
                let child = be32(entries, max * entry + index * 4).unwrap();
                let range = self.descend(agno, shape, child, level - 1, root, walk, last, next);
                assert_eq!((shape.stored)(key), range.0);
                if shape.high.is_some() { assert_eq!((shape.stored)(&key[shape.key..]), range.1); }
                range
            };
            low = low.or(Some(first));
            high = high.max(Some(highest));
        }
        (low.unwrap_or_default(), high.unwrap_or_default())
    }

    /// Returns the owner, first block, length and file offset of each reverse-map record of a group.
    pub(super) fn owners(&self, agno: u32) -> Vec<(u64, u32, u32, u64)> {
        let agf = self.read_at(self.group_block(agno, 0) + SECTOR as u64, SECTOR).unwrap();
        self.walk(agno, &REVERSE_MAP, be32(&agf, 24).unwrap(), be32(&agf, 36).unwrap()).records.iter().map(|record| {
            (be64(record, 8).unwrap(), be32(record, 0).unwrap(), be32(record, 4).unwrap(), be64(record, 16).unwrap())
        }).collect()
    }

    /// Checks all space metadata of a group against each other and returns its free extents and the levels of its trees.
    pub(super) fn check_group(&self, agno: u32) -> (Vec<(u32, u32)>, [u32; 3]) {
        let agf = self.read_at(self.group_block(agno, 0) + SECTOR as u64, SECTOR).unwrap();
        let agfl = self.read_at(self.group_block(agno, 0) + 3 * SECTOR as u64, SECTOR).unwrap();
        self.superblock().validate_ag(agno, &agf, &self.read_at(self.group_block(agno, 0) + 2 * SECTOR as u64, SECTOR).unwrap(), &agfl).unwrap();
        let field = |at| be32(&agf, at).unwrap();
        let [by_block, by_size, owners] = [(BY_BLOCK, 16), (BY_SIZE, 20), (REVERSE_MAP, 24)]
            .map(|(shape, at)| self.walk(agno, &shape, field(at), field(at + 12)));
        let extent = |record: &Vec<u8>| (be32(record, 0).unwrap(), be32(record, 4).unwrap());
        let free: Vec<_> = by_block.records.iter().map(extent).collect();
        let mut sorted: Vec<_> = by_size.records.iter().map(extent).collect();
        sorted.sort_unstable();
        assert_eq!(free, sorted);
        assert_eq!(field(52), free.iter().map(|extent| extent.1).sum::<u32>());
        assert_eq!(field(56), free.iter().map(|extent| extent.1).max().unwrap_or(0));

        // Each block is free or has an owner, and neighbors that could be one record are.
        let mut all: Vec<_> = free.iter().map(|&(start, blocks)| (start, blocks, 0, 0)).collect();
        all.extend(owners.records.iter().map(|record| {
            let (start, blocks) = extent(record);
            (start, blocks, be64(record, 8).unwrap(), be64(record, 16).unwrap())
        }));
        all.sort_unstable();
        let mut uses = vec![0u32; field(12) as usize];
        for &(start, blocks, ..) in &all { for block in &mut uses[start as usize..(start + blocks) as usize] { *block += 1; } }
        assert!(uses.iter().all(|&count| count > 0));
        let mut counted: Vec<(u32, u32, u32)> = Vec::new();
        for (block, &count) in (0..).zip(&uses).filter(|(_, count)| **count > 1) {
            match counted.last_mut() {
                Some((start, blocks, last)) if *start + *blocks == block && *last == count => *blocks += 1,
                _ => counted.push((block, 1, count)),
            }
        }
        // Only files share blocks.
        for &(start, blocks, owner, _) in all.iter().filter(|extent| extent.2 >> 63 != 0 || extent.2 == 0) {
            assert!(uses[start as usize..(start + blocks) as usize].iter().all(|&count| count == 1), "owner {owner}");
        }
        let shared = self.walk(agno, &SHARED, field(88), field(92));
        let recorded: Vec<_> = shared.records.iter().map(|record| (extent(record).0, extent(record).1, be32(record, 8).unwrap())).collect();
        let copies = all.iter().filter(|extent| extent.2 == UNFINISHED_COPY_OWNER).map(|&(start, blocks, ..)| (1 << 31 | start, blocks, 1));
        assert_eq!(recorded, counted.into_iter().chain(copies).collect::<Vec<_>>());
        for pair in all.windows(2) { assert!(pair[0].2 != pair[1].2 || pair[0].2 >> 63 == 0 && pair[0].2 != 0, "{pair:?}"); }

        let count = field(48) as usize;
        assert_eq!((field(40) as usize + count) % 119, (field(44) as usize + 1) % 119);
        let list = (0..count).map(|index| be32(&agfl, 36 + (field(40) as usize + index) % 119 * 4).unwrap());
        let mut group: Vec<u32> = [&by_block, &by_size, &owners].iter().flat_map(|walk| walk.blocks.iter().copied()).chain(list).collect();
        let trees = group.len() - count;
        group.sort_unstable();
        let owned = |owner| -> Vec<u32> { all.iter().filter(|extent| extent.2 == owner).flat_map(|extent| extent.0..extent.0 + extent.1).collect() };
        assert_eq!(group, owned(GROUP_OWNER));
        let mut blocks = shared.blocks;
        blocks.sort_unstable();
        assert_eq!((field(84) as usize, blocks), (owned(SHARED_TREE_OWNER).len(), owned(SHARED_TREE_OWNER)));
        assert_eq!((field(60) as usize, field(80) as usize), (trees - 3, owners.blocks.len()));
        (free, [by_block.levels, by_size.levels, owners.levels])
    }

    /// Checks the inode B-trees of a group against its header, its reverse map and its inodes, and
    /// returns the number of inodes, the free ones and the levels of the trees.
    pub(super) fn check_inodes(&self, agno: u32) -> (u32, u32, [u32; 2]) {
        let agi = self.read_at(self.group_block(agno, 0) + 2 * SECTOR as u64, SECTOR).unwrap();
        let field = |at| be32(&agi, at).unwrap();
        let all = self.walk(agno, &chunks(0x4941_4233), field(20), field(24));
        let free = self.walk(agno, &chunks(0x4649_4233), field(328), field(332));
        assert_eq!((field(336) as usize, field(340) as usize), (all.blocks.len(), free.blocks.len()));
        let free_count = |record: &Vec<u8>| be64(record, 8).unwrap().count_ones();
        assert_eq!(free.records, all.records.iter().filter(|record| free_count(record) != 0).cloned().collect::<Vec<_>>());
        for record in &all.records { assert_eq!((record[4..7].to_vec(), u32::from(record[7])), (vec![0, 0, 64], free_count(record))); }
        assert_eq!(field(16) as usize, 64 * all.records.len());
        assert_eq!(field(28), all.records.iter().map(free_count).sum::<u32>());

        let owned = |owner| -> Vec<u32> {
            self.owners(agno).iter().filter(|extent| extent.0 == owner).flat_map(|extent| extent.1..extent.1 + extent.2).collect()
        };
        let mut trees = [all.blocks, free.blocks].concat();
        trees.sort_unstable();
        assert_eq!(trees, owned(INODE_TREE_OWNER));
        let blocks: Vec<u32> = all.records.iter().flat_map(|record| (0..8).map(|index| be32(record, 0).unwrap() / 8 + index)).collect();
        assert_eq!(blocks, owned(INODE_OWNER));

        let superblock = self.superblock();
        for record in &all.records {
            let first = be32(record, 0).unwrap();
            assert_eq!(first % 64, 0);
            for index in 0..64 {
                let inode = u64::from(agno) << superblock.ag_block_log << superblock.inodes_per_block_log | u64::from(first + index);
                let raw = self.inode_bytes(inode);
                crate::checksum(&raw, 100).unwrap();
                assert_eq!((&raw[..2], raw[4], be64(&raw, 152)), (&b"IN"[..], 3, Ok(inode)));
                let is_free = be64(record, 8).unwrap() >> index & 1 != 0;
                assert_eq!(be16(&raw, 2).unwrap() == 0, is_free, "inode {inode}");
            }
        }
        (field(16), field(28), [all.levels, free.levels])
    }

    /// Returns the first block, the length and the number of owners of each shared extent of a group.
    pub(super) fn shared_extents(&self, agno: u32) -> Vec<(u32, u32, u32)> {
        let agf = self.read_at(self.group_block(agno, 0) + SECTOR as u64, SECTOR).unwrap();
        let tree = self.walk(agno, &SHARED, be32(&agf, 88).unwrap(), be32(&agf, 92).unwrap());
        tree.records.iter().map(|record| (be32(record, 0).unwrap(), be32(record, 4).unwrap(), be32(record, 8).unwrap())).collect()
    }

    /// Applies metadata as a completed transaction would.
    pub(super) fn apply(&mut self, buffers: Vec<LoggedBuffer>) {
        for buffer in buffers {
            let checksum = match buffer.kind { AGF_BUFFER => 216, AGFL_BUFFER => 32, AGI_BUFFER => 312, _ => 52 };
            self.patch(buffer.offset, buffer.image.len(), checksum, |image| image.copy_from_slice(&buffer.image));
        }
    }

    fn take_blocks(&mut self, superblock: &Superblock, agno: u32, inode: u64, logical: u64, blocks: u32) -> Extent {
        let request = Request { inode, logical, blocks, unwritten: false, goal: None };
        let allocation = allocate(superblock, self, agno, &request).unwrap().unwrap();
        self.apply(allocation.buffers);
        allocation.extent
    }
}

/// Returns pseudorandom numbers that are the same in each run.
pub(super) fn random(state: &mut u64) -> usize {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (*state >> 16) as usize
}

#[test]
fn trees_grow_and_shrink_by_several_levels() {
    let mut device = Device::clean();
    let superblock = device.superblock();
    let (agno, inode) = (1, device.marker());
    let (free, levels) = device.check_group(agno);
    assert_eq!(levels, [1; 3]);
    // Even file blocks only, so that no two mappings are one record.
    let mut taken: Vec<Extent> = (0..9000).map(|index| device.take_blocks(&superblock, agno, inode, index * 2, 1)).collect();
    assert_eq!(device.check_group(agno).1[2], 3);

    let mut state = 0x9e37_79b9_7f4a_7c15;
    for index in (0..taken.len()).rev().step_by(2) {
        device.apply(free_extent(&superblock, &device, inode, &taken.swap_remove(index)).unwrap());
    }
    assert_eq!(device.check_group(agno).1, [2; 3]);
    for step in 0..1500 {
        if random(&mut state).is_multiple_of(2) {
            taken.push(device.take_blocks(&superblock, agno, inode, (20_000 + step) * 2, 1));
        } else {
            let extent = taken.swap_remove(random(&mut state) % taken.len());
            device.apply(free_extent(&superblock, &device, inode, &extent).unwrap());
        }
        if step % 300 == 0 { device.check_group(agno); }
    }
    while !taken.is_empty() {
        let extent = taken.swap_remove(random(&mut state) % taken.len());
        device.apply(free_extent(&superblock, &device, inode, &extent).unwrap());
        if taken.len() % 1000 == 0 { device.check_group(agno); }
    }
    let (left, levels) = device.check_group(agno);
    assert_eq!(levels, [1; 3]);
    // The free list can hold other blocks than before.
    let blocks = |free: &[(u32, u32)]| free.iter().map(|extent| extent.1).sum::<u32>();
    assert!(blocks(&left).abs_diff(blocks(&free)) <= 6);
}

/// Returns a volume where allocating two blocks for the marker file splits blocks in the trees of
/// its group and logs more than `minimum` bytes, with the file's inode and group.
fn before_a_split(minimum: usize) -> (Device, u64, u32) {
    let mut device = Device::clean();
    let superblock = device.superblock();
    let inode = device.marker();
    let agno = (inode >> superblock.inodes_per_block_log >> superblock.ag_block_log) as u32;
    // Another inode owns the blocks between, so that they never join the file. Single free blocks
    // that no request takes make the free-space trees higher.
    let owner = inode + 1;
    let single: Vec<_> = (0..2000).map(|index| device.take_blocks(&superblock, agno, owner, index * 3, 1)).collect();
    for extent in single.iter().step_by(2) { device.apply(free_extent(&superblock, &device, owner, extent).unwrap()); }
    for index in 0.. {
        let request = Request { inode, logical: 1, blocks: 2, unwritten: false, goal: None };
        let next = allocate(&superblock, &device, agno, &request).unwrap().unwrap();
        let logged: usize = next.buffers.iter().map(|buffer| buffer.image.len()).sum();
        if logged > minimum && next.buffers.iter().any(|buffer| buffer.replaces_unused) { break; }
        device.take_blocks(&superblock, agno, owner, 10_000 + index * 3, 2);
    }
    device.cuts = vec![device.durable.clone()];
    (device, inode, agno)
}

#[test]
fn every_crash_state_of_a_split_recovers() {
    // A log record holds 32 KiB, so the second transaction needs two.
    for (minimum, records) in [(0, 1), (32 * 1024, 2)] {
        let (mut device, inode, agno) = before_a_split(minimum);
        let old = device.contents(inode);
        let free = device.free_blocks();
        let mut journal = Journal::open(&device).unwrap();
        let data = pattern(8192);
        write(&mut journal, &mut device, inode, 4096, &data);
        // The data, the log records, and the bodies and headers of the home blocks.
        assert_eq!(device.flushes, 3 + records);
        device.check_group(agno);
        journal.close(&mut device).unwrap();
        let mut new = old.clone();
        new.resize(4096, 0);
        new.extend(&data);
        let mut committed = 0;
        // Reading the log for each state is slow, and the larger transaction has many states.
        for (state, mut crashed) in device.crash_states().step_by(if records == 1 { 1 } else { 5 }) {
            crashed.recover();
            crashed.check_group(agno);
            let contents = crashed.contents(inode);
            assert!(contents == old || contents == new, "{state}");
            assert_eq!(crashed.free_blocks(), free - 2 * u64::from(contents == new), "{state}");
            committed += usize::from(contents == new);
            // The journal can continue from every state.
            let mut journal = Journal::open(&crashed).unwrap();
            write(&mut journal, &mut crashed, inode, 4096, &data);
            assert_eq!(crashed.contents(inode), new, "{state}");
        }
        assert!(committed > 0);
    }
}

#[test]
fn an_old_block_that_looks_newer_does_not_stop_replay() {
    let (mut device, inode, agno) = before_a_split(0);
    // Each block of the free list holds a leaf that claims to be newer than the log.
    let agf = device.read_at(device.group_block(agno, 0) + SECTOR as u64, SECTOR).unwrap();
    let agfl = device.read_at(device.group_block(agno, 0) + 3 * SECTOR as u64, SECTOR).unwrap();
    let leaf = device.read_at(device.group_block(agno, be32(&agf, 16).unwrap()), 4096).unwrap();
    for index in 0..be32(&agf, 48).unwrap() {
        let slot = (be32(&agf, 40).unwrap() + index) % 119;
        let offset = device.group_block(agno, be32(&agfl, 36 + slot as usize * 4).unwrap());
        device.patch(offset, 4096, 52, |image| {
            image.copy_from_slice(&leaf);
            image[16..24].copy_from_slice(&(offset / SECTOR as u64).to_be_bytes());
            image[24..32].copy_from_slice(&(1u64 << 32 | 9999).to_be_bytes());
        });
    }
    device.cuts = vec![device.durable.clone()];
    let mut journal = Journal::open(&device).unwrap();
    let old = device.contents(inode);
    write(&mut journal, &mut device, inode, 4096, &pattern(8192));
    let new = device.contents(inode);
    let mut committed = 0;
    for cut in 0..device.cuts.len() {
        let mut crashed = device.crash(cut);
        crashed.recover();
        crashed.check_group(agno);
        let contents = crashed.contents(inode);
        assert!(contents == old || contents == new, "{cut}");
        committed += usize::from(contents == new);
    }
    assert!(committed > 0);
}

#[test]
fn a_tree_refuses_a_spare_block_that_is_in_use() {
    let (device, inode, agno) = before_a_split(0);
    let superblock = device.superblock();
    let header = device.group_block(agno, 0);
    let [agf, agi, agfl] = [1, 2, 3].map(|index| device.read_at(header + index * SECTOR as u64, SECTOR).unwrap());
    let first = be32(&agf, 40).unwrap() as usize;
    let entry = |index: usize| 36 + (first + index) % 119 * 4;
    let request = Request { inode, logical: 1, blocks: 2, unwritten: false, goal: None };
    assert!(allocate(&superblock, &device, agno, &request).unwrap().is_some());
    let file_block = (device.mappings(inode)[0].physical & ((1 << superblock.ag_block_log) - 1)) as u32;
    // Another entry of the list, the root of the inode tree, a block of a file and one after the end of the group.
    let used = [be32(&agfl, entry(1)).unwrap(), be32(&agi, 20).unwrap(), file_block, superblock.ag_blocks()];
    for block in used {
        let mut device = Device::with(device.durable.clone());
        device.patch(header + 3 * SECTOR as u64, SECTOR, 32, |agfl| agfl[entry(0)..][..4].copy_from_slice(&block.to_be_bytes()));
        assert_eq!(allocate(&superblock, &device, agno, &request).err(), Some(Error::Corrupt), "block {block}");
    }
}

#[test]
fn a_tree_without_spare_blocks_refuses_to_grow() {
    let (mut device, inode, agno) = before_a_split(0);
    let header = device.group_block(agno, 0);
    device.patch(header + SECTOR as u64, SECTOR, 216, |agf| {
        let first = be32(agf, 40).unwrap();
        agf[44..48].copy_from_slice(&((first + 118) % 119).to_be_bytes());
        agf[48..52].fill(0);
    });
    let superblock = device.superblock();
    let request = Request { inode, logical: 1, blocks: 2, unwritten: false, goal: None };
    assert_eq!(allocate(&superblock, &device, agno, &request).err(), Some(Error::Unsupported));
    // Another group has room.
    let mut journal = Journal::open(&device).unwrap();
    let data = pattern(8192);
    let request = FileWrite { inode, offset: 4096, data: &data, permissions: 0o644, time: TIME };
    assert_eq!(journal.write(&mut device, request), Ok(8192));
    assert_ne!(device.mappings(inode)[1].physical >> superblock.ag_block_log, u64::from(agno));
}

#[test]
fn edits_trees_that_linux_wrote() {
    let mut device = Device::with_fixture("fragmented", Sectors::new());
    let inode = device.marker();
    assert_eq!(device.check_group(0).1, [2; 3]);
    let mut journal = Journal::open(&device).unwrap();
    for index in 1..8 {
        write(&mut journal, &mut device, inode, index * 8192, &pattern(4096));
        // The leaves are half full, so the first write joins some and logs two records.
        if index == 1 { assert_eq!(device.flushes, 5); }
        device.check_group(0);
    }
    let size = FileResize { inode, size: 0, permissions: 0o644, time: TIME };
    while journal.resize(&mut device, size).unwrap() { device.check_group(0); }
    assert_eq!(device.check_group(0).1, [2; 3]);
}
