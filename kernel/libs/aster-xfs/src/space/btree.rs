// SPDX-License-Identifier: MPL-2.0

//! Edits of the B-trees that describe the blocks of one allocation group.
//!
//! An edit changes blocks in memory only. A block that overflows is split and
//! one that is less than half full joins a neighbor, as Linux requires, so an
//! edit touches a few blocks beside the path to its record.

use alloc::{collections::BTreeMap, vec, vec::Vec};

use super::{LoggedBuffer, BTREE_BUFFER};
use crate::{BlockReader, Error, Superblock, be16, be32, be64, checksum};

const HEADER: usize = 56;
const POINTER: usize = 4;
const NO_BLOCK: u32 = u32::MAX;
const MAX_LEVELS: u32 = 9;

/// The sort key of a record. Unused fields are zero.
pub(crate) type Key = [u64; 3];

/// One allocation group's place on the volume.
#[derive(Clone, Copy)]
pub(crate) struct GroupGeometry<'a> {
    pub(crate) superblock: &'a Superblock,
    pub(crate) agno: u32,
    /// Blocks in this group.
    pub(crate) blocks: u32,
    /// Blocks that hold the headers at the start of the group.
    pub(crate) headers: u32,
}

/// A record of a B-tree that has short block pointers.
pub(crate) trait Record: Copy + Eq {
    const MAGIC: u32;
    const BYTES: usize;
    const KEY_BYTES: usize;
    /// Whether an entry also holds the highest key below it, because records can overlap.
    const HAS_HIGH_KEYS: bool = false;

    /// # Errors
    /// Returns `Corrupt` for a record that the group cannot have.
    fn decode(bytes: &[u8], group: GroupGeometry<'_>) -> Result<Self, Error>;
    fn encode(&self, bytes: &mut [u8]);
    fn key(&self) -> Key;
    fn high_key(&self) -> Key { self.key() }
    fn decode_key(bytes: &[u8]) -> Result<Key, Error>;
    fn encode_key(key: Key, bytes: &mut [u8]);
}

/// Where a B-tree takes its new blocks from and returns unused ones to.
pub(super) trait BlockSource {
    /// Takes a block for a tree.
    ///
    /// # Errors
    /// Returns `Unsupported` if there is none, and other errors for invalid
    /// metadata or failed reads.
    fn take(&mut self) -> Result<u32, Error>;
    /// Returns a block whose contents must stay intact until the transaction commits.
    fn give_back(&mut self, block: u32);
}

/// A block one level down, with the lowest and highest key that it holds.
#[derive(Clone, Copy)]
struct Child {
    low: Key,
    high: Key,
    block: u32,
}

/// A block of the tree. Only leaves have records, and only other blocks have children.
struct Node<R> {
    level: u16,
    left: u32,
    right: u32,
    records: Vec<R>,
    children: Vec<Child>,
    /// The block on disk, or `None` if the tree did not have it before.
    old: Option<Vec<u8>>,
}

#[derive(Clone, Copy)]
enum Edit<R> {
    Insert(R),
    Remove(R),
    /// Puts the second record in the place of the first. It must sort between the same neighbors.
    Replace(R, R),
}

/// A B-tree with changes that are not on disk.
pub(super) struct Tree<'a, R, D> {
    group: GroupGeometry<'a>,
    device: &'a D,
    root: u32,
    levels: u32,
    /// How many blocks the tree gained or lost.
    growth: i64,
    nodes: BTreeMap<u32, Node<R>>,
}

impl<'a, R: Record, D: BlockReader> Tree<'a, R, D> {
    pub(super) fn new(group: GroupGeometry<'a>, device: &'a D, root: u32, levels: u32) -> Result<Self, Error> {
        if !(1..=MAX_LEVELS).contains(&levels) { return Err(Error::Corrupt); }
        Ok(Self { group, device, root, levels, growth: 0, nodes: BTreeMap::new() })
    }

    pub(super) fn root(&self) -> u32 { self.root }

    pub(super) fn levels(&self) -> u32 { self.levels }

    pub(super) fn growth(&self) -> i64 { self.growth }

    /// Returns the root and the other blocks that were read or added.
    pub(super) fn known_blocks(&self) -> impl Iterator<Item = u32> {
        let unread = (!self.nodes.contains_key(&self.root)).then_some(self.root);
        self.nodes.keys().copied().chain(unread)
    }

    /// Returns the records of the leaves that were read or added.
    pub(super) fn known_records(&self) -> impl Iterator<Item = &R> { self.nodes.values().flat_map(|node| &node.records) }

    /// Returns a record that has blocks between `start` and `end` and that `matches` accepts.
    pub(super) fn overlapping(&mut self, start: u64, end: u64, matches: impl Fn(&R) -> bool) -> Result<Option<R>, Error> {
        debug_assert!(R::HAS_HIGH_KEYS);
        let overlaps = |low: Key, high: Key| low[0] < end && high[0] >= start;
        let mut pending = vec![(self.root, (self.levels - 1) as u16)];
        while let Some((block, level)) = pending.pop() {
            let node = self.node(block, level)?;
            let found = node.records.iter().find(|record| overlaps(record.key(), record.high_key()) && matches(record));
            if found.is_some() { return Ok(found.copied()); }
            pending.extend(node.children.iter().filter(|child| overlaps(child.low, child.high)).map(|child| (child.block, level - 1)));
        }
        Ok(None)
    }

    /// Returns the last record whose key is not above `key`.
    pub(super) fn at_most(&mut self, key: Key) -> Result<Option<R>, Error> {
        let mut block = self.root;
        for level in (1..self.levels as u16).rev() {
            let node = self.node(block, level)?;
            block = node.children[node.child_for(key)].block;
        }
        let leaf = self.node(block, 0)?;
        let index = leaf.records.partition_point(|record| record.key() <= key);
        Ok(index.checked_sub(1).map(|index| leaf.records[index]))
    }

    /// Returns the first record whose key is not below `key`.
    pub(super) fn at_least(&mut self, key: Key) -> Result<Option<R>, Error> {
        let mut block = self.root;
        for level in (1..self.levels as u16).rev() {
            let node = self.node(block, level)?;
            block = node.children[node.child_for(key)].block;
        }
        let leaf = self.node(block, 0)?;
        let index = leaf.records.partition_point(|record| record.key() < key);
        let (found, right) = (leaf.records.get(index).copied(), leaf.right);
        if found.is_some() || right == NO_BLOCK { return Ok(found); }
        let next = self.node(right, 0)?.records.first().copied();
        if next.is_none_or(|record| record.key() < key) { return Err(Error::Corrupt); }
        Ok(next)
    }

    /// # Errors
    /// Returns `Corrupt` if the tree already has a record with this key, and
    /// `Unsupported` if `spare` has too few blocks.
    pub(super) fn insert(&mut self, record: R, spare: &mut impl BlockSource) -> Result<(), Error> {
        self.apply(record.key(), &Edit::Insert(record), spare)
    }

    /// # Errors
    /// Returns `Corrupt` if the tree does not have exactly this record.
    pub(super) fn remove(&mut self, record: R, spare: &mut impl BlockSource) -> Result<(), Error> {
        self.apply(record.key(), &Edit::Remove(record), spare)
    }

    /// Changes a record.
    ///
    /// # Errors
    /// Returns `Corrupt` if the tree does not have exactly the old record.
    pub(super) fn replace(&mut self, old: R, new: R, spare: &mut impl BlockSource) -> Result<(), Error> {
        // Records that overlap can have others between the old key and the new one.
        let nearest = if new.key() > old.key() { self.at_most(new.key())? } else { self.at_least(new.key())? };
        if nearest == Some(old) { return self.apply(old.key(), &Edit::Replace(old, new), spare); }
        self.remove(old, spare)?;
        self.insert(new, spare)
    }

    /// Returns the complete images of the blocks that changed.
    pub(super) fn into_buffers(self) -> Result<Vec<LoggedBuffer>, Error> {
        let mut buffers = Vec::new();
        for (&block, node) in &self.nodes {
            let image = self.encode(block, node)?;
            if node.old.as_ref() == Some(&image) { continue; }
            buffers.push(LoggedBuffer {
                offset: self.offset(block)?, kind: BTREE_BUFFER, image, replaces_unused: node.old.is_none(),
            });
        }
        Ok(buffers)
    }

    fn apply(&mut self, key: Key, edit: &Edit<R>, spare: &mut impl BlockSource) -> Result<(), Error> {
        let level = (self.levels - 1) as u16;
        self.edit(self.root, level, key, edit, spare)?;
        let (superblock, top) = (self.group.superblock, self.root);
        let root = self.node(top, level)?;
        if root.len() > max_entries::<R>(superblock, level) {
            let old = root.as_child(top)?;
            let block = spare.take()?;
            let mut above = Node { level: level + 1, children: vec![old], ..Node::empty() };
            self.balance(&mut above, 0, spare)?;
            self.add(block, above)?;
            self.root = block;
            self.levels += 1;
            self.growth += 1;
        } else if let [only] = root.children[..] {
            self.drop_block(top, spare);
            self.root = only.block;
            self.levels -= 1;
        }
        Ok(())
    }

    fn edit(&mut self, block: u32, level: u16, key: Key, edit: &Edit<R>, spare: &mut impl BlockSource) -> Result<(), Error> {
        let mut node = self.take(block, level)?;
        if level > 0 {
            let index = node.child_for(key);
            self.edit(node.children[index].block, level - 1, key, edit, spare)?;
            self.balance(&mut node, index, spare)?;
        } else {
            let place = node.records.binary_search_by_key(&key, R::key);
            match (*edit, place) {
                (Edit::Insert(record), Err(index)) => node.records.insert(index, record),
                (Edit::Remove(old), Ok(index)) if node.records[index] == old => { node.records.remove(index); }
                (Edit::Replace(old, new), Ok(index)) if node.records[index] == old => node.records[index] = new,
                _ => return Err(Error::Corrupt),
            }
            if !node.records.is_sorted_by(|left, right| left.key() < right.key()) { return Err(Error::Corrupt); }
        }
        self.nodes.insert(block, node);
        Ok(())
    }

    /// Splits or joins a changed child as its size requires, and updates its keys in `parent`.
    fn balance(&mut self, parent: &mut Node<R>, index: usize, spare: &mut impl BlockSource) -> Result<(), Error> {
        let level = parent.level - 1;
        let max = max_entries::<R>(self.group.superblock, level);
        let block = parent.children[index].block;
        let length = self.node(block, level)?.len();
        if length > max {
            let mut left = self.take(block, level)?;
            let new = spare.take()?;
            let right = Node { left: block, right: left.right, ..left.split_off(length / 2) };
            left.right = new;
            if right.right != NO_BLOCK { self.node(right.right, level)?.left = new; }
            parent.children[index] = left.as_child(block)?;
            parent.children.insert(index + 1, right.as_child(new)?);
            self.nodes.insert(block, left);
            self.add(new, right)?;
            self.growth += 1;
        } else if length < max / 2 && parent.children.len() > 1 {
            let index = index.saturating_sub(1);
            let [left_block, right_block] = [index, index + 1].map(|index| parent.children[index].block);
            let mut left = self.take(left_block, level)?;
            let mut right = self.take(right_block, level)?;
            if left.right != right_block || right.left != left_block { return Err(Error::Corrupt); }
            left.records.append(&mut right.records);
            left.children.append(&mut right.children);
            if left.len() > max {
                let half = left.split_off(left.len() / 2);
                right = Node { records: half.records, children: half.children, ..right };
                parent.children[index + 1] = right.as_child(right_block)?;
                self.nodes.insert(right_block, right);
            } else {
                left.right = right.right;
                if left.right != NO_BLOCK { self.node(left.right, level)?.left = left_block; }
                parent.children.remove(index + 1);
                self.drop_block(right_block, spare);
            }
            parent.children[index] = left.as_child(left_block)?;
            self.nodes.insert(left_block, left);
        } else {
            parent.children[index] = self.node(block, level)?.as_child(block)?;
        }
        Ok(())
    }

    /// Adds a node in a block from the free list, which must not be part of the tree already.
    fn add(&mut self, block: u32, node: Node<R>) -> Result<(), Error> {
        if self.nodes.insert(block, node).is_some() { return Err(Error::Corrupt); }
        Ok(())
    }

    fn drop_block(&mut self, block: u32, spare: &mut impl BlockSource) {
        self.nodes.remove(&block);
        spare.give_back(block);
        self.growth -= 1;
    }

    fn node(&mut self, block: u32, level: u16) -> Result<&mut Node<R>, Error> {
        let node = self.take(block, level)?;
        Ok(self.nodes.entry(block).or_insert(node))
    }

    /// Removes a node from the known ones, and reads it first if it is not among them.
    fn take(&mut self, block: u32, level: u16) -> Result<Node<R>, Error> {
        let node = match self.nodes.remove(&block) { Some(node) => node, None => self.read(block, level)? };
        if node.level != level { return Err(Error::Corrupt); }
        Ok(node)
    }

    fn offset(&self, block: u32) -> Result<u64, Error> {
        if !(self.group.headers..self.group.blocks).contains(&block) { return Err(Error::Corrupt); }
        let superblock = self.group.superblock;
        superblock.fsb_offset(u64::from(self.group.agno) << superblock.ag_block_log | u64::from(block))
    }

    fn read(&self, block: u32, level: u16) -> Result<Node<R>, Error> {
        let superblock = self.group.superblock;
        let offset = self.offset(block)?;
        let image = self.device.read_at(offset, superblock.block_size as usize).ok_or(Error::Io)?;
        checksum(&image, 52)?;
        let count = usize::from(be16(&image, 6)?);
        let max = max_entries::<R>(superblock, level);
        let is_root = block == self.root;
        if be32(&image, 0)? != R::MAGIC || be16(&image, 4)? != level || be64(&image, 16)? != offset / 512
            || image.get(32..48) != Some(superblock.uuid.as_slice()) || be32(&image, 48)? != self.group.agno
            || count > max || count == 0 && !(is_root && level == 0) {
            return Err(Error::Corrupt);
        }
        let mut node = Node { level, left: be32(&image, 8)?, right: be32(&image, 12)?, ..Node::empty() };
        if is_root && (node.left, node.right) != (NO_BLOCK, NO_BLOCK) { return Err(Error::Corrupt); }
        let entries = &image[HEADER..];
        if level == 0 {
            node.records = entries.chunks(R::BYTES).take(count).map(|bytes| R::decode(bytes, self.group)).collect::<Result<_, _>>()?;
        } else {
            let entry_bytes = entry_bytes::<R>();
            for (index, bytes) in entries.chunks(entry_bytes).take(count).enumerate() {
                let low = R::decode_key(bytes)?;
                let high = if R::HAS_HIGH_KEYS { R::decode_key(&bytes[R::KEY_BYTES..])? } else { low };
                node.children.push(Child { low, high, block: be32(entries, max * entry_bytes + index * POINTER)? });
            }
        }
        if !node.records.is_sorted_by(|left, right| left.key() < right.key())
            || !node.children.is_sorted_by(|left, right| left.low < right.low) {
            return Err(Error::Corrupt);
        }
        node.old = Some(image);
        Ok(node)
    }

    /// Returns the block's image. Unused bytes keep their old value.
    fn encode(&self, block: u32, node: &Node<R>) -> Result<Vec<u8>, Error> {
        let superblock = self.group.superblock;
        let mut image = match &node.old {
            Some(old) => old.clone(),
            None => {
                let mut image = vec![0; superblock.block_size as usize];
                image[..4].copy_from_slice(&R::MAGIC.to_be_bytes());
                image[4..6].copy_from_slice(&node.level.to_be_bytes());
                image[16..24].copy_from_slice(&(self.offset(block)? / 512).to_be_bytes());
                image[32..48].copy_from_slice(&superblock.uuid);
                image[48..52].copy_from_slice(&self.group.agno.to_be_bytes());
                image
            }
        };
        image[6..8].copy_from_slice(&(node.len() as u16).to_be_bytes());
        image[8..12].copy_from_slice(&node.left.to_be_bytes());
        image[12..16].copy_from_slice(&node.right.to_be_bytes());
        let entries = &mut image[HEADER..];
        for (bytes, record) in entries.chunks_mut(R::BYTES).zip(&node.records) { record.encode(bytes); }
        let entry_bytes = entry_bytes::<R>();
        let pointers = max_entries::<R>(superblock, 1) * entry_bytes;
        for (index, child) in node.children.iter().enumerate() {
            let bytes = &mut entries[index * entry_bytes..][..entry_bytes];
            R::encode_key(child.low, bytes);
            if R::HAS_HIGH_KEYS { R::encode_key(child.high, &mut bytes[R::KEY_BYTES..]); }
            entries[pointers + index * POINTER..][..POINTER].copy_from_slice(&child.block.to_be_bytes());
        }
        Ok(image)
    }
}

impl<R: Record> Node<R> {
    fn empty() -> Self {
        Self { level: 0, left: NO_BLOCK, right: NO_BLOCK, records: Vec::new(), children: Vec::new(), old: None }
    }

    fn len(&self) -> usize { self.records.len() + self.children.len() }

    /// Returns the index of the child whose range of keys includes `key`.
    fn child_for(&self, key: Key) -> usize {
        self.children.partition_point(|child| child.low <= key).saturating_sub(1)
    }

    /// Moves the entries from `index` on to a new node without neighbors.
    fn split_off(&mut self, index: usize) -> Self {
        let mut right = Self { level: self.level, ..Self::empty() };
        if self.level == 0 { right.records = self.records.split_off(index); }
        else { right.children = self.children.split_off(index); }
        right
    }

    fn as_child(&self, block: u32) -> Result<Child, Error> {
        let low = self.records.first().map(R::key).or(self.children.first().map(|child| child.low)).ok_or(Error::Corrupt)?;
        let highs = self.records.iter().map(R::high_key).chain(self.children.iter().map(|child| child.high));
        Ok(Child { low, high: highs.max().ok_or(Error::Corrupt)?, block })
    }
}

fn entry_bytes<R: Record>() -> usize { if R::HAS_HIGH_KEYS { 2 * R::KEY_BYTES } else { R::KEY_BYTES } }

fn max_entries<R: Record>(superblock: &Superblock, level: u16) -> usize {
    let entry = if level == 0 { R::BYTES } else { entry_bytes::<R>() + POINTER };
    (superblock.block_size as usize - HEADER) / entry
}
