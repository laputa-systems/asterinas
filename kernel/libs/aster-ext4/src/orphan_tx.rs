// SPDX-License-Identifier: MPL-2.0

extern crate alloc;

use alloc::{collections::{BTreeMap, BTreeSet}, vec, vec::Vec};
use core::{cell::RefCell, ops::Range};

use crate::{
    SUPER_BLOCK_OFFSET, dir_edit,
    jbd2::internal::MetadataBlock,
    orphan::{ORPHAN_HEAD_OFFSET, ORPHAN_NEXT_OFFSET, collect},
    reader::{BlockReader, BlockWriter, Geometry, block_bitmap_offset_from, extent_tree_with_nodes_from, geometry_from,
        inode_bitmap_offset_from, inode_number_to_group, inode_offset_from, read_file_from,
        read_inode_from},
    recovery::{RecoveryDevice, ReplayDevice, publish_internal_transaction},
};

type DirAppend = (Vec<u8>, Option<usize>);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Invalid,
    Io,
    Publication,
    NameExists,
    NotFound,
    NoSpace,
    IsDirectory,
    NotDirectory,
    NotEmpty,
}

/// Filesystem IDs assigned to a whiteout inode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WhiteoutOwner {
    pub uid: u32,
    pub gid: u32,
}

/// An inode created with a directory entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NewInode {
    File(u16),
    Directory(u16),
}

impl core::fmt::Display for Error {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(formatter, "ext4 namespace transaction failed: {self:?}")
    }
}

impl core::error::Error for Error {}

fn first_free_bit(bitmap: &[u8], count: usize) -> Option<usize> {
    bitmap.iter().take(count.div_ceil(8)).enumerate().find_map(|(index, byte)| {
        if *byte == u8::MAX { return None; }
        let bit = index * 8 + (!*byte).trailing_zeros() as usize;
        (bit < count).then_some(bit)
    })
}

struct CreateDevice<'a> {
    device: &'a dyn RecoveryDevice,
    reads: RefCell<BTreeMap<(u64, usize), Vec<u8>>>,
}

impl CreateDevice<'_> {
    fn invalidate(&self, offset: u64, len: usize) {
        let end = u64::try_from(len).ok().and_then(|len| offset.checked_add(len));
        self.reads.borrow_mut().retain(|&(start, size), _| {
            let cached_end = u64::try_from(size).ok().and_then(|size| start.checked_add(size));
            match (end, cached_end) {
                (Some(end), Some(cached_end)) => cached_end <= offset || end <= start,
                _ => false,
            }
        });
    }
}

impl BlockReader for CreateDevice<'_> {
    fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        let end = offset.checked_add(u64::try_from(len).ok()?)?;
        {
            let reads = self.reads.borrow();
            for (&(start, _), bytes) in reads.range(..=(offset, usize::MAX)).rev() {
                if offset - start > 4096 { break; }
                let cached_end = start.checked_add(u64::try_from(bytes.len()).ok()?)?;
                if end <= cached_end {
                    let first = usize::try_from(offset - start).ok()?;
                    return Some(bytes[first..first + len].to_vec());
                }
            }
        }
        let bytes = self.device.read_at(offset, len)?;
        if bytes.len() == len && len <= 4096 {
            let mut reads = self.reads.borrow_mut();
            if reads.len() == 256 { reads.clear(); }
            reads.insert((offset, len), bytes.clone());
        }
        Some(bytes)
    }

    fn read_sparse_windows(&self, offset: u64, len: usize, windows: &[Range<usize>]) -> Option<Vec<Vec<u8>>> {
        self.device.read_sparse_windows(offset, len, windows)
    }

    fn read_windows(&self, offset: u64, len: usize, windows: &[Range<usize>]) -> Option<Vec<Vec<u8>>> {
        self.device.read_windows(offset, len, windows)
    }
}

impl BlockWriter for CreateDevice<'_> {
    fn write_at(&self, offset: u64, data: &[u8]) -> Option<()> {
        self.invalidate(offset, data.len());
        self.device.write_at(offset, data)
    }
}

impl ReplayDevice for CreateDevice<'_> {
    fn flush(&self) -> Option<()> { self.device.flush() }

    fn write_checkpoint_sector(&self, offset: u64, sector: &[u8; 512]) -> Option<()> {
        self.invalidate(offset, sector.len());
        self.device.write_checkpoint_sector(offset, sector)
    }
}

impl RecoveryDevice for CreateDevice<'_> {
    fn take_journal_layout(&self) -> Option<crate::recovery::JournalLayout> {
        self.device.take_journal_layout()
    }

    fn put_journal_layout(&self, layout: crate::recovery::JournalLayout) {
        self.device.put_journal_layout(layout);
    }

    fn write_recovered_superblock(&self, data: &[u8; 1024]) -> Option<()> {
        self.invalidate(SUPER_BLOCK_OFFSET as u64, data.len());
        self.device.write_recovered_superblock(data)
    }
}

struct Transaction<'a> {
    device: &'a dyn RecoveryDevice,
    geometry: Geometry,
    blocks: BTreeMap<u64, Vec<u8>>,
}

impl<'a> Transaction<'a> {
    fn new(device: &'a dyn RecoveryDevice) -> Result<Self, Error> {
        let geometry = geometry_from(device).map_err(|_| Error::Invalid)?;
        Ok(Self { device, geometry, blocks: BTreeMap::new() })
    }

    fn block(&mut self, offset: u64) -> Result<&mut [u8], Error> {
        let size = self.geometry.block_size;
        let number = offset / size as u64;
        if !self.blocks.contains_key(&number) {
            let data = self.device.read_at(number * size as u64, size).filter(|v| v.len() == size).ok_or(Error::Io)?;
            self.blocks.insert(number, data);
        }
        Ok(self.blocks.get_mut(&number).ok_or(Error::Io)?.as_mut_slice())
    }

    fn edit(&mut self, offset: u64, length: usize) -> Result<&mut [u8], Error> {
        let start = (offset % self.geometry.block_size as u64) as usize;
        self.block(offset)?.get_mut(start..start.checked_add(length).ok_or(Error::Invalid)?).ok_or(Error::Invalid)
    }

    fn publish(&self) -> Result<(), Error> {
        let metadata: Vec<_> = self.blocks.iter().map(|(number, data)| MetadataBlock {
            fs_block: *number, data,
        }).collect();
        publish_internal_transaction(self.device, &[], &metadata).map_err(|_| Error::Publication)?;
        Ok(())
    }

    fn add_u16(&mut self, offset: u64, delta: i32) -> Result<(), Error> {
        let field = self.edit(offset, 2)?;
        let old = u16::from_le_bytes(field.try_into().map_err(|_| Error::Invalid)?);
        let new = u16::try_from(i32::from(old) + delta).map_err(|_| Error::Invalid)?;
        field.copy_from_slice(&new.to_le_bytes());
        Ok(())
    }

    fn add_u32(&mut self, offset: u64, delta: i64) -> Result<(), Error> {
        let field = self.edit(offset, 4)?;
        let old = u32::from_le_bytes(field.try_into().map_err(|_| Error::Invalid)?);
        let new = u32::try_from(i64::from(old) + delta).map_err(|_| Error::Invalid)?;
        field.copy_from_slice(&new.to_le_bytes());
        Ok(())
    }

    fn allocate_block(&mut self, preferred_group: usize) -> Result<u64, Error> {
        let geom = self.geometry;
        if geom.blocks_per_group > geom.block_size * 8 { return Err(Error::Invalid); }
        let groups = (geom.blocks_count - geom.first_data_block).div_ceil(geom.blocks_per_group as u64) as usize;
        for step in 0..groups {
            let group = (preferred_group + step) % groups;
            let bitmap_offset = block_bitmap_offset_from(self.device, &geom, group).map_err(|_| Error::Invalid)?;
            let bitmap = self.block(bitmap_offset)?;
            if let Some(bit) = first_free_bit(bitmap, geom.usable_blocks(group)) {
                bitmap[bit / 8] |= 1 << (bit % 8);
                let descriptor = geom.group_desc_table + group * geom.group_desc_size;
                self.add_u16(descriptor as u64 + 12, -1)?;
                self.add_u32(SUPER_BLOCK_OFFSET as u64 + 12, -1)?;
                return Ok(geom.first_data_block + group as u64 * geom.blocks_per_group as u64 + bit as u64);
            }
        }
        Err(Error::NoSpace)
    }

    fn allocate_directory_block(&mut self, preferred_group: usize) -> Result<u64, Error> {
        let geometry = self.geometry;
        let field = self.edit(SUPER_BLOCK_OFFSET as u64 + 12, 4)?;
        let free = u32::from_le_bytes(field.try_into().map_err(|_| Error::Invalid)?);
        if !crate::write::data_block_available(&geometry, free) {
            return Err(Error::NoSpace);
        }
        self.allocate_block(preferred_group)
    }

    fn allocate_inode(&mut self, preferred_group: usize, mode: u16, uid: u32, gid: u32) -> Result<(u32, usize), Error> {
        let geom = self.geometry;
        if geom.inodes_per_group == 0 || geom.inodes_per_group > geom.block_size * 8 { return Err(Error::Invalid); }
        let groups = (geom.inodes_count as usize).div_ceil(geom.inodes_per_group);
        for step in 0..groups {
            let group = (preferred_group + step) % groups;
            let start = group * geom.inodes_per_group;
            let count = (geom.inodes_count as usize - start).min(geom.inodes_per_group);
            let bitmap_offset = inode_bitmap_offset_from(self.device, &geom, group).map_err(|_| Error::Invalid)?;
            let bitmap = self.block(bitmap_offset)?;
            if let Some(bit) = first_free_bit(bitmap, count) {
                bitmap[bit / 8] |= 1 << (bit % 8);
                let number = u32::try_from(start + bit + 1).map_err(|_| Error::Invalid)?;
                let descriptor = geom.group_desc_table + group * geom.group_desc_size;
                self.add_u16(descriptor as u64 + 14, -1)?;
                self.add_u32(SUPER_BLOCK_OFFSET as u64 + 16, -1)?;
                let offset = inode_offset_from(self.device, &geom, number).map_err(|_| Error::Invalid)?;
                let raw = self.edit(offset, geom.inode_size)?;
                raw.fill(0);
                raw[0..2].copy_from_slice(&mode.to_le_bytes());
                raw[2..4].copy_from_slice(&(uid as u16).to_le_bytes());
                raw[0x18..0x1a].copy_from_slice(&(gid as u16).to_le_bytes());
                raw[0x1a..0x1c].copy_from_slice(&1u16.to_le_bytes());
                raw[0x78..0x7a].copy_from_slice(&((uid >> 16) as u16).to_le_bytes());
                raw[0x7a..0x7c].copy_from_slice(&((gid >> 16) as u16).to_le_bytes());
                if matches!(mode & 0xf000, 0x4000 | 0x8000) {
                    raw[0x20..0x24].copy_from_slice(&crate::reader::INODE_EXTENTS_FLAG.to_le_bytes());
                    raw[0x28..0x2a].copy_from_slice(&crate::reader::EXTENT_MAGIC.to_le_bytes());
                    raw[0x2c..0x2e].copy_from_slice(&4u16.to_le_bytes());
                }
                return Ok((number, group));
            }
        }
        Err(Error::NoSpace)
    }

    fn rewrite_directory(&mut self, inode: &crate::reader::Inode, old: &[u8], updated: &[u8]) -> Result<(), Error> {
        let geom = self.geometry;
        if updated.len() < old.len() || !old.len().is_multiple_of(geom.block_size) || !updated.len().is_multiple_of(geom.block_size) { return Err(Error::Invalid); }
        let (extents, mut nodes) = extent_tree_with_nodes_from(self.device, &geom, inode).map_err(|_| Error::Invalid)?;
        let (group, _) = inode_number_to_group(&geom, inode.number);
        let mut editor = crate::extent_edit::ExtentEditor::from_extents(extents, u64::from(u32::MAX) + 1).map_err(|_| Error::Invalid)?;
        let mut allocated = 0i64;
        for logical in old.len() / geom.block_size..updated.len() / geom.block_size {
            let physical = self.allocate_directory_block(group)?;
            editor.insert(logical as u64, physical, 1, false).map_err(|_| Error::Invalid)?;
            allocated += 1;
        }
        editor.merge();
        let extents = editor.extents();
        for (logical, block) in updated.chunks_exact(geom.block_size).enumerate() {
            if let Some(previous) = old.get(logical * geom.block_size..(logical + 1) * geom.block_size)
                && block == previous { continue; }
            let extent = extents.iter().find(|e| !e.unwritten && e.logical_block <= logical as u64
                && logical as u64 - e.logical_block < u64::from(e.len)).ok_or(Error::Invalid)?;
            let physical = extent.physical_block + logical as u64 - extent.logical_block;
            self.block(physical * geom.block_size as u64)?.copy_from_slice(block);
        }
        let inode_offset = inode_offset_from(self.device, &geom, inode.number).map_err(|_| Error::Invalid)?;
        if allocated != 0 {
            let capacity = (geom.block_size - 12) / 12;
            let needed = if nodes.is_empty() && extents.len() <= 4 { 0 } else { extents.len().div_ceil(capacity) };
            if needed > 4 { return Err(Error::NoSpace); }
            while nodes.len() < needed {
                nodes.push(self.allocate_block(group)?);
                allocated += 1;
            }
            while nodes.len() > needed {
                self.free_block(nodes.pop().ok_or(Error::Invalid)?)?;
                allocated -= 1;
            }
            let mut tree = [0u8; 60];
            if nodes.is_empty() {
                crate::write::encode_extent_block(&mut tree, inode.generation, extents).map_err(|_| Error::Invalid)?;
            } else {
                tree[0..2].copy_from_slice(&crate::reader::EXTENT_MAGIC.to_le_bytes());
                tree[2..4].copy_from_slice(&(nodes.len() as u16).to_le_bytes());
                tree[4..6].copy_from_slice(&4u16.to_le_bytes());
                tree[6..8].copy_from_slice(&1u16.to_le_bytes());
                tree[8..12].copy_from_slice(&inode.generation.to_le_bytes());
                for (index, chunk) in extents.chunks(capacity).enumerate() {
                    let mut leaf = vec![0; geom.block_size];
                    crate::write::encode_extent_block(&mut leaf, inode.generation, chunk).map_err(|_| Error::Invalid)?;
                    let number = nodes[index];
                    self.block(number * geom.block_size as u64)?.copy_from_slice(&leaf);
                    let offset = 12 + index * 12;
                    tree[offset..offset + 4].copy_from_slice(&(chunk[0].logical_block as u32).to_le_bytes());
                    tree[offset + 4..offset + 8].copy_from_slice(&(number as u32).to_le_bytes());
                    tree[offset + 8..offset + 10].copy_from_slice(&((number >> 32) as u16).to_le_bytes());
                }
            }
            let sectors = i64::from(inode.blocks) + allocated * (geom.block_size / 512) as i64;
            let sectors = u32::try_from(sectors).map_err(|_| Error::Invalid)?;
            let raw = self.edit(inode_offset, geom.inode_size)?;
            raw[4..8].copy_from_slice(&(updated.len() as u32).to_le_bytes());
            raw[0x6c..0x70].copy_from_slice(&((updated.len() as u64 >> 32) as u32).to_le_bytes());
            raw[0x1c..0x20].copy_from_slice(&sectors.to_le_bytes());
            raw[0x28..0x64].copy_from_slice(&tree);
        }
        if inode.flags & 0x1000 != 0 {
            self.edit(inode_offset + 0x20, 4)?.copy_from_slice(&(inode.flags & !0x1000).to_le_bytes());
        }
        Ok(())
    }

    fn drop_link(&mut self, ino: u32) -> Result<(), Error> {
        let inode_offset = inode_offset_from(self.device, &self.geometry, ino).map_err(|_| Error::Invalid)?;
        let field = self.edit(inode_offset + 0x1a, 2)?;
        let links = u16::from_le_bytes(field.try_into().map_err(|_| Error::Invalid)?)
            .checked_sub(1).ok_or(Error::Invalid)?;
        field.copy_from_slice(&links.to_le_bytes());
        if links == 0 {
            let head = self.edit(SUPER_BLOCK_OFFSET as u64 + ORPHAN_HEAD_OFFSET as u64, 4)?.to_vec();
            self.edit(inode_offset + ORPHAN_NEXT_OFFSET as u64, 4)?.copy_from_slice(&head);
            self.edit(SUPER_BLOCK_OFFSET as u64 + ORPHAN_HEAD_OFFSET as u64, 4)?.copy_from_slice(&ino.to_le_bytes());
        }
        Ok(())
    }

    fn free_block(&mut self, block: u64) -> Result<(), Error> {
        let index = block.checked_sub(self.geometry.first_data_block).ok_or(Error::Invalid)?;
        if block >= self.geometry.blocks_count { return Err(Error::Invalid); }
        let group = usize::try_from(index / self.geometry.blocks_per_group as u64).map_err(|_| Error::Invalid)?;
        let bit = usize::try_from(index % self.geometry.blocks_per_group as u64).map_err(|_| Error::Invalid)?;
        let bitmap = block_bitmap_offset_from(self.device, &self.geometry, group).map_err(|_| Error::Invalid)?;
        let byte = self.edit(bitmap + (bit / 8) as u64, 1)?;
        let mask = 1 << (bit % 8);
        if byte[0] & mask == 0 { return Err(Error::Invalid); }
        byte[0] &= !mask;
        let descriptor = self.geometry.group_desc_table + group * self.geometry.group_desc_size;
        self.add_u16(descriptor as u64 + 12, 1)?;
        self.add_u32(SUPER_BLOCK_OFFSET as u64 + 12, 1)
    }
}

/// Creates a file or directory and its parent entry in one transaction.
///
/// The caller must serialize mutations on the device.
///
/// # Errors
/// Returns an error for invalid metadata or names, insufficient space, I/O failure,
/// or failed publication.
pub fn create(device: &dyn RecoveryDevice, parent: u32, name: &[u8], kind: NewInode) -> Result<u32, Error> {
    let cache = CreateDevice { device, reads: RefCell::new(BTreeMap::new()) };
    let device = &cache;
    let mut tx = Transaction::new(device)?;
    let (number, _, _) = create_in_transaction(&mut tx, parent, name, kind, None)?;
    tx.publish()?;
    Ok(number)
}

fn create_in_transaction(tx: &mut Transaction<'_>, parent: u32, name: &[u8], kind: NewInode, cached: Option<&DirectorySnapshot>) -> Result<(u32, Vec<u8>, Option<usize>), Error> {
    let device = tx.device;
    let geom = tx.geometry;
    let parent_inode = read_inode_from(device, &geom, parent).map_err(|_| Error::Invalid)?;
    let loaded;
    let parent_data = if let Some(snapshot) = cached { &snapshot.data } else {
        loaded = read_file_from(device, &geom, &parent_inode).map_err(|_| Error::Io)?;
        &loaded
    };
    let (file_type, mode) = match kind {
        NewInode::File(mode) if mode & !0o7777 == 0 => (1, mode | 0x8000),
        NewInode::Directory(mode) if mode & !0o7777 == 0 => (2, mode | 0x4000),
        _ => return Err(Error::Invalid),
    };
    let (preferred, _) = inode_number_to_group(&geom, parent);
    let (number, group) = tx.allocate_inode(preferred, mode, 0, 0)?;
    let fast = cached.and_then(|snapshot| snapshot.append(number, name, file_type, geom.block_size));
    let (updated, tail) = if let Some(result) = fast {
        result?
    } else {
        let updated = dir_edit::add(parent_data, number, name, file_type, geom.block_size).map_err(|error| match error {
            dir_edit::DirError::Exists => Error::NameExists,
            _ => Error::Invalid,
        })?;
        (updated, None)
    };
    tx.rewrite_directory(&parent_inode, parent_data, &updated)?;
    if matches!(kind, NewInode::Directory(_)) {
        let block = tx.allocate_block(group)?;
        let data = dir_edit::add(&vec![0; geom.block_size], number, b".", 2, geom.block_size).map_err(|_| Error::Invalid)?;
        let data = dir_edit::add(&data, parent, b"..", 2, geom.block_size).map_err(|_| Error::Invalid)?;
        tx.block(block * geom.block_size as u64)?.copy_from_slice(&data);
        let offset = inode_offset_from(device, &geom, number).map_err(|_| Error::Invalid)?;
        let raw = tx.edit(offset, geom.inode_size)?;
        raw[4..8].copy_from_slice(&(geom.block_size as u32).to_le_bytes());
        raw[0x1a..0x1c].copy_from_slice(&2u16.to_le_bytes());
        raw[0x1c..0x20].copy_from_slice(&((geom.block_size / 512) as u32).to_le_bytes());
        raw[0x2a..0x2c].copy_from_slice(&1u16.to_le_bytes());
        raw[0x38..0x3a].copy_from_slice(&1u16.to_le_bytes());
        raw[0x3a..0x3c].copy_from_slice(&((block >> 32) as u16).to_le_bytes());
        raw[0x3c..0x40].copy_from_slice(&(block as u32).to_le_bytes());
        let parent_offset = inode_offset_from(device, &geom, parent).map_err(|_| Error::Invalid)?;
        tx.add_u16(parent_offset + 0x1a, 1)?;
        tx.add_u16((geom.group_desc_table + group * geom.group_desc_size + 16) as u64, 1)?;
    }
    Ok((number, updated, tail))
}

struct DirectorySnapshot {
    parent: u32,
    data: Vec<u8>,
    names: BTreeSet<Vec<u8>>,
    tail: usize,
}

impl DirectorySnapshot {
    fn new(parent: u32, data: Vec<u8>, block_size: usize) -> Option<Self> {
        if data.len() > 128 * 1024 || block_size == 0 { return None; }
        let entries = dir_edit::parse(&data).ok()?;
        let names = entries.into_iter().map(|entry| entry.name).collect();
        let mut cursor = 0;
        let mut tail = None;
        while cursor + 8 <= data.len() {
            let number = u32::from_le_bytes(data[cursor..cursor + 4].try_into().ok()?);
            let len = u16::from_le_bytes(data[cursor + 4..cursor + 6].try_into().ok()?) as usize;
            if len < 8 || cursor.checked_add(len)? > data.len() { return None; }
            if number != 0 { tail = Some(cursor); }
            cursor += len;
        }
        Some(Self { parent, data, names, tail: tail? })
    }

    fn append(&self, ino: u32, name: &[u8], file_type: u8, block_size: usize) -> Option<Result<DirAppend, Error>> {
        if self.names.contains(name) { return Some(Err(Error::NameExists)); }
        if name.len() > 255 { return None; }
        let old_name_len = self.data[self.tail + 6] as usize;
        let old_used = (8 + old_name_len + 3) & !3;
        let needed = (8 + name.len() + 3) & !3;
        let rec_len = u16::from_le_bytes(self.data[self.tail + 4..self.tail + 6].try_into().ok()?) as usize;
        let next = self.tail.checked_add(old_used)?;
        let end = self.tail.checked_add(rec_len)?;
        if end != self.data.len() || end % block_size != 0 || needed > rec_len.checked_sub(old_used)? { return None; }
        let mut updated = self.data.clone();
        updated[self.tail + 4..self.tail + 6].copy_from_slice(&(old_used as u16).to_le_bytes());
        updated[next..next + 4].copy_from_slice(&ino.to_le_bytes());
        updated[next + 4..next + 6].copy_from_slice(&((end - next) as u16).to_le_bytes());
        updated[next + 6] = name.len() as u8;
        updated[next + 7] = file_type;
        updated[next + 8..next + 8 + name.len()].copy_from_slice(name);
        Some(Ok((updated, Some(next))))
    }
}

/// A bounded set of regular-file creates awaiting one journal publication.
///
/// The caller must use the same device for every operation, serialize access, and
/// preserve exclusive ownership from construction through publication. Reads must
/// apply [`Self::overlay`] until publication. Other mutations must wait for publication.
pub struct PendingCreates {
    blocks: BTreeMap<u64, Vec<u8>>,
    block_size: usize,
    journal: crate::recovery::StagedJournal,
    failed: bool,
    directory: Option<DirectorySnapshot>,
}

impl core::fmt::Debug for PendingCreates {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.debug_struct("PendingCreates")
            .field("blocks", &self.blocks.len())
            .field("block_size", &self.block_size)
            .field("credits", &self.journal.credits)
            .field("failed", &self.failed)
            .finish()
    }
}

/// An unsuccessful attempt to stage a regular-file create.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StageError {
    /// The current batch must be published before retrying.
    Full,
    /// The create failed. I/O or publication validation failure poisons the batch.
    Create(Error),
}

impl PendingCreates {
    /// Inspects the journal to establish the available transaction credits.
    ///
    /// # Errors
    /// Returns an error if the filesystem or its journal cannot be inspected.
    pub fn new(device: &dyn RecoveryDevice) -> Result<Self, crate::recovery::ReplayError> {
        let journal = crate::recovery::metadata_transaction_capacity(device)?;
        let block_size = geometry_from(device).map_err(crate::recovery::ReplayError::Read)?.block_size;
        Ok(Self { blocks: BTreeMap::new(), block_size, journal, failed: false, directory: None })
    }

    /// Returns the device byte offset of the atomic journal checkpoint sector.
    pub fn checkpoint_offset(&self) -> u64 { self.journal.checkpoint_offset }

    /// Applies staged block images to a successful device read.
    pub fn overlay(&self, offset: u64, data: &mut [u8]) -> Option<()> {
        if self.failed { return None; }
        let end = offset.checked_add(data.len() as u64)?;
        if data.is_empty() { return Some(()); }
        let first = offset / self.block_size as u64;
        let last = (end - 1) / self.block_size as u64;
        for (&number, block) in self.blocks.range(first..=last) {
            let start = number.checked_mul(self.block_size as u64)?;
            let stop = start.checked_add(block.len() as u64)?;
            let lo = start.max(offset);
            let hi = stop.min(end);
            if lo < hi {
                data[(lo - offset) as usize..(hi - offset) as usize]
                    .copy_from_slice(&block[(lo - start) as usize..(hi - start) as usize]);
            }
        }
        Some(())
    }

    /// Applies staged changes to selected windows without materializing the full span.
    ///
    /// Returns `None` for mismatched windows, offsets, or a poisoned batch.
    pub fn overlay_windows(&self, offset: u64, windows: &[Range<usize>], parts: &mut [Vec<u8>]) -> Option<()> {
        if self.failed || windows.len() != parts.len() { return None; }
        for (window, part) in windows.iter().zip(parts.iter()) {
            if window.start > window.end || window.len() != part.len()
                || offset.checked_add(window.end as u64).is_none() { return None; }
        }
        for (window, part) in windows.iter().zip(parts.iter_mut()) {
            self.overlay(offset.checked_add(window.start as u64)?, part)?;
        }
        Some(())
    }

    /// Stages one file create. Duplicate, space and credit rejections preserve the batch.
    ///
    /// # Errors
    /// Reports a full batch or a create failure. A full empty batch cannot fit
    /// this create in the supported journal transaction format.
    pub fn create(&mut self, device: &dyn RecoveryDevice, parent: u32, name: &[u8], mode: u16) -> Result<u32, StageError> {
        if self.failed { return Err(StageError::Create(Error::Publication)); }
        let attempt = (|| {
            let view = PendingView { device, pending: self };
            let cache = CreateDevice { device: &view, reads: RefCell::new(BTreeMap::new()) };
            let mut tx = Transaction::new(&cache).map_err(|_| StageError::Create(Error::Publication))?;
            let cached = self.directory.as_ref().filter(|directory| directory.parent == parent);
            let (number, updated, tail) = create_in_transaction(&mut tx, parent, name, NewInode::File(mode), cached).map_err(StageError::Create)?;
            let additional = tx.blocks.keys().filter(|key| !self.blocks.contains_key(key)).count();
            if self.blocks.len() + additional > self.journal.credits { return Err(StageError::Full); }
            let updates: Vec<_> = tx.blocks.iter().map(|(&number, block)| (number, block.as_slice())).collect();
            if !self.journal.validate(&cache, &updates) { return Err(StageError::Create(Error::Publication)); }
            Ok((number, tx.blocks, updated, tail))
        })();
        match attempt {
            Ok((number, blocks, data, tail)) => {
                self.blocks.extend(blocks);
                if let Some(tail) = tail {
                    let directory = self.directory.as_mut().expect("fast append needs a directory snapshot");
                    directory.names.insert(name.to_vec());
                    directory.data = data;
                    directory.tail = tail;
                } else {
                    self.directory = DirectorySnapshot::new(parent, data, self.block_size);
                }
                Ok(number)
            }
            Err(error @ StageError::Create(Error::Io | Error::Publication)) => {
                self.blocks.clear();
                self.directory = None;
                self.failed = true;
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    /// Returns whether the current validated directory snapshot proves a name absent.
    ///
    /// A false result also covers a present name or an unavailable snapshot; callers
    /// must perform an ordinary lookup in either case. The caller must hold the same
    /// serialization and exclusive device ownership required for staged creates.
    ///
    /// # Errors
    /// Returns an error when the batch has been poisoned by an I/O failure.
    pub fn name_is_absent(&self, parent: u32, name: &[u8]) -> Result<bool, Error> {
        if self.failed { return Err(Error::Publication); }
        Ok(self.directory.as_ref().is_some_and(|directory| directory.parent == parent && !directory.names.contains(name)))
    }

    /// Returns whether no creates are awaiting publication.
    pub fn is_empty(&self) -> bool { self.blocks.is_empty() }

    /// Publishes all staged creates atomically. Failure permanently poisons this batch.
    ///
    /// # Errors
    /// Returns an error if publication fails or an earlier publication failed.
    pub fn publish(&mut self, device: &dyn RecoveryDevice) -> Result<(), Error> {
        if self.failed { return Err(Error::Publication); }
        if self.blocks.is_empty() { return Ok(()); }
        let metadata: Vec<_> = self.blocks.iter().map(|(&fs_block, data)| MetadataBlock { fs_block, data }).collect();
        let result = publish_internal_transaction(device, &[], &metadata);
        self.blocks.clear();
        self.directory = None;
        if result.is_err() { self.failed = true; return Err(Error::Publication); }
        Ok(())
    }
}

struct PendingView<'a> { device: &'a dyn RecoveryDevice, pending: &'a PendingCreates }
impl BlockReader for PendingView<'_> {
    fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        if self.pending.failed { return None; }
        let end = offset.checked_add(u64::try_from(len).ok()?)?;
        if len != 0 {
            let block_size = self.pending.block_size as u64;
            let mut cursor = offset;
            while cursor < end {
                let number = cursor / block_size;
                let Some(block) = self.pending.blocks.get(&number) else { break };
                if block.len() != self.pending.block_size { return None; }
                cursor = end.min(number.checked_add(1)?.checked_mul(block_size)?);
            }
            if cursor == end {
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(len).ok()?;
                bytes.resize(len, 0);
                self.pending.overlay(offset, &mut bytes)?;
                return Some(bytes);
            }
        }
        let mut bytes = self.device.read_at(offset, len)?;
        if bytes.len() != len { return None; }
        self.pending.overlay(offset, &mut bytes)?;
        Some(bytes)
    }
}
impl BlockWriter for PendingView<'_> {
    fn write_at(&self, _: u64, _: &[u8]) -> Option<()> { None }
}
impl ReplayDevice for PendingView<'_> {
    fn flush(&self) -> Option<()> { None }
    fn write_checkpoint_sector(&self, _: u64, _: &[u8; 512]) -> Option<()> { None }
}
impl RecoveryDevice for PendingView<'_> {
    fn write_recovered_superblock(&self, _: &[u8; 1024]) -> Option<()> { None }
}

/// Publishes a directory entry removal and the resulting orphan link together.
pub fn unlink(device: &dyn RecoveryDevice, parent: u32, name: &[u8], child: u32) -> Result<(), Error> {
    let mut tx = Transaction::new(device)?;
    let geom = tx.geometry;
    let parent_inode = read_inode_from(device, &geom, parent).map_err(|_| Error::Invalid)?;
    let data = read_file_from(device, &geom, &parent_inode).map_err(|_| Error::Io)?;
    let updated = dir_edit::remove(&data, name, geom.block_size).map_err(|error| match error {
        dir_edit::DirError::NotFound => Error::NotFound,
        _ => Error::Invalid,
    })?;
    tx.rewrite_directory(&parent_inode, &data, &updated)?;
    tx.drop_link(child)?;
    tx.publish()
}

/// Publishes a hard link and its inode link count together.
pub fn link(device: &dyn RecoveryDevice, parent: u32, name: &[u8], child: u32, file_type: u8) -> Result<(), Error> {
    let mut tx = Transaction::new(device)?;
    let geom = tx.geometry;
    let parent_inode = read_inode_from(device, &geom, parent).map_err(|_| Error::Invalid)?;
    let data = read_file_from(device, &geom, &parent_inode).map_err(|_| Error::Io)?;
    let updated = dir_edit::add(&data, child, name, file_type, geom.block_size).map_err(|error| match error {
        dir_edit::DirError::Exists => Error::NameExists,
        _ => Error::Invalid,
    })?;
    tx.rewrite_directory(&parent_inode, &data, &updated)?;
    let child_offset = inode_offset_from(device, &geom, child).map_err(|_| Error::Invalid)?;
    tx.add_u16(child_offset + 0x1a, 1)?;
    tx.publish()
}

/// Removes an empty directory and links it into the orphan list.
pub fn remove_directory(device: &dyn RecoveryDevice, parent: u32, name: &[u8], child: u32) -> Result<(), Error> {
    let mut tx = Transaction::new(device)?;
    let geom = tx.geometry;
    let child_inode = read_inode_from(device, &geom, child).map_err(|_| Error::Invalid)?;
    if child_inode.mode & 0xf000 != 0x4000 || !matches!(child_inode.links, 1 | 2) { return Err(Error::Invalid); }
    let child_data = read_file_from(device, &geom, &child_inode).map_err(|_| Error::Io)?;
    if !dir_edit::is_empty(&child_data).map_err(|_| Error::Invalid)? { return Err(Error::Invalid); }
    let parent_inode = read_inode_from(device, &geom, parent).map_err(|_| Error::Invalid)?;
    let data = read_file_from(device, &geom, &parent_inode).map_err(|_| Error::Io)?;
    let updated = dir_edit::remove(&data, name, geom.block_size).map_err(|error| match error {
        dir_edit::DirError::NotFound => Error::NotFound,
        _ => Error::Invalid,
    })?;
    tx.rewrite_directory(&parent_inode, &data, &updated)?;
    let parent_offset = inode_offset_from(device, &geom, parent).map_err(|_| Error::Invalid)?;
    tx.add_u16(parent_offset + 0x1a, -1)?;
    if child_inode.links == 2 { tx.drop_link(child)?; }
    tx.drop_link(child)?;
    tx.publish()
}

/// Atomically moves an entry to an absent destination.
///
/// The caller must serialize mutations on the device.
///
/// # Errors
/// Returns an error if an entry is missing or conflicts, metadata is invalid,
/// space is exhausted, I/O fails, or publication fails.
pub fn rename_move(
    device: &dyn RecoveryDevice, old_parent: u32, old_name: &[u8],
    new_parent: u32, new_name: &[u8], child: u32,
) -> Result<(), Error> {
    let mut tx = Transaction::new(device)?;
    let geom = tx.geometry;
    let old_inode = read_inode_from(device, &geom, old_parent).map_err(|_| Error::Invalid)?;
    let old_data = read_file_from(device, &geom, &old_inode).map_err(|_| Error::Io)?;
    let entry = dir_edit::parse(&old_data).map_err(|_| Error::Invalid)?.into_iter()
        .find(|entry| entry.name == old_name && entry.ino == child).ok_or(Error::NotFound)?;
    let removed = dir_edit::remove(&old_data, old_name, geom.block_size).map_err(|_| Error::Invalid)?;
    if old_parent == new_parent {
        let updated = dir_edit::add(&removed, child, new_name, entry.file_type, geom.block_size)
            .map_err(|error| if error == dir_edit::DirError::Exists { Error::NameExists } else { Error::Invalid })?;
        tx.rewrite_directory(&old_inode, &old_data, &updated)?;
    } else {
        let new_inode = read_inode_from(device, &geom, new_parent).map_err(|_| Error::Invalid)?;
        let new_data = read_file_from(device, &geom, &new_inode).map_err(|_| Error::Io)?;
        let updated = dir_edit::add(&new_data, child, new_name, entry.file_type, geom.block_size)
            .map_err(|error| if error == dir_edit::DirError::Exists { Error::NameExists } else { Error::Invalid })?;
        tx.rewrite_directory(&old_inode, &old_data, &removed)?;
        tx.rewrite_directory(&new_inode, &new_data, &updated)?;
        let child_inode = read_inode_from(device, &geom, child).map_err(|_| Error::Invalid)?;
        if child_inode.mode & 0xf000 == 0x4000 {
            let child_data = read_file_from(device, &geom, &child_inode).map_err(|_| Error::Io)?;
            let removed_parent = dir_edit::remove(&child_data, b"..", geom.block_size).map_err(|_| Error::Invalid)?;
            let updated_child = dir_edit::add(&removed_parent, new_parent, b"..", 2, geom.block_size).map_err(|_| Error::Invalid)?;
            tx.rewrite_directory(&child_inode, &child_data, &updated_child)?;
            let old_offset = inode_offset_from(device, &geom, old_parent).map_err(|_| Error::Invalid)?;
            let new_offset = inode_offset_from(device, &geom, new_parent).map_err(|_| Error::Invalid)?;
            tx.add_u16(old_offset + 0x1a, -1)?;
            tx.add_u16(new_offset + 0x1a, 1)?;
        }
    }
    tx.publish()
}

/// Atomically exchanges two directory entries.
///
/// The caller must serialize mutations on the device, and the inode numbers
/// must identify the named entries.
///
/// # Errors
/// Returns an error if an entry is missing, metadata is invalid, space is
/// exhausted, I/O fails, or publication fails.
pub fn exchange(
    device: &dyn RecoveryDevice, old_parent: u32, old_name: &[u8], child: u32,
    new_parent: u32, new_name: &[u8], target: u32,
) -> Result<(), Error> {
    if child == target { return Ok(()); }
    let mut tx = Transaction::new(device)?;
    let geom = tx.geometry;
    let old_inode = read_inode_from(device, &geom, old_parent).map_err(|_| Error::Invalid)?;
    let old_data = read_file_from(device, &geom, &old_inode).map_err(|_| Error::Io)?;
    let new_inode = read_inode_from(device, &geom, new_parent).map_err(|_| Error::Invalid)?;
    let new_data = if old_parent == new_parent { old_data.clone() } else {
        read_file_from(device, &geom, &new_inode).map_err(|_| Error::Io)?
    };
    let source = dir_edit::parse(&old_data).map_err(|_| Error::Invalid)?.into_iter()
        .find(|entry| entry.name == old_name && entry.ino == child).ok_or(Error::NotFound)?;
    let destination = dir_edit::parse(&new_data).map_err(|_| Error::Invalid)?.into_iter()
        .find(|entry| entry.name == new_name && entry.ino == target).ok_or(Error::NotFound)?;
    let old_removed = dir_edit::remove(&old_data, old_name, geom.block_size).map_err(|_| Error::Invalid)?;
    if old_parent == new_parent {
        let removed = dir_edit::remove(&old_removed, new_name, geom.block_size).map_err(|_| Error::Invalid)?;
        let updated = dir_edit::add(&removed, target, old_name, destination.file_type, geom.block_size).map_err(|_| Error::Invalid)?;
        let updated = dir_edit::add(&updated, child, new_name, source.file_type, geom.block_size).map_err(|_| Error::Invalid)?;
        tx.rewrite_directory(&old_inode, &old_data, &updated)?;
    } else {
        let new_removed = dir_edit::remove(&new_data, new_name, geom.block_size).map_err(|_| Error::Invalid)?;
        let old_updated = dir_edit::add(&old_removed, target, old_name, destination.file_type, geom.block_size).map_err(|_| Error::Invalid)?;
        let new_updated = dir_edit::add(&new_removed, child, new_name, source.file_type, geom.block_size).map_err(|_| Error::Invalid)?;
        tx.rewrite_directory(&old_inode, &old_data, &old_updated)?;
        tx.rewrite_directory(&new_inode, &new_data, &new_updated)?;
        let mut delta = 0i32;
        for (number, parent, change) in [(child, new_parent, -1), (target, old_parent, 1)] {
            let inode = read_inode_from(device, &geom, number).map_err(|_| Error::Invalid)?;
            if inode.mode & 0xf000 != 0x4000 { continue; }
            let data = read_file_from(device, &geom, &inode).map_err(|_| Error::Io)?;
            let removed = dir_edit::remove(&data, b"..", geom.block_size).map_err(|_| Error::Invalid)?;
            let updated = dir_edit::add(&removed, parent, b"..", 2, geom.block_size).map_err(|_| Error::Invalid)?;
            tx.rewrite_directory(&inode, &data, &updated)?;
            delta += change;
        }
        if delta != 0 {
            let old_offset = inode_offset_from(device, &geom, old_parent).map_err(|_| Error::Invalid)?;
            let new_offset = inode_offset_from(device, &geom, new_parent).map_err(|_| Error::Invalid)?;
            tx.add_u16(old_offset + 0x1a, delta)?;
            tx.add_u16(new_offset + 0x1a, -delta)?;
        }
    }
    tx.publish()
}

/// Atomically moves an entry and creates a character-device whiteout at its former name.
///
/// The caller must serialize mutations on the device, and the inode numbers
/// must identify the named entries.
///
/// # Errors
/// Returns an error if the names or inode types conflict, metadata is invalid,
/// space is exhausted, I/O fails, or publication fails.
#[expect(clippy::too_many_arguments, reason = "each argument is a distinct rename operand")]
pub fn rename_whiteout(
    device: &dyn RecoveryDevice, old_parent: u32, old_name: &[u8],
    new_parent: u32, new_name: &[u8], child: u32, replaced: Option<u32>, owner: WhiteoutOwner,
) -> Result<(), Error> {
    if replaced == Some(child) { return Ok(()); }
    let mut tx = Transaction::new(device)?;
    let geom = tx.geometry;
    let child_inode = read_inode_from(device, &geom, child).map_err(|_| Error::Invalid)?;
    let child_is_dir = child_inode.mode & 0xf000 == 0x4000;
    let replaced_inode = replaced.map(|number| read_inode_from(device, &geom, number).map_err(|_| Error::Invalid)).transpose()?;
    if let Some(inode) = &replaced_inode {
        let target_is_dir = inode.mode & 0xf000 == 0x4000;
        if child_is_dir && !target_is_dir { return Err(Error::NotDirectory); }
        if !child_is_dir && target_is_dir { return Err(Error::IsDirectory); }
        if target_is_dir {
            if !matches!(inode.links, 1 | 2) { return Err(Error::Invalid); }
            let data = read_file_from(device, &geom, inode).map_err(|_| Error::Io)?;
            if !dir_edit::is_empty(&data).map_err(|_| Error::Invalid)? { return Err(Error::NotEmpty); }
        }
    }
    let old_inode = read_inode_from(device, &geom, old_parent).map_err(|_| Error::Invalid)?;
    let old_data = read_file_from(device, &geom, &old_inode).map_err(|_| Error::Io)?;
    let source = dir_edit::parse(&old_data).map_err(|_| Error::Invalid)?.into_iter()
        .find(|entry| entry.name == old_name && entry.ino == child).ok_or(Error::NotFound)?;
    let (group, _) = inode_number_to_group(&geom, old_parent);
    let (whiteout, _) = tx.allocate_inode(group, 0x2000, owner.uid, owner.gid)?;
    let removed = dir_edit::remove(&old_data, old_name, geom.block_size).map_err(|_| Error::Invalid)?;
    let old_updated = dir_edit::add(&removed, whiteout, old_name, 3, geom.block_size).map_err(|_| Error::Invalid)?;
    if old_parent == new_parent {
        let without_target = if replaced.is_some() {
            dir_edit::remove(&old_updated, new_name, geom.block_size).map_err(|_| Error::NotFound)?
        } else { old_updated };
        let updated = dir_edit::add(&without_target, child, new_name, source.file_type, geom.block_size).map_err(|error| match error {
            dir_edit::DirError::Exists => Error::NameExists,
            _ => Error::Invalid,
        })?;
        tx.rewrite_directory(&old_inode, &old_data, &updated)?;
    } else {
        let new_inode = read_inode_from(device, &geom, new_parent).map_err(|_| Error::Invalid)?;
        let new_data = read_file_from(device, &geom, &new_inode).map_err(|_| Error::Io)?;
        let without_target = if replaced.is_some() {
            dir_edit::remove(&new_data, new_name, geom.block_size).map_err(|_| Error::NotFound)?
        } else { new_data.clone() };
        let updated = dir_edit::add(&without_target, child, new_name, source.file_type, geom.block_size).map_err(|error| match error {
            dir_edit::DirError::Exists => Error::NameExists,
            _ => Error::Invalid,
        })?;
        tx.rewrite_directory(&old_inode, &old_data, &old_updated)?;
        tx.rewrite_directory(&new_inode, &new_data, &updated)?;
    }
    if child_is_dir {
        if old_parent != new_parent {
            let data = read_file_from(device, &geom, &child_inode).map_err(|_| Error::Io)?;
            let removed = dir_edit::remove(&data, b"..", geom.block_size).map_err(|_| Error::Invalid)?;
            let updated = dir_edit::add(&removed, new_parent, b"..", 2, geom.block_size).map_err(|_| Error::Invalid)?;
            tx.rewrite_directory(&child_inode, &data, &updated)?;
            let old_offset = inode_offset_from(device, &geom, old_parent).map_err(|_| Error::Invalid)?;
            tx.add_u16(old_offset + 0x1a, -1)?;
            if replaced.is_none() {
                let new_offset = inode_offset_from(device, &geom, new_parent).map_err(|_| Error::Invalid)?;
                tx.add_u16(new_offset + 0x1a, 1)?;
            }
        } else if replaced.is_some() {
            let parent_offset = inode_offset_from(device, &geom, old_parent).map_err(|_| Error::Invalid)?;
            tx.add_u16(parent_offset + 0x1a, -1)?;
        }
    }
    if let (Some(number), Some(inode)) = (replaced, replaced_inode) {
        if child_is_dir && inode.links == 2 { tx.drop_link(number)?; }
        tx.drop_link(number)?;
    }
    tx.publish()
}

/// Atomically replaces an existing directory entry and orphans its former inode when needed.
pub fn rename_replace(
    device: &dyn RecoveryDevice, old_parent: u32, old_name: &[u8],
    new_parent: u32, new_name: &[u8], child: u32, replaced: u32,
) -> Result<(), Error> {
    if child == replaced { return Ok(()); }
    let mut tx = Transaction::new(device)?;
    let geom = tx.geometry;
    let child_inode = read_inode_from(device, &geom, child).map_err(|_| Error::Invalid)?;
    let replaced_inode = read_inode_from(device, &geom, replaced).map_err(|_| Error::Invalid)?;
    let child_is_dir = child_inode.mode & 0xf000 == 0x4000;
    let replaced_is_dir = replaced_inode.mode & 0xf000 == 0x4000;
    if child_is_dir && !replaced_is_dir { return Err(Error::NotDirectory); }
    if !child_is_dir && replaced_is_dir { return Err(Error::IsDirectory); }
    if child_is_dir {
        if !matches!(replaced_inode.links, 1 | 2) { return Err(Error::Invalid); }
        let contents = read_file_from(device, &geom, &replaced_inode).map_err(|_| Error::Io)?;
        if !dir_edit::is_empty(&contents).map_err(|_| Error::Invalid)? { return Err(Error::NotEmpty); }
    }
    let old_inode = read_inode_from(device, &geom, old_parent).map_err(|_| Error::Invalid)?;
    let old_data = read_file_from(device, &geom, &old_inode).map_err(|_| Error::Io)?;
    let entry = dir_edit::parse(&old_data).map_err(|_| Error::Invalid)?.into_iter()
        .find(|entry| entry.name == old_name && entry.ino == child).ok_or(Error::Invalid)?;
    if old_parent == new_parent {
        let without_dest = dir_edit::remove(&old_data, new_name, geom.block_size).map_err(|_| Error::Invalid)?;
        let without_old = dir_edit::remove(&without_dest, old_name, geom.block_size).map_err(|_| Error::Invalid)?;
        let updated = dir_edit::add(&without_old, child, new_name, entry.file_type, geom.block_size).map_err(|_| Error::Invalid)?;
        tx.rewrite_directory(&old_inode, &old_data, &updated)?;
    } else {
        let new_inode = read_inode_from(device, &geom, new_parent).map_err(|_| Error::Invalid)?;
        let new_data = read_file_from(device, &geom, &new_inode).map_err(|_| Error::Io)?;
        let removed = dir_edit::remove(&old_data, old_name, geom.block_size).map_err(|_| Error::Invalid)?;
        let without_dest = dir_edit::remove(&new_data, new_name, geom.block_size).map_err(|_| Error::Invalid)?;
        let added = dir_edit::add(&without_dest, child, new_name, entry.file_type, geom.block_size).map_err(|_| Error::Invalid)?;
        tx.rewrite_directory(&old_inode, &old_data, &removed)?;
        tx.rewrite_directory(&new_inode, &new_data, &added)?;
    }
    if child_is_dir {
        if replaced_inode.links == 2 { tx.drop_link(replaced)?; }
        if old_parent == new_parent {
            let parent = inode_offset_from(device, &geom, old_parent).map_err(|_| Error::Invalid)?;
            tx.add_u16(parent + 0x1a, -1)?;
        } else {
            let child_data = read_file_from(device, &geom, &child_inode).map_err(|_| Error::Io)?;
            let removed = dir_edit::remove(&child_data, b"..", geom.block_size).map_err(|_| Error::Invalid)?;
            let updated = dir_edit::add(&removed, new_parent, b"..", 2, geom.block_size).map_err(|_| Error::Invalid)?;
            tx.rewrite_directory(&child_inode, &child_data, &updated)?;
            let parent = inode_offset_from(device, &geom, old_parent).map_err(|_| Error::Invalid)?;
            tx.add_u16(parent + 0x1a, -1)?;
        }
    }
    tx.drop_link(replaced)?;
    tx.publish()
}

/// Reclaims an unlinked orphan and its allocation metadata in one transaction.
pub fn reclaim(device: &dyn RecoveryDevice, ino: u32) -> Result<(), Error> {
    let mut tx = Transaction::new(device)?;
    let geom = tx.geometry;
    let inode = read_inode_from(device, &geom, ino).map_err(|_| Error::Invalid)?;
    if inode.links != 0 { return Err(Error::Invalid); }
    let chain = collect(device, &geom).map_err(|_| Error::Invalid)?;
    let position = chain.iter().position(|entry| *entry == ino).ok_or(Error::Invalid)?;
    let inode_offset = inode_offset_from(device, &geom, ino).map_err(|_| Error::Invalid)?;
    let next = tx.edit(inode_offset + ORPHAN_NEXT_OFFSET as u64, 4)?.to_vec();
    let prev_offset = if position == 0 { SUPER_BLOCK_OFFSET as u64 + ORPHAN_HEAD_OFFSET as u64 }
        else { inode_offset_from(device, &geom, chain[position - 1]).map_err(|_| Error::Invalid)? + ORPHAN_NEXT_OFFSET as u64 };
    tx.edit(prev_offset, 4)?.copy_from_slice(&next);
    let acl = {
        let field = tx.edit(inode_offset + 0x68, 4)?;
        u32::from_le_bytes(field.try_into().map_err(|_| Error::Invalid)?)
    };
    if inode.flags & crate::reader::INODE_EXTENTS_FLAG != 0 {
        let (extents, nodes) = extent_tree_with_nodes_from(device, &geom, &inode).map_err(|_| Error::Invalid)?;
        for block in nodes { tx.free_block(block)?; }
        for extent in extents {
            for block in extent.physical_block..extent.physical_block + u64::from(extent.len) { tx.free_block(block)?; }
        }
    } else {
        let attribute_sectors = if acl == 0 { 0 } else { (geom.block_size / 512) as u32 };
        if inode.blocks != attribute_sectors { return Err(Error::Invalid); }
    }
    if acl != 0 {
        let offset = u64::from(acl) * geom.block_size as u64;
        let count = {
            let field = tx.edit(offset + 4, 4)?;
            u32::from_le_bytes(field.try_into().map_err(|_| Error::Invalid)?)
        };
        if count == 1 { tx.free_block(u64::from(acl))?; }
        else if count > 1 { tx.add_u32(offset + 4, -1)?; }
        else { return Err(Error::Invalid); }
    }
    let (group, index) = inode_number_to_group(&geom, ino);
    let bitmap = inode_bitmap_offset_from(device, &geom, group).map_err(|_| Error::Invalid)?;
    let byte = tx.edit(bitmap + (index / 8) as u64, 1)?;
    let mask = 1 << (index % 8);
    if byte[0] & mask == 0 { return Err(Error::Invalid); }
    byte[0] &= !mask;
    let descriptor = geom.group_desc_table + group * geom.group_desc_size;
    tx.add_u16(descriptor as u64 + 14, 1)?;
    if inode.mode & 0xf000 == 0x4000 { tx.add_u16(descriptor as u64 + 16, -1)?; }
    tx.add_u32(SUPER_BLOCK_OFFSET as u64 + 16, 1)?;
    tx.edit(inode_offset, geom.inode_size)?.fill(0);
    tx.publish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;

    struct TestDevice {
        bytes: RefCell<Vec<u8>>,
        reads: Cell<usize>,
        fail_write: Cell<bool>,
        fail_read: Cell<bool>,
        short_read: Cell<bool>,
    }

    impl BlockReader for TestDevice {
        fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
            self.reads.set(self.reads.get() + 1);
            if self.fail_read.get() { return None; }
            let offset = usize::try_from(offset).ok()?;
            let mut bytes = self.bytes.borrow().get(offset..offset.checked_add(len)?)?.to_vec();
            if self.short_read.get() { bytes.pop(); }
            Some(bytes)
        }
    }

    impl BlockWriter for TestDevice {
        fn write_at(&self, offset: u64, data: &[u8]) -> Option<()> {
            let offset = usize::try_from(offset).ok()?;
            self.bytes.borrow_mut().get_mut(offset..offset.checked_add(data.len())?)?.copy_from_slice(data);
            (!self.fail_write.get()).then_some(())
        }
    }

    impl ReplayDevice for TestDevice {
        fn flush(&self) -> Option<()> { Some(()) }
        fn write_checkpoint_sector(&self, offset: u64, sector: &[u8; 512]) -> Option<()> {
            self.write_at(offset, sector)
        }
    }

    impl RecoveryDevice for TestDevice {
        fn write_recovered_superblock(&self, data: &[u8; 1024]) -> Option<()> {
            self.write_at(SUPER_BLOCK_OFFSET as u64, data)
        }
    }

    #[test]
    fn staged_absence_tracks_parent_publication_and_conflicting_mutation() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/ext4/basic.ext4");
        let device = TestDevice { bytes: RefCell::new(std::fs::read(path).unwrap()), reads: Cell::new(0), fail_write: Cell::new(false), fail_read: Cell::new(false), short_read: Cell::new(false) };
        let mut pending = PendingCreates::new(&device).unwrap();
        assert_eq!(pending.name_is_absent(2, b"first"), Ok(false));
        let first = pending.create(&device, 2, b"first", 0o644).unwrap();
        assert_eq!(pending.name_is_absent(2, b"first"), Ok(false));
        assert_eq!(pending.name_is_absent(2, b"missing"), Ok(true));
        struct OverlayView<'a> { device: &'a TestDevice, pending: &'a PendingCreates }
        impl BlockReader for OverlayView<'_> {
            fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
                let mut data = self.device.read_at(offset, len)?;
                self.pending.overlay(offset, &mut data)?;
                Some(data)
            }
        }
        let geometry = geometry_from(&device).unwrap();
        let view = OverlayView { device: &device, pending: &pending };
        device.reads.set(0);
        let root = read_inode_from(&view, &geometry, 2).unwrap();
        let inode_reads = device.reads.get();
        assert_eq!(pending.name_is_absent(2, b"missing"), Ok(true));
        assert_eq!(device.reads.get(), inode_reads);
        assert!(crate::reader::lookup_from(&view, &geometry, &root, b"missing").is_none());
        assert!(device.reads.get() > inode_reads);
        assert_eq!(crate::reader::lookup_from(&view, &geometry, &root, b"first"), Some(first));
        assert_eq!(pending.name_is_absent(3, b"missing"), Ok(false));
        assert_eq!(pending.create(&device, 2, b"first", 0o644), Err(StageError::Create(Error::NameExists)));
        assert_eq!(pending.name_is_absent(2, b"first"), Ok(false));
        pending.publish(&device).unwrap();
        assert_eq!(pending.name_is_absent(2, b"missing"), Ok(false));
        rename_move(&device, 2, b"first", 2, b"moved", first).unwrap();
        let child = create(&device, 2, b"child", NewInode::Directory(0o755)).unwrap();
        pending.create(&device, child, b"inside", 0o644).unwrap();
        assert_eq!(pending.name_is_absent(2, b"moved"), Ok(false));
        assert_eq!(pending.name_is_absent(child, b"inside"), Ok(false));
        assert_eq!(pending.name_is_absent(child, b"missing"), Ok(true));
        pending.create(&device, 2, b"new-root", 0o644).unwrap();
        assert_eq!(pending.name_is_absent(child, b"missing"), Ok(false));
        assert_eq!(pending.name_is_absent(2, b"moved"), Ok(false));
        assert_eq!(pending.name_is_absent(2, b"first"), Ok(true));
        device.fail_write.set(true);
        assert_eq!(pending.publish(&device), Err(Error::Publication));
        assert_eq!(pending.name_is_absent(2, b"first"), Err(Error::Publication));
    }

    #[test]
    fn staged_reads_use_only_fully_covered_blocks_and_publish_still_checks_device() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/ext4/basic.ext4");
        let image = std::fs::read(path).unwrap();
        let device = TestDevice { bytes: RefCell::new(image), reads: Cell::new(0), fail_write: Cell::new(false), fail_read: Cell::new(false), short_read: Cell::new(false) };
        let mut pending = PendingCreates::new(&device).unwrap();
        pending.create(&device, 2, b"staged", 0o644).unwrap();
        let size = pending.block_size;
        let number = *pending.blocks.keys().find(|&&number| !pending.blocks.contains_key(&(number + 1))).unwrap();
        let offset = number * size as u64;
        let expected = pending.blocks[&number][size - 8..].to_vec();
        device.reads.set(0);
        device.fail_read.set(true);
        let view = PendingView { device: &device, pending: &pending };
        assert_eq!(view.read_at(offset + size as u64 - 8, 8), Some(expected.clone()));
        assert_eq!(device.reads.get(), 0);
        assert_eq!(view.read_at(offset + size as u64 - 8, 16), None);
        assert_eq!(device.reads.get(), 1);
        device.fail_read.set(false);
        device.short_read.set(true);
        assert_eq!(view.read_at(offset + size as u64 - 8, 16), None);
        device.short_read.set(false);
        let next_offset = offset + size as u64;
        let next = device.read_at(next_offset, size).unwrap();
        pending.blocks.insert(number + 1, next.clone());
        device.reads.set(0);
        let view = PendingView { device: &device, pending: &pending };
        let mut joined = expected;
        joined.extend_from_slice(&next[..8]);
        assert_eq!(view.read_at(offset + size as u64 - 8, 16), Some(joined));
        assert_eq!(device.reads.get(), 0);
        device.fail_read.set(true);
        assert_eq!(pending.publish(&device), Err(Error::Publication));
        device.fail_read.set(false);
        let reads = device.reads.get();
        let view = PendingView { device: &device, pending: &pending };
        assert_eq!(view.read_at(offset, 8), None);
        assert_eq!(device.reads.get(), reads);
        assert_eq!(pending.publish(&device), Err(Error::Publication));
    }

    #[test]
    fn directory_snapshot_matches_builder_across_boundaries_and_duplicates() {
        let block = 1024;
        let mut data = vec![0; block];
        let mut fast_count = 0;
        for i in 0..350 {
            let name = alloc::format!("entry-{i:04}-{}", "x".repeat(i % 13));
            let expected = dir_edit::add(&data, i as u32 + 10, name.as_bytes(), 1, block).unwrap();
            if let Some(snapshot) = DirectorySnapshot::new(2, data.clone(), block) {
                if let Some(result) = snapshot.append(i as u32 + 10, name.as_bytes(), 1, block) {
                    let (actual, _) = result.unwrap();
                    assert_eq!(actual, expected);
                    fast_count += 1;
                }
                if i > 0 {
                    assert_eq!(snapshot.append(i as u32 + 10, b"entry-0000-", 1, block), Some(Err(Error::NameExists)));
                }
            }
            data = expected;
        }
        assert!(fast_count > 300);
        assert!(DirectorySnapshot::new(2, vec![0; 128 * 1024 + 1024], block).is_none());
    }

    #[test]
    fn directory_snapshot_rejects_corruption_and_does_not_hide_late_errors() {
        let block = 1024;
        let mut data = dir_edit::add(&vec![0; block], 2, b"duplicate", 1, block).unwrap();
        data[4..6].copy_from_slice(&20u16.to_le_bytes());
        data[20..24].copy_from_slice(&3u32.to_le_bytes());
        data[24..26].copy_from_slice(&0u16.to_le_bytes());
        assert!(DirectorySnapshot::new(2, data.clone(), block).is_none());
        assert_eq!(dir_edit::add(&data, 4, b"duplicate", 1, block), Err(dir_edit::DirError::Truncated));
    }

    #[test]
    fn allocation_does_not_use_bitmap_padding() {
        assert_eq!(first_free_bit(&[0xff, 0xfe], 9), Some(8));
        assert_eq!(first_free_bit(&[0xff, 0xfd], 9), None);
        assert_eq!(first_free_bit(&[0xff, 0xfe], 8), None);
    }

    #[test]
    fn create_device_invalidates_reads_even_when_a_write_fails() {
        let device = TestDevice { bytes: RefCell::new(vec![0; 4096]), reads: Cell::new(0), fail_write: Cell::new(false), fail_read: Cell::new(false), short_read: Cell::new(false) };
        let cache = CreateDevice { device: &device, reads: RefCell::new(BTreeMap::new()) };
        assert_eq!(cache.read_at(0, 4), Some(vec![0; 4]));
        assert_eq!(cache.read_at(0, 4), Some(vec![0; 4]));
        assert_eq!(cache.read_at(1, 2), Some(vec![0; 2]));
        assert_eq!(cache.read_at(2048, 4), Some(vec![0; 4]));
        assert_eq!(device.reads.get(), 2);
        cache.write_at(2, &[1, 2]).unwrap();
        assert_eq!(cache.read_at(0, 4), Some(vec![0, 0, 1, 2]));
        assert_eq!(cache.read_at(2048, 4), Some(vec![0; 4]));
        device.fail_write.set(true);
        assert_eq!(cache.write_checkpoint_sector(0, &[3; 512]), None);
        assert_eq!(cache.read_at(0, 4), Some(vec![3; 4]));
        assert_eq!(cache.read_at(2048, 4), Some(vec![0; 4]));
        assert_eq!(device.reads.get(), 4);
    }
}
