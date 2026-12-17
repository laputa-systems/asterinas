// SPDX-License-Identifier: MPL-2.0

//! Ext4 file writes, allocation, and size changes.

extern crate alloc;

use alloc::{collections::BTreeMap, vec, vec::Vec};

use crate::{
    extent_edit::BlockAllocator,
    reader::{
        BlockReader, BlockWriter, EXTENT_MAGIC, Geometry, Inode, Extent, block_bitmap_offset_from,
        inode_offset_from, read_block_bitmap_from, read_file_from, extent_tree_with_nodes_from,
    },
};

const MAX_FILE_SIZE: usize = 128 * 1024 * 1024;
const EXTENT_HEADER_LEN: usize = 12;
const EXTENT_METADATA_RESERVE_DIVISOR: u64 = 50;
const EXTENT_METADATA_RESERVE_MAX_BLOCKS: u64 = 4096;

/// Returns whether a data block may be allocated without consuming the extent metadata reserve.
pub fn data_block_available(geometry: &Geometry, free_blocks: u32) -> bool {
    let reserve = (geometry.blocks_count / EXTENT_METADATA_RESERVE_DIVISOR)
        .min(EXTENT_METADATA_RESERVE_MAX_BLOCKS);
    u64::from(free_blocks) > reserve
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WriteError {
    TooLarge,
    NoSpace,
    Io,
    BadGeometry,
    PublicationFailed,
}

/// Determines whether preallocation extends the file's visible size.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AllocationSize {
    Extend,
    Keep,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum WriteCompletion {
    Partial,
    All,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum BlockPurpose {
    Data,
    ExtentTree,
}

pub struct WriteEngine<'a, R: BlockReader, W: BlockWriter> {
    reader: &'a R,
    writer: &'a W,
    geom: &'a Geometry,
    inode: &'a Inode,
    group: usize,
}

impl<'a, R: BlockReader, W: BlockWriter> WriteEngine<'a, R, W> {
    pub fn new(reader: &'a R, writer: &'a W, geom: &'a Geometry, inode: &'a Inode, group: usize) -> Self {
        Self {
            reader,
            writer,
            geom,
            inode,
            group,
        }
    }

    fn prepare(&self, offset: usize, data: &[u8]) -> Result<Prepared, WriteError> {
        if data.len() > MAX_FILE_SIZE {
            return Err(WriteError::TooLarge);
        }
        let end = offset.checked_add(data.len()).ok_or(WriteError::TooLarge)?;
        if end > MAX_FILE_SIZE {
            return Err(WriteError::TooLarge);
        }

        let mut content = read_file_from(self.reader, self.geom, self.inode)
            .map_err(|_| WriteError::Io)?;
        if content.len() < end {
            content.resize(end, 0);
        }
        content[offset..end].copy_from_slice(data);

        let block_size = self.geom.block_size;
        if !matches!(block_size, 1024 | 2048 | 4096) {
            return Err(WriteError::BadGeometry);
        }
        let nr_blocks = content.len().div_ceil(block_size);
        if nr_blocks > u16::MAX as usize {
            return Err(WriteError::TooLarge);
        }

        let bitmap = read_block_bitmap_from(self.reader, self.geom, self.group)
            .map_err(|_| WriteError::Io)?;
        let mut allocator = BlockAllocator::from_bitmap(&bitmap, self.geom.usable_blocks(self.group));
        let mut physical = Vec::with_capacity(nr_blocks);
        for _ in 0..nr_blocks {
            physical.push(allocator.allocate().ok_or(WriteError::NoSpace)?);
        }

        let inode_offset = inode_offset_from(self.reader, self.geom, self.inode.number)
            .map_err(|_| WriteError::Io)?;
        let mut raw = self
            .reader
            .read_at(inode_offset, self.geom.inode_size)
            .ok_or(WriteError::Io)?;
        let size = content.len() as u64;
        raw[0x04..0x08].copy_from_slice(&(size as u32).to_le_bytes());
        raw[0x6C..0x70].copy_from_slice(&((size >> 32) as u32).to_le_bytes());
        let sectors = (nr_blocks * (block_size / 512)) as u32;
        raw[0x1C..0x20].copy_from_slice(&sectors.to_le_bytes());

        let tree = &mut raw[0x28..0x28 + 60];
        tree[0..2].copy_from_slice(&EXTENT_MAGIC.to_le_bytes());
        tree[2..4].copy_from_slice(&1u16.to_le_bytes());
        tree[4..6].copy_from_slice(&4u16.to_le_bytes());
        tree[6..8].copy_from_slice(&0u16.to_le_bytes());
        tree[8..12].copy_from_slice(&self.inode.generation.to_le_bytes());
        tree[EXTENT_HEADER_LEN..EXTENT_HEADER_LEN + 4].copy_from_slice(&0u32.to_le_bytes());
        tree[EXTENT_HEADER_LEN + 4..EXTENT_HEADER_LEN + 6]
            .copy_from_slice(&(nr_blocks as u16).to_le_bytes());
        tree[EXTENT_HEADER_LEN + 6..EXTENT_HEADER_LEN + 8].copy_from_slice(&0u16.to_le_bytes());
        tree[EXTENT_HEADER_LEN + 8..EXTENT_HEADER_LEN + 12]
            .copy_from_slice(&(physical[0] as u32).to_le_bytes());

        let bitmap_offset = block_bitmap_offset_from(self.reader, self.geom, self.group)
            .map_err(|_| WriteError::Io)?;
        let mut updated_bitmap = bitmap;
        for block in &physical {
            let index = *block as usize;
            if let Some(byte) = updated_bitmap.get_mut(index / 8) {
                *byte |= 1 << (index % 8);
            }
        }

        Ok(Prepared {
            content,
            physical,
            inode_offset,
            raw,
            bitmap_offset,
            updated_bitmap,
        })
    }

    fn apply(&self, prepared: &Prepared) -> Result<(), WriteError> {
        let block_size = self.geom.block_size;
        for (index, block) in prepared.physical.iter().enumerate() {
            let mut buffer = vec![0u8; block_size];
            let start = index * block_size;
            let stop = (start + block_size).min(prepared.content.len());
            buffer[..stop - start].copy_from_slice(&prepared.content[start..stop]);
            let offset = block
                .checked_mul(block_size as u64)
                .ok_or(WriteError::TooLarge)?;
            self.writer.write_at(offset, &buffer).ok_or(WriteError::Io)?;
        }
        self.writer
            .write_at(prepared.bitmap_offset, &prepared.updated_bitmap)
            .ok_or(WriteError::Io)?;
        self.writer
            .write_at(prepared.inode_offset, &prepared.raw)
            .ok_or(WriteError::Io)?;
        Ok(())
    }

    pub fn write_at(&self, offset: usize, data: &[u8]) -> Result<(), WriteError> {
        let prepared = self.prepare(offset, data)?;
        self.apply(&prepared)
    }

    /// Publishes a write and returns the number of bytes committed.
    ///
    /// The caller must serialize filesystem mutations on the device.
    ///
    /// # Errors
    /// Returns an error if no byte can be written or publication fails.
    pub fn write_at_published(
        &self, offset: usize, data: &[u8], device: &dyn crate::recovery::RecoveryDevice,
    ) -> Result<usize, WriteError> {
        self.write_published(offset, data, device, WriteCompletion::Partial)
    }

    /// Publishes the entire write or leaves it unpublished if space is insufficient.
    ///
    /// The caller must serialize filesystem mutations on the device.
    ///
    /// # Errors
    /// Returns an error if the whole write cannot be prepared or publication fails.
    pub fn write_all_published(
        &self, offset: usize, data: &[u8], device: &dyn crate::recovery::RecoveryDevice,
    ) -> Result<(), WriteError> {
        self.write_published(offset, data, device, WriteCompletion::All).map(|_| ())
    }

    fn write_published(
        &self, offset: usize, data: &[u8], device: &dyn crate::recovery::RecoveryDevice, completion: WriteCompletion,
    ) -> Result<usize, WriteError> {
        if data.is_empty() { return Ok(0); }
        let end = offset.checked_add(data.len()).ok_or(WriteError::TooLarge)?;
        let size = self.geom.block_size;
        let first = offset / size;
        let requested_last = (end - 1) / size;
        if first > u32::MAX as usize { return Err(WriteError::TooLarge); }
        let last = requested_last.min(first.saturating_add(1023)).min(u32::MAX as usize);
        if completion == WriteCompletion::All && last != requested_last { return Err(WriteError::TooLarge); }
        let mut transferred = 0;
        let mut tx = FileTransaction::new(device, self.geom, self.inode, self.group)?;
        for logical in first..=last {
            let existing = tx.extents.iter().find(|extent| {
                logical as u64 >= extent.logical_block && (logical as u64) < extent.logical_block + u64::from(extent.len)
            }).copied();
            let physical = match existing {
                Some(extent) => extent.physical_block + logical as u64 - extent.logical_block,
                None => match tx.allocate(BlockPurpose::Data) {
                    Ok(block) => block,
                    Err(WriteError::NoSpace) if completion == WriteCompletion::Partial && transferred != 0 => break,
                    Err(error) => return Err(error),
                },
            };
            let mut block = if existing.is_some_and(|extent| !extent.unwritten) {
                device.read_at(physical * size as u64, size).filter(|b| b.len() == size).ok_or(WriteError::Io)?
            } else { vec![0; size] };
            let block_start = logical * size;
            let start = offset.max(block_start);
            let stop = end.min(block_start + size);
            if self.inode.size < start as u64 {
                let zero_start = self.inode.size.saturating_sub(block_start as u64) as usize;
                block[zero_start..start - block_start].fill(0);
            }
            block[start - block_start..stop - block_start].copy_from_slice(&data[start - offset..stop - offset]);
            let previous_extents = tx.extents.clone();
            let previous_nodes = tx.nodes.len();
            tx.set_extent(logical as u64, physical, false)?;
            if let Err(error) = tx.reserve_nodes() {
                tx.extents = previous_extents;
                while tx.nodes.len() > previous_nodes {
                    let node = tx.nodes.pop().ok_or(WriteError::BadGeometry)?;
                    tx.free(node)?;
                }
                if existing.is_none() { tx.free(physical)?; }
                if error == WriteError::NoSpace && completion == WriteCompletion::Partial && transferred != 0 { break; }
                return Err(error);
            }
            tx.ordered.insert(physical, block);
            transferred += stop - start;
        }
        tx.finish(self.inode.size.max((offset + transferred) as u64))?;
        Ok(transferred)
    }
    /// Publishes a size change and releases blocks beyond a shortened file.
    ///
    /// The caller must serialize filesystem mutations on the device.
    ///
    /// # Errors
    /// Returns an error if preparation or publication fails.
    pub fn resize_published(&self, size: usize, device: &dyn crate::recovery::RecoveryDevice) -> Result<(), WriteError> {
        let mut tx = FileTransaction::new(device, self.geom, self.inode, self.group)?;
        if (size as u64) < self.inode.size {
            let block_size = self.geom.block_size;
            let keep_blocks = size.div_ceil(block_size) as u64;
            let extents = core::mem::take(&mut tx.extents);
            for mut extent in extents {
                let end = extent.logical_block + u64::from(extent.len);
                let retained = keep_blocks.saturating_sub(extent.logical_block).min(u64::from(extent.len));
                for block in extent.physical_block + retained..extent.physical_block + u64::from(extent.len) {
                    tx.free(block)?;
                }
                if retained != 0 {
                    extent.len = retained as u16;
                    if !size.is_multiple_of(block_size) && !extent.unwritten && end >= keep_blocks && extent.logical_block < keep_blocks {
                        let block = extent.physical_block + keep_blocks - 1 - extent.logical_block;
                        tx.block(block)?[size % block_size..].fill(0);
                    }
                    tx.extents.push(extent);
                }
            }
        }
        tx.finish(size as u64)
    }

    /// Publishes unwritten allocations in the requested byte range.
    ///
    /// The caller must serialize filesystem mutations on the device.
    ///
    /// # Errors
    /// Returns an error if the range cannot be allocated or publication fails.
    pub fn allocate_published(&self, offset: usize, len: usize, size_policy: AllocationSize, device: &dyn crate::recovery::RecoveryDevice) -> Result<(), WriteError> {
        if len == 0 { return Ok(()); }
        let end = offset.checked_add(len).ok_or(WriteError::TooLarge)?;
        let block_size = self.geom.block_size;
        let last = (end - 1) / block_size;
        if last > u32::MAX as usize { return Err(WriteError::TooLarge); }
        let mut tx = FileTransaction::new(device, self.geom, self.inode, self.group)?;
        for logical in offset / block_size..=last {
            if tx.extents.iter().any(|e| e.logical_block <= logical as u64 && logical as u64 - e.logical_block < u64::from(e.len)) { continue; }
            let physical = tx.allocate(BlockPurpose::Data)?;
            tx.set_extent(logical as u64, physical, true)?;
        }
        let size = match size_policy {
            AllocationSize::Keep => self.inode.size,
            AllocationSize::Extend => self.inode.size.max(end as u64),
        };
        tx.finish(size)
    }

}

struct FileTransaction<'a> {
    device: &'a dyn crate::recovery::RecoveryDevice,
    geom: &'a Geometry,
    inode: &'a Inode,
    preferred_group: usize,
    metadata: BTreeMap<u64, Vec<u8>>,
    ordered: BTreeMap<u64, Vec<u8>>,
    extents: Vec<Extent>,
    nodes: Vec<u64>,
    allocated: i64,
}

impl<'a> FileTransaction<'a> {
    fn new(device: &'a dyn crate::recovery::RecoveryDevice, geom: &'a Geometry, inode: &'a Inode, preferred_group: usize) -> Result<Self, WriteError> {
        if !matches!(geom.block_size, 1024 | 2048 | 4096)
            || geom.blocks_per_group == 0 || geom.blocks_per_group > geom.block_size * 8
            || geom.first_data_block >= geom.blocks_count
        { return Err(WriteError::BadGeometry); }
        let groups = (geom.blocks_count - geom.first_data_block).div_ceil(geom.blocks_per_group as u64);
        if preferred_group as u64 >= groups { return Err(WriteError::BadGeometry); }
        let (extents, nodes) = extent_tree_with_nodes_from(device, geom, inode).map_err(|_| WriteError::Io)?;
        Ok(Self { device, geom, inode, preferred_group, metadata: BTreeMap::new(), ordered: BTreeMap::new(), extents, nodes, allocated: 0 })
    }

    fn block(&mut self, number: u64) -> Result<&mut Vec<u8>, WriteError> {
        if !self.metadata.contains_key(&number) {
            let size = self.geom.block_size;
            let data = self.device.read_at(number * size as u64, size).filter(|b| b.len() == size).ok_or(WriteError::Io)?;
            self.metadata.insert(number, data);
        }
        self.metadata.get_mut(&number).ok_or(WriteError::Io)
    }

    fn edit(&mut self, offset: u64, len: usize) -> Result<&mut [u8], WriteError> {
        let size = self.geom.block_size as u64;
        let start = (offset % size) as usize;
        self.block(offset / size)?.get_mut(start..start.checked_add(len).ok_or(WriteError::BadGeometry)?).ok_or(WriteError::BadGeometry)
    }

    fn change_free(&mut self, group: usize, delta: i32) -> Result<(), WriteError> {
        let field = self.edit((self.geom.group_desc_table + group * self.geom.group_desc_size + 12) as u64, 2)?;
        let old = u16::from_le_bytes(field.try_into().map_err(|_| WriteError::BadGeometry)?);
        let new = u16::try_from(i32::from(old) + delta).map_err(|_| WriteError::BadGeometry)?;
        field.copy_from_slice(&new.to_le_bytes());
        let field = self.edit(crate::SUPER_BLOCK_OFFSET as u64 + 12, 4)?;
        let old = u32::from_le_bytes(field.try_into().map_err(|_| WriteError::BadGeometry)?);
        let new = u32::try_from(i64::from(old) + i64::from(delta)).map_err(|_| WriteError::BadGeometry)?;
        field.copy_from_slice(&new.to_le_bytes());
        Ok(())
    }

    fn allocate(&mut self, purpose: BlockPurpose) -> Result<u64, WriteError> {
        if purpose == BlockPurpose::Data {
            let field = self.edit(crate::SUPER_BLOCK_OFFSET as u64 + 12, 4)?;
            let free = u32::from_le_bytes(field.try_into().map_err(|_| WriteError::BadGeometry)?);
            if !data_block_available(self.geom, free) { return Err(WriteError::NoSpace); }
        }
        let groups = (self.geom.blocks_count - self.geom.first_data_block).div_ceil(self.geom.blocks_per_group as u64) as usize;
        for step in 0..groups {
            let group = (self.preferred_group + step) % groups;
            let bitmap_offset = block_bitmap_offset_from(self.device, self.geom, group).map_err(|_| WriteError::Io)?;
            let usable = self.geom.usable_blocks(group);
            let bitmap = self.block(bitmap_offset / self.geom.block_size as u64)?;
            if let Some(bit) = (0..usable).find(|bit| bitmap[bit / 8] & (1 << (bit % 8)) == 0) {
                bitmap[bit / 8] |= 1 << (bit % 8);
                self.change_free(group, -1)?;
                self.allocated += 1;
                return Ok(self.geom.first_data_block + group as u64 * self.geom.blocks_per_group as u64 + bit as u64);
            }
        }
        Err(WriteError::NoSpace)
    }

    fn free(&mut self, number: u64) -> Result<(), WriteError> {
        let index = number.checked_sub(self.geom.first_data_block).filter(|_| number < self.geom.blocks_count).ok_or(WriteError::BadGeometry)?;
        let group = (index / self.geom.blocks_per_group as u64) as usize;
        let bit = (index % self.geom.blocks_per_group as u64) as usize;
        let offset = block_bitmap_offset_from(self.device, self.geom, group).map_err(|_| WriteError::Io)?;
        let field = self.edit(offset + (bit / 8) as u64, 1)?;
        let mask = 1 << (bit % 8);
        if field[0] & mask == 0 { return Err(WriteError::BadGeometry); }
        field[0] &= !mask;
        self.change_free(group, 1)?;
        self.allocated -= 1;
        Ok(())
    }

    fn set_extent(&mut self, logical: u64, physical: u64, unwritten: bool) -> Result<(), WriteError> {
        let mut editor = crate::extent_edit::ExtentEditor::from_extents(core::mem::take(&mut self.extents), u64::from(u32::MAX) + 1).map_err(|_| WriteError::BadGeometry)?;
        editor.insert(logical, physical, 1, unwritten).map_err(|_| WriteError::BadGeometry)?;
        editor.merge();
        self.extents = editor.extents().to_vec();
        Ok(())
    }

    fn needed_nodes(&self) -> Result<usize, WriteError> {
        let capacity = (self.geom.block_size - EXTENT_HEADER_LEN) / 12;
        let needed = if self.extents.is_empty() || (self.nodes.is_empty() && self.extents.len() <= 4) { 0 } else { self.extents.len().div_ceil(capacity) };
        if needed > 4 { return Err(WriteError::NoSpace); }
        Ok(needed)
    }

    fn reserve_nodes(&mut self) -> Result<(), WriteError> {
        let needed = self.needed_nodes()?;
        while self.nodes.len() < needed {
            let block = self.allocate(BlockPurpose::ExtentTree)?;
            self.nodes.push(block);
        }
        Ok(())
    }

    fn finish(mut self, length: u64) -> Result<(), WriteError> {
        let size = self.geom.block_size;
        let capacity = (size - EXTENT_HEADER_LEN) / 12;
        self.reserve_nodes()?;
        let needed = self.needed_nodes()?;
        while self.nodes.len() > needed {
            let block = self.nodes.pop().ok_or(WriteError::BadGeometry)?;
            self.free(block)?;
        }
        let mut tree = [0u8; 60];
        if needed == 0 {
            encode_inline_extents(&mut tree, self.inode.generation, &self.extents)?;
        } else {
            tree[0..2].copy_from_slice(&EXTENT_MAGIC.to_le_bytes());
            tree[2..4].copy_from_slice(&(needed as u16).to_le_bytes());
            tree[4..6].copy_from_slice(&4u16.to_le_bytes());
            tree[6..8].copy_from_slice(&1u16.to_le_bytes());
            tree[8..12].copy_from_slice(&self.inode.generation.to_le_bytes());
            for (index, chunk) in self.extents.chunks(capacity).enumerate() {
                let number = self.nodes[index];
                let mut leaf = vec![0; size];
                encode_extent_block(&mut leaf, self.inode.generation, chunk)?;
                self.metadata.insert(number, leaf);
                let entry = EXTENT_HEADER_LEN + index * 12;
                tree[entry..entry + 4].copy_from_slice(&(chunk[0].logical_block as u32).to_le_bytes());
                tree[entry + 4..entry + 8].copy_from_slice(&(number as u32).to_le_bytes());
                tree[entry + 8..entry + 10].copy_from_slice(&((number >> 32) as u16).to_le_bytes());
            }
        }
        let inode_offset = inode_offset_from(self.device, self.geom, self.inode.number).map_err(|_| WriteError::Io)?;
        let sectors = i64::from(self.inode.blocks) + self.allocated * (size / 512) as i64;
        let sectors = u32::try_from(sectors).map_err(|_| WriteError::TooLarge)?;
        let raw = self.edit(inode_offset, self.geom.inode_size)?;
        raw[4..8].copy_from_slice(&(length as u32).to_le_bytes());
        raw[0x6c..0x70].copy_from_slice(&((length >> 32) as u32).to_le_bytes());
        raw[0x1c..0x20].copy_from_slice(&sectors.to_le_bytes());
        raw[0x28..0x64].copy_from_slice(&tree);
        let ordered: Vec<_> = self.ordered.iter().map(|(fs_block, data)| crate::recovery::OrderedBlock { fs_block: *fs_block, data }).collect();
        let metadata: Vec<_> = self.metadata.iter().map(|(fs_block, data)| crate::jbd2::internal::MetadataBlock { fs_block: *fs_block, data }).collect();
        crate::recovery::publish_internal_transaction(self.device, &ordered, &metadata).map_err(|_| WriteError::PublicationFailed)?;
        Ok(())
    }
}

fn encode_inline_extents(tree: &mut [u8], generation: u32, extents: &[Extent]) -> Result<(), WriteError> {
    encode_extent_block(tree, generation, extents)
}

pub(crate) fn encode_extent_block(tree: &mut [u8], generation: u32, extents: &[Extent]) -> Result<(), WriteError> {
    let capacity = (tree.len().checked_sub(EXTENT_HEADER_LEN).ok_or(WriteError::BadGeometry)?) / 12;
    if extents.len() > capacity { return Err(WriteError::NoSpace); }
    tree.fill(0);
    tree[0..2].copy_from_slice(&EXTENT_MAGIC.to_le_bytes());
    tree[2..4].copy_from_slice(&(extents.len() as u16).to_le_bytes());
    tree[4..6].copy_from_slice(&(capacity as u16).to_le_bytes());
    tree[8..12].copy_from_slice(&generation.to_le_bytes());
    for (index, extent) in extents.iter().enumerate() {
        if extent.physical_block >= 1u64 << 48 || extent.logical_block > u32::MAX as u64
            || extent.len == 0 || extent.len > if extent.unwritten { 32767 } else { 32768 }
        { return Err(WriteError::NoSpace); }
        let entry = EXTENT_HEADER_LEN + index * 12;
        tree[entry..entry + 4].copy_from_slice(&(extent.logical_block as u32).to_le_bytes());
        let len = extent.len + if extent.unwritten { 32768 } else { 0 };
        tree[entry + 4..entry + 6].copy_from_slice(&len.to_le_bytes());
        tree[entry + 6..entry + 8].copy_from_slice(&((extent.physical_block >> 32) as u16).to_le_bytes());
        tree[entry + 8..entry + 12].copy_from_slice(&(extent.physical_block as u32).to_le_bytes());
    }
    Ok(())
}

struct Prepared {
    content: Vec<u8>,
    physical: Vec<u64>,
    inode_offset: u64,
    raw: Vec<u8>,
    bitmap_offset: u64,
    updated_bitmap: Vec<u8>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf, sync::Mutex};

    #[test]
    fn sparse_extent_encoding_keeps_holes_and_rejects_five_extents() {
        let mut tree = [0u8; 60];
        let extents = [
            Extent { logical_block: 0, physical_block: 100, len: 1, unwritten: false },
            Extent { logical_block: 32768, physical_block: 101, len: 1, unwritten: false },
        ];
        encode_inline_extents(&mut tree, 0, &extents).unwrap();
        assert_eq!(u16::from_le_bytes(tree[2..4].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(tree[24..28].try_into().unwrap()), 32768);
        let five = [extents[0]; 5];
        assert_eq!(encode_inline_extents(&mut tree, 0, &five), Err(WriteError::NoSpace));
    }

    struct MemoryDevice {
        bytes: Mutex<Vec<u8>>,
    }

    impl BlockReader for MemoryDevice {
        fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
            let start = usize::try_from(offset).ok()?;
            self.bytes.lock().unwrap().get(start..start.checked_add(len)?).map(|s| s.to_vec())
        }
    }

    impl BlockWriter for MemoryDevice {
        fn write_at(&self, offset: u64, data: &[u8]) -> Option<()> {
            let start = usize::try_from(offset).ok()?;
            let end = start.checked_add(data.len())?;
            let mut bytes = self.bytes.lock().unwrap();
            let slot = bytes.get_mut(start..end)?;
            slot.copy_from_slice(data);
            Some(())
        }
    }

    impl crate::recovery::ReplayDevice for MemoryDevice {
        fn flush(&self) -> Option<()> { Some(()) }

        fn write_checkpoint_sector(&self, offset: u64, data: &[u8; 512]) -> Option<()> {
            self.write_at(offset, data)
        }
    }

    impl crate::recovery::RecoveryDevice for MemoryDevice {
        fn write_recovered_superblock(&self, data: &[u8; 1024]) -> Option<()> {
            self.write_at(1024, data)
        }
    }

    #[test]
    fn published_sparse_write_allocates_only_the_written_block() {
        let image = fixture("basic");
        let device = MemoryDevice { bytes: Mutex::new(image.clone()) };
        let geom = crate::reader::geometry(&image).unwrap();
        let root = crate::reader::read_inode(&image, &geom, crate::reader::ROOT_INO).unwrap();
        let ino = crate::reader::lookup(&image, &geom, &root, b"marker.txt").unwrap();
        let inode = crate::reader::read_inode(&image, &geom, ino).unwrap();
        let engine = WriteEngine::new(&device, &device, &geom, &inode, 0);
        engine.write_at_published(128 * 1024 * 1024, b"x", &device).unwrap();
        let updated = device.bytes.lock().unwrap().clone();
        let new_inode = crate::reader::read_inode(&updated, &geom, ino).unwrap();
        assert_eq!(new_inode.size, 128 * 1024 * 1024 + 1);
        assert_eq!(new_inode.blocks, inode.blocks + (geom.block_size / 512) as u32);
        let original_bitmap = crate::reader::read_block_bitmap(&image, &geom, 0).unwrap();
        let new_bitmap = crate::reader::read_block_bitmap(&updated, &geom, 0).unwrap();
        let original_used: u32 = original_bitmap.iter().map(|byte| byte.count_ones()).sum();
        let new_used: u32 = new_bitmap.iter().map(|byte| byte.count_ones()).sum();
        assert_eq!(new_used, original_used + 1);
        let descriptor = geom.group_desc_table + 12;
        let original_free = u16::from_le_bytes(image[descriptor..descriptor + 2].try_into().unwrap());
        let new_free = u16::from_le_bytes(updated[descriptor..descriptor + 2].try_into().unwrap());
        assert_eq!(new_free + 1, original_free);
        let reader = crate::reader::ExtentFileReader::new(&device, &geom, &new_inode).unwrap();
        let mut data = [1; 3];
        assert_eq!(reader.read_at(128 * 1024 * 1024 - 2, &mut data), Ok(3));
        assert_eq!(&data, b"\0\0x");
    }

    #[test]
    fn published_write_grows_extent_tree_and_accounts_for_leaf() {
        let image = fixture("basic");
        let device = MemoryDevice { bytes: Mutex::new(image.clone()) };
        let geom = crate::reader::geometry(&image).unwrap();
        let root = crate::reader::read_inode(&image, &geom, crate::reader::ROOT_INO).unwrap();
        let ino = crate::reader::lookup(&image, &geom, &root, b"marker.txt").unwrap();
        let initial = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
        for logical in [10, 20, 30, 40, 50] {
            let inode = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
            WriteEngine::new(&device, &device, &geom, &inode, 0)
                .write_at_published(logical * geom.block_size, b"x", &device).unwrap();
        }
        let inode = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
        let (extents, nodes) = extent_tree_with_nodes_from(&device, &geom, &inode).unwrap();
        assert_eq!(extents.len(), 6);
        assert_eq!(nodes.len(), 1);
        assert_eq!(inode.blocks, initial.blocks + 6 * (geom.block_size / 512) as u32);
        let reader = crate::reader::ExtentFileReader::new(&device, &geom, &inode).unwrap();
        for logical in [10, 20, 30, 40, 50] {
            let mut byte = [0];
            assert_eq!(reader.read_at((logical * geom.block_size) as u64, &mut byte), Ok(1));
            assert_eq!(byte, *b"x");
        }
    }

    #[test]
    fn truncate_frees_data_and_leaf_and_zeroes_the_tail() {
        let image = fixture("basic");
        let device = MemoryDevice { bytes: Mutex::new(image.clone()) };
        let geom = crate::reader::geometry(&image).unwrap();
        let root = crate::reader::read_inode(&image, &geom, crate::reader::ROOT_INO).unwrap();
        let ino = crate::reader::lookup(&image, &geom, &root, b"marker.txt").unwrap();
        for logical in [10, 20, 30, 40] {
            let inode = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
            WriteEngine::new(&device, &device, &geom, &inode, 0)
                .write_at_published(logical * geom.block_size, b"x", &device).unwrap();
        }
        let inode = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
        WriteEngine::new(&device, &device, &geom, &inode, 0)
            .resize_published(3, &device).unwrap();
        let inode = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
        assert_eq!(inode.size, 3);
        assert_eq!(inode.blocks, 2 * (geom.block_size / 512) as u32);
        assert_eq!(extent_tree_with_nodes_from(&device, &geom, &inode).unwrap().1.len(), 1);
        WriteEngine::new(&device, &device, &geom, &inode, 0)
            .resize_published(geom.block_size, &device).unwrap();
        let inode = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
        let mut data = vec![1; geom.block_size];
        assert_eq!(crate::reader::ExtentFileReader::new(&device, &geom, &inode).unwrap().read_at(0, &mut data), Ok(geom.block_size));
        assert!(data[3..].iter().all(|byte| *byte == 0));
        WriteEngine::new(&device, &device, &geom, &inode, 0).resize_published(0, &device).unwrap();
        let inode = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
        assert_eq!(inode.blocks, 0);
        assert!(extent_tree_with_nodes_from(&device, &geom, &inode).unwrap().1.is_empty());
        WriteEngine::new(&device, &device, &geom, &inode, 0).write_at_published(0, b"abc", &device).unwrap();
        let updated = device.bytes.lock().unwrap().clone();
        let original = crate::analyze(&image).unwrap();
        let after = crate::analyze(&updated).unwrap();
        assert_eq!(after.free_blocks_count, original.free_blocks_count);
    }

    #[test]
    fn preallocation_converts_only_written_blocks() {
        let image = fixture("basic");
        let device = MemoryDevice { bytes: Mutex::new(image.clone()) };
        let geom = crate::reader::geometry(&image).unwrap();
        let root = crate::reader::read_inode(&image, &geom, crate::reader::ROOT_INO).unwrap();
        let ino = crate::reader::lookup(&image, &geom, &root, b"marker.txt").unwrap();
        let inode = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
        WriteEngine::new(&device, &device, &geom, &inode, 0)
            .allocate_published(geom.block_size, 3 * geom.block_size, AllocationSize::Keep, &device).unwrap();
        let inode = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
        assert_eq!(inode.size, 11);
        assert_eq!(inode.blocks, 4 * (geom.block_size / 512) as u32);
        assert!(extent_tree_with_nodes_from(&device, &geom, &inode).unwrap().0[1].unwritten);
        WriteEngine::new(&device, &device, &geom, &inode, 0)
            .write_at_published(2 * geom.block_size + 1, b"x", &device).unwrap();
        let inode = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
        let extents = extent_tree_with_nodes_from(&device, &geom, &inode).unwrap().0;
        assert!(extents[1].unwritten);
        assert!(!extents[2].unwritten);
        assert!(extents[3].unwritten);
        let mut data = vec![1; 2 * geom.block_size];
        assert_eq!(crate::reader::ExtentFileReader::new(&device, &geom, &inode).unwrap().read_at(geom.block_size as u64, &mut data), Ok(geom.block_size + 2));
        assert!(data[..geom.block_size + 1].iter().all(|byte| *byte == 0));
        assert_eq!(data[geom.block_size + 1], b'x');
    }

    #[test]
    fn full_volume_preserves_a_short_prefix_at_the_reserved_space_limit() {
        let image = fixture("basic");
        let device = MemoryDevice { bytes: Mutex::new(image.clone()) };
        let geom = crate::reader::geometry(&image).unwrap();
        let root = crate::reader::read_inode(&image, &geom, crate::reader::ROOT_INO).unwrap();
        let ino = crate::reader::lookup(&image, &geom, &root, b"marker.txt").unwrap();
        for logical in [2, 4, 6] {
            let inode = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
            WriteEngine::new(&device, &device, &geom, &inode, 0)
                .write_at_published(logical * geom.block_size, b"x", &device).unwrap();
        }
        let bitmap_offset = block_bitmap_offset_from(&device, &geom, 0).unwrap() as usize;
        {
            let mut bytes = device.bytes.lock().unwrap();
            let free = (0..geom.usable_blocks(0)).rfind(|bit| bytes[bitmap_offset + bit / 8] & (1 << (bit % 8)) == 0).unwrap();
            for bit in 0..geom.usable_blocks(0) {
                if bit != free { bytes[bitmap_offset + bit / 8] |= 1 << (bit % 8); }
            }
            let descriptor = geom.group_desc_table + 12;
            bytes[descriptor..descriptor + 2].copy_from_slice(&1u16.to_le_bytes());
            bytes[crate::SUPER_BLOCK_OFFSET + 12..crate::SUPER_BLOCK_OFFSET + 16].copy_from_slice(&1u32.to_le_bytes());
        }
        let inode = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
        let data = vec![b'b'; 2 * geom.block_size];
        let before = device.bytes.lock().unwrap().clone();
        let engine = WriteEngine::new(&device, &device, &geom, &inode, 0);
        assert_eq!(engine.write_all_published(6 * geom.block_size, &data, &device), Err(WriteError::NoSpace));
        assert_eq!(*device.bytes.lock().unwrap(), before);
        assert_eq!(engine.write_at_published(6 * geom.block_size, &data, &device), Ok(geom.block_size));
        let updated = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
        assert_eq!(updated.blocks, inode.blocks);
        let (extents, nodes) = extent_tree_with_nodes_from(&device, &geom, &updated).unwrap();
        assert_eq!(extents.len(), 4);
        assert!(nodes.is_empty());
        let mut bytes = vec![0; geom.block_size];
        assert_eq!(crate::reader::ExtentFileReader::new(&device, &geom, &updated).unwrap()
            .read_at((6 * geom.block_size) as u64, &mut bytes), Ok(geom.block_size));
        assert!(bytes.iter().all(|byte| *byte == b'b'));
    }

    #[test]
    fn published_write_rejects_a_group_larger_than_its_bitmap() {
        let image = fixture("basic");
        let device = MemoryDevice { bytes: Mutex::new(image.clone()) };
        let mut geom = crate::reader::geometry(&image).unwrap();
        let root = crate::reader::read_inode(&image, &geom, crate::reader::ROOT_INO).unwrap();
        let ino = crate::reader::lookup(&image, &geom, &root, b"marker.txt").unwrap();
        let inode = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
        geom.blocks_per_group = geom.block_size * 8 + 1;
        assert_eq!(WriteEngine::new(&device, &device, &geom, &inode, 0)
            .write_at_published(geom.block_size, b"x", &device), Err(WriteError::BadGeometry));
        assert_eq!(*device.bytes.lock().unwrap(), image);
    }

    #[test]
    fn allocation_reserves_space_for_extent_metadata() {
        let image = fixture("basic");
        let device = MemoryDevice { bytes: Mutex::new(image.clone()) };
        let geom = crate::reader::geometry(&image).unwrap();
        let root = crate::reader::read_inode(&image, &geom, crate::reader::ROOT_INO).unwrap();
        let ino = crate::reader::lookup(&image, &geom, &root, b"marker.txt").unwrap();
        let reserve = (geom.blocks_count / 50).min(4096) as usize;
        let bitmap_offset = block_bitmap_offset_from(&device, &geom, 0).unwrap() as usize;
        {
            let mut bytes = device.bytes.lock().unwrap();
            let free: Vec<_> = (0..geom.usable_blocks(0))
                .filter(|bit| bytes[bitmap_offset + bit / 8] & (1 << (bit % 8)) == 0)
                .take(reserve + 1).collect();
            assert_eq!(free.len(), reserve + 1);
            for bit in 0..geom.usable_blocks(0) {
                if !free.contains(&bit) { bytes[bitmap_offset + bit / 8] |= 1 << (bit % 8); }
            }
            let descriptor = geom.group_desc_table + 12;
            bytes[descriptor..descriptor + 2].copy_from_slice(&((reserve + 1) as u16).to_le_bytes());
            bytes[crate::SUPER_BLOCK_OFFSET + 12..crate::SUPER_BLOCK_OFFSET + 16]
                .copy_from_slice(&((reserve + 1) as u32).to_le_bytes());
        }
        let inode = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
        let data = vec![b'x'; 2 * geom.block_size];
        let engine = WriteEngine::new(&device, &device, &geom, &inode, 0);
        assert_eq!(engine.write_at_published(geom.block_size, &data, &device), Ok(geom.block_size));
        let bytes = device.bytes.lock().unwrap();
        let free = u32::from_le_bytes(bytes[crate::SUPER_BLOCK_OFFSET + 12..crate::SUPER_BLOCK_OFFSET + 16].try_into().unwrap());
        assert_eq!(free, reserve as u32);
    }

    fn fixture(name: &str) -> Vec<u8> {
        let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.pop();
        path.pop();
        path.pop();
        path.push("target/qualification/inputs/ext4");
        path.push(format!("{name}.ext4"));
        fs::read(path).unwrap()
    }

    #[test]
    fn rewrites_file_and_readback_matches() {
        let image = fixture("basic");
        let device = MemoryDevice { bytes: Mutex::new(image.clone()) };
        let geom = crate::reader::geometry(&image).unwrap();
        let inode = crate::reader::read_inode(&image, &geom, crate::reader::ROOT_INO).unwrap();

        let engine = WriteEngine::new(&device, &device, &geom, &inode, 0);
        engine.write_at(0, b"written-by-lc20\n").unwrap();

        let updated = device.bytes.lock().unwrap().clone();
        let new_inode = crate::reader::read_inode(&updated, &geom, inode.number).unwrap();
        assert_eq!(new_inode.size, inode.size);
        let data = crate::reader::read_file(&updated, &geom, &new_inode).unwrap();
        assert_eq!(&data[..16], b"written-by-lc20\n");
    }

    #[test]
    fn rejects_oversize_write() {
        let image = fixture("basic");
        let device = MemoryDevice { bytes: Mutex::new(image.clone()) };
        let geom = crate::reader::geometry(&image).unwrap();
        let inode = crate::reader::read_inode(&image, &geom, crate::reader::ROOT_INO).unwrap();
        let engine = WriteEngine::new(&device, &device, &geom, &inode, 0);
        assert_eq!(engine.write_at(MAX_FILE_SIZE, b"x"), Err(WriteError::TooLarge));
    }
}
