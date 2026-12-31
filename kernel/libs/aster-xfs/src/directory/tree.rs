// SPDX-License-Identifier: MPL-2.0

//! The index of a directory that has too many names for one block.
//!
//! The leaves of the tree hold the hash and the position of each name, in the
//! order of the hashes. The nodes above them hold the last hash of each block
//! below. The root is always the first block of the index.

use alloc::{collections::BTreeMap, vec, vec::Vec};
use core::ops::Range;

use crate::Error;

/// No tree of a volume that Linux mounts is higher.
const MAX_LEVELS: u16 = 6;

/// A block of the tree as it is on disk.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct TreeBlock {
    /// The distance from the leaves.
    pub(super) level: u16,
    pub(super) next: u32,
    pub(super) previous: u32,
    /// A hash in the upper half, with a position in a leaf, or a block in a node, in the lower half.
    pub(super) entries: Vec<u64>,
}

/// The tree in memory, with the changes that are not on disk.
#[derive(Debug)]
pub(super) struct Tree {
    /// The number of the root in file blocks.
    root: u64,
    /// The number of entries that fit in a block.
    capacity: usize,
    /// The entries of all leaves in order. Those that Linux removed have the position 0.
    entries: Vec<u64>,
    /// The blocks of each level from the leaves up. The last level is the root.
    levels: Vec<Vec<Block>>,
    /// The blocks on disk.
    stored: BTreeMap<u64, TreeBlock>,
}

/// A block and the number of its entries, which follow those of the block before it.
#[derive(Debug)]
struct Block {
    number: u64,
    count: usize,
}

impl Tree {
    /// Returns a tree of one block that is not on disk.
    pub(super) fn new(root: u64, capacity: usize, entries: Vec<u64>) -> Self {
        let leaf = Block { number: root, count: entries.len() };
        Self { root, capacity, entries, levels: vec![vec![leaf]], stored: BTreeMap::new() }
    }

    /// Builds the tree from its blocks on disk.
    ///
    /// # Errors
    /// Returns `Corrupt` unless the blocks form one ordered tree.
    pub(super) fn read(root: u64, capacity: usize, stored: BTreeMap<u64, TreeBlock>) -> Result<Self, Error> {
        let top = stored.get(&root).ok_or(Error::Corrupt)?.level;
        if top >= MAX_LEVELS { return Err(Error::Corrupt); }
        let mut levels = Vec::new();
        let mut entries = vec![root];
        for level in (0..=top).rev() {
            if entries.len() > stored.len() { return Err(Error::Corrupt); }
            let mut blocks = Vec::new();
            let mut below = Vec::new();
            for number in entries.iter().map(|entry| entry & u64::from(u32::MAX)) {
                let block = stored.get(&number).filter(|block| block.level == level && (1..=capacity).contains(&block.entries.len()));
                let block = block.ok_or(Error::Corrupt)?;
                blocks.push(Block { number, count: block.entries.len() });
                below.extend(&block.entries);
            }
            levels.insert(0, blocks);
            entries = below;
        }
        let mut tree = Self { root, capacity, entries, levels, stored: BTreeMap::new() };
        // This also proves the links and the hashes of the nodes, and that no block is outside the tree.
        if !tree.entries.is_sorted_by_key(|entry| hash(*entry)) || tree.blocks() != stored { return Err(Error::Corrupt); }
        tree.stored = stored;
        Ok(tree)
    }

    /// Returns the entries of the names that exist.
    pub(super) fn live_entries(&self) -> impl Iterator<Item = u64> { self.entries.iter().copied().filter(|entry| is_live(*entry)) }

    pub(super) fn numbers(&self) -> impl Iterator<Item = u64> { self.levels.iter().flatten().map(|block| block.number) }

    /// Returns the blocks that differ from those on disk.
    pub(super) fn changed_blocks(&self) -> Vec<(u64, TreeBlock)> {
        self.blocks().into_iter().filter(|(number, block)| self.stored.get(number) != Some(block)).collect()
    }

    /// Records that the disk has the blocks as they are now.
    pub(super) fn mark_stored(&mut self) { self.stored = self.blocks(); }

    pub(super) fn insert(&mut self, entry: u64) {
        // A search takes the first leaf whose last hash is not smaller.
        let found = self.leaves().enumerate().find(|(_, range)| hash(self.entries[range.end - 1]) >= hash(entry));
        let leaf = found.map_or(self.levels[0].len() - 1, |(leaf, _)| leaf);
        let range = self.clean_leaf(leaf);
        let position = range.start + self.entries[range].partition_point(|other| hash(*other) < hash(entry));
        self.entries.insert(position, entry);
        self.grow(0, leaf);
    }

    /// Removes an entry, and returns whether there was one.
    pub(super) fn remove(&mut self, entry: u64) -> bool {
        let Some(position) = self.entries.iter().position(|other| *other == entry) else { return false };
        let Some(leaf) = self.leaves().position(|range| range.contains(&position)) else { return false };
        self.entries.remove(position);
        self.levels[0][leaf].count -= 1;
        self.clean_leaf(leaf);
        self.shrink(0, leaf);
        true
    }

    /// Returns the ranges of entries that the leaves hold.
    fn leaves(&self) -> impl Iterator<Item = Range<usize>> { ranges(&self.levels[0]) }

    /// Forgets the removed entries of a leaf and returns the range of the others.
    fn clean_leaf(&mut self, leaf: usize) -> Range<usize> {
        let Range { start, end } = self.leaves().nth(leaf).unwrap_or_default();
        let live: Vec<u64> = self.entries[start..end].iter().copied().filter(|entry| is_live(*entry)).collect();
        let count = live.len();
        self.entries.splice(start..end, live);
        self.levels[0][leaf].count = count;
        start..start + count
    }

    /// Counts a new entry of a block, and splits the block if it has too many.
    fn grow(&mut self, level: usize, index: usize) {
        let block = &mut self.levels[level][index];
        block.count += 1;
        if block.count <= self.capacity { return; }
        let count = block.count / 2;
        let rest = block.count - count;
        block.count = count;
        let number = self.unused_number();
        self.levels[level].insert(index + 1, Block { number, count: rest });
        if level + 1 < self.levels.len() {
            let (parent, _) = self.parent(level, index);
            self.grow(level + 1, parent);
        } else {
            self.levels[level][index].number = self.unused_number();
            self.levels.push(vec![Block { number: self.root, count: 2 }]);
        }
    }

    /// Removes a block that lost entries if it is empty or its neighbour has room for the rest.
    fn shrink(&mut self, level: usize, index: usize) {
        if level + 1 == self.levels.len() {
            // A node with one block below it is of no use as the root.
            while let [.., below, top] = &mut self.levels[..] && top[0].count == 1 {
                below[0].number = self.root;
                self.levels.pop();
            }
            return;
        }
        let (parent, siblings) = self.parent(level, index);
        let blocks = &mut self.levels[level];
        let count = blocks[index].count;
        if count > 0 {
            // Like Linux, this leaves room in the block for new entries.
            let has_room = |other: &usize| siblings.contains(other) && count <= self.capacity / 2 && blocks[*other].count + count <= self.capacity / 4 * 3;
            let Some(other) = [index + 1, index.wrapping_sub(1)].into_iter().find(has_room) else { return };
            let removed = blocks.remove(index.max(other));
            blocks[index.min(other)].count += removed.count;
        } else {
            blocks.remove(index);
        }
        self.levels[level + 1][parent].count -= 1;
        self.shrink(level + 1, parent);
    }

    /// Returns the node that names a block, and the range of all blocks that it names.
    fn parent(&self, level: usize, index: usize) -> (usize, Range<usize>) {
        ranges(&self.levels[level + 1]).enumerate().find(|(_, range)| range.contains(&index)).unwrap_or_default()
    }

    /// Returns the first file block of the index that the tree does not use.
    fn unused_number(&self) -> u64 {
        let mut numbers: Vec<u64> = self.numbers().collect();
        numbers.sort_unstable();
        (self.root..).zip(numbers).find(|(expected, number)| expected != number).map_or(self.root + self.numbers().count() as u64, |(expected, _)| expected)
    }

    fn blocks(&self) -> BTreeMap<u64, TreeBlock> {
        let mut result = BTreeMap::new();
        let mut entries = self.entries.clone();
        for (level, blocks) in (0..).zip(&self.levels) {
            let number = |index: usize| blocks.get(index).map_or(0, |block| block.number as u32);
            let mut above = Vec::new();
            for (index, range) in ranges(blocks).enumerate() {
                let own = entries[range].to_vec();
                let last = own.last().map_or(0, |last| hash(*last));
                above.push(u64::from(last) << 32 | u64::from(number(index)));
                let block = TreeBlock { level, next: number(index + 1), previous: number(index.wrapping_sub(1)), entries: own };
                result.insert(blocks[index].number, block);
            }
            entries = above;
        }
        result
    }
}

/// Returns the ranges of the entries of blocks that follow each other.
fn ranges(blocks: &[Block]) -> impl Iterator<Item = Range<usize>> {
    blocks.iter().scan(0, |end, block| {
        let start = *end;
        *end += block.count;
        Some(start..*end)
    })
}

fn hash(entry: u64) -> u32 { (entry >> 32) as u32 }

pub(super) fn is_live(entry: u64) -> bool { entry as u32 != 0 }

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks a tree by reading its blocks, and returns the number of its levels.
    fn check(tree: &Tree, expected: &[u64]) -> usize {
        let read = Tree::read(tree.root, tree.capacity, tree.blocks()).unwrap();
        let mut entries: Vec<u64> = read.live_entries().collect();
        entries.sort_unstable();
        assert_eq!(entries, expected);
        for levels in tree.levels.windows(2) { assert!(levels[1].len() < levels[0].len()); }
        tree.levels.len()
    }

    /// Returns entries in a scattered order. `hashes` is the number of different hashes.
    fn scattered(count: u64, hashes: u64) -> Vec<u64> {
        (0..count).map(|index| (index * 7919 % count % hashes) << 32 | (index + 8)).collect()
    }

    #[test]
    fn grows_and_shrinks_with_every_order_of_entries() {
        for hashes in [1, 7, 1000] {
            let entries = scattered(1000, hashes);
            let mut tree = Tree::new(100, 8, vec![entries[0]]);
            let mut expected = vec![entries[0]];
            let mut highest = 0;
            for entry in &entries[1..] {
                tree.insert(*entry);
                expected.insert(expected.partition_point(|other| other < entry), *entry);
                highest = highest.max(check(&tree, &expected));
            }
            assert!(highest >= 4);
            // The numbers of the blocks have no gaps.
            assert_eq!(tree.unused_number(), 100 + tree.numbers().count() as u64);
            for step in [3, 1] {
                for entry in entries[1..].iter().step_by(step) {
                    let is_there = expected.binary_search(entry).map(|index| expected.remove(index)).is_ok();
                    assert_eq!(tree.remove(*entry), is_there);
                    check(&tree, &expected);
                }
            }
            assert_eq!((tree.levels.len(), tree.numbers().collect::<Vec<_>>()), (1, vec![100]));
        }
    }

    #[test]
    fn changes_only_the_blocks_on_the_way_to_an_entry() {
        let entries = scattered(1000, 1000);
        let mut tree = Tree::new(100, 8, vec![entries[0]]);
        for entry in &entries[1..] { tree.insert(*entry); }
        let mut tree = Tree::read(100, 8, tree.blocks()).unwrap();
        assert!(tree.changed_blocks().is_empty());
        // The smallest entry is not the last of its leaf, so no node changes.
        tree.remove(entries[0]);
        assert_eq!(tree.changed_blocks().len(), 1);
        tree.insert(entries[0]);
        assert!(tree.changed_blocks().is_empty());
    }

    #[test]
    fn keeps_the_removed_entries_of_other_leaves() {
        let leaf = |previous, next, entries| TreeBlock { level: 0, next, previous, entries };
        let blocks = || BTreeMap::from([
            (100, TreeBlock { level: 1, next: 0, previous: 0, entries: vec![5 << 32 | 101, 9 << 32 | 102] }),
            (101, leaf(0, 102, vec![1 << 32 | 8, 5 << 32])),
            (102, leaf(101, 0, vec![7 << 32 | 9, 9 << 32 | 10])),
        ]);
        let mut tree = Tree::read(100, 4, blocks()).unwrap();
        tree.insert(8 << 32 | 11);
        assert_eq!(tree.changed_blocks().iter().map(|(number, _)| *number).collect::<Vec<_>>(), [102]);
        // The first leaf ends with the hash 5, and so gets this one.
        tree.insert(4 << 32 | 12);
        let changed = tree.changed_blocks();
        assert_eq!(changed.iter().map(|(number, _)| *number).collect::<Vec<_>>(), [100, 101, 102]);
        assert_eq!(changed[0].1.entries, [4 << 32 | 101, 9 << 32 | 102]);
        assert_eq!(changed[1].1.entries, [1 << 32 | 8, 4 << 32 | 12]);

        let refuses = |change: &dyn Fn(&mut BTreeMap<u64, TreeBlock>)| {
            let mut blocks = blocks();
            change(&mut blocks);
            assert!(Tree::read(100, 4, blocks).is_err());
        };
        refuses(&|blocks| { blocks.remove(&102); });
        refuses(&|blocks| { blocks.insert(103, leaf(0, 0, vec![1])); });
        refuses(&|blocks| blocks.get_mut(&102).unwrap().previous = 0);
        refuses(&|blocks| blocks.get_mut(&102).unwrap().level = 1);
        refuses(&|blocks| blocks.get_mut(&102).unwrap().entries.clear());
        refuses(&|blocks| blocks.get_mut(&102).unwrap().entries.swap(0, 1));
        refuses(&|blocks| blocks.get_mut(&102).unwrap().entries.extend([9 << 32; 3]));
        refuses(&|blocks| blocks.get_mut(&100).unwrap().entries[0] = 6 << 32 | 101);
        refuses(&|blocks| blocks.get_mut(&100).unwrap().entries[1] = 9 << 32 | 100);
        refuses(&|blocks| blocks.get_mut(&100).unwrap().entries = vec![5 << 32 | 101; 2]);
        refuses(&|blocks| blocks.get_mut(&100).unwrap().level = MAX_LEVELS);
    }
}
