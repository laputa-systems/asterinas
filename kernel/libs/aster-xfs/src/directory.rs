// SPDX-License-Identifier: MPL-2.0

use alloc::{vec, vec::Vec};

use crate::{be16, be32, be64, checksum, BlockReader, Error, Inode, Superblock};

mod blocks;
mod tree;

pub(crate) use blocks::{BlockDirectory, DATA_BUFFER, FREE_BUFFER, INDEX_BUFFER, LEAF_BUFFER, NODE_BUFFER, SINGLE_BUFFER};

/// The type of an entry that names a directory.
pub(crate) const DIRECTORY: u8 = 2;
/// Where the entries of a directory itself, of its parent and of its first file are in its first block.
const SELF_OFFSET: u64 = 64;
const PARENT_OFFSET: u64 = 80;
const FIRST_OFFSET: u64 = 96;

/// A directory entry with its raw name, XFS type and directory position.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirEntry {
    pub name: Vec<u8>,
    pub inode: u64,
    pub file_type: u8,
    pub offset: u64,
}

fn entry(name: &[u8], inode: u64, file_type: u8, offset: u64) -> Result<DirEntry, Error> {
    if name.is_empty() || name.len() > 255 || name.contains(&0) || name.contains(&b'/') || inode == 0 || file_type > 8 {
        return Err(Error::Corrupt);
    }
    Ok(DirEntry { name: name.to_vec(), inode, file_type, offset })
}

/// A directory whose entries are in its inode.
#[derive(Clone)]
pub(crate) struct ShortDirectory {
    parent: u64,
    /// The entries other than those of the directory itself and its parent, by position.
    entries: Vec<DirEntry>,
}

impl ShortDirectory {
    pub(crate) fn empty(parent: u64) -> Self { Self { parent, entries: Vec::new() } }

    /// # Errors
    /// Returns `Corrupt` for invalid entries.
    pub(crate) fn read(inode: &Inode) -> Result<Self, Error> {
        let data = inode.data_fork.get(..usize::try_from(inode.size).map_err(|_| Error::Corrupt)?).ok_or(Error::Corrupt)?;
        let count = usize::from(*data.first().ok_or(Error::Corrupt)?);
        let wide = *data.get(1).ok_or(Error::Corrupt)? != 0;
        let width = if wide { 8 } else { 4 };
        let number = |at: usize| if wide { be64(data, at) } else { be32(data, at).map(u64::from) };
        let parent = number(2)?;
        let mut entries = Vec::new();
        let mut pos = 2 + width;
        let mut free = FIRST_OFFSET;
        for _ in 0..count {
            let len = usize::from(*data.get(pos).ok_or(Error::Corrupt)?);
            let offset = u64::from(be16(data, pos + 1)?);
            let name = data.get(pos + 3..pos + 3 + len).ok_or(Error::Corrupt)?;
            let file_type = *data.get(pos + 3 + len).ok_or(Error::Corrupt)?;
            if offset < free || offset % 8 != 0 { return Err(Error::Corrupt); }
            free = offset + entry_bytes(name);
            entries.push(entry(name, number(pos + 4 + len)?, file_type, offset / 8)?);
            pos += 4 + len + width;
        }
        if pos != data.len() { return Err(Error::Corrupt); }
        Ok(Self { parent, entries })
    }

    pub(crate) fn contains(&self, name: &[u8]) -> bool {
        name == b"." || name == b".." || self.entries.iter().any(|entry| entry.name == name)
    }

    pub(crate) fn is_empty(&self) -> bool { self.entries.is_empty() }

    /// Makes the entry with this name and inode name another file, and returns whether there was one.
    pub(crate) fn replace(&mut self, name: &[u8], old: u64, inode: u64, file_type: u8) -> bool {
        if name == b".." && self.parent == old { self.parent = inode; return true; }
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.name == name && entry.inode == old) else { return false };
        (entry.inode, entry.file_type) = (inode, file_type);
        true
    }

    /// Removes the entry with this name and inode, and returns whether there was one.
    pub(crate) fn remove(&mut self, name: &[u8], inode: u64) -> bool {
        let old = self.entries.len();
        self.entries.retain(|entry| entry.name != name || entry.inode != inode);
        self.entries.len() < old
    }

    /// Adds an entry at the position that Linux gives it.
    ///
    /// The entries must also fit in one directory block, so that a later
    /// conversion can keep their positions.
    ///
    /// # Errors
    /// Returns `Unsupported` if they do not fit, and `Corrupt` for an invalid name.
    pub(crate) fn insert(&mut self, name: &[u8], inode: u64, file_type: u8, block_bytes: u64) -> Result<(), Error> {
        let bytes = entry_bytes(name);
        let mut end = FIRST_OFFSET;
        let mut hole = None;
        for (index, entry) in self.entries.iter().enumerate() {
            let start = entry.offset * 8;
            if hole.is_none() && end + bytes <= start { hole = Some((index, end)); }
            end = start + entry_bytes(&entry.name);
        }
        // A block also holds a hash entry for each name and for the two implied ones, and their count.
        let used = end + (self.entries.len() as u64 + 3) * 8 + 8;
        let place = if used + bytes <= block_bytes { Some((self.entries.len(), end)) } else { hole.filter(|_| used <= block_bytes) };
        let (index, offset) = place.ok_or(Error::Unsupported)?;
        self.entries.insert(index, entry(name, inode, file_type, offset / 8)?);
        Ok(())
    }

    /// Returns the entries as the inode holds them.
    ///
    /// # Errors
    /// Returns `Unsupported` for too many entries.
    pub(crate) fn encode(&self) -> Result<Vec<u8>, Error> {
        let wide_count = self.entries.iter().map(|entry| entry.inode).chain([self.parent]).filter(|inode| *inode > u64::from(u32::MAX)).count();
        let counts = [self.entries.len(), wide_count].map(u8::try_from);
        let [Ok(count), Ok(wide_count)] = counts else { return Err(Error::Unsupported) };
        let number = |inode: u64| inode.to_be_bytes().into_iter().skip(if wide_count == 0 { 4 } else { 0 });
        let mut data = vec![count, wide_count];
        data.extend(number(self.parent));
        for entry in &self.entries {
            data.push(entry.name.len() as u8);
            data.extend(((entry.offset * 8) as u16).to_be_bytes());
            data.extend(&entry.name);
            data.push(entry.file_type);
            data.extend(number(entry.inode));
        }
        Ok(data)
    }
}

/// Returns the size of an entry in a directory block.
fn entry_bytes(name: &[u8]) -> u64 { (12 + name.len() as u64).next_multiple_of(8) }

impl Superblock {
    /// Reads directory entries with stable on-disk offsets.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid directory metadata or I/O failure.
    pub fn read_dir(&self, reader: &impl BlockReader, inode: &Inode) -> Result<Vec<DirEntry>, Error> {
        if inode.mode & 0xf000 != 0x4000 { return Err(Error::Corrupt); }
        if inode.format == 1 {
            let ShortDirectory { parent, entries } = ShortDirectory::read(inode)?;
            let mut result = vec![
                entry(b".", inode.number, DIRECTORY, SELF_OFFSET / 8)?, entry(b"..", parent, DIRECTORY, PARENT_OFFSET / 8)?,
            ];
            result.extend(entries);
            return Ok(result);
        }
        let dir_size = usize::try_from(u64::from(self.block_size) << self.dir_block_log).map_err(|_| Error::Corrupt)?;
        let map = self.metadata_extents(reader, inode)?;
        let mut result = Vec::new();
        let block_size = u64::from(self.block_size);
        let count = inode.size.div_ceil(dir_size as u64);
        if count > self.data_blocks { return Err(Error::Corrupt); }
        for block in 0..count {
            let logical = block.checked_mul(dir_size as u64).ok_or(Error::Corrupt)?;
            let fsblock = logical / block_size;
            let Some(extent) = map.iter().find(|e| e.logical <= fsblock && fsblock < e.logical + u64::from(e.blocks)) else { continue };
            if extent.unwritten || fsblock + (dir_size as u64 / block_size) > extent.logical + u64::from(extent.blocks) { return Err(Error::Corrupt); }
            let physical = self.fsb_offset(extent.physical + fsblock - extent.logical)?;
            let data = reader.read_at(physical, dir_size).ok_or(Error::Io)?;
            if data.len() != dir_size || !matches!(be32(&data, 0)?, 0x58444233 | 0x58444433)
                || be64(&data, 8)? != physical / 512 || data.get(24..40) != Some(self.uuid.as_slice())
                || be64(&data, 40)? != inode.number { return Err(Error::Corrupt); }
            checksum(&data, 4)?;
            let end = if be32(&data, 0)? == 0x58444233 {
                let count = usize::try_from(be32(&data, dir_size - 8)?).map_err(|_| Error::Corrupt)?;
                dir_size.checked_sub(8).and_then(|n| n.checked_sub(count.checked_mul(8)?)).ok_or(Error::Corrupt)?
            } else { dir_size };
            let mut pos = 64usize;
            while pos < end {
                let start = pos;
                let length;
                if be16(&data, pos)? == 0xffff {
                    length = usize::from(be16(&data, pos + 2)?);
                    if length < 8 || length % 8 != 0 { return Err(Error::Corrupt); }
                } else {
                    let ino = be64(&data, pos)?;
                    let name_len = usize::from(*data.get(pos + 8).ok_or(Error::Corrupt)?);
                    let name = data.get(pos + 9..pos + 9 + name_len).ok_or(Error::Corrupt)?;
                    let file_type = *data.get(pos + 9 + name_len).ok_or(Error::Corrupt)?;
                    length = (12 + name_len + 7) & !7;
                    result.push(entry(name, ino, file_type, (logical + pos as u64) / 8)?);
                }
                pos = pos.checked_add(length).ok_or(Error::Corrupt)?;
                if pos > end || be16(&data, pos - 2)? as usize != start { return Err(Error::Corrupt); }
            }
            if pos != end { return Err(Error::Corrupt); }
        }
        Ok(result)
    }
}
