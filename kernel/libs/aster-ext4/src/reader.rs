// SPDX-License-Identifier: MPL-2.0

//! Bounded read-only inode and extent-tree access for clean ext4 images.
//!
//! All reads go through the [`BlockReader`] trait so the same logic serves a
//! whole-image byte slice in host tests and an on-demand block device in the
//! kernel. The reader walks the extent tree, materializes holes as zeros and
//! treats unwritten extents as zeros, then truncates to the inode's size.

extern crate alloc;

use alloc::{vec, vec::Vec};

use crate::SUPER_BLOCK_OFFSET;

pub const EXTENT_MAGIC: u16 = 0xF30A;
pub const EXTENT_HEADER_LEN: usize = 12;
pub const EXTENT_ENTRY_LEN: usize = 12;
pub const INODE_BLOCK_PTRS_OFFSET: usize = 0x28;
pub const INODE_BLOCK_PTRS_LEN: usize = 60;
pub const UNWRITTEN_EXTENT: u16 = 0x8000;
pub const INODE_EXTENTS_FLAG: u32 = 0x0008_0000;
pub const ROOT_INO: u32 = 2;
const MAX_EXTENT_DEPTH: u16 = 5;
const MAX_EXTENT_NODES: usize = 256;

/// A bounded source of ext4 metadata and data bytes.
///
/// The kernel implements this over its block device; host tests use
/// [`SliceReader`]. A failed read is reported as `None` so no caller can
/// observe bytes outside the requested range.
pub trait BlockReader {
    fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>>;

    /// Reads exactly `buffer.len()` bytes, or returns `None` if the read fails.
    fn read_into(&self, offset: u64, buffer: &mut [u8]) -> Option<()> {
        let bytes = self.read_at(offset, buffer.len())?;
        if bytes.len() != buffer.len() { return None; }
        buffer.copy_from_slice(&bytes);
        Some(())
    }

    /// Reads selected windows after checking that the complete source range is mapped.
    /// Errors in unselected bytes need not be detected.
    ///
    /// Returns `None` for an invalid mapping or a failed selected read.
    fn read_sparse_windows(&self, offset: u64, len: usize, windows: &[core::ops::Range<usize>]) -> Option<Vec<Vec<u8>>> {
        self.read_windows(offset, len, windows)
    }

    /// Reads the entire source range and returns only the requested byte windows.
    fn read_windows(&self, offset: u64, len: usize, windows: &[core::ops::Range<usize>]) -> Option<Vec<Vec<u8>>> {
        let bytes = self.read_at(offset, len)?;
        if bytes.len() != len { return None; }
        windows.iter().map(|window| bytes.get(window.clone()).map(|part| part.to_vec())).collect()
    }
}

/// Reads selected windows within a source range bounded by the device capacity.
/// `capacity` must be the current byte length of `reader`. Read errors in
/// unselected bytes need not be detected.
///
/// Returns `None` for an invalid range, a short read, or a failed selected read.
pub fn read_sparse_windows(
    reader: &dyn BlockReader, offset: u64, len: usize, capacity: u64,
    windows: &[core::ops::Range<usize>],
) -> Option<Vec<Vec<u8>>> {
    if offset.checked_add(u64::try_from(len).ok()?)? > capacity
        || windows.iter().any(|window| window.start > window.end || window.end > len)
    {
        return None;
    }
    let mut order: Vec<usize> = (0..windows.len()).filter(|&index| windows[index].start != windows[index].end).collect();
    order.sort_unstable_by_key(|&index| (windows[index].start, windows[index].end));
    let mut parts = vec![Vec::new(); windows.len()];
    let mut next = 0;
    while next < order.len() {
        let start = windows[order[next]].start;
        let mut end = windows[order[next]].end;
        let mut last = next + 1;
        while last < order.len() && windows[order[last]].start <= end.saturating_add(4096) {
            end = end.max(windows[order[last]].end);
            last += 1;
        }
        let bytes = reader.read_at(offset.checked_add(u64::try_from(start).ok()?)?, end - start)?;
        if bytes.len() != end - start { return None; }
        for &index in &order[next..last] {
            let window = &windows[index];
            parts[index] = bytes.get(window.start - start..window.end - start)?.to_vec();
        }
        next = last;
    }
    Some(parts)
}

/// A bounded destination for ext4 metadata and data bytes.
pub trait BlockWriter {
    fn write_at(&self, offset: u64, data: &[u8]) -> Option<()>;
}

pub struct SliceReader<'a>(&'a [u8]);

impl<'a> SliceReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self(data)
    }
}

impl BlockReader for SliceReader<'_> {
    fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        let start = usize::try_from(offset).ok()?;
        let end = start.checked_add(len)?;
        Some(self.0.get(start..end)?.to_vec())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReaderError {
    Truncated,
    BadExtentMagic,
    BadExtentDepth,
    BadExtentRange,
    ExtentLimitExceeded,
    InodeOutOfRange,
    InodeChecksumMismatch,
    BadBlockSize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Geometry {
    pub block_size: usize,
    pub blocks_count: u64,
    pub first_data_block: u64,
    pub inodes_count: u32,
    pub inodes_per_group: usize,
    pub inode_size: usize,
    pub blocks_per_group: usize,
    pub group_desc_size: usize,
    pub group_desc_table: usize,
}

impl Geometry {
    /// Number of blocks that actually exist in a group, excluding the
    /// unused tail of the on-disk bitmap beyond the device capacity.
    pub fn usable_blocks(&self, group: usize) -> usize {
        let start = (group as u64)
            .saturating_mul(self.blocks_per_group as u64)
            .saturating_add(self.first_data_block);
        let available = self.blocks_count.saturating_sub(start);
        usize::try_from(available)
            .unwrap_or(usize::MAX)
            .min(self.blocks_per_group)
    }
}

fn le_u16(buf: &[u8], offset: usize) -> Option<u16> {
    buf.get(offset..offset + 2)
        .and_then(|slice| <[u8; 2]>::try_from(slice).ok())
        .map(u16::from_le_bytes)
}

fn le_u32(buf: &[u8], offset: usize) -> Option<u32> {
    buf.get(offset..offset + 4)
        .and_then(|slice| <[u8; 4]>::try_from(slice).ok())
        .map(u32::from_le_bytes)
}

pub fn geometry_from(reader: &dyn BlockReader) -> Result<Geometry, ReaderError> {
    let sb = reader
        .read_at(SUPER_BLOCK_OFFSET as u64, 1024)
        .ok_or(ReaderError::Truncated)?;
    let log_block_size = le_u32(&sb, 0x18).ok_or(ReaderError::Truncated)?;
    if log_block_size > 6 {
        return Err(ReaderError::BadBlockSize);
    }
    let block_size = 1024usize << log_block_size;
    let blocks_count_lo = le_u32(&sb, 0x04).ok_or(ReaderError::Truncated)? as u64;
    let incompat = le_u32(&sb, 0x60).ok_or(ReaderError::Truncated)?;
    let blocks_count_hi = if incompat & crate::INCOMPAT_64BIT != 0 {
        le_u32(&sb, 0x150).ok_or(ReaderError::Truncated)? as u64
    } else {
        0
    };
    let blocks_count = blocks_count_lo | (blocks_count_hi << 32);
    let first_data_block = u64::from(le_u32(&sb, 0x14).ok_or(ReaderError::Truncated)?);
    let inodes_count = le_u32(&sb, 0).ok_or(ReaderError::Truncated)?;
    let inodes_per_group = le_u32(&sb, 0x28).ok_or(ReaderError::Truncated)? as usize;
    let inode_size = le_u16(&sb, 0x58).ok_or(ReaderError::Truncated)? as usize;
    let blocks_per_group = le_u32(&sb, 0x20).ok_or(ReaderError::Truncated)? as usize;
    if inodes_per_group == 0 || inode_size < 128 || inode_size > block_size
        || blocks_per_group == 0 || first_data_block >= blocks_count
    {
        return Err(ReaderError::BadBlockSize);
    }
    let group_desc_table = block_size * ((1024 + 1024 + block_size - 1) / block_size);
    Ok(Geometry {
        block_size,
        blocks_count,
        first_data_block,
        inodes_count,
        inodes_per_group,
        inode_size,
        blocks_per_group,
        group_desc_size: crate::descriptor_size(&sb, incompat, block_size)
            .map_err(|_| ReaderError::BadBlockSize)?,
        group_desc_table,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Inode {
    pub number: u32,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub links: u16,
    pub blocks: u32,
    pub flags: u32,
    pub atime: u32,
    pub ctime: u32,
    pub mtime: u32,
    pub generation: u32,
    pub block_ptrs: [u8; INODE_BLOCK_PTRS_LEN],
}

pub fn inode_number_to_group(geom: &Geometry, ino: u32) -> (usize, usize) {
    let zero_based = (ino - 1) as usize;
    (zero_based / geom.inodes_per_group, zero_based % geom.inodes_per_group)
}

/// Byte offset of an inode's raw record on the device.
pub fn inode_offset_from(
    reader: &dyn BlockReader,
    geom: &Geometry,
    ino: u32,
) -> Result<u64, ReaderError> {
    if ino == 0 || ino > geom.inodes_count {
        return Err(ReaderError::InodeOutOfRange);
    }
    let (group, index) = inode_number_to_group(geom, ino);
    let within_table = index.checked_mul(geom.inode_size).ok_or(ReaderError::Truncated)?;
    let offset = group_metadata_offset(reader, geom, group, 0x08)?
        .checked_add(within_table as u64)
        .ok_or(ReaderError::Truncated)?;
    let device_len = geom.blocks_count.checked_mul(geom.block_size as u64)
        .ok_or(ReaderError::Truncated)?;
    if offset.checked_add(geom.inode_size as u64).is_none_or(|end| end > device_len) {
        return Err(ReaderError::InodeOutOfRange);
    }
    Ok(offset)
}

pub fn read_inode_from(
    reader: &dyn BlockReader,
    geom: &Geometry,
    ino: u32,
) -> Result<Inode, ReaderError> {
    read_inode_with_checksum_from(reader, geom, ino, None)
}

/// Reads an inode and validates its on-disk checksum when supplied the filesystem's seed.
///
/// # Errors
///
/// Returns an error for an invalid inode number, unreadable metadata, or a checksum mismatch.
pub fn read_inode_with_checksum_from(
    reader: &dyn BlockReader,
    geom: &Geometry,
    ino: u32,
    metadata_seed: Option<u32>,
) -> Result<Inode, ReaderError> {
    let offset = inode_offset_from(reader, geom, ino)?;
    let mut raw = reader
        .read_at(offset, geom.inode_size)
        .filter(|raw| raw.len() == geom.inode_size && raw.len() >= 128)
        .ok_or(ReaderError::Truncated)?;
    if let Some(seed) = metadata_seed {
        verify_inode_checksum(&mut raw, ino, seed)?;
    }
    let mut block_ptrs = [0u8; INODE_BLOCK_PTRS_LEN];
    block_ptrs.copy_from_slice(
        &raw[INODE_BLOCK_PTRS_OFFSET..INODE_BLOCK_PTRS_OFFSET + INODE_BLOCK_PTRS_LEN],
    );
    let size_lo = le_u32(&raw, 0x04).ok_or(ReaderError::Truncated)? as u64;
    let size_hi = le_u32(&raw, 0x6C).ok_or(ReaderError::Truncated)? as u64;
    Ok(Inode {
        number: ino,
        mode: le_u16(&raw, 0x00).ok_or(ReaderError::Truncated)?,
        uid: le_u16(&raw, 0x02).ok_or(ReaderError::Truncated)? as u32,
        gid: le_u16(&raw, 0x18).ok_or(ReaderError::Truncated)? as u32,
        size: size_lo | (size_hi << 32),
        links: le_u16(&raw, 0x1A).ok_or(ReaderError::Truncated)?,
        blocks: le_u32(&raw, 0x1C).ok_or(ReaderError::Truncated)?,
        flags: le_u32(&raw, 0x20).ok_or(ReaderError::Truncated)?,
        atime: le_u32(&raw, 0x08).ok_or(ReaderError::Truncated)?,
        ctime: le_u32(&raw, 0x0C).ok_or(ReaderError::Truncated)?,
        mtime: le_u32(&raw, 0x10).ok_or(ReaderError::Truncated)?,
        generation: le_u32(&raw, 0x64).ok_or(ReaderError::Truncated)?,
        block_ptrs,
    })
}

fn verify_inode_checksum(raw: &mut [u8], inode: u32, seed: u32) -> Result<(), ReaderError> {
    const LO: usize = 0x7c;
    const HI: usize = 0x82;
    let has_high = if raw.len() > 128 {
        let extra = usize::from(le_u16(raw, 0x80).ok_or(ReaderError::Truncated)?);
        if extra > raw.len() - 128 {
            return Err(ReaderError::InodeChecksumMismatch);
        }
        extra >= 4
    } else {
        false
    };
    let mut provided = u32::from(le_u16(raw, LO).ok_or(ReaderError::Truncated)?);
    raw[LO..LO + 2].fill(0);
    if has_high {
        provided |= u32::from(le_u16(raw, HI).ok_or(ReaderError::Truncated)?) << 16;
        raw[HI..HI + 2].fill(0);
    }
    let seed = crate::ext4_crc32c(seed, &inode.to_le_bytes());
    let seed = crate::ext4_crc32c(seed, &raw[0x64..0x68]);
    let calculated = crate::ext4_crc32c(seed, raw);
    let actual = if has_high { calculated } else { calculated & 0xffff };
    if provided != actual {
        return Err(ReaderError::InodeChecksumMismatch);
    }
    Ok(())
}

/// Byte offset of a group's block-allocation bitmap.
pub fn block_bitmap_offset_from(
    reader: &dyn BlockReader,
    geom: &Geometry,
    group: usize,
) -> Result<u64, ReaderError> {
    group_metadata_offset(reader, geom, group, 0x00)
}

/// Byte offset of a group's inode-allocation bitmap.
pub fn inode_bitmap_offset_from(
    reader: &dyn BlockReader,
    geom: &Geometry,
    group: usize,
) -> Result<u64, ReaderError> {
    group_metadata_offset(reader, geom, group, 0x04)
}

fn group_metadata_offset(
    reader: &dyn BlockReader,
    geom: &Geometry,
    group: usize,
    field_offset: usize,
) -> Result<u64, ReaderError> {
    if geom.usable_blocks(group) == 0 {
        return Err(ReaderError::Truncated);
    }
    let desc_start = geom
        .group_desc_table
        .checked_add(
            group
                .checked_mul(geom.group_desc_size)
                .ok_or(ReaderError::Truncated)?,
        )
        .ok_or(ReaderError::Truncated)?;
    let desc = reader
        .read_at(desc_start as u64, geom.group_desc_size)
        .ok_or(ReaderError::Truncated)?;
    let lo = u64::from(le_u32(&desc, field_offset).ok_or(ReaderError::Truncated)?);
    let hi = if geom.group_desc_size >= crate::GROUP_DESC_SIZE_64 {
        u64::from(le_u32(&desc, field_offset + 0x20).ok_or(ReaderError::Truncated)?)
    } else {
        0
    };
    let block = lo | (hi << 32);
    if block <= geom.first_data_block || block >= geom.blocks_count {
        return Err(ReaderError::Truncated);
    }
    block
        .checked_mul(geom.block_size as u64)
        .ok_or(ReaderError::Truncated)
}

/// Reads the inode-allocation bitmap for a group.
pub fn read_inode_bitmap_from(
    reader: &dyn BlockReader,
    geom: &Geometry,
    group: usize,
) -> Result<Vec<u8>, ReaderError> {
    let start = inode_bitmap_offset_from(reader, geom, group)?;
    reader
        .read_at(start, geom.block_size)
        .ok_or(ReaderError::Truncated)
}

/// Reads the block-allocation bitmap for a group.
pub fn read_block_bitmap_from(
    reader: &dyn BlockReader,
    geom: &Geometry,
    group: usize,
) -> Result<Vec<u8>, ReaderError> {
    let start = block_bitmap_offset_from(reader, geom, group)?;
    reader
        .read_at(start, geom.block_size)
        .ok_or(ReaderError::Truncated)
}

pub fn read_block_bitmap(image: &[u8], geom: &Geometry, group: usize) -> Result<Vec<u8>, ReaderError> {
    read_block_bitmap_from(&SliceReader::new(image), geom, group)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Extent {
    pub logical_block: u64,
    pub physical_block: u64,
    pub len: u16,
    pub unwritten: bool,
}

fn parse_extent_body(body: &[u8], depth: u16) -> Result<(Vec<Extent>, Vec<u64>), ReaderError> {
    if body.len() < EXTENT_HEADER_LEN {
        return Err(ReaderError::Truncated);
    }
    if le_u16(body, 0x00).ok_or(ReaderError::Truncated)? != EXTENT_MAGIC {
        return Err(ReaderError::BadExtentMagic);
    }
    if le_u16(body, 0x06) != Some(depth) || depth > MAX_EXTENT_DEPTH {
        return Err(ReaderError::BadExtentDepth);
    }
    let entries = le_u16(body, 0x02).ok_or(ReaderError::Truncated)? as usize;
    let capacity = le_u16(body, 0x04).ok_or(ReaderError::Truncated)? as usize;
    if entries > capacity || capacity > (body.len() - EXTENT_HEADER_LEN) / EXTENT_ENTRY_LEN {
        return Err(ReaderError::ExtentLimitExceeded);
    }
    let mut extents = Vec::new();
    let mut indices = Vec::new();
    for index in 0..entries {
        let offset = EXTENT_HEADER_LEN + index * EXTENT_ENTRY_LEN;
        let entry = body
            .get(offset..offset + EXTENT_ENTRY_LEN)
            .ok_or(ReaderError::Truncated)?;
        let logical = le_u32(entry, 0x00).ok_or(ReaderError::Truncated)? as u64;
        if depth == 0 {
            let raw_len = le_u16(entry, 0x04).ok_or(ReaderError::Truncated)?;
            let unwritten = raw_len > UNWRITTEN_EXTENT;
            let len = if unwritten { raw_len & !UNWRITTEN_EXTENT } else { raw_len };
            let start_hi = le_u16(entry, 0x06).ok_or(ReaderError::Truncated)? as u64;
            let start_lo = le_u32(entry, 0x08).ok_or(ReaderError::Truncated)? as u64;
            extents.push(Extent {
                logical_block: logical,
                physical_block: (start_hi << 32) | start_lo,
                len,
                unwritten,
            });
        } else {
            let leaf_lo = le_u32(entry, 0x04).ok_or(ReaderError::Truncated)? as u64;
            let leaf_hi = le_u16(entry, 0x08).ok_or(ReaderError::Truncated)? as u64;
            indices.push((leaf_hi << 32) | leaf_lo);
        }
    }
    Ok((extents, indices))
}

pub fn extent_tree_from(
    reader: &dyn BlockReader,
    geom: &Geometry,
    inode: &Inode,
) -> Result<Vec<Extent>, ReaderError> {
    extent_tree_with_nodes_from(reader, geom, inode).map(|(extents, _)| extents)
}

/// Returns the validated data extents and allocated extent-tree blocks.
pub fn extent_tree_with_nodes_from(
    reader: &dyn BlockReader,
    geom: &Geometry,
    inode: &Inode,
) -> Result<(Vec<Extent>, Vec<u64>), ReaderError> {
    if inode.flags & INODE_EXTENTS_FLAG == 0 {
        return Err(ReaderError::BadExtentMagic);
    }
    let depth = le_u16(&inode.block_ptrs, 0x06).ok_or(ReaderError::Truncated)?;
    let (mut extents, children) = parse_extent_body(&inode.block_ptrs, depth)?;
    let mut queue: Vec<_> = children.into_iter().map(|block| (block, depth - 1)).collect();
    let mut nodes_read = 0;
    let mut nodes = Vec::new();

    while let Some((block, depth)) = queue.pop() {
        nodes_read += 1;
        if nodes_read + queue.len() > MAX_EXTENT_NODES {
            return Err(ReaderError::ExtentLimitExceeded);
        }
        if block == 0 || block >= geom.blocks_count {
            return Err(ReaderError::BadExtentRange);
        }
        if nodes.contains(&block) { return Err(ReaderError::BadExtentRange); }
        nodes.push(block);
        let start = block
            .checked_mul(geom.block_size as u64)
            .ok_or(ReaderError::Truncated)?;
        let node = reader
            .read_at(start, geom.block_size)
            .ok_or(ReaderError::Truncated)?;
        let (found, deeper) = parse_extent_body(&node, depth)?;
        extents.extend(found);
        queue.extend(deeper.into_iter().map(|child| (child, depth - 1)));
    }
    extents.sort_by_key(|item| item.logical_block);
    let mut end = 0;
    for extent in &extents {
        if extent.len == 0 || extent.logical_block < end
            || extent.physical_block == 0
            || extent.physical_block + u64::from(extent.len) > geom.blocks_count
        {
            return Err(ReaderError::BadExtentRange);
        }
        end = extent.logical_block + u64::from(extent.len);
    }
    Ok((extents, nodes))
}

/// A file's validated extent map for reading into caller-provided buffers.
pub struct ExtentFileReader<'a> {
    device: &'a dyn BlockReader,
    block_size: u64,
    size: u64,
    extents: Vec<Extent>,
}

impl core::fmt::Debug for ExtentFileReader<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ExtentFileReader")
            .field("size", &self.size)
            .field("block_size", &self.block_size)
            .field("extent_count", &self.extents.len())
            .finish_non_exhaustive()
    }
}

impl<'a> ExtentFileReader<'a> {
    pub fn new(
        device: &'a dyn BlockReader,
        geom: &Geometry,
        inode: &Inode,
    ) -> Result<Self, ReaderError> {
        if inode.flags & 0x1000_0000 != 0 {
            return Err(ReaderError::BadBlockSize);
        }
        Ok(Self {
            device,
            block_size: geom.block_size as u64,
            size: inode.size,
            extents: extent_tree_from(device, geom, inode)?,
        })
    }

    /// Reads up to EOF, filling holes and unwritten extents with zeros.
    /// Bytes in the destination beyond EOF are left untouched.
    pub fn read_at(&self, offset: u64, dest: &mut [u8]) -> Result<usize, ReaderError> {
        let count = self.size.saturating_sub(offset).min(dest.len() as u64) as usize;
        if count == 0 {
            return Ok(0);
        }
        dest[..count].fill(0);
        let end = offset + count as u64;
        let first = self.extents.partition_point(|extent| {
            (extent.logical_block + u64::from(extent.len)) * self.block_size <= offset
        });
        for extent in &self.extents[first..] {
            let logical = extent.logical_block * self.block_size;
            if logical >= end {
                break;
            }
            if extent.unwritten {
                continue;
            }
            let extent_end = logical + u64::from(extent.len) * self.block_size;
            let mut cursor = logical.max(offset);
            let copy_end = end.min(extent_end);
            let physical = extent.physical_block.checked_mul(self.block_size)
                .ok_or(ReaderError::Truncated)?;
            while cursor < copy_end {
                let len = (copy_end - cursor).min(128 * 1024) as usize;
                let src = physical.checked_add(cursor - logical).ok_or(ReaderError::Truncated)?;
                let dst = (cursor - offset) as usize;
                self.device.read_into(src, &mut dest[dst..dst + len]).ok_or(ReaderError::Truncated)?;
                cursor += len as u64;
            }
        }
        Ok(count)
    }
}

/// Reads file data, materializing holes and unwritten extents as zeros.
pub fn read_file_from(
    reader: &dyn BlockReader,
    geom: &Geometry,
    inode: &Inode,
) -> Result<Vec<u8>, ReaderError> {
    let file = ExtentFileReader::new(reader, geom, inode)?;
    let size = usize::try_from(inode.size).map_err(|_| ReaderError::Truncated)?;
    let mut data = vec![0u8; size];
    file.read_at(0, &mut data)?;
    Ok(data)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiskEntryType {
    Unknown,
    File,
    Dir,
    CharDevice,
    BlockDevice,
    Fifo,
    Socket,
    Symlink,
}

impl DiskEntryType {
    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::File,
            2 => Self::Dir,
            3 => Self::CharDevice,
            4 => Self::BlockDevice,
            5 => Self::Fifo,
            6 => Self::Socket,
            7 => Self::Symlink,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirEntry {
    pub ino: u32,
    pub name: Vec<u8>,
    pub file_type: DiskEntryType,
}

/// Parses linear directory entries from a directory's data blocks.
pub fn read_dir_from(
    reader: &dyn BlockReader,
    geom: &Geometry,
    inode: &Inode,
) -> Result<Vec<DirEntry>, ReaderError> {
    let data = read_file_from(reader, geom, inode)?;
    let mut entries = Vec::new();
    visit_dir(&data, |ino, name, file_type| entries.push(DirEntry {
        ino, name: name.to_vec(), file_type: DiskEntryType::from_u8(file_type),
    }))?;
    Ok(entries)
}

fn visit_dir(data: &[u8], mut visit: impl FnMut(u32, &[u8], u8)) -> Result<(), ReaderError> {
    let mut cursor = 0usize;
    while cursor + 8 <= data.len() {
        let ino = le_u32(&data, cursor).ok_or(ReaderError::Truncated)?;
        let rec_len = le_u16(&data, cursor + 4).ok_or(ReaderError::Truncated)? as usize;
        if rec_len < 8 || cursor + rec_len > data.len() {
            return Err(ReaderError::Truncated);
        }
        let name_len = data[cursor + 6] as usize;
        let file_type = data[cursor + 7];
        if name_len + 8 > rec_len {
            return Err(ReaderError::Truncated);
        }
        if ino != 0 {
            visit(ino, &data[cursor + 8..cursor + 8 + name_len], file_type);
        }
        cursor += rec_len;
    }
    Ok(())
}

pub fn lookup_from(
    reader: &dyn BlockReader,
    geom: &Geometry,
    dir: &Inode,
    name: &[u8],
) -> Option<u32> {
    let data = read_file_from(reader, geom, dir).ok()?;
    let mut found = None;
    visit_dir(&data, |ino, entry_name, _| {
        if found.is_none() && entry_name == name { found = Some(ino); }
    }).ok()?;
    found
}

/// Reads a fast symlink target stored inline in the inode's block pointers.
pub fn fast_symlink(inode: &Inode) -> Option<Vec<u8>> {
    if inode.size as usize > INODE_BLOCK_PTRS_LEN || inode.size == 0 {
        return None;
    }
    if inode.mode & 0xF000 != 0xA000 {
        return None;
    }
    Some(inode.block_ptrs[..inode.size as usize].to_vec())
}

// Slice convenience wrappers retained for host tests and simple callers.
pub fn geometry(image: &[u8]) -> Result<Geometry, ReaderError> {
    geometry_from(&SliceReader::new(image))
}

pub fn read_inode(image: &[u8], geom: &Geometry, ino: u32) -> Result<Inode, ReaderError> {
    read_inode_from(&SliceReader::new(image), geom, ino)
}

pub fn extent_tree(image: &[u8], geom: &Geometry, inode: &Inode) -> Result<Vec<Extent>, ReaderError> {
    extent_tree_from(&SliceReader::new(image), geom, inode)
}

pub fn read_file(image: &[u8], geom: &Geometry, inode: &Inode) -> Result<Vec<u8>, ReaderError> {
    read_file_from(&SliceReader::new(image), geom, inode)
}

pub fn read_dir(image: &[u8], geom: &Geometry, inode: &Inode) -> Result<Vec<DirEntry>, ReaderError> {
    read_dir_from(&SliceReader::new(image), geom, inode)
}

pub fn lookup(image: &[u8], geom: &Geometry, dir: &Inode, name: &[u8]) -> Option<u32> {
    lookup_from(&SliceReader::new(image), geom, dir, name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

    #[test]
    fn read_into_rejects_short_backend_reads() {
        struct ShortReader;
        impl BlockReader for ShortReader {
            fn read_at(&self, _offset: u64, len: usize) -> Option<Vec<u8>> {
                Some(vec![1; len.saturating_sub(1)])
            }
        }
        let mut buffer = [7; 4];
        assert_eq!(ShortReader.read_into(0, &mut buffer), None);
        assert_eq!(buffer, [7; 4]);
        assert_eq!(SliceReader::new(b"abcde").read_into(1, &mut buffer), Some(()));
        assert_eq!(&buffer, b"bcde");
    }

    #[test]
    fn read_windows_requires_the_entire_source_range() {
        let reader = SliceReader::new(b"abcdef");
        assert_eq!(reader.read_windows(1, 5, &[0..2, 3..5]), Some(vec![b"bc".to_vec(), b"ef".to_vec()]));
        assert_eq!(reader.read_windows(1, 6, &[0..2]), None);
        assert_eq!(reader.read_windows(1, 6, &[]), None);
        assert_eq!(reader.read_windows(1, 5, &[4..6]), None);
    }

    #[test]
    fn sparse_windows_check_mapping_and_propagate_requested_read_errors() {
        struct FaultReader;
        impl BlockReader for FaultReader {
            fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
                if offset >= 8192 { return None; }
                if offset == 4096 { return Some(Vec::new()); }
                Some(vec![offset as u8; len])
            }
        }
        let reader = FaultReader;
        assert_eq!(read_sparse_windows(&reader, 0, 12288, 12288, &[0..2, 8192..8194]), None);
        assert_eq!(read_sparse_windows(&reader, 0, 12288, 12287, &[0..2]), None);
        assert_eq!(read_sparse_windows(&reader, 0, 12288, 12288, &[4096..4098]), None);
        assert_eq!(read_sparse_windows(&reader, 0, 12288, 12288, &[12287..12289]), None);
        assert_eq!(read_sparse_windows(&reader, u64::MAX, 2, u64::MAX, &[]), None);
        assert_eq!(read_sparse_windows(&reader, 0, 12288, 12288, &[0..2]), Some(vec![vec![0; 2]]));
        assert_eq!(read_sparse_windows(&reader, 0, 12288, 12288, &[8192..8192, 1..3]), Some(vec![vec![], vec![1; 2]]));
        let slice = SliceReader::new(b"abcde");
        assert_eq!(read_sparse_windows(&slice, 0, 5, 5, &[3..5, 0..2, 1..4]),
            Some(vec![b"de".to_vec(), b"ab".to_vec(), b"bcd".to_vec()]));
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
    fn device_reader_matches_slice_reader() {
        let image = fixture("basic");
        let slice_geom = geometry(&image).unwrap();
        let device_geom = geometry_from(&SliceReader::new(&image)).unwrap();
        assert_eq!(slice_geom, device_geom);

        let root = read_inode_from(&SliceReader::new(&image), &device_geom, ROOT_INO).unwrap();
        let expected = read_inode(&image, &slice_geom, ROOT_INO).unwrap();
        assert_eq!(root, expected);

        let tree = extent_tree_from(&SliceReader::new(&image), &device_geom, &root).unwrap();
        assert_eq!(tree, extent_tree(&image, &slice_geom, &root).unwrap());

        let data = read_file_from(&SliceReader::new(&image), &device_geom, &root).unwrap();
        assert_eq!(data, read_file(&image, &slice_geom, &root).unwrap());
    }

    #[test]
    fn reads_root_inode_and_extent_tree() {
        let image = fixture("basic");
        let geom = geometry(&image).unwrap();
        let root = read_inode(&image, &geom, ROOT_INO).unwrap();
        assert_eq!(root.mode & 0xF000, 0x4000);
        let extents = extent_tree(&image, &geom, &root).unwrap();
        assert!(!extents.is_empty());
    }

    #[test]
    fn reads_marker_file_content() {
        let image = fixture("basic");
        let geom = geometry(&image).unwrap();
        let root = read_inode(&image, &geom, ROOT_INO).unwrap();
        let data = read_file(&image, &geom, &root).unwrap();
        assert!(!data.is_empty());
    }

    #[test]
    fn reads_depth_one_extents_from_mkfs() {
        let image = fixture("fragmented");
        let geom = geometry(&image).unwrap();
        let root = read_inode(&image, &geom, ROOT_INO).unwrap();
        let ino = lookup(&image, &geom, &root, b"extents.bin").unwrap();
        let inode = read_inode(&image, &geom, ino).unwrap();
        assert_eq!(le_u16(&inode.block_ptrs, 0x06), Some(1));
        let data = read_file(&image, &geom, &inode).unwrap();
        let mut expected = vec![0; 8 * geom.block_size + 1];
        for block in [0, 2, 4, 6, 8] {
            expected[block * geom.block_size] = b'0' + block as u8;
        }
        assert_eq!(data, expected);
    }

    #[test]
    fn reads_ranges_across_holes_and_stops_at_eof() {
        let image = fixture("fragmented");
        let device = SliceReader::new(&image);
        let geom = geometry_from(&device).unwrap();
        let root = read_inode_from(&device, &geom, ROOT_INO).unwrap();
        let ino = lookup_from(&device, &geom, &root, b"extents.bin").unwrap();
        let mut inode = read_inode_from(&device, &geom, ino).unwrap();
        let file = ExtentFileReader::new(&device, &geom, &inode).unwrap();

        let mut bytes = [0xff; 4];
        assert_eq!(file.read_at(2 * geom.block_size as u64 - 2, &mut bytes), Ok(4));
        assert_eq!(bytes, [0, 0, b'2', 0]);
        assert_eq!(file.read_at(inode.size - 1, &mut bytes), Ok(1));
        assert_eq!(bytes, [b'8', 0, b'2', 0]);

        inode.size = 1 << 40;
        let file = ExtentFileReader::new(&device, &geom, &inode).unwrap();
        assert_eq!(file.read_at(inode.size - 4, &mut bytes), Ok(4));
        assert_eq!(bytes, [0; 4]);
    }

    #[test]
    fn reads_unaligned_ranges_across_large_contiguous_extents() {
        let image: Vec<u8> = (0..160 * 1024).map(|index| (index % 251) as u8).collect();
        let device = SliceReader::new(&image);
        let file = ExtentFileReader {
            device: &device,
            block_size: 4096,
            size: image.len() as u64,
            extents: vec![Extent { logical_block: 0, physical_block: 0, len: 40, unwritten: false }],
        };
        let mut result = vec![0; 150 * 1024];
        assert_eq!(file.read_at(37, &mut result), Ok(result.len()));
        assert_eq!(result, image[37..37 + result.len()]);
    }

    #[test]
    fn descriptor_addresses_keep_their_high_word() {
        let mut image = fixture("large-address");
        let mut geom = geometry(&image).unwrap();
        geom.blocks_count = 1 << 33;
        let table = geom.group_desc_table;
        image[table + 0x20..table + 0x24].copy_from_slice(&1u32.to_le_bytes());
        image[table + 0x28..table + 0x2C].copy_from_slice(&1u32.to_le_bytes());
        let bitmap_lo = u64::from(le_u32(&image, table).unwrap());
        let inode_table_lo = u64::from(le_u32(&image, table + 8).unwrap());
        let reader = SliceReader::new(&image);
        assert_eq!(block_bitmap_offset_from(&reader, &geom, 0), Ok((bitmap_lo + (1 << 32)) * 4096));
        assert_eq!(inode_offset_from(&reader, &geom, 1), Ok((inode_table_lo + (1 << 32)) * 4096));
        assert_eq!(inode_offset_from(&reader, &geom, geom.inodes_count + 1), Err(ReaderError::InodeOutOfRange));
    }

    #[test]
    fn inode_record_cannot_extend_past_the_volume() {
        let mut image = fixture("basic");
        let geom = geometry(&image).unwrap();
        let field = geom.group_desc_table + 8;
        image[field..field + 4].copy_from_slice(&((geom.blocks_count - 1) as u32).to_le_bytes());
        let ino = u32::try_from(geom.block_size / geom.inode_size + 1).unwrap();
        assert_eq!(inode_offset_from(&SliceReader::new(&image), &geom, ino), Err(ReaderError::InodeOutOfRange));
    }

    #[test]
    fn sparse_fixture_reads_without_error() {
        let image = fixture("sparse");
        let geom = geometry(&image).unwrap();
        let root = read_inode(&image, &geom, ROOT_INO).unwrap();
        let _ = read_file(&image, &geom, &root).unwrap();
    }

    #[test]
    fn reads_root_directory_and_finds_marker() {
        let image = fixture("basic");
        let geom = geometry(&image).unwrap();
        let root = read_inode(&image, &geom, ROOT_INO).unwrap();
        let entries = read_dir(&image, &geom, &root).unwrap();
        assert!(entries.iter().any(|entry| entry.name == b"marker.txt"));
        let ino = lookup(&image, &geom, &root, b"marker.txt").unwrap();
        let marker = read_inode(&image, &geom, ino).unwrap();
        let data = read_file(&image, &geom, &marker).unwrap();
        assert_eq!(data, b"lc14-basic\n");
    }

    #[test]
    fn lookup_rejects_a_malformed_record_after_a_match() {
        let mut image = fixture("basic");
        let geom = geometry(&image).unwrap();
        let root = read_inode(&image, &geom, ROOT_INO).unwrap();
        assert_eq!(lookup(&image, &geom, &root, b"."), Some(ROOT_INO));
        let block = extent_tree(&image, &geom, &root).unwrap()[0].physical_block as usize * geom.block_size;
        let next = block + usize::from(le_u16(&image, block + 4).unwrap());
        image[next + 4..next + 6].fill(0);
        assert_eq!(lookup(&image, &geom, &root, b"."), None);
    }

}
