// SPDX-License-Identifier: MPL-2.0

//! Synchronous writes to regular files, changes of their size and preallocation.

use alloc::{vec, vec::Vec};

use super::{InodeUpdate, Journal, JournalError, LARGE_EXTENT_COUNTS, Publication, SECTOR};
use crate::{
    BlockReader, Error, Extent, Inode, SectorDevice, Timestamp, be16, be64,
    log::LogHead,
    space::{self, LoggedBuffer, Request},
};

const REALTIME: u16 = 1;
/// Tells Linux to keep blocks after the end of the file.
const PREALLOCATED: u16 = 2;
const IMMUTABLE: u16 = 8;
const APPEND_ONLY: u16 = 0x10;
const EXTENT_SIZE_HINT: u16 = 0x800;
const SHARED_EXTENTS: u64 = 2;
const COW_EXTENT_SIZE_HINT: u64 = 4;
const EXTENTS_FORMAT: u8 = 2;
const EXTENT_BYTES: usize = 16;
const INODE_CORE_BYTES: usize = 176;
const MAX_EXTENT_BLOCKS: u32 = (1 << 21) - 1;
const MAX_WRITE_BYTES: u64 = 1024 * 1024;

/// Bytes to write to a regular file.
#[derive(Clone, Copy, Debug)]
pub struct FileWrite<'a> {
    pub inode: u64,
    pub offset: u64,
    pub data: &'a [u8],
    /// The file's permission bits after the write.
    pub permissions: u16,
    /// The new modification and change time.
    pub time: Timestamp,
}

/// A new size for a regular file.
#[derive(Clone, Copy, Debug)]
pub struct FileResize {
    pub inode: u64,
    pub size: u64,
    /// The file's permission bits after the change.
    pub permissions: u16,
    /// The new modification and change time.
    pub time: Timestamp,
}

/// A range of a regular file that needs blocks.
#[derive(Clone, Copy, Debug)]
pub struct FilePreallocation {
    pub inode: u64,
    pub offset: u64,
    pub length: u64,
    /// The file's permission bits after the change.
    pub permissions: u16,
    /// The new modification and change time.
    pub time: Timestamp,
}

/// A regular file that the journal can change.
struct OpenFile {
    home: u64,
    node: Inode,
    /// The inode on disk.
    raw: Vec<u8>,
    extents: Vec<Extent>,
}

struct PreparedWrite {
    /// The volume's free blocks after the write.
    free_blocks: u64,
    /// Whole sectors to write before the transaction.
    data: Vec<(u64, Vec<u8>)>,
    publication: Publication,
}

/// Blocks that a write starts to use, and the metadata that records them.
struct NewBlocks {
    extent: Extent,
    /// The number of blocks that were free before.
    allocated: u64,
    buffers: Vec<LoggedBuffer>,
}

/// Blocks that no extent of a file maps.
struct Hole {
    /// The position in the extent list where an extent for the hole belongs.
    index: usize,
    logical: u64,
    blocks: u64,
}

impl Journal {
    /// Durably writes to a regular file and returns the number of bytes written.
    ///
    /// Writes at most one contiguous run of blocks, so callers must repeat
    /// the call for the remaining bytes. Holes are filled and the file grows
    /// as needed. New and unwritten blocks hold their data before a
    /// transaction makes them readable, so a crash never exposes their old
    /// contents. A crash during an overwrite can leave any of its sectors old
    /// or new.
    ///
    /// # Errors
    /// Returns `NoSpace` if no group can spare a block, `DataFailed` if
    /// writing the data failed, `Refused` for unsupported files and layouts,
    /// `ShutDown` after an earlier failure, and `Interrupted` when the
    /// transaction's publication fails.
    pub fn write(&mut self, device: &mut impl SectorDevice, write: FileWrite<'_>) -> Result<usize, JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        if write.data.is_empty() { return Ok(0); }
        let prepared = self.prepare_write(device, head, write).map_err(JournalError::Refused)?.ok_or(JournalError::NoSpace)?;
        let (length, prepared) = prepared;
        self.commit(device, prepared)?;
        Ok(length)
    }

    /// Returns the number of bytes to write, or `None` if no allocation group can spare a block.
    fn prepare_write(
        &self, device: &impl BlockReader, head: LogHead, write: FileWrite<'_>,
    ) -> Result<Option<(usize, PreparedWrite)>, Error> {
        let FileWrite { inode, offset, data, permissions, time } = write;
        let superblock = &self.superblock;
        let OpenFile { home, node, raw: old, mut extents } = self.open_file(device, inode, permissions, time)?;
        let mut raw = old.clone();
        let block_size = u64::from(superblock.block_size);
        let block = offset / block_size;
        let within = offset % block_size;
        let wanted = (data.len() as u64).min(MAX_WRITE_BYTES - within);
        offset.checked_add(wanted).filter(|end| *end <= i64::MAX as u64).ok_or(Error::Unsupported)?;
        let wanted_blocks = (within + wanted).div_ceil(block_size);

        if exposes_old_blocks(&extents, node.size.div_ceil(block_size), block) { return Err(Error::Unsupported); }

        let mut index = extents.partition_point(|extent| extent.logical + u64::from(extent.blocks) <= block);
        // The mapped blocks from the start of the write on.
        let mapped = extents.get(index).filter(|extent| extent.logical <= block).and_then(|extent| part_after(extent, block));
        let (run, new) = match mapped {
            Some(run) if !run.unwritten => (run, None),
            Some(run) => {
                let extent = Extent { blocks: u64::from(run.blocks).min(wanted_blocks) as u32, unwritten: false, ..run };
                let buffers = space::mark_written(superblock, device, inode, &extent)?;
                (extent, Some(NewBlocks { extent, allocated: 0, buffers }))
            }
            None => {
                let next = extents.get(index).map_or(u64::MAX, |next| next.logical);
                let hole = Hole { index, logical: block, blocks: wanted_blocks.min(next - block) };
                let Some(new) = self.fill_hole(device, inode, &extents, &hole, false)? else { return Ok(None) };
                (new.extent, Some(new))
            }
        };
        let length = wanted.min(u64::from(run.blocks) * block_size - within);
        let end = offset + length;
        let sectors = self.file_sectors(device, &extents, node.size, run.physical, new.is_some(), offset, &data[..length as usize])?;

        let mut fork = None;
        if let Some(new) = &new {
            if new.allocated == 0 { index = remove_blocks(&mut extents, index, &new.extent); }
            insert_extent(&mut extents, index, new.extent);
            let blocks = be64(&raw, 64)? + new.allocated;
            fork = Some(set_extents(&mut raw, &extents, blocks)?);
        }
        raw[56..64].copy_from_slice(&node.size.max(end).to_be_bytes());
        let core = self.log_dinode(&raw, inode, node.mode & 0xf000 | permissions, time, time)?;
        let (buffers, allocated) = new.as_ref().map_or((&[][..], 0), |new| (&new.buffers, new.allocated));
        let update = InodeUpdate { number: inode, home, old: &old, core, extents: fork.as_deref() };
        Ok(Some((length as usize, PreparedWrite {
            free_blocks: superblock.free_blocks.checked_sub(allocated).ok_or(Error::Corrupt)?,
            data: sectors,
            publication: self.prepare_transaction(device, head, buffers, update)?,
        })))
    }

    /// Durably gives blocks to the first hole in a range of a regular file.
    ///
    /// The blocks read as zeroes until a write, and the size stays the same.
    /// Returns whether the range still has a hole, so callers must repeat the
    /// call until it returns `false`. Blocks from earlier calls stay if a later
    /// one fails.
    ///
    /// # Errors
    /// Returns `NoSpace` if no group can spare a block, `Refused` for
    /// unsupported files and layouts, `ShutDown` after an earlier failure,
    /// `Interrupted` when the transaction's publication fails, and
    /// `DataFailed` if a write before the transaction failed.
    pub fn preallocate(&mut self, device: &mut impl SectorDevice, range: FilePreallocation) -> Result<bool, JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        let prepared = self.prepare_preallocation(device, head, range).map_err(JournalError::Refused)?;
        let (prepared, more) = prepared.ok_or(JournalError::NoSpace)?;
        self.commit(device, prepared)?;
        Ok(more)
    }

    /// Returns `None` if no allocation group can spare a block.
    fn prepare_preallocation(
        &self, device: &impl BlockReader, head: LogHead, range: FilePreallocation,
    ) -> Result<Option<(PreparedWrite, bool)>, Error> {
        let FilePreallocation { inode, offset, length, permissions, time } = range;
        let superblock = &self.superblock;
        let OpenFile { home, node, raw: old, mut extents } = self.open_file(device, inode, permissions, time)?;
        let mut raw = old.clone();
        let block_size = u64::from(superblock.block_size);
        let end = offset.checked_add(length).filter(|end| *end <= i64::MAX as u64).ok_or(Error::Unsupported)?.div_ceil(block_size);
        let flags = be16(&raw, 90)? | PREALLOCATED;
        raw[90..92].copy_from_slice(&flags.to_be_bytes());
        let mut buffers = Vec::new();
        let mut fork = None;
        let mut allocated = 0;
        if let Some(hole) = first_hole(&extents, offset / block_size, end) {
            let Some(new) = self.fill_hole(device, inode, &extents, &hole, true)? else { return Ok(None) };
            insert_extent(&mut extents, hole.index, new.extent);
            let blocks = be64(&raw, 64)? + new.allocated;
            fork = Some(set_extents(&mut raw, &extents, blocks)?);
            NewBlocks { buffers, allocated, .. } = new;
        }
        let core = self.log_dinode(&raw, inode, node.mode & 0xf000 | permissions, time, time)?;
        let update = InodeUpdate { number: inode, home, old: &old, core, extents: fork.as_deref() };
        Ok(Some((PreparedWrite {
            free_blocks: superblock.free_blocks.checked_sub(allocated).ok_or(Error::Corrupt)?,
            data: Vec::new(),
            publication: self.prepare_transaction(device, head, &buffers, update)?,
        }, first_hole(&extents, offset / block_size, end).is_some())))
    }

    /// Durably changes the size of a regular file and frees blocks after its end.
    ///
    /// The size changes with the first call. If the file does not grow, a call
    /// frees at most one extent, the last, and returns whether others are left,
    /// so callers must repeat the call until it returns `false`. A crash in
    /// between leaves blocks after the end, which another call can free. A file
    /// that grows keeps all its blocks, as those after the new end can be
    /// preallocated.
    ///
    /// # Errors
    /// Returns `DataFailed` if clearing the bytes after the old end failed,
    /// `Refused` for unsupported files and layouts, `ShutDown` after an
    /// earlier failure, and `Interrupted` when the transaction's publication
    /// fails.
    pub fn resize(&mut self, device: &mut impl SectorDevice, resize: FileResize) -> Result<bool, JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        let (prepared, more) = self.prepare_resize(device, head, resize).map_err(JournalError::Refused)?;
        self.commit(device, prepared)?;
        Ok(more)
    }

    /// Checks, without writing, that a resize can free all blocks after the new end.
    ///
    /// Without this check, [`Journal::resize`] can be refused after it already changed the size.
    ///
    /// # Errors
    /// Returns `Refused` for unsupported files and layouts, and `ShutDown` after an earlier failure.
    pub fn check_resize(&self, device: &impl BlockReader, resize: FileResize) -> Result<(), JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        let check = || {
            self.prepare_resize(device, head, resize)?;
            let end = resize.size.div_ceil(u64::from(self.superblock.block_size));
            let file = self.open_file(device, resize.inode, resize.permissions, resize.time)?;
            if resize.size > file.node.size { return Ok(()); }
            for removed in file.extents.iter().filter_map(|extent| part_after(extent, end)) {
                space::free(&self.superblock, device, resize.inode, &removed)?;
            }
            Ok(())
        };
        check().map_err(JournalError::Refused)
    }

    fn prepare_resize(
        &self, device: &impl BlockReader, head: LogHead, resize: FileResize,
    ) -> Result<(PreparedWrite, bool), Error> {
        let FileResize { inode, size, permissions, time } = resize;
        if size > i64::MAX as u64 { return Err(Error::Unsupported); }
        let superblock = &self.superblock;
        let OpenFile { home, node, raw: old, mut extents } = self.open_file(device, inode, permissions, time)?;
        let mut raw = old.clone();
        let block_size = u64::from(superblock.block_size);
        let end = size.div_ceil(block_size);
        let mut data = Vec::new();
        let mut buffers = Vec::new();
        let mut fork = None;
        let mut freed = 0;
        if size > node.size {
            if exposes_old_blocks(&extents, node.size.div_ceil(block_size), end) { return Err(Error::Unsupported); }
            data.extend(self.cleared_tail(device, &extents, node.size)?);
        } else if let Some(last) = extents.last_mut() && let Some(removed) = part_after(last, end) {
            last.blocks -= removed.blocks;
            if last.blocks == 0 { extents.pop(); }
            buffers = space::free(superblock, device, inode, &removed)?;
            freed = u64::from(removed.blocks);
            let blocks = be64(&raw, 64)?.checked_sub(freed).ok_or(Error::Corrupt)?;
            // Linux logs no data fork for a file without extents.
            fork = Some(set_extents(&mut raw, &extents, blocks)?).filter(|records| !records.is_empty());
        }
        raw[56..64].copy_from_slice(&size.to_be_bytes());
        let core = self.log_dinode(&raw, inode, node.mode & 0xf000 | permissions, time, time)?;
        let update = InodeUpdate { number: inode, home, old: &old, core, extents: fork.as_deref() };
        let more = size <= node.size && extents.last().is_some_and(|last| part_after(last, end).is_some());
        Ok((PreparedWrite {
            free_blocks: superblock.free_blocks + freed,
            data,
            publication: self.prepare_transaction(device, head, &buffers, update)?,
        }, more))
    }

    /// Writes the data and then commits the transaction that makes it part of the file.
    fn commit(&mut self, device: &mut impl SectorDevice, prepared: PreparedWrite) -> Result<(), JournalError> {
        for (offset, bytes) in &prepared.data {
            device.write_sectors(*offset, bytes).map_err(|_| JournalError::DataFailed)?;
        }
        for (offset, sector) in &prepared.publication.unused {
            device.write_sector(*offset, sector).map_err(|_| JournalError::DataFailed)?;
        }
        if !prepared.data.is_empty() || !prepared.publication.unused.is_empty() { device.flush().map_err(|_| JournalError::DataFailed)?; }
        self.publish(device, prepared.publication)?;
        self.superblock.free_blocks = prepared.free_blocks;
        Ok(())
    }

    /// Reads a file and refuses those that a write or a resize cannot handle.
    fn open_file(&self, device: &impl BlockReader, inode: u64, permissions: u16, time: Timestamp) -> Result<OpenFile, Error> {
        let superblock = &self.superblock;
        let home = superblock.inode_offset(inode)?;
        let node = superblock.read_inode(device, inode)?;
        let raw = device.read_at(home, usize::from(superblock.inode_size)).ok_or(Error::Io)?;
        if node.mode & 0xf000 != 0x8000 || node.format != EXTENTS_FORMAT
            || be16(&raw, 90)? & (REALTIME | IMMUTABLE | APPEND_ONLY | EXTENT_SIZE_HINT) != 0
            || be64(&raw, 120)? & (SHARED_EXTENTS | COW_EXTENT_SIZE_HINT) != 0
            || permissions & !0o7777 != 0 || time.nanoseconds >= 1_000_000_000 {
            return Err(Error::Unsupported);
        }
        let extents = superblock.extents(device, &node)?;
        Ok(OpenFile { home, node, raw, extents })
    }

    /// Allocates blocks for the start of a hole, or returns `None` if no group can spare one.
    fn fill_hole(
        &self, device: &impl BlockReader, inode: u64, extents: &[Extent], hole: &Hole, unwritten: bool,
    ) -> Result<Option<NewBlocks>, Error> {
        let goal = hole.index.checked_sub(1).map(|index| extents[index])
            .filter(|extent| extent.logical + u64::from(extent.blocks) == hole.logical)
            .map(|extent| extent.physical + u64::from(extent.blocks));
        let blocks = hole.blocks.min(u64::from(MAX_EXTENT_BLOCKS)) as u32;
        let allocation = self.allocate(device, &Request { inode, logical: hole.logical, blocks, unwritten, goal })?;
        Ok(allocation.map(|space::Allocation { physical, blocks, buffers }| NewBlocks {
            extent: Extent { logical: hole.logical, physical, blocks, unwritten }, allocated: u64::from(blocks), buffers,
        }))
    }

    /// Tries the group of the goal or else of the inode first, then the others.
    fn allocate(&self, device: &impl BlockReader, request: &Request) -> Result<Option<space::Allocation>, Error> {
        let superblock = &self.superblock;
        let near = request.goal.unwrap_or(request.inode >> superblock.inodes_per_block_log) >> superblock.ag_block_log;
        let first = u32::try_from(near).map_err(|_| Error::Corrupt)?;
        let mut unsupported = false;
        for index in 0..superblock.ag_count {
            let agno = (first + index) % superblock.ag_count;
            match space::allocate(superblock, device, agno, request) {
                Ok(Some(allocation)) => return Ok(Some(allocation)),
                Ok(None) => {}
                Err(Error::Unsupported) => unsupported = true,
                Err(error) => return Err(error),
            }
        }
        if unsupported { Err(Error::Unsupported) } else { Ok(None) }
    }

    /// Builds the data sectors of a write, with zeroes where the file has none.
    ///
    /// Blocks can hold leftover bytes after the end of the file. A write
    /// that grows the file clears those that become readable.
    #[expect(clippy::too_many_arguments, reason = "one caller passes the state of the write it plans")]
    fn file_sectors(
        &self, device: &impl BlockReader, extents: &[Extent], size: u64, physical: u64, new_blocks: bool, offset: u64, data: &[u8],
    ) -> Result<Vec<(u64, Vec<u8>)>, Error> {
        let block_size = u64::from(self.superblock.block_size);
        let end = offset + data.len() as u64;
        let block_start = offset - offset % block_size;
        let device_start = self.superblock.fsb_offset(physical)?;
        let mut sectors = Vec::new();
        let first_stale = size.max(block_start);
        if new_blocks {
            let blocks = (end - block_start).div_ceil(block_size);
            let mut bytes = vec![0; (blocks * block_size) as usize];
            bytes[(offset - block_start) as usize..][..data.len()].copy_from_slice(data);
            sectors.push((device_start, bytes));
        } else {
            let sector = SECTOR as u64;
            let start = offset.min(first_stale) / sector * sector;
            let stop = end.next_multiple_of(if end > size { block_size } else { sector });
            let position = device_start + (start - block_start);
            let mut bytes = device.read_at(position, (stop - start) as usize).ok_or(Error::Io)?;
            if first_stale < stop { bytes[(first_stale.max(start) - start) as usize..].fill(0); }
            bytes[(offset - start) as usize..][..data.len()].copy_from_slice(data);
            sectors.push((position, bytes));
        }
        if block_start > size { sectors.extend(self.cleared_tail(device, extents, size)?); }
        Ok(sectors)
    }

    /// Returns the sectors after the end of a file in its last block, without leftover bytes.
    fn cleared_tail(
        &self, device: &impl BlockReader, extents: &[Extent], size: u64,
    ) -> Result<Option<(u64, Vec<u8>)>, Error> {
        let block_size = u64::from(self.superblock.block_size);
        let last_block = size / block_size;
        let extent = extents.iter().find(|extent| {
            (extent.logical..extent.logical + u64::from(extent.blocks)).contains(&last_block) && !extent.unwritten
        });
        let Some(extent) = extent.filter(|_| size % block_size != 0) else { return Ok(None) };
        let start = size / SECTOR as u64 * SECTOR as u64;
        let position = self.superblock.fsb_offset(extent.physical + (last_block - extent.logical))? + start % block_size;
        let mut bytes = device.read_at(position, (block_size - start % block_size) as usize).ok_or(Error::Io)?;
        bytes[(size - start) as usize..].fill(0);
        Ok(Some((position, bytes)))
    }
}

/// Returns the part of an extent that lies after the first `end` blocks of its file.
fn part_after(extent: &Extent, end: u64) -> Option<Extent> {
    let kept = end.saturating_sub(extent.logical);
    (kept < u64::from(extent.blocks)).then(|| Extent {
        logical: extent.logical + kept, physical: extent.physical + kept, blocks: extent.blocks - kept as u32, ..*extent
    })
}

/// Returns the first blocks between `start` and `end` that no extent maps.
fn first_hole(extents: &[Extent], mut start: u64, end: u64) -> Option<Hole> {
    let mut index = extents.partition_point(|extent| extent.logical + u64::from(extent.blocks) <= start);
    while let Some(extent) = extents.get(index).filter(|extent| extent.logical <= start) {
        start = extent.logical + u64::from(extent.blocks);
        index += 1;
    }
    let end = extents.get(index).map_or(end, |next| next.logical.min(end));
    (start < end).then(|| Hole { index, logical: start, blocks: end - start })
}

/// Reports whether a file that grows from `size` to `end` blocks would expose the old contents of blocks that it owns.
fn exposes_old_blocks(extents: &[Extent], size: u64, end: u64) -> bool {
    extents.iter().any(|extent| {
        !extent.unwritten && extent.logical < end && extent.logical + u64::from(extent.blocks) > size && end > size
    })
}

/// Stores the block and extent counts in an inode core and returns the records of its data fork.
fn set_extents(raw: &mut [u8], extents: &[Extent], blocks: u64) -> Result<Vec<u8>, Error> {
    let fork_end = if raw[82] == 0 { raw.len() } else { INODE_CORE_BYTES + usize::from(raw[82]) * 8 };
    if INODE_CORE_BYTES + extents.len() * EXTENT_BYTES > fork_end { return Err(Error::Unsupported); }
    raw[64..72].copy_from_slice(&blocks.to_be_bytes());
    let count = extents.len() as u64;
    if be64(raw, 120)? & LARGE_EXTENT_COUNTS != 0 { raw[24..32].copy_from_slice(&count.to_be_bytes()); }
    else { raw[76..80].copy_from_slice(&(count as u32).to_be_bytes()); }
    Ok(extents.iter().flat_map(Extent::encode).collect())
}

/// Removes blocks from the extent that maps them and returns their position in the list.
fn remove_blocks(extents: &mut Vec<Extent>, index: usize, removed: &Extent) -> usize {
    let extent = extents.remove(index);
    let kept = (removed.logical - extent.logical) as u32;
    let before = (kept > 0).then_some(Extent { blocks: kept, ..extent });
    let after = part_after(&extent, removed.logical + u64::from(removed.blocks));
    let position = index + usize::from(before.is_some());
    extents.splice(index..index, before.into_iter().chain(after));
    position
}

/// Inserts an extent, joining it with neighbors that it continues.
fn insert_extent(extents: &mut Vec<Extent>, mut index: usize, mut extent: Extent) {
    let continues = |left: &Extent, right: &Extent| {
        left.logical + u64::from(left.blocks) == right.logical && left.physical + u64::from(left.blocks) == right.physical
            && left.unwritten == right.unwritten && left.blocks + right.blocks <= MAX_EXTENT_BLOCKS
    };
    if index > 0 && continues(&extents[index - 1], &extent) {
        index -= 1;
        let left = extents.remove(index);
        extent = Extent { blocks: left.blocks + extent.blocks, ..left };
    }
    if extents.get(index).is_some_and(|right| continues(&extent, right)) {
        extent.blocks += extents.remove(index).blocks;
    }
    extents.insert(index, extent);
}
