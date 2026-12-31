// SPDX-License-Identifier: MPL-2.0

//! Directories whose entries are in blocks.
//!
//! A directory of one block also holds an index of its names in that block.
//! With more blocks the index gets its own, and becomes a tree once one block
//! is not enough. The free index then says how much room each data block has.
//! An insertion never moves another entry.

use alloc::{collections::BTreeMap, vec, vec::Vec};
use core::ops::Range;

use super::{DIRECTORY, DirEntry, PARENT_OFFSET, SELF_OFFSET, ShortDirectory, entry, entry_bytes, tree::{Tree, TreeBlock, is_live}};
use crate::{BlockReader, Error, Extent, Inode, Superblock, be16, be32, be64, checksum, log::BlockLayout, space::LoggedBuffer};

/// Where the index and the free index start in a directory.
const INDEX_OFFSET: u64 = 1 << 35;
const FREE_OFFSET: u64 = 1 << 36;
const SINGLE_BLOCK: u32 = 0x5844_4233;
const DATA_BLOCK: u32 = 0x5844_4433;
const FREE_BLOCK: u32 = 0x5844_4633;
const INDEX_BLOCK: u16 = 0x3df1;
const LEAF_BLOCK: u16 = 0x3dff;
const NODE_BLOCK: u16 = 0x3ebe;
pub(crate) const SINGLE_BUFFER: u8 = 10;
pub(crate) const DATA_BUFFER: u8 = 11;
pub(crate) const FREE_BUFFER: u8 = 12;
pub(crate) const INDEX_BUFFER: u8 = 13;
pub(crate) const LEAF_BUFFER: u8 = 14;
pub(crate) const NODE_BUFFER: u8 = 15;
const HEADER: usize = 64;
/// The number of index entries in a single block, or of data blocks in an index.
const BLOCK_TAIL: usize = 8;
const INDEX_TAIL: usize = 4;
const INDEX_ENTRY: usize = 8;
/// The index says that a data block does not exist.
const NO_BLOCK: u16 = u16::MAX;

/// A directory with entries in blocks, and changes that are not on disk.
#[derive(Debug)]
pub(crate) struct BlockDirectory {
    inode: u64,
    block_bytes: usize,
    /// The entries of each data block by position.
    blocks: BTreeMap<u64, DataBlock>,
    index: Index,
}

/// Where the index of a directory is.
#[derive(Debug)]
enum Index {
    /// In its only data block.
    InBlock,
    /// In a block of its own, with the longest hole of each data block.
    OneBlock,
    Tree {
        tree: Tree,
        /// The blocks of the free index on disk.
        stored_holes: BTreeMap<u64, Vec<u16>>,
    },
}

#[derive(Debug)]
struct DataBlock {
    /// Where the block starts in the directory.
    start: u64,
    entries: Vec<DirEntry>,
    is_changed: bool,
}

/// Unused bytes of a data block.
#[derive(Clone, Copy)]
struct Hole {
    start: usize,
    bytes: usize,
}

impl BlockDirectory {
    /// Moves the entries of an inode to a block, at the same positions.
    ///
    /// # Errors
    /// Returns `Unsupported` if a directory block is not one block of the volume.
    pub(crate) fn from_short(superblock: &Superblock, inode: u64, short: ShortDirectory) -> Result<Self, Error> {
        let mut entries = vec![entry(b".", inode, DIRECTORY, SELF_OFFSET / 8)?, entry(b"..", short.parent, DIRECTORY, PARENT_OFFSET / 8)?];
        entries.extend(short.entries);
        let block = DataBlock { start: 0, entries, is_changed: true };
        Ok(Self { inode, block_bytes: block_bytes(superblock)?, blocks: BTreeMap::from([(0, block)]), index: Index::InBlock })
    }

    /// Reads a directory and checks its index.
    ///
    /// # Errors
    /// Returns `Unsupported` if a directory block is not one block of the
    /// volume, and other errors for invalid metadata or failed reads.
    pub(crate) fn read(superblock: &Superblock, reader: &impl BlockReader, inode: &Inode, extents: &[Extent]) -> Result<Self, Error> {
        let block_bytes = block_bytes(superblock)?;
        let first_index = INDEX_OFFSET / block_bytes as u64;
        // This also refuses extents that share blocks.
        let entries = superblock.read_dir(reader, inode)?;
        let mut blocks = BTreeMap::new();
        let mut index = BTreeMap::new();
        for extent in extents {
            for (logical, physical) in (extent.logical..).zip(extent.physical..).take(extent.blocks as usize) {
                if logical < first_index {
                    let start = logical * block_bytes as u64;
                    blocks.insert(logical, DataBlock { start, entries: Vec::new(), is_changed: false });
                } else {
                    let offset = superblock.fsb_offset(physical)?;
                    let image = reader.read_at(offset, block_bytes).ok_or(Error::Io)?;
                    if BlockLayout::of(&image).is_none() { return Err(Error::Corrupt); }
                    index.insert(logical, (offset, image));
                }
            }
        }
        for entry in entries {
            let block = blocks.get_mut(&(entry.offset * 8 / block_bytes as u64)).ok_or(Error::Corrupt)?;
            block.entries.push(entry);
        }
        let mut directory = Self { inode: inode.number, block_bytes, blocks, index: Index::InBlock };
        let end = directory.blocks.last_key_value().map(|(last, _)| (last + 1) * block_bytes as u64);
        if end != Some(inode.size) { return Err(Error::Corrupt); }
        directory.index = match index.get(&first_index) {
            None if index.is_empty() && directory.blocks.len() == 1 => Index::InBlock,
            None => return Err(Error::Corrupt),
            Some((offset, image)) if be16(image, 8)? == INDEX_BLOCK => {
                if index.len() != 1 { return Err(Error::Corrupt); }
                directory.check_index(superblock, *offset, image)?;
                Index::OneBlock
            }
            Some(_) => directory.read_tree(superblock, &index)?,
        };
        Ok(directory)
    }

    pub(crate) fn contains(&self, name: &[u8]) -> bool { self.entries().any(|entry| entry.name == name) }

    /// Adds an entry, in a new block if no other has room.
    ///
    /// # Errors
    /// Returns `Corrupt` for an invalid name.
    pub(crate) fn insert(&mut self, name: &[u8], inode: u64, file_type: u8) -> Result<(), Error> {
        let bytes = entry_bytes(name) as usize;
        let count = self.entries().count() + 1;
        let mut end = self.block_bytes;
        if matches!(self.index, Index::InBlock) {
            let with_index = (self.block_bytes - BLOCK_TAIL).checked_sub(count * INDEX_ENTRY);
            if let Some(with_index) = with_index.filter(|end| self.blocks[&0].place(bytes, *end).is_some()) {
                end = with_index;
            } else {
                self.index = Index::OneBlock;
                // The block no longer ends with the index.
                for block in self.blocks.values_mut() { block.is_changed = true; }
            }
        }
        let found = self.blocks.iter().find_map(|(number, block)| Some((*number, block.place(bytes, end)?)));
        let (number, position) = found.unwrap_or_else(|| {
            let missing = (0..).find(|number| !self.blocks.contains_key(number)).unwrap_or_default();
            (missing, HEADER)
        });
        let start = number * self.block_bytes as u64;
        let block = self.blocks.entry(number).or_insert(DataBlock { start, entries: Vec::new(), is_changed: true });
        block.is_changed = true;
        let offset = start + position as u64;
        let index = block.entries.partition_point(|entry| entry.offset * 8 < offset);
        let new = entry(name, inode, file_type, offset / 8)?;
        let key = index_entry(&new);
        block.entries.insert(index, new);
        let needs_tree = matches!(self.index, Index::OneBlock) && !self.fits_one_block();
        if let Index::Tree { tree, .. } = &mut self.index {
            tree.insert(key);
        } else if needs_tree {
            let tree = Tree::new(self.first_index(), self.tree_capacity(), self.index_entries());
            self.index = Index::Tree { tree, stored_holes: BTreeMap::new() };
        }
        Ok(())
    }

    /// Makes the entry with this name and inode name another file, and returns whether there was one.
    pub(crate) fn replace(&mut self, name: &[u8], old: u64, inode: u64, file_type: u8) -> bool {
        for block in self.blocks.values_mut() {
            let Some(entry) = block.entries.iter_mut().find(|entry| entry.name == name && entry.inode == old) else { continue };
            (entry.inode, entry.file_type, block.is_changed) = (inode, file_type, true);
            return true;
        }
        false
    }

    /// Removes the entry with this name and inode, and returns whether there was one.
    ///
    /// A block without entries is no longer part of the directory. An index
    /// that fits in one block again is no longer a tree, and moves back into
    /// the only data block that is left if it fits there.
    pub(crate) fn remove(&mut self, name: &[u8], inode: u64) -> bool {
        let is_removed = |entry: &DirEntry| entry.name == name && entry.inode == inode;
        let found = self.blocks.iter().find_map(|(number, block)| Some((*number, block.entries.iter().position(is_removed)?)));
        let Some((number, index)) = found else { return false };
        if let Some(block) = self.blocks.get_mut(&number) {
            let removed = block.entries.remove(index);
            block.is_changed = true;
            if block.entries.is_empty() { self.blocks.remove(&number); }
            if let Index::Tree { tree, .. } = &mut self.index { tree.remove(index_entry(&removed)); }
        }
        if matches!(self.index, Index::Tree { .. }) && self.fits_one_block() { self.index = Index::OneBlock; }
        let index_start = (self.block_bytes - BLOCK_TAIL).checked_sub(self.entries().count() * INDEX_ENTRY);
        if matches!(self.index, Index::OneBlock) && self.block_count() == 1
            && let Some(end) = index_start
            && let Some(block) = self.blocks.get_mut(&0)
            && block.entries.last().is_some_and(|last| (last.offset * 8 + entry_bytes(&last.name)) as usize <= end) {
            self.index = Index::InBlock;
            block.is_changed = true;
        }
        true
    }

    /// Returns the entries as an inode holds them if they are all in the first block.
    ///
    /// # Errors
    /// Returns `Corrupt` if the directory has no entry for its parent.
    pub(crate) fn to_short(&self) -> Result<Option<ShortDirectory>, Error> {
        if !matches!(self.index, Index::InBlock) { return Ok(None); }
        let parent = self.entries().find(|entry| entry.name == b"..").ok_or(Error::Corrupt)?.inode;
        let entries = self.entries().filter(|entry| entry.name != b"." && entry.name != b"..").cloned().collect();
        Ok(Some(ShortDirectory { parent, entries }))
    }

    /// Returns the size of the directory in bytes, without the index.
    pub(crate) fn size(&self) -> u64 { (self.block_count() * self.block_bytes) as u64 }

    /// Returns the positions of all blocks in file blocks.
    pub(crate) fn file_blocks(&self) -> impl Iterator<Item = u64> {
        let mut index = match &self.index {
            Index::InBlock => Vec::new(),
            Index::OneBlock => vec![self.first_index()],
            Index::Tree { tree, .. } => tree.numbers().chain(self.free_index().into_keys()).collect(),
        };
        index.sort_unstable();
        self.blocks.keys().copied().chain(index)
    }

    /// Returns the images of the changed blocks.
    ///
    /// `place_of` gives the place on the device of a file block, and whether the directory did not have the block before.
    ///
    /// # Errors
    /// Returns the errors of `place_of`.
    pub(crate) fn buffers(&self, superblock: &Superblock, place_of: impl Fn(u64) -> Result<(u64, bool), Error>) -> Result<Vec<LoggedBuffer>, Error> {
        let in_block = if matches!(self.index, Index::InBlock) { Some(encode_entries(&self.index_entries())) } else { None };
        let mut buffers = Vec::new();
        for (&number, block) in self.blocks.iter().filter(|(_, block)| block.is_changed) {
            let (offset, replaces_unused) = place_of(number)?;
            let end = self.block_bytes - in_block.as_ref().map_or(0, |index| BLOCK_TAIL + index.len());
            let (kind, magic) = if in_block.is_some() { (SINGLE_BUFFER, SINGLE_BLOCK) } else { (DATA_BUFFER, DATA_BLOCK) };
            let mut image = self.data_image(superblock, magic, offset);
            block.encode(&mut image, end)?;
            if let Some(index) = &in_block {
                image[end..end + index.len()].copy_from_slice(index);
                image[end + index.len()..][..4].copy_from_slice(&((index.len() / INDEX_ENTRY) as u32).to_be_bytes());
            }
            buffers.push(LoggedBuffer { offset, kind, image, replaces_unused });
        }
        match &self.index {
            Index::InBlock => {}
            Index::OneBlock => {
                let (offset, replaces_unused) = place_of(self.first_index())?;
                let mut image = self.index_image(superblock, INDEX_BLOCK, offset, &self.index_entries());
                let longest = encode_holes(&self.longest_holes());
                let tail = self.block_bytes - INDEX_TAIL;
                image[tail - longest.len()..tail].copy_from_slice(&longest);
                image[tail..].copy_from_slice(&((longest.len() / 2) as u32).to_be_bytes());
                buffers.push(LoggedBuffer { offset, kind: INDEX_BUFFER, image, replaces_unused });
            }
            Index::Tree { tree, stored_holes } => {
                for (number, TreeBlock { level, next, previous, entries }) in tree.changed_blocks() {
                    let (offset, replaces_unused) = place_of(number)?;
                    let (kind, magic) = if level == 0 { (LEAF_BUFFER, LEAF_BLOCK) } else { (NODE_BUFFER, NODE_BLOCK) };
                    let mut image = self.index_image(superblock, magic, offset, &entries);
                    image[..4].copy_from_slice(&next.to_be_bytes());
                    image[4..8].copy_from_slice(&previous.to_be_bytes());
                    // A leaf has the number of its removed entries here.
                    let removed = entries.iter().filter(|entry| !is_live(**entry)).count() as u16;
                    image[58..60].copy_from_slice(&if level == 0 { removed } else { level }.to_be_bytes());
                    buffers.push(LoggedBuffer { offset, kind, image, replaces_unused });
                }
                for (number, longest) in self.free_index() {
                    if stored_holes.get(&number) == Some(&longest) { continue; }
                    let (offset, replaces_unused) = place_of(number)?;
                    let mut image = self.data_image(superblock, FREE_BLOCK, offset);
                    let used = longest.iter().filter(|longest| **longest != NO_BLOCK).count();
                    let fields = [self.first_described(number), longest.len() as u64, used as u64].map(|field| (field as u32).to_be_bytes());
                    image[48..60].copy_from_slice(fields.as_flattened());
                    image[HEADER..][..2 * longest.len()].copy_from_slice(&encode_holes(&longest));
                    buffers.push(LoggedBuffer { offset, kind: FREE_BUFFER, image, replaces_unused });
                }
            }
        }
        Ok(buffers)
    }

    /// Returns a block with the header that data blocks and the free index share.
    fn data_image(&self, superblock: &Superblock, magic: u32, offset: u64) -> Vec<u8> {
        let mut image = vec![0; self.block_bytes];
        image[..4].copy_from_slice(&magic.to_be_bytes());
        image[8..16].copy_from_slice(&(offset / 512).to_be_bytes());
        image[24..40].copy_from_slice(&superblock.uuid);
        image[40..48].copy_from_slice(&self.inode.to_be_bytes());
        image
    }

    /// Returns an index block with these entries.
    fn index_image(&self, superblock: &Superblock, magic: u16, offset: u64, entries: &[u64]) -> Vec<u8> {
        let mut image = vec![0; self.block_bytes];
        image[8..10].copy_from_slice(&magic.to_be_bytes());
        image[16..24].copy_from_slice(&(offset / 512).to_be_bytes());
        image[32..48].copy_from_slice(&superblock.uuid);
        image[48..56].copy_from_slice(&self.inode.to_be_bytes());
        image[56..58].copy_from_slice(&(entries.len() as u16).to_be_bytes());
        image[HEADER..][..entries.len() * INDEX_ENTRY].copy_from_slice(&encode_entries(entries));
        image
    }

    fn first_index(&self) -> u64 { INDEX_OFFSET / self.block_bytes as u64 }

    fn tree_capacity(&self) -> usize { (self.block_bytes - HEADER) / INDEX_ENTRY }

    fn fits_one_block(&self) -> bool {
        HEADER + self.entries().count() * INDEX_ENTRY + self.block_count() * 2 + INDEX_TAIL <= self.block_bytes
    }

    /// Returns the first data block that a block of the free index describes.
    fn first_described(&self, number: u64) -> u64 {
        (number - FREE_OFFSET / self.block_bytes as u64) * self.holes_per_block() as u64
    }

    fn holes_per_block(&self) -> usize { (self.block_bytes - HEADER) / 2 }

    /// Returns the longest holes that each block of the free index holds.
    fn free_index(&self) -> BTreeMap<u64, Vec<u16>> {
        let longest = self.longest_holes();
        (FREE_OFFSET / self.block_bytes as u64..).zip(longest.chunks(self.holes_per_block()))
            .map(|(number, longest)| (number, without_missing_end(longest))).filter(|(_, longest)| !longest.is_empty()).collect()
    }

    pub(crate) fn inode(&self) -> u64 { self.inode }

    /// Records that the disk has the directory as it is now.
    pub(crate) fn mark_stored(&mut self) {
        for block in self.blocks.values_mut() { block.is_changed = false; }
        let holes = self.free_index();
        if let Index::Tree { tree, stored_holes } = &mut self.index {
            tree.mark_stored();
            *stored_holes = holes;
        }
    }

    pub(crate) fn entries(&self) -> impl Iterator<Item = &DirEntry> { self.blocks.values().flat_map(|block| &block.entries) }

    /// Returns the number of blocks up to the last one, with those that do not exist.
    fn block_count(&self) -> usize { self.blocks.last_key_value().map_or(0, |(last, _)| *last as usize + 1) }

    /// Returns the hash and the position of each name, in order.
    fn index_entries(&self) -> Vec<u64> {
        let mut index: Vec<_> = self.entries().map(index_entry).collect();
        index.sort_unstable();
        index
    }

    /// Returns the longest hole of each data block, once the directory has an index.
    fn longest_holes(&self) -> Vec<u16> {
        (0..self.block_count() as u64).map(|number| self.blocks.get(&number).map_or(NO_BLOCK, |block| {
            block.holes(self.block_bytes).iter().map(|hole| hole.bytes as u16).max().unwrap_or(0)
        })).collect()
    }

    fn check_index(&self, superblock: &Superblock, offset: u64, image: &[u8]) -> Result<(), Error> {
        let entries = self.read_entries(superblock, offset, image)?;
        let tail = image.len() - INDEX_TAIL;
        let start = tail.checked_sub(be32(image, tail)? as usize * 2).ok_or(Error::Corrupt)?;
        let mut live: Vec<_> = entries.iter().copied().filter(|entry| is_live(*entry)).collect();
        if HEADER + entries.len() * INDEX_ENTRY > start || !entries.is_sorted_by_key(|entry| entry >> 32)
            || entries.len() - live.len() != usize::from(be16(image, 58)?) {
            return Err(Error::Corrupt);
        }
        live.sort_unstable();
        if live != self.index_entries() || image[start..tail] != encode_holes(&self.longest_holes()) { return Err(Error::Corrupt); }
        Ok(())
    }

    /// Reads the blocks beyond the data, given by their number with their place on the device.
    fn read_tree(&self, superblock: &Superblock, images: &BTreeMap<u64, (u64, Vec<u8>)>) -> Result<Index, Error> {
        let first_free = FREE_OFFSET / self.block_bytes as u64;
        let mut blocks = BTreeMap::new();
        for (number, (offset, image)) in images.range(..first_free) {
            let entries = self.read_entries(superblock, *offset, image)?;
            let level = be16(image, 58)?;
            let level = match be16(image, 8)? {
                NODE_BLOCK if level > 0 => level,
                LEAF_BLOCK if usize::from(level) == entries.iter().filter(|entry| !is_live(**entry)).count() => 0,
                _ => return Err(Error::Corrupt),
            };
            blocks.insert(*number, TreeBlock { level, next: be32(image, 0)?, previous: be32(image, 4)?, entries });
        }
        let tree = Tree::read(self.first_index(), self.tree_capacity(), blocks)?;
        let mut live: Vec<u64> = tree.live_entries().collect();
        live.sort_unstable();
        let mut stored_holes = BTreeMap::new();
        for (number, (offset, image)) in images.range(first_free..) {
            checksum(image, 4)?;
            let count = be32(image, 52)? as usize;
            if be32(image, 0)? != FREE_BLOCK || be64(image, 8)? != offset / 512 || image.get(24..40) != Some(superblock.uuid.as_slice())
                || be64(image, 40)? != self.inode || u64::from(be32(image, 48)?) != self.first_described(*number) || count > self.holes_per_block() {
                return Err(Error::Corrupt);
            }
            let longest: Vec<u16> = image[HEADER..][..2 * count].as_chunks::<2>().0.iter().map(|longest| u16::from_be_bytes(*longest)).collect();
            if longest.iter().filter(|longest| **longest != NO_BLOCK).count() != be32(image, 56)? as usize { return Err(Error::Corrupt); }
            stored_holes.insert(*number, without_missing_end(&longest));
        }
        if live != self.index_entries() || stored_holes != self.free_index() { return Err(Error::Corrupt); }
        Ok(Index::Tree { tree, stored_holes })
    }

    /// Checks the header of an index block and returns its entries, with those of removed names.
    fn read_entries(&self, superblock: &Superblock, offset: u64, image: &[u8]) -> Result<Vec<u64>, Error> {
        checksum(image, 12)?;
        if be64(image, 16)? != offset / 512 || image.get(32..48) != Some(superblock.uuid.as_slice()) || be64(image, 48)? != self.inode {
            return Err(Error::Corrupt);
        }
        let entries = image.get(HEADER..HEADER + usize::from(be16(image, 56)?) * INDEX_ENTRY).ok_or(Error::Corrupt)?;
        Ok(entries.as_chunks::<INDEX_ENTRY>().0.iter().map(|entry| u64::from_be_bytes(*entry)).collect())
    }
}

/// Returns the hash and the position of a name as the index holds them.
fn index_entry(entry: &DirEntry) -> u64 { u64::from(name_hash(&entry.name)) << 32 | entry.offset }

fn encode_entries(entries: &[u64]) -> Vec<u8> { entries.iter().flat_map(|entry| entry.to_be_bytes()).collect() }

fn encode_holes(longest: &[u16]) -> Vec<u8> { longest.iter().flat_map(|longest| longest.to_be_bytes()).collect() }

fn without_missing_end(longest: &[u16]) -> Vec<u16> {
    let count = longest.iter().rposition(|longest| *longest != NO_BLOCK).map_or(0, |last| last + 1);
    longest[..count].to_vec()
}

impl DataBlock {
    /// Returns where an entry starts and ends in the block.
    fn range(&self, entry: &DirEntry) -> Range<usize> {
        let start = (entry.offset * 8 - self.start) as usize;
        start..start + entry_bytes(&entry.name) as usize
    }

    /// Returns the unused parts between the header and `end`.
    fn holes(&self, end: usize) -> Vec<Hole> {
        let mut free = HEADER;
        let mut holes = Vec::new();
        for entry in &self.entries {
            let used = self.range(entry);
            if used.start > free { holes.push(Hole { start: free, bytes: used.start - free }); }
            free = used.end;
        }
        if end > free { holes.push(Hole { start: free, bytes: end - free }); }
        holes
    }

    /// Returns where an entry goes in a block whose entries must end before `end`, or `None` if it does not fit.
    fn place(&self, bytes: usize, end: usize) -> Option<usize> {
        if self.entries.last().is_some_and(|last| self.range(last).end > end) { return None; }
        // Like Linux, this uses the longest hole.
        let longest = self.holes(end).into_iter().rev().max_by_key(|hole| hole.bytes)?;
        (longest.bytes >= bytes).then_some(longest.start)
    }

    fn encode(&self, image: &mut [u8], end: usize) -> Result<(), Error> {
        for entry in &self.entries {
            let Range { start, end: entry_end } = self.range(entry);
            let raw = image.get_mut(start..entry_end).filter(|_| start >= HEADER && entry_end <= end).ok_or(Error::Corrupt)?;
            raw[..8].copy_from_slice(&entry.inode.to_be_bytes());
            raw[8] = entry.name.len() as u8;
            raw[9..9 + entry.name.len()].copy_from_slice(&entry.name);
            raw[9 + entry.name.len()] = entry.file_type;
            raw[entry_end - start - 2..].copy_from_slice(&(start as u16).to_be_bytes());
        }
        let mut holes = self.holes(end);
        for Hole { start, bytes } in &holes {
            let raw = &mut image[*start..start + bytes];
            raw[..2].fill(0xff);
            raw[2..4].copy_from_slice(&(*bytes as u16).to_be_bytes());
            raw[bytes - 2..].copy_from_slice(&(*start as u16).to_be_bytes());
        }
        // The header names the three longest holes.
        holes.sort_by_key(|hole| core::cmp::Reverse(hole.bytes));
        for (place, Hole { start, bytes }) in image[48..60].chunks_mut(4).zip(holes) {
            place[..2].copy_from_slice(&(start as u16).to_be_bytes());
            place[2..].copy_from_slice(&(bytes as u16).to_be_bytes());
        }
        Ok(())
    }
}

/// Returns the size of a directory block, which must be one block of the volume.
fn block_bytes(superblock: &Superblock) -> Result<usize, Error> {
    // Positions in a block of 64 KiB do not leave room for the mark of a missing block.
    if superblock.dir_block_log != 0 || superblock.block_size > 32768 { return Err(Error::Unsupported); }
    Ok(superblock.block_size as usize)
}

fn name_hash(name: &[u8]) -> u32 {
    let (words, rest) = name.as_chunks::<4>();
    let mix = |bytes: &[u8]| bytes.iter().fold(0, |mixed, byte| mixed << 7 ^ u32::from(*byte));
    let hash = words.iter().fold(0u32, |hash, word| mix(word) ^ hash.rotate_left(28));
    if rest.is_empty() { hash } else { mix(rest) ^ hash.rotate_left(7 * rest.len() as u32) }
}
