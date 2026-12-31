// SPDX-License-Identifier: MPL-2.0

//! Directories whose entries are in blocks.
//!
//! A directory of one block also holds an index of its names in that block.
//! With more blocks the index gets its own. An insertion changes one data
//! block and the index, and never moves another entry.

use alloc::{collections::BTreeMap, vec, vec::Vec};
use core::ops::Range;

use super::{DIRECTORY, DirEntry, PARENT_OFFSET, SELF_OFFSET, ShortDirectory, entry, entry_bytes};
use crate::{BlockReader, Error, Extent, Inode, Superblock, be16, be32, be64, checksum, space::LoggedBuffer};

/// Where the index and the space beyond it start in a directory.
const INDEX_OFFSET: u64 = 1 << 35;
const SINGLE_BLOCK: u32 = 0x5844_4233;
const DATA_BLOCK: u32 = 0x5844_4433;
const INDEX_BLOCK: u16 = 0x3df1;
pub(crate) const SINGLE_BUFFER: u8 = 10;
pub(crate) const DATA_BUFFER: u8 = 11;
pub(crate) const INDEX_BUFFER: u8 = 13;
const HEADER: usize = 64;
/// The number of index entries in a single block, or of data blocks in an index.
const BLOCK_TAIL: usize = 8;
const INDEX_TAIL: usize = 4;
const INDEX_ENTRY: usize = 8;
/// The index says that a data block does not exist.
const NO_BLOCK: u16 = u16::MAX;

/// A directory with entries in blocks, and changes that are not on disk.
pub(crate) struct BlockDirectory {
    inode: u64,
    block_bytes: usize,
    /// The entries of each data block by position.
    blocks: BTreeMap<u64, DataBlock>,
    has_index: bool,
}

struct DataBlock {
    /// Where the block starts in the directory.
    start: u64,
    entries: Vec<DirEntry>,
    is_changed: bool,
    is_new: bool,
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
        let block = DataBlock { start: 0, entries, is_changed: true, is_new: true };
        Ok(Self { inode, block_bytes: block_bytes(superblock)?, blocks: BTreeMap::from([(0, block)]), has_index: false })
    }

    /// Reads a directory and checks its index.
    ///
    /// # Errors
    /// Returns `Unsupported` for an index of several blocks, and other errors
    /// for invalid metadata or failed reads.
    pub(crate) fn read(superblock: &Superblock, reader: &impl BlockReader, inode: &Inode, extents: &[Extent]) -> Result<Self, Error> {
        let block_bytes = block_bytes(superblock)?;
        let first_index = INDEX_OFFSET / block_bytes as u64;
        let mut blocks = BTreeMap::new();
        let mut index = None;
        for extent in extents {
            for (logical, physical) in (extent.logical..).zip(extent.physical..).take(extent.blocks as usize) {
                if logical < first_index {
                    let start = logical * block_bytes as u64;
                    blocks.insert(logical, DataBlock { start, entries: Vec::new(), is_changed: false, is_new: false });
                }
                else if logical == first_index { index = Some(physical); }
                else { return Err(Error::Unsupported); }
            }
        }
        for entry in superblock.read_dir(reader, inode)? {
            let block = blocks.get_mut(&(entry.offset * 8 / block_bytes as u64)).ok_or(Error::Corrupt)?;
            block.entries.push(entry);
        }
        let directory = Self { inode: inode.number, block_bytes, blocks, has_index: index.is_some() };
        let end = directory.blocks.last_key_value().map(|(last, _)| (last + 1) * block_bytes as u64);
        if end != Some(inode.size) || !directory.has_index && directory.blocks.len() != 1 { return Err(Error::Corrupt); }
        if let Some(physical) = index {
            let offset = superblock.fsb_offset(physical)?;
            directory.check_index(superblock, offset, &reader.read_at(offset, block_bytes).ok_or(Error::Io)?)?;
        }
        Ok(directory)
    }

    pub(crate) fn contains(&self, name: &[u8]) -> bool { self.entries().any(|entry| entry.name == name) }

    /// Adds an entry, in a new block if no other has room.
    ///
    /// # Errors
    /// Returns `Unsupported` if the index does not fit in one block, and `Corrupt` for an invalid name.
    pub(crate) fn insert(&mut self, name: &[u8], inode: u64, file_type: u8) -> Result<(), Error> {
        let bytes = entry_bytes(name) as usize;
        let count = self.entries().count() + 1;
        let single_end = (self.block_bytes - BLOCK_TAIL).checked_sub(count * INDEX_ENTRY).filter(|_| !self.has_index);
        if !self.has_index && single_end.is_none_or(|end| self.blocks[&0].place(bytes, end).is_none()) {
            self.has_index = true;
            // The block no longer ends with the index.
            for block in self.blocks.values_mut() { block.is_changed = true; }
        }
        let end = if self.has_index { self.block_bytes } else { single_end.ok_or(Error::Corrupt)? };
        let found = self.blocks.iter().find_map(|(number, block)| Some((*number, block.place(bytes, end)?)));
        let (number, position) = found.unwrap_or_else(|| {
            let missing = (0..).find(|number| !self.blocks.contains_key(number)).unwrap_or_default();
            (missing, HEADER)
        });
        let start = number * self.block_bytes as u64;
        let block = self.blocks.entry(number).or_insert(DataBlock { start, entries: Vec::new(), is_changed: true, is_new: true });
        block.is_changed = true;
        let offset = start + position as u64;
        let index = block.entries.partition_point(|entry| entry.offset * 8 < offset);
        block.entries.insert(index, entry(name, inode, file_type, offset / 8)?);
        let index_bytes = HEADER + count * INDEX_ENTRY + self.block_count() * 2 + INDEX_TAIL;
        if self.has_index && index_bytes > self.block_bytes { return Err(Error::Unsupported); }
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
    /// A block without entries is no longer part of the directory, and the
    /// index moves back into the only block that is left if it fits there.
    pub(crate) fn remove(&mut self, name: &[u8], inode: u64) -> bool {
        let is_removed = |entry: &DirEntry| entry.name == name && entry.inode == inode;
        let found = self.blocks.iter().find_map(|(number, block)| Some((*number, block.entries.iter().position(is_removed)?)));
        let Some((number, index)) = found else { return false };
        if let Some(block) = self.blocks.get_mut(&number) {
            block.entries.remove(index);
            block.is_changed = true;
            if block.entries.is_empty() { self.blocks.remove(&number); }
        }
        let index_start = (self.block_bytes - BLOCK_TAIL).checked_sub(self.entries().count() * INDEX_ENTRY);
        if self.has_index && self.block_count() == 1
            && let Some(end) = index_start
            && let Some(block) = self.blocks.get_mut(&0)
            && block.entries.last().is_some_and(|last| (last.offset * 8 + entry_bytes(&last.name)) as usize <= end) {
            self.has_index = false;
            block.is_changed = true;
        }
        true
    }

    /// Returns the entries as an inode holds them if they are all in the first block.
    ///
    /// # Errors
    /// Returns `Corrupt` if the directory has no entry for its parent.
    pub(crate) fn to_short(&self) -> Result<Option<ShortDirectory>, Error> {
        if self.has_index { return Ok(None); }
        let parent = self.entries().find(|entry| entry.name == b"..").ok_or(Error::Corrupt)?.inode;
        let entries = self.entries().filter(|entry| entry.name != b"." && entry.name != b"..").cloned().collect();
        Ok(Some(ShortDirectory { parent, entries }))
    }

    /// Returns the size of the directory in bytes, without the index.
    pub(crate) fn size(&self) -> u64 { (self.block_count() * self.block_bytes) as u64 }

    /// Returns the positions of all blocks in file blocks.
    pub(crate) fn file_blocks(&self) -> impl Iterator<Item = u64> {
        self.blocks.keys().copied().chain(self.has_index.then_some(INDEX_OFFSET / self.block_bytes as u64))
    }

    /// Returns the images of the changed blocks. `offset_of` gives the place on the device of a file block.
    ///
    /// # Errors
    /// Returns the errors of `offset_of`.
    pub(crate) fn buffers(&self, superblock: &Superblock, had_index: bool, offset_of: impl Fn(u64) -> Result<u64, Error>) -> Result<Vec<LoggedBuffer>, Error> {
        let index = self.index();
        let mut buffers = Vec::new();
        for (&number, block) in self.blocks.iter().filter(|(_, block)| block.is_changed) {
            let offset = offset_of(number)?;
            let mut image = vec![0; self.block_bytes];
            let (kind, magic, end) = if self.has_index { (DATA_BUFFER, DATA_BLOCK, self.block_bytes) }
                else { (SINGLE_BUFFER, SINGLE_BLOCK, self.block_bytes - BLOCK_TAIL - index.len() * INDEX_ENTRY) };
            image[..4].copy_from_slice(&magic.to_be_bytes());
            image[8..16].copy_from_slice(&(offset / 512).to_be_bytes());
            image[24..40].copy_from_slice(&superblock.uuid);
            image[40..48].copy_from_slice(&self.inode.to_be_bytes());
            block.encode(&mut image, end)?;
            if !self.has_index {
                image[end..self.block_bytes - BLOCK_TAIL].copy_from_slice(index.as_flattened());
                image[self.block_bytes - BLOCK_TAIL..][..4].copy_from_slice(&(index.len() as u32).to_be_bytes());
            }
            buffers.push(LoggedBuffer { offset, kind, image, replaces_unused: block.is_new });
        }
        if self.has_index {
            let offset = offset_of(INDEX_OFFSET / self.block_bytes as u64)?;
            let mut image = vec![0; self.block_bytes];
            image[8..10].copy_from_slice(&INDEX_BLOCK.to_be_bytes());
            image[16..24].copy_from_slice(&(offset / 512).to_be_bytes());
            image[32..48].copy_from_slice(&superblock.uuid);
            image[48..56].copy_from_slice(&self.inode.to_be_bytes());
            image[56..58].copy_from_slice(&(index.len() as u16).to_be_bytes());
            image[HEADER..][..index.len() * INDEX_ENTRY].copy_from_slice(index.as_flattened());
            let longest = self.longest_holes();
            let tail = self.block_bytes - INDEX_TAIL;
            for (bytes, longest) in image[tail - 2 * longest.len()..tail].chunks_mut(2).zip(&longest) { bytes.copy_from_slice(&longest.to_be_bytes()); }
            image[tail..].copy_from_slice(&(longest.len() as u32).to_be_bytes());
            buffers.push(LoggedBuffer { offset, kind: INDEX_BUFFER, image, replaces_unused: !had_index });
        }
        Ok(buffers)
    }

    pub(crate) fn has_index(&self) -> bool { self.has_index }

    fn entries(&self) -> impl Iterator<Item = &DirEntry> { self.blocks.values().flat_map(|block| &block.entries) }

    /// Returns the number of blocks up to the last one, with those that do not exist.
    fn block_count(&self) -> usize { self.blocks.last_key_value().map_or(0, |(last, _)| *last as usize + 1) }

    /// Returns the hash and the position of each name, in order.
    fn index(&self) -> Vec<[u8; INDEX_ENTRY]> {
        let mut index: Vec<_> = self.entries().map(|entry| (u64::from(name_hash(&entry.name)) << 32 | entry.offset).to_be_bytes()).collect();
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
        if be16(image, 8)? != INDEX_BLOCK { return Err(Error::Unsupported); }
        checksum(image, 12)?;
        if be64(image, 16)? != offset / 512 || image.get(32..48) != Some(superblock.uuid.as_slice()) || be64(image, 48)? != self.inode {
            return Err(Error::Corrupt);
        }
        let count = usize::from(be16(image, 56)?);
        let tail = image.len() - INDEX_TAIL;
        let holes = be32(image, tail)? as usize;
        let start = holes.checked_mul(2).and_then(|bytes| tail.checked_sub(bytes)).ok_or(Error::Corrupt)?;
        let (entries, _) = image.get(HEADER..HEADER + count * INDEX_ENTRY).filter(|_| HEADER + count * INDEX_ENTRY <= start)
            .ok_or(Error::Corrupt)?.as_chunks::<INDEX_ENTRY>();
        // Linux keeps the hash of a removed name and clears its position.
        let mut live: Vec<_> = entries.iter().copied().filter(|entry| entry[4..] != [0; 4]).collect();
        if !entries.is_sorted_by_key(|entry| [entry[0], entry[1], entry[2], entry[3]]) || count - live.len() != usize::from(be16(image, 58)?) {
            return Err(Error::Corrupt);
        }
        live.sort_unstable();
        let longest: Vec<u8> = self.longest_holes().iter().flat_map(|longest| longest.to_be_bytes()).collect();
        if live != self.index() || image[start..tail] != longest { return Err(Error::Corrupt); }
        Ok(())
    }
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
