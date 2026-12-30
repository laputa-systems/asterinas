// SPDX-License-Identifier: MPL-2.0

//! Synchronous writes to regular files, changes of their size, preallocation and holes.

use alloc::{vec, vec::Vec};
use core::ops::Range;

use super::{
    InodeUpdate, Journal, JournalError, LARGE_EXTENT_COUNTS, Publication, SECTOR,
    extent_tree::{BTREE_FORMAT, EXTENTS_FORMAT, ExtentTree, Fork},
};
use crate::{
    BlockReader, Error, Extent, Inode, SectorDevice, Timestamp, be16, be64,
    log::LogHead,
    space::{Request, Space},
};

const REALTIME: u16 = 1;
/// Tells Linux to keep blocks after the end of the file.
const PREALLOCATED: u16 = 2;
const IMMUTABLE: u16 = 8;
const APPEND_ONLY: u16 = 0x10;
const EXTENT_SIZE_HINT: u16 = 0x800;
const SHARED_EXTENTS: u64 = 2;
const COW_EXTENT_SIZE_HINT: u64 = 4;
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

/// A range of a regular file to preallocate or to punch out.
#[derive(Clone, Copy, Debug)]
pub struct FileRange {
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
    old: Vec<u8>,
    /// The inode with changes that are not on disk.
    raw: Vec<u8>,
    extents: Vec<Extent>,
    tree: ExtentTree,
}

struct PreparedWrite {
    /// The volume's free blocks after the write.
    free_blocks: u64,
    /// Whole sectors to write before the transaction.
    data: Vec<(u64, Vec<u8>)>,
    publication: Publication,
}

/// Whether file data goes to new blocks before they become part of the file.
enum NewBlocks { Written, Unwritten }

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
        let mut file = self.open_file(device, inode, permissions, time)?;
        let mut space = Space::new(superblock, device);
        let size = file.node.size;
        let block_size = u64::from(superblock.block_size);
        let block = offset / block_size;
        let within = offset % block_size;
        let wanted = (data.len() as u64).min(MAX_WRITE_BYTES - within);
        offset.checked_add(wanted).filter(|end| *end <= i64::MAX as u64).ok_or(Error::Unsupported)?;
        let wanted_blocks = (within + wanted).div_ceil(block_size);

        if exposes_old_blocks(&file.extents, size.div_ceil(block_size), block) { return Err(Error::Unsupported); }

        let mut index = file.extents.partition_point(|extent| extent.logical + u64::from(extent.blocks) <= block);
        // The mapped blocks from the start of the write on.
        let mapped = file.extents.get(index).filter(|extent| extent.logical <= block).and_then(|extent| part_after(extent, block));
        let is_new = mapped.is_none_or(|run| run.unwritten);
        let run = match mapped {
            Some(run) if !run.unwritten => run,
            Some(run) => {
                let run = Extent { blocks: u64::from(run.blocks).min(wanted_blocks) as u32, unwritten: false, ..run };
                space.mark_written(inode, &run)?;
                index = remove_blocks(&mut file.extents, index, &run);
                insert_extent(&mut file.extents, index, run);
                run
            }
            None => {
                let next = file.extents.get(index).map_or(u64::MAX, |next| next.logical);
                let hole = Hole { index, logical: block, blocks: wanted_blocks.min(next - block) };
                let Some(run) = file.fill_hole(&mut space, &hole, NewBlocks::Written)? else { return Ok(None) };
                run
            }
        };
        let length = wanted.min(u64::from(run.blocks) * block_size - within);
        let end = offset + length;
        let sectors = self.file_sectors(device, &file.extents, size, run.physical, is_new, offset, &data[..length as usize])?;
        let fork = if is_new {
            let Some(fork) = file.store_extents(&mut space)? else { return Ok(None) };
            Some(fork)
        } else {
            None
        };
        file.raw[56..64].copy_from_slice(&size.max(end).to_be_bytes());
        let prepared = self.prepare_file(device, head, &file, space, fork.as_ref(), permissions, time)?;
        Ok(Some((length as usize, PreparedWrite { data: sectors, ..prepared })))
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
    pub fn preallocate(&mut self, device: &mut impl SectorDevice, range: FileRange) -> Result<bool, JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        let prepared = self.prepare_preallocation(device, head, range).map_err(JournalError::Refused)?;
        let (prepared, more) = prepared.ok_or(JournalError::NoSpace)?;
        self.commit(device, prepared)?;
        Ok(more)
    }

    /// Returns `None` if no allocation group can spare a block.
    fn prepare_preallocation(
        &self, device: &impl BlockReader, head: LogHead, range: FileRange,
    ) -> Result<Option<(PreparedWrite, bool)>, Error> {
        let FileRange { inode, offset, length, permissions, time } = range;
        let mut file = self.open_file(device, inode, permissions, time)?;
        let mut space = Space::new(&self.superblock, device);
        let block_size = u64::from(self.superblock.block_size);
        let first = offset / block_size;
        let end = offset.checked_add(length).filter(|end| *end <= i64::MAX as u64).ok_or(Error::Unsupported)?.div_ceil(block_size);
        let flags = be16(&file.raw, 90)? | PREALLOCATED;
        file.raw[90..92].copy_from_slice(&flags.to_be_bytes());
        let mut fork = None;
        if let Some(hole) = first_hole(&file.extents, first, end) {
            if file.fill_hole(&mut space, &hole, NewBlocks::Unwritten)?.is_none() { return Ok(None); }
            fork = file.store_extents(&mut space)?;
            if fork.is_none() { return Ok(None); }
        }
        let prepared = self.prepare_file(device, head, &file, space, fork.as_ref(), permissions, time)?;
        Ok(Some((prepared, first_hole(&file.extents, first, end).is_some())))
    }

    /// Durably makes a range of a regular file read as zeroes and frees the blocks that it covers.
    ///
    /// The size stays the same. A call frees at most one extent, the first,
    /// and returns whether others are left, so callers must repeat the call
    /// until it returns `false`. The last call also clears the bytes in blocks
    /// that the range covers only partly. A crash can leave any of their
    /// sectors old or zero.
    ///
    /// # Errors
    /// Returns `NoSpace` if the extent list needs a block that no group can
    /// spare, `DataFailed` if clearing the bytes failed, `Refused` for
    /// unsupported files and layouts, `ShutDown` after an earlier failure, and
    /// `Interrupted` when the transaction's publication fails.
    pub fn punch(&mut self, device: &mut impl SectorDevice, range: FileRange) -> Result<bool, JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        let prepared = self.prepare_punch(device, head, range).map_err(JournalError::Refused)?;
        let (prepared, more) = prepared.ok_or(JournalError::NoSpace)?;
        self.commit(device, prepared)?;
        Ok(more)
    }

    /// Returns `None` if no allocation group can spare a block for the extent list.
    fn prepare_punch(
        &self, device: &impl BlockReader, head: LogHead, range: FileRange,
    ) -> Result<Option<(PreparedWrite, bool)>, Error> {
        let FileRange { inode, offset, length, permissions, time } = range;
        let mut file = self.open_file(device, inode, permissions, time)?;
        let mut space = Space::new(&self.superblock, device);
        let block_size = u64::from(self.superblock.block_size);
        let end = offset.checked_add(length).filter(|end| *end <= i64::MAX as u64).ok_or(Error::Unsupported)?;
        let whole = offset.div_ceil(block_size)..end / block_size;
        let mut fork = None;
        if let Some((index, removed)) = first_mapped(&file.extents, &whole) {
            remove_blocks(&mut file.extents, index, &removed);
            file.change_blocks(-i64::from(removed.blocks))?;
            // The list can need a new block. It must not get one that the file uses until the commit.
            fork = file.store_extents(&mut space)?;
            if fork.is_none() { return Ok(None); }
            space.free(inode, &removed)?;
        }
        let more = first_mapped(&file.extents, &whole).is_some();
        let mut data = Vec::new();
        if !more {
            let first_end = offset.next_multiple_of(block_size).min(end);
            let last_start = first_end.max(end - end % block_size);
            for bytes in [offset..first_end, last_start..end] { data.extend(self.cleared_bytes(device, &file.extents, bytes)?); }
        }
        let prepared = self.prepare_file(device, head, &file, space, fork.as_ref(), permissions, time)?;
        Ok(Some((PreparedWrite { data, ..prepared }, more)))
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
            let mut space = Space::new(&self.superblock, device);
            let mut removed = file.extents.iter().filter_map(|extent| part_after(extent, end)).peekable();
            if removed.peek().is_none() { return Ok(()); }
            for extent in removed { space.free(resize.inode, &extent)?; }
            for block in file.tree.blocks() { space.free_tree_block(resize.inode, block)?; }
            Ok(())
        };
        check().map_err(JournalError::Refused)
    }

    fn prepare_resize(
        &self, device: &impl BlockReader, head: LogHead, resize: FileResize,
    ) -> Result<(PreparedWrite, bool), Error> {
        let FileResize { inode, size, permissions, time } = resize;
        if size > i64::MAX as u64 { return Err(Error::Unsupported); }
        let mut file = self.open_file(device, inode, permissions, time)?;
        let mut space = Space::new(&self.superblock, device);
        let old_size = file.node.size;
        let block_size = u64::from(self.superblock.block_size);
        let end = size.div_ceil(block_size);
        let mut data = Vec::new();
        let mut fork = None;
        if size > old_size {
            if exposes_old_blocks(&file.extents, old_size.div_ceil(block_size), end) { return Err(Error::Unsupported); }
            data.extend(self.cleared_bytes(device, &file.extents, old_size..old_size.next_multiple_of(block_size))?);
        } else if let Some(last) = file.extents.last_mut() && let Some(removed) = part_after(last, end) {
            last.blocks -= removed.blocks;
            if last.blocks == 0 { file.extents.pop(); }
            space.free(inode, &removed)?;
            file.change_blocks(-i64::from(removed.blocks))?;
            // A shorter list needs no new blocks.
            fork = Some(file.store_extents(&mut space)?.ok_or(Error::Corrupt)?);
        }
        file.raw[56..64].copy_from_slice(&size.to_be_bytes());
        let prepared = self.prepare_file(device, head, &file, space, fork.as_ref(), permissions, time)?;
        let more = size <= old_size && file.extents.last().is_some_and(|last| part_after(last, end).is_some());
        Ok((PreparedWrite { data, ..prepared }, more))
    }

    /// Prepares the transaction that stores a changed file and the space that it uses.
    #[expect(clippy::too_many_arguments, reason = "the callers pass the state of the update they plan")]
    fn prepare_file<D: BlockReader>(
        &self, device: &D, head: LogHead, file: &OpenFile, space: Space<'_, D>, fork: Option<&Fork>, permissions: u16, time: Timestamp,
    ) -> Result<PreparedWrite, Error> {
        let mut buffers = space.into_buffers()?;
        buffers.extend(file.tree.buffers(&self.superblock)?);
        let inode = file.node.number;
        let core = self.log_dinode(&file.raw, inode, file.node.mode & 0xf000 | permissions, time, time)?;
        let update = InodeUpdate { number: inode, home: file.home, old: &file.old, core, fork };
        let free_blocks = (self.superblock.free_blocks + be64(&file.old, 64)?).checked_sub(be64(&file.raw, 64)?).ok_or(Error::Corrupt)?;
        Ok(PreparedWrite { free_blocks, data: Vec::new(), publication: self.prepare_transaction(device, head, &buffers, update)? })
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
        let old = device.read_at(home, usize::from(superblock.inode_size)).ok_or(Error::Io)?;
        // Moving extents back into an inode of several sectors changes more than one of them, which a transaction refuses.
        if node.format == BTREE_FORMAT && old.len() != SECTOR { return Err(Error::Unsupported); }
        if node.mode & 0xf000 != 0x8000 || !matches!(node.format, EXTENTS_FORMAT | BTREE_FORMAT)
            || be16(&old, 90)? & (REALTIME | IMMUTABLE | APPEND_ONLY | EXTENT_SIZE_HINT) != 0
            || be64(&old, 120)? & (SHARED_EXTENTS | COW_EXTENT_SIZE_HINT) != 0
            || permissions & !0o7777 != 0 || time.nanoseconds >= 1_000_000_000 {
            return Err(Error::Unsupported);
        }
        let (extents, tree) = ExtentTree::read(superblock, device, &node)?;
        Ok(OpenFile { home, node, raw: old.clone(), old, extents, tree })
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
        if block_start > size { sectors.extend(self.cleared_bytes(device, extents, size..size.next_multiple_of(block_size))?); }
        Ok(sectors)
    }

    /// Returns the sectors of a range within one block with zeroes in the range, or `None` if it already reads as zeroes.
    fn cleared_bytes(
        &self, device: &impl BlockReader, extents: &[Extent], range: Range<u64>,
    ) -> Result<Option<(u64, Vec<u8>)>, Error> {
        if range.is_empty() { return Ok(None); }
        let block_size = u64::from(self.superblock.block_size);
        let block = range.start / block_size;
        let Some((_, mapped)) = first_mapped(extents, &(block..block + 1)).filter(|(_, mapped)| !mapped.unwritten) else { return Ok(None) };
        let sector = SECTOR as u64;
        let start = range.start / sector * sector;
        let position = self.superblock.fsb_offset(mapped.physical)? + start % block_size;
        let mut bytes = device.read_at(position, (range.end.next_multiple_of(sector) - start) as usize).ok_or(Error::Io)?;
        bytes[(range.start - start) as usize..(range.end - start) as usize].fill(0);
        Ok(Some((position, bytes)))
    }
}

impl OpenFile {
    /// Allocates blocks for the start of a hole, or returns `None` if no group can spare one.
    fn fill_hole(&mut self, space: &mut Space<'_, impl BlockReader>, hole: &Hole, kind: NewBlocks) -> Result<Option<Extent>, Error> {
        let goal = hole.index.checked_sub(1).map(|index| self.extents[index])
            .filter(|extent| extent.logical + u64::from(extent.blocks) == hole.logical)
            .map(|extent| extent.physical + u64::from(extent.blocks));
        let blocks = hole.blocks.min(u64::from(MAX_EXTENT_BLOCKS)) as u32;
        let request = Request { inode: self.node.number, logical: hole.logical, blocks, unwritten: matches!(kind, NewBlocks::Unwritten), goal };
        let Some(extent) = space.allocate(&request)? else { return Ok(None) };
        insert_extent(&mut self.extents, hole.index, extent);
        self.change_blocks(i64::from(extent.blocks))?;
        Ok(Some(extent))
    }

    /// Stores the extents in the inode and its tree, and returns the new data fork or `None` if the volume is full.
    fn store_extents(&mut self, space: &mut Space<'_, impl BlockReader>) -> Result<Option<Fork>, Error> {
        let old = self.tree.blocks().count() as i64;
        let Some(fork) = self.tree.update(&self.extents, space)? else { return Ok(None) };
        self.change_blocks(self.tree.blocks().count() as i64 - old)?;
        self.raw[5] = fork.format;
        let count = self.extents.len() as u64;
        if be64(&self.raw, 120)? & LARGE_EXTENT_COUNTS != 0 { self.raw[24..32].copy_from_slice(&count.to_be_bytes()); }
        else { self.raw[76..80].copy_from_slice(&(count as u32).to_be_bytes()); }
        Ok(Some(fork))
    }

    /// Changes the number of blocks that the file uses, with those of its tree.
    fn change_blocks(&mut self, change: i64) -> Result<(), Error> {
        let blocks = be64(&self.raw, 64)?.checked_add_signed(change).ok_or(Error::Corrupt)?;
        self.raw[64..72].copy_from_slice(&blocks.to_be_bytes());
        Ok(())
    }
}

/// Returns the part of an extent that lies after the first `end` blocks of its file.
fn part_after(extent: &Extent, end: u64) -> Option<Extent> {
    let kept = end.saturating_sub(extent.logical);
    (kept < u64::from(extent.blocks)).then(|| Extent {
        logical: extent.logical + kept, physical: extent.physical + kept, blocks: extent.blocks - kept as u32, ..*extent
    })
}

/// Returns the first part of an extent in a range of file blocks, and the extent's position in the list.
fn first_mapped(extents: &[Extent], range: &Range<u64>) -> Option<(usize, Extent)> {
    let index = extents.partition_point(|extent| extent.logical + u64::from(extent.blocks) <= range.start);
    let part = part_after(extents.get(index)?, range.start).filter(|part| part.logical < range.end)?;
    Some((index, Extent { blocks: u64::from(part.blocks).min(range.end - part.logical) as u32, ..part }))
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
