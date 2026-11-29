// SPDX-License-Identifier: MPL-2.0

//! Bounded whole-file write engine for the experimental writable path.
//!
//! The engine reads the existing file, applies the byte range, allocates
//! blocks from the group bitmap, rewrites the inline extent tree and writes
//! the data, inode and bitmap back. Every size and offset is checked before
//! any write is issued, so a failing write never leaves a partial extent tree.

extern crate alloc;

use alloc::{vec, vec::Vec};

use crate::{
    extent_edit::BlockAllocator,
    reader::{
        BlockReader, BlockWriter, EXTENT_MAGIC, Geometry, Inode, Extent, block_bitmap_offset_from,
        inode_offset_from, read_block_bitmap_from, read_file_from, extent_tree_from,
    },
};

const MAX_FILE_SIZE: usize = 128 * 1024 * 1024;
const EXTENT_HEADER_LEN: usize = 12;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WriteError {
    TooLarge,
    NoSpace,
    Io,
    BadGeometry,
    PublicationFailed,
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

    pub fn write_at_published(
        &self, offset: usize, data: &[u8], device: &dyn crate::recovery::RecoveryDevice,
    ) -> Result<(), WriteError> {
        if data.is_empty() { return Ok(()); }
        let end = offset.checked_add(data.len()).ok_or(WriteError::TooLarge)?;
        let size = self.geom.block_size;
        if !matches!(size, 1024 | 2048 | 4096) { return Err(WriteError::BadGeometry); }
        let first = offset / size;
        let last = (end - 1) / size;
        if last > u32::MAX as usize || last - first >= 1024 { return Err(WriteError::TooLarge); }
        if self.inode.block_ptrs[6..8] != [0, 0] { return Err(WriteError::NoSpace); }
        let mut extents = extent_tree_from(self.reader, self.geom, self.inode).map_err(|_| WriteError::Io)?;
        if extents.iter().any(|extent| extent.unwritten) { return Err(WriteError::BadGeometry); }
        let mut bitmap = read_block_bitmap_from(self.reader, self.geom, self.group).map_err(|_| WriteError::Io)?;
        let mut allocator = BlockAllocator::from_bitmap(&bitmap, self.geom.usable_blocks(self.group));
        let group_start = self.geom.first_data_block + self.group as u64 * self.geom.blocks_per_group as u64;
        let mut allocated = 0u32;
        let mut blocks = Vec::new();
        for logical in first..=last {
            let existing = extents.iter().find(|extent| {
                logical as u64 >= extent.logical_block && (logical as u64) < extent.logical_block + u64::from(extent.len)
            });
            let (physical, mut block) = if let Some(extent) = existing {
                let physical = extent.physical_block + logical as u64 - extent.logical_block;
                let block = self.reader.read_at(physical * size as u64, size).ok_or(WriteError::Io)?;
                (physical, block)
            } else {
                let bit = allocator.allocate().ok_or(WriteError::NoSpace)?;
                bitmap[bit as usize / 8] |= 1 << (bit % 8);
                let physical = group_start + bit;
                allocated += 1;
                extents.push(Extent { logical_block: logical as u64, physical_block: physical, len: 1, unwritten: false });
                (physical, vec![0; size])
            };
            let block_start = logical * size;
            let start = offset.max(block_start);
            let stop = end.min(block_start + size);
            if self.inode.size < start as u64 {
                let zero_start = self.inode.size.saturating_sub(block_start as u64) as usize;
                block[zero_start..start - block_start].fill(0);
            }
            block[start - block_start..stop - block_start].copy_from_slice(&data[start - offset..stop - offset]);
            blocks.push((physical, block));
        }
        extents.sort_by_key(|extent| extent.logical_block);
        let mut merged: Vec<Extent> = Vec::new();
        for extent in extents {
            if let Some(previous) = merged.last_mut() {
                let length = u32::from(previous.len) + u32::from(extent.len);
                if previous.logical_block + u64::from(previous.len) == extent.logical_block
                    && previous.physical_block + u64::from(previous.len) == extent.physical_block
                    && length <= 32768
                {
                    previous.len = length as u16;
                    continue;
                }
            }
            merged.push(extent);
        }
        let inode_offset = inode_offset_from(self.reader, self.geom, self.inode.number).map_err(|_| WriteError::Io)?;
        let inode_block_offset = inode_offset / size as u64 * size as u64;
        let mut inode_block = self.reader.read_at(inode_block_offset, size).ok_or(WriteError::Io)?;
        let inode_start = (inode_offset - inode_block_offset) as usize;
        let raw = inode_block.get_mut(inode_start..inode_start + self.geom.inode_size).ok_or(WriteError::BadGeometry)?;
        let length = self.inode.size.max(end as u64);
        raw[4..8].copy_from_slice(&(length as u32).to_le_bytes());
        raw[0x6c..0x70].copy_from_slice(&((length >> 32) as u32).to_le_bytes());
        let sectors = self.inode.blocks.checked_add(allocated.checked_mul((size / 512) as u32).ok_or(WriteError::TooLarge)?)
            .ok_or(WriteError::TooLarge)?;
        raw[0x1c..0x20].copy_from_slice(&sectors.to_le_bytes());
        encode_inline_extents(&mut raw[0x28..0x64], self.inode.generation, &merged)?;
        let mut descriptor = Vec::new();
        let mut descriptor_offset = 0u64;
        let bitmap_offset = block_bitmap_offset_from(self.reader, self.geom, self.group).map_err(|_| WriteError::Io)?;
        if allocated != 0 {
            let desc_offset = self.geom.group_desc_table + self.group * self.geom.group_desc_size;
            descriptor_offset = (desc_offset / size * size) as u64;
            descriptor = self.reader.read_at(descriptor_offset, size).ok_or(WriteError::Io)?;
            let index = desc_offset % size;
            let desc = descriptor.get_mut(index..index + self.geom.group_desc_size).ok_or(WriteError::BadGeometry)?;
            let free = u16::from_le_bytes([desc[12], desc[13]]);
            let free = u32::from(free).checked_sub(allocated).ok_or(WriteError::BadGeometry)?;
            desc[12..14].copy_from_slice(&(free as u16).to_le_bytes());
        }
        let mut superblock = Vec::new();
        let superblock_block = crate::SUPER_BLOCK_OFFSET / size;
        if allocated != 0 {
            superblock = self.reader.read_at((superblock_block * size) as u64, size).ok_or(WriteError::Io)?;
            let start = crate::SUPER_BLOCK_OFFSET % size + 12;
            let free = u32::from_le_bytes(superblock[start..start + 4].try_into().map_err(|_| WriteError::BadGeometry)?);
            let free = free.checked_sub(allocated).ok_or(WriteError::BadGeometry)?;
            superblock[start..start + 4].copy_from_slice(&free.to_le_bytes());
        }
        let ordered: Vec<_> = blocks.iter().map(|(fs_block, data)|
            crate::recovery::OrderedBlock { fs_block: *fs_block, data }).collect();
        let mut metadata = vec![crate::jbd2::internal::MetadataBlock { fs_block: inode_block_offset / size as u64, data: &inode_block }];
        if allocated != 0 {
            metadata.push(crate::jbd2::internal::MetadataBlock { fs_block: superblock_block as u64, data: &superblock });
            metadata.push(crate::jbd2::internal::MetadataBlock { fs_block: bitmap_offset / size as u64, data: &bitmap });
            metadata.push(crate::jbd2::internal::MetadataBlock { fs_block: descriptor_offset / size as u64, data: &descriptor });
        }
        crate::recovery::publish_internal_transaction(device, &ordered, &metadata).map_err(|_| WriteError::PublicationFailed)?;
        Ok(())
    }

}

fn encode_inline_extents(tree: &mut [u8], generation: u32, extents: &[Extent]) -> Result<(), WriteError> {
    if extents.len() > 4 { return Err(WriteError::NoSpace); }
    tree.fill(0);
    tree[0..2].copy_from_slice(&EXTENT_MAGIC.to_le_bytes());
    tree[2..4].copy_from_slice(&(extents.len() as u16).to_le_bytes());
    tree[4..6].copy_from_slice(&4u16.to_le_bytes());
    tree[8..12].copy_from_slice(&generation.to_le_bytes());
    for (index, extent) in extents.iter().enumerate() {
        if extent.physical_block >= 1u64 << 48 || extent.logical_block > u32::MAX as u64
            || extent.len == 0 || extent.len > 32768 || extent.unwritten
        { return Err(WriteError::NoSpace); }
        let entry = EXTENT_HEADER_LEN + index * 12;
        tree[entry..entry + 4].copy_from_slice(&(extent.logical_block as u32).to_le_bytes());
        tree[entry + 4..entry + 6].copy_from_slice(&extent.len.to_le_bytes());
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
    fn published_write_rejects_a_fifth_extent_without_allocating() {
        let image = fixture("basic");
        let device = MemoryDevice { bytes: Mutex::new(image.clone()) };
        let geom = crate::reader::geometry(&image).unwrap();
        let root = crate::reader::read_inode(&image, &geom, crate::reader::ROOT_INO).unwrap();
        let ino = crate::reader::lookup(&image, &geom, &root, b"marker.txt").unwrap();
        for logical in [10, 20, 30] {
            let inode = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
            WriteEngine::new(&device, &device, &geom, &inode, 0)
                .write_at_published(logical * geom.block_size, b"x", &device).unwrap();
        }
        let before = device.bytes.lock().unwrap().clone();
        let inode = crate::reader::read_inode_from(&device, &geom, ino).unwrap();
        assert_eq!(WriteEngine::new(&device, &device, &geom, &inode, 0)
            .write_at_published(40 * geom.block_size, b"x", &device), Err(WriteError::NoSpace));
        assert_eq!(*device.bytes.lock().unwrap(), before);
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
