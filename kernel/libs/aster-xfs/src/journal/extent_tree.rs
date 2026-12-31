// SPDX-License-Identifier: MPL-2.0

//! Edits of the B-tree that holds a file's extents when the inode has no room for them.
//!
//! The inode holds the root. An edit starts from the file's whole extent
//! list, so it compares each level with the entries that it needs and changes
//! only the blocks around the difference.

use alloc::{vec, vec::Vec};

use super::{INODE_BTREE, INODE_EXTENTS};
use crate::{
    BlockReader, Error, Extent, Inode, Superblock, be16, be64,
    space::{BTREE_BUFFER, LoggedBuffer, Space},
};

const MAGIC: u32 = 0x424d_4133;
const HEADER: usize = 72;
/// The bytes of an extent record, and of a key and a pointer together.
const ENTRY: usize = 16;
/// The level and the entry count of a root on disk.
const ROOT_HEADER: usize = 4;
const NO_BLOCK: u64 = u64::MAX;
pub(super) const EXTENTS_FORMAT: u8 = 2;
pub(super) const BTREE_FORMAT: u8 = 3;

/// An extent record of a leaf, or the first file block below another entry and its block.
type TreeEntry = [u64; 2];

/// A new fork of an inode.
pub(super) struct Fork {
    pub(super) format: u8,
    /// The kind of the log region that holds the fork.
    pub(super) field: u32,
    /// The fork as the log holds it.
    pub(super) image: Vec<u8>,
}

struct Node {
    block: u64,
    /// The block on disk, or `None` if the tree did not have it before.
    old: Option<Vec<u8>>,
    entries: Vec<TreeEntry>,
}

/// The blocks of a file's extent B-tree, with changes that are not on disk.
pub(super) struct ExtentTree {
    inode: u64,
    /// The space for the data fork in the inode.
    fork_bytes: usize,
    /// The most entries that a block holds.
    max: usize,
    /// The nodes of each level in file order, from the leaves up.
    levels: Vec<Vec<Node>>,
}

impl ExtentTree {
    /// Returns the tree of a file without extents.
    pub(super) fn empty(superblock: &Superblock, node: &Inode) -> Self {
        let max = (superblock.block_size as usize - HEADER) / ENTRY;
        Self { inode: node.number, fork_bytes: node.data_fork.len(), max, levels: Vec::new() }
    }

    /// Reads the extents of a file and the tree that holds them. The tree has no blocks if the inode has room for them.
    ///
    /// # Errors
    /// Returns an error for invalid metadata or failed reads.
    pub(super) fn read(superblock: &Superblock, device: &impl BlockReader, node: &Inode) -> Result<(Vec<Extent>, Self), Error> {
        let mut blocks = Vec::new();
        let extents = superblock.visit_extents(device, node, &mut |block, image| blocks.push((block, image.to_vec())))?;
        let mut tree = Self::empty(superblock, node);
        let max = tree.max;
        for (block, image) in blocks {
            let level = usize::from(be16(&image, 4)?);
            if tree.levels.len() <= level { tree.levels.resize_with(level + 1, Vec::new); }
            let (second, step) = entry_layout(level, max);
            let entries = (0..usize::from(be16(&image, 6)?)).map(|index| {
                Ok([be64(&image, HEADER + index * step)?, be64(&image, HEADER + second + index * step)?])
            }).collect::<Result<_, _>>()?;
            tree.levels[level].push(Node { block, old: Some(image), entries });
        }
        for nodes in &tree.levels {
            for (index, node) in nodes.iter().enumerate() {
                let image = node.old.as_ref().ok_or(Error::Corrupt)?;
                if [be64(image, 8)?, be64(image, 16)?] != siblings(nodes, index) { return Err(Error::Corrupt); }
            }
        }
        Ok((extents, tree))
    }

    pub(super) fn blocks(&self) -> impl Iterator<Item = u64> { self.levels.iter().flatten().map(|node| node.block) }

    /// Makes the tree hold these extents and returns the new data fork, or `None` if the volume is full.
    ///
    /// The extents move into the inode if it has room for them.
    ///
    /// # Errors
    /// Returns the errors of allocating and freeing the tree's blocks.
    pub(super) fn update(&mut self, extents: &[Extent], space: &mut Space<'_, impl BlockReader>) -> Result<Option<Fork>, Error> {
        let mut entries: Vec<TreeEntry> = extents.iter().map(Extent::encode).collect();
        let root_max = self.fork_bytes.saturating_sub(ROOT_HEADER) / ENTRY;
        if root_max == 0 { return Err(Error::Unsupported); }
        let mut level = 0;
        let in_inode = extents.len() * ENTRY <= self.fork_bytes;
        while !in_inode && (level == 0 || entries.len() > root_max) {
            if level == self.levels.len() { self.levels.push(Vec::new()); }
            if !self.update_level(level, &entries, space)? { return Ok(None); }
            entries = self.levels[level].iter().map(|node| [first_file_block(node, level), node.block]).collect();
            level += 1;
        }
        for node in self.levels.drain(level..).flatten() { space.free_tree_block(self.inode, node.block)?; }
        let mut image = Vec::new();
        if in_inode {
            image.extend(entries.as_flattened().iter().flat_map(|half| half.to_be_bytes()));
            return Ok(Some(Fork { format: EXTENTS_FORMAT, field: INODE_EXTENTS, image }));
        }
        image.resize(HEADER + entries.len() * ENTRY, 0);
        write_header(&mut image, level, self.inode, &space.superblock().uuid, NO_BLOCK);
        write_node(&mut image, level, entries.len(), &entries, [NO_BLOCK; 2]);
        Ok(Some(Fork { format: BTREE_FORMAT, field: INODE_BTREE, image }))
    }

    /// Returns the complete images of the blocks that changed.
    ///
    /// # Errors
    /// Returns `Corrupt` for a block outside the volume.
    pub(super) fn buffers(&self, superblock: &Superblock) -> Result<Vec<LoggedBuffer>, Error> {
        let mut buffers = Vec::new();
        for (level, nodes) in self.levels.iter().enumerate() {
            for (index, node) in nodes.iter().enumerate() {
                let offset = superblock.fsb_offset(node.block)?;
                let mut image = node.old.clone().unwrap_or_else(|| {
                    let mut image = vec![0; superblock.block_size as usize];
                    write_header(&mut image, level, self.inode, &superblock.uuid, offset / 512);
                    image
                });
                write_node(&mut image, level, self.max, &node.entries, siblings(nodes, index));
                if node.old.as_ref() == Some(&image) { continue; }
                buffers.push(LoggedBuffer { offset, kind: BTREE_BUFFER, image, replaces_unused: node.old.is_none() });
            }
        }
        Ok(buffers)
    }

    /// Makes a level hold these entries. Returns `false` if the volume is full.
    fn update_level(&mut self, level: usize, entries: &[TreeEntry], space: &mut Space<'_, impl BlockReader>) -> Result<bool, Error> {
        let nodes = &mut self.levels[level];
        if nodes.is_empty() {
            let Some(block) = space.allocate_tree_block(self.inode)? else { return Ok(false) };
            nodes.push(Node { block, old: None, entries: Vec::new() });
        }
        let old = || nodes.iter().flat_map(|node| &node.entries);
        let count = old().count();
        let before = old().zip(entries).take_while(|(old, new)| old == new).count();
        let after = old().rev().zip(entries.iter().rev()).take(count.min(entries.len()) - before).take_while(|(old, new)| old == new).count();
        let mut removed = count - before - after;

        // New entries belong with those that they replace or else with the one before them.
        let place = if removed > 0 { before } else { before.saturating_sub(1) };
        let mut target = 0;
        let mut start = 0;
        while target + 1 < nodes.len() && start + nodes[target].entries.len() <= place {
            start += nodes[target].entries.len();
            target += 1;
        }
        let mut from = before - start;
        for node in &mut nodes[target..] {
            let end = node.entries.len().min(from + removed);
            removed -= end - from;
            node.entries.drain(from..end);
            from = 0;
        }
        nodes[target].entries.splice(before - start..before - start, entries[before..entries.len() - after].iter().copied());

        for index in (0..nodes.len()).rev() {
            let length = nodes[index].entries.len();
            let parts = length.div_ceil(self.max);
            for part in (1..parts).rev() {
                let Some(block) = space.allocate_tree_block(self.inode)? else { return Ok(false) };
                let entries = nodes[index].entries.split_off(part * length / parts);
                nodes.insert(index + 1, Node { block, old: None, entries });
            }
        }
        // A block and its neighbour fit into two blocks only once no block has too many entries.
        for index in (0..nodes.len()).rev() {
            if nodes[index].entries.len() < self.max / 2 && nodes.len() > 1 {
                let left = index.saturating_sub(1);
                let mut right = nodes.remove(left + 1);
                let entries = &mut nodes[left].entries;
                entries.append(&mut right.entries);
                if entries.len() > self.max {
                    right.entries = entries.split_off(entries.len() / 2);
                    nodes.insert(left + 1, right);
                } else {
                    space.free_tree_block(self.inode, right.block)?;
                }
            }
        }
        Ok(true)
    }
}

fn first_file_block(node: &Node, level: usize) -> u64 {
    let first = node.entries[0][0];
    if level == 0 { Extent::logical_of(first) } else { first }
}

/// Returns the blocks to the left and to the right of a node.
fn siblings(nodes: &[Node], index: usize) -> [u64; 2] {
    [index.checked_sub(1), Some(index + 1)].map(|index| index.and_then(|index| nodes.get(index)).map_or(NO_BLOCK, |node| node.block))
}

/// Returns where the second half of the first entry starts, and the distance between entries.
fn entry_layout(level: usize, max: usize) -> (usize, usize) { if level == 0 { (8, ENTRY) } else { (max * 8, 8) } }

/// Writes the part of a block's header that never changes.
fn write_header(image: &mut [u8], level: usize, inode: u64, uuid: &[u8; 16], sector: u64) {
    image[..4].copy_from_slice(&MAGIC.to_be_bytes());
    image[4..6].copy_from_slice(&(level as u16).to_be_bytes());
    image[24..32].copy_from_slice(&sector.to_be_bytes());
    image[40..56].copy_from_slice(uuid);
    image[56..64].copy_from_slice(&inode.to_be_bytes());
}

/// Writes the entries of a block that has room for `max`. Unused bytes keep their old value.
fn write_node(image: &mut [u8], level: usize, max: usize, entries: &[TreeEntry], [left, right]: [u64; 2]) {
    image[6..8].copy_from_slice(&(entries.len() as u16).to_be_bytes());
    image[8..16].copy_from_slice(&left.to_be_bytes());
    image[16..24].copy_from_slice(&right.to_be_bytes());
    let (second, step) = entry_layout(level, max);
    for (index, [low, high]) in entries.iter().enumerate() {
        image[HEADER + index * step..][..8].copy_from_slice(&low.to_be_bytes());
        image[HEADER + second + index * step..][..8].copy_from_slice(&high.to_be_bytes());
    }
}
