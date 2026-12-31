// SPDX-License-Identifier: MPL-2.0

//! Synchronous writes to regular files, changes of their size, preallocation and holes.

use alloc::{vec, vec::Vec};
use core::ops::Range;

use super::{
    AttributeChange, InodeUpdate, Journal, JournalError, LARGE_EXTENT_COUNTS, Publication, SECTOR,
    extent_tree::{BTREE_FORMAT, EXTENTS_FORMAT, ExtentTree, Fork},
};
use crate::{
    BlockReader, Error, Extent, Inode, SectorDevice, Superblock, Timestamp, be16, be64, directory::BlockDirectory,
    log::LogHead,
    space::{Request, Space, SpaceUpdate},
};

pub(super) const REALTIME: u16 = 1;
/// Tells Linux to keep blocks after the end of the file.
const PREALLOCATED: u16 = 2;
pub(super) const IMMUTABLE: u16 = 8;
pub(super) const APPEND_ONLY: u16 = 0x10;
const EXTENT_SIZE_HINT: u16 = 0x800;
pub(super) const SHARED_EXTENTS: u64 = 2;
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
pub(super) struct OpenFile {
    pub(super) home: u64,
    pub(super) node: Inode,
    /// The inode on disk.
    pub(super) old: Vec<u8>,
    /// The inode with changes that are not on disk.
    pub(super) raw: Vec<u8>,
    pub(super) extents: Vec<Extent>,
    pub(super) tree: ExtentTree,
    /// Whether `extents` differs from the list on disk.
    pub(super) has_new_extents: bool,
    /// The new data fork, once the new extents are stored.
    pub(super) fork: Option<Fork>,
}

pub(super) struct PreparedWrite {
    /// The volume's free blocks after the write.
    pub(super) free_blocks: u64,
    /// Whole sectors to write before the transaction.
    pub(super) data: Vec<(u64, Vec<u8>)>,
    pub(super) publication: Publication,
    /// The entries of the changed directories.
    pub(super) directories: Vec<BlockDirectory>,
}

/// Whether file data goes to new blocks before they become part of the file.
pub(super) enum NewBlocks { Written, Unwritten }

/// What the blocks that receive file data hold before a write.
enum OldContents {
    /// The file's current contents.
    Current,
    /// Nothing of the file, whose current contents are in other blocks.
    Elsewhere(u64),
    /// Nothing of the file, which has no contents there.
    Missing,
}

/// Bytes in a written block that must become zeroes.
struct StaleBytes {
    block: Extent,
    /// Whether the block has other owners on the disk.
    is_shared: bool,
    /// The whole block.
    contents: Vec<u8>,
    /// Where the bytes are in the block.
    range: Range<usize>,
}

/// Blocks that no extent of a file maps.
pub(super) struct Hole {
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

        // The mapped blocks from the start of the write on, as far as they are alike.
        let mapped = match first_mapped(&file.extents, &(block..u64::MAX)).filter(|(_, run)| run.logical == block) {
            Some((_, run)) => Some(file.first_run(&mut space, &run)?),
            None => None,
        };
        let mut sectors = Vec::new();
        // The bytes after the old end become readable.
        if block * block_size > size && let Some(stale) = file.stale_bytes(superblock, device, &mut space, &(size..size.next_multiple_of(block_size)))? {
            // One transaction replaces shared blocks in one place only. Just an interrupted truncate leaves blocks for a second one.
            if stale.is_shared && mapped.is_some_and(|(_, is_shared)| is_shared) { return Err(Error::Unsupported); }
            let Some(cleared) = file.clear(superblock, &mut space, stale)? else { return Ok(None) };
            sectors.push(cleared);
        }
        let shortened = |run: Extent| Extent { blocks: u64::from(run.blocks).min(wanted_blocks) as u32, ..run };
        let (run, old) = match mapped {
            Some((run, true)) => {
                let old = if run.unwritten { OldContents::Missing } else { OldContents::Elsewhere(run.physical) };
                let Some(run) = file.unshare(&mut space, &shortened(run))? else { return Ok(None) };
                (run, old)
            }
            Some((run, false)) if !run.unwritten => (run, OldContents::Current),
            Some((run, false)) => {
                let run = Extent { unwritten: false, ..shortened(run) };
                space.mark_written(inode, &run)?;
                file.replace(&run);
                (run, OldContents::Missing)
            }
            None => {
                let hole = first_hole(&file.extents, block, block + wanted_blocks).ok_or(Error::Corrupt)?;
                let Some(run) = file.fill_hole(&mut space, &hole, NewBlocks::Written)? else { return Ok(None) };
                (run, OldContents::Missing)
            }
        };
        let length = wanted.min(u64::from(run.blocks) * block_size - within);
        let end = offset + length;
        sectors.push(self.file_sectors(device, size, run.physical, &old, offset, &data[..length as usize])?);
        if !file.store_extents(&mut space)? { return Ok(None); }
        file.raw[56..64].copy_from_slice(&size.max(end).to_be_bytes());
        let prepared = self.prepare_file(device, head, file, space, permissions, time)?;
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
        if let Some(hole) = first_hole(&file.extents, first, end)
            && file.fill_hole(&mut space, &hole, NewBlocks::Unwritten)?.is_none() { return Ok(None); }
        if !file.store_extents(&mut space)? { return Ok(None); }
        let more = first_hole(&file.extents, first, end).is_some();
        Ok(Some((self.prepare_file(device, head, file, space, permissions, time)?, more)))
    }

    /// Durably makes a range of a regular file read as zeroes and frees the blocks that it covers.
    ///
    /// The size stays the same. A call frees at most one extent, the first,
    /// and returns whether others are left, so callers must repeat the call
    /// until it returns `false`. The bytes in blocks that the range covers only
    /// partly are cleared after that: a shared block is replaced in a call of its
    /// own, and the last call clears the others in place. A crash can leave any
    /// of their sectors old or zero.
    ///
    /// # Errors
    /// Returns `NoSpace` if the extent list or bytes in a shared block need a
    /// new block that no group can spare, `DataFailed` if clearing the bytes
    /// failed, `Refused` for unsupported files and layouts, `ShutDown` after an
    /// earlier failure, and `Interrupted` when the transaction's publication
    /// fails.
    pub fn punch(&mut self, device: &mut impl SectorDevice, range: FileRange) -> Result<bool, JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        let prepared = self.prepare_punch(device, head, range).map_err(JournalError::Refused)?;
        let (prepared, more) = prepared.ok_or(JournalError::NoSpace)?;
        self.commit(device, prepared)?;
        Ok(more)
    }

    /// Returns `None` if no allocation group can spare a block for the extent list or to replace a shared one.
    fn prepare_punch(
        &self, device: &impl BlockReader, head: LogHead, range: FileRange,
    ) -> Result<Option<(PreparedWrite, bool)>, Error> {
        let FileRange { inode, offset, length, permissions, time } = range;
        let superblock = &self.superblock;
        let mut file = self.open_file(device, inode, permissions, time)?;
        let mut space = Space::new(superblock, device);
        let block_size = u64::from(superblock.block_size);
        let end = offset.checked_add(length).filter(|end| *end <= i64::MAX as u64).ok_or(Error::Unsupported)?;
        let whole = offset.div_ceil(block_size)..end / block_size;
        let first_end = offset.next_multiple_of(block_size).min(end);
        let last_start = first_end.max(end - end % block_size);
        let mut edges = Vec::new();
        for bytes in [offset..first_end, last_start..end] { edges.extend(file.stale_bytes(superblock, device, &mut space, &bytes)?); }
        let mut data = Vec::new();
        // A file can map a block twice. At most one owner of a block goes in each transaction, so that no block that is
        // shared until the commit changes in place.
        let mut removed = None;
        if let Some((index, mapped)) = first_mapped(&file.extents, &whole) {
            let (run, is_shared) = file.first_run(&mut space, &mapped)?;
            file.remove(index, &run);
            file.change_blocks(-i64::from(run.blocks))?;
            if is_shared { space.free(inode, &run)?; } else { removed = Some(run); }
        } else if let Some(index) = edges.iter().position(|edge| edge.is_shared) {
            let Some(cleared) = file.clear(superblock, &mut space, edges.remove(index))? else { return Ok(None) };
            data.push(cleared);
        }
        let more = first_mapped(&file.extents, &whole).is_some() || edges.iter().any(|edge| edge.is_shared);
        if !more {
            for edge in edges { data.extend(file.clear(superblock, &mut space, edge)?); }
        }
        if !file.store_extents(&mut space)? { return Ok(None); }
        // New blocks must not be those that the file uses until the commit, so this comes last.
        if let Some(removed) = removed { space.free(inode, &removed)?; }
        let prepared = self.prepare_file(device, head, file, space, permissions, time)?;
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
    /// Returns `NoSpace` if the file shares its last block and no group can
    /// spare one, `DataFailed` if clearing the bytes after the old end failed,
    /// `Refused` for unsupported files and layouts, `ShutDown` after an
    /// earlier failure, and `Interrupted` when the transaction's publication
    /// fails.
    pub fn resize(&mut self, device: &mut impl SectorDevice, resize: FileResize) -> Result<bool, JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        let prepared = self.prepare_resize(device, head, resize).map_err(JournalError::Refused)?;
        let (prepared, more) = prepared.ok_or(JournalError::NoSpace)?;
        self.commit(device, prepared)?;
        Ok(more)
    }

    /// Checks, without writing, that a resize can free all blocks after the new end.
    ///
    /// Without this check, [`Journal::resize`] can be refused after it already changed the size.
    ///
    /// # Errors
    /// Returns `NoSpace` if the file shares its last block and no group can spare one, `Refused` for unsupported files
    /// and layouts, and `ShutDown` after an earlier failure.
    pub fn check_resize(&self, device: &impl BlockReader, resize: FileResize) -> Result<(), JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        if self.prepare_resize(device, head, resize).map_err(JournalError::Refused)?.is_none() { return Err(JournalError::NoSpace); }
        let check = || {
            let end = resize.size.div_ceil(u64::from(self.superblock.block_size));
            let file = self.open_file(device, resize.inode, resize.permissions, resize.time)?;
            if resize.size > file.node.size { return Ok(()); }
            self.free_all_after(&mut Space::new(&self.superblock, device), &file, end)
        };
        check().map_err(JournalError::Refused)
    }

    /// Frees all blocks of a file after the first `end`, and those of its tree if there are any.
    pub(super) fn free_all_after(&self, space: &mut Space<'_, impl BlockReader>, file: &OpenFile, end: u64) -> Result<(), Error> {
        let inode = file.node.number;
        let mut removed = file.extents.iter().filter_map(|extent| part_after(extent, end)).peekable();
        if removed.peek().is_none() { return Ok(()); }
        for extent in removed {
            let mut rest = Some(extent);
            while let Some(part) = rest {
                let (run, _) = space.first_run(&part)?;
                space.free(inode, &run)?;
                rest = part_after(&part, run.logical + u64::from(run.blocks));
            }
        }
        for block in file.tree.blocks() { space.free_tree_block(inode, block)?; }
        Ok(())
    }

    /// Returns `None` if no allocation group can spare a block to replace a shared one.
    fn prepare_resize(
        &self, device: &impl BlockReader, head: LogHead, resize: FileResize,
    ) -> Result<Option<(PreparedWrite, bool)>, Error> {
        let FileResize { inode, size, permissions, time } = resize;
        if size > i64::MAX as u64 { return Err(Error::Unsupported); }
        let mut file = self.open_file(device, inode, permissions, time)?;
        let mut space = Space::new(&self.superblock, device);
        let old_size = file.node.size;
        let block_size = u64::from(self.superblock.block_size);
        let end = size.div_ceil(block_size);
        let mut data = Vec::new();
        if size > old_size {
            if exposes_old_blocks(&file.extents, old_size.div_ceil(block_size), end) { return Err(Error::Unsupported); }
            if let Some(stale) = file.stale_bytes(&self.superblock, device, &mut space, &(old_size..old_size.next_multiple_of(block_size)))? {
                let Some(cleared) = file.clear(&self.superblock, &mut space, stale)? else { return Ok(None) };
                data.push(cleared);
            }
        } else { file.free_last(&mut space, end)?; }
        if !file.store_extents(&mut space)? { return Ok(None); }
        file.raw[56..64].copy_from_slice(&size.to_be_bytes());
        let more = size <= old_size && file.extents.last().is_some_and(|last| part_after(last, end).is_some());
        let prepared = self.prepare_file(device, head, file, space, permissions, time)?;
        Ok(Some((PreparedWrite { data, ..prepared }, more)))
    }

    /// Prepares the transaction that stores a changed file and the space that it uses.
    pub(super) fn prepare_file<D: BlockReader>(
        &self, device: &D, head: LogHead, file: OpenFile, space: Space<'_, D>, permissions: u16, time: Timestamp,
    ) -> Result<PreparedWrite, Error> {
        let SpaceUpdate { mut buffers, freed_blocks } = space.into_update()?;
        buffers.extend(file.tree.buffers(&self.superblock)?);
        let inode = file.node.number;
        let core = self.log_dinode(&file.raw, inode, AttributeChange {
            permissions: Some(permissions), mtime: Some(time), ctime: Some(time), ..Default::default()
        })?;
        let update = InodeUpdate { number: inode, home: file.home, old: file.old, core, forks: file.fork.into_iter().collect(), next_deleted: None };
        let free_blocks = self.superblock.free_blocks.checked_add_signed(freed_blocks).ok_or(Error::Corrupt)?;
        Ok(PreparedWrite { free_blocks, data: Vec::new(), publication: self.prepare_transaction(device, head, &buffers, &[update])?, directories: Vec::new() })
    }

    /// Writes the data and then commits the transaction that makes it part of the file.
    pub(super) fn commit(&mut self, device: &mut impl SectorDevice, prepared: PreparedWrite) -> Result<(), JournalError> {
        for (offset, bytes) in &prepared.data {
            device.write_sectors(*offset, bytes).map_err(|_| JournalError::DataFailed)?;
        }
        for (offset, sector) in &prepared.publication.unused {
            device.write_sector(*offset, sector).map_err(|_| JournalError::DataFailed)?;
        }
        if !prepared.data.is_empty() || !prepared.publication.unused.is_empty() { device.flush().map_err(|_| JournalError::DataFailed)?; }
        self.publish(device, prepared.publication)?;
        self.superblock.free_blocks = prepared.free_blocks;
        self.keep_known(prepared.directories);
        Ok(())
    }

    /// Returns an inode with its place on the device and its contents there.
    pub(super) fn read_file(&self, device: &impl BlockReader, inode: u64) -> Result<(Inode, u64, Vec<u8>), Error> {
        let home = self.superblock.inode_offset(inode)?;
        let node = self.superblock.read_inode(device, inode)?;
        Ok((node, home, device.read_at(home, usize::from(self.superblock.inode_size)).ok_or(Error::Io)?))
    }

    /// Reads a file and refuses those that a write or a resize cannot handle.
    pub(super) fn open_file(&self, device: &impl BlockReader, inode: u64, permissions: u16, time: Timestamp) -> Result<OpenFile, Error> {
        let superblock = &self.superblock;
        let (node, home, old) = self.read_file(device, inode)?;
        // Moving extents back into an inode of several sectors changes more than one of them, which a transaction refuses.
        if node.format == BTREE_FORMAT && old.len() != SECTOR { return Err(Error::Unsupported); }
        if node.mode & 0xf000 != 0x8000 || !matches!(node.format, EXTENTS_FORMAT | BTREE_FORMAT)
            || be16(&old, 90)? & (REALTIME | IMMUTABLE | APPEND_ONLY | EXTENT_SIZE_HINT) != 0
            || be64(&old, 120)? & COW_EXTENT_SIZE_HINT != 0
            || permissions & !0o7777 != 0 || time.nanoseconds >= 1_000_000_000 {
            return Err(Error::Unsupported);
        }
        let (extents, tree) = ExtentTree::read(superblock, device, &node)?;
        Ok(OpenFile { home, node, raw: old.clone(), old, extents, tree, has_new_extents: false, fork: None })
    }

    /// Builds the data sectors of a write, with zeroes where the file has none.
    ///
    /// Blocks can hold leftover bytes after the end of the file. A write
    /// that grows the file clears those that become readable.
    fn file_sectors(
        &self, device: &impl BlockReader, size: u64, physical: u64, old: &OldContents, offset: u64, data: &[u8],
    ) -> Result<(u64, Vec<u8>), Error> {
        let block_size = u64::from(self.superblock.block_size);
        let end = offset + data.len() as u64;
        let block_start = offset - offset % block_size;
        let blocks_end = end.next_multiple_of(block_size);
        let first_stale = size.max(block_start);
        let (start, stop) = match old {
            OldContents::Current => {
                let sector = SECTOR as u64;
                (offset.min(first_stale) / sector * sector, if end > size { blocks_end } else { end.next_multiple_of(sector) })
            }
            OldContents::Elsewhere(_) | OldContents::Missing => (block_start, blocks_end),
        };
        let source = match old {
            OldContents::Current => Some(physical),
            OldContents::Elsewhere(source) => Some(*source),
            OldContents::Missing => None,
        };
        let mut bytes = vec![0; (stop - start) as usize];
        if let Some(source) = source {
            let source = self.superblock.fsb_offset(source)? + (start - block_start);
            // Only the ends can keep old contents.
            for kept in [start..offset.next_multiple_of(SECTOR as u64), end / SECTOR as u64 * SECTOR as u64..stop] {
                if kept.is_empty() { continue; }
                let part = (kept.start - start) as usize..(kept.end - start) as usize;
                bytes[part.clone()].copy_from_slice(&device.read_at(source + part.start as u64, part.len()).ok_or(Error::Io)?);
            }
        }
        if first_stale < stop { bytes[(first_stale.max(start) - start) as usize..].fill(0); }
        bytes[(offset - start) as usize..][..data.len()].copy_from_slice(data);
        Ok((self.superblock.fsb_offset(physical)? + (start - block_start), bytes))
    }
}

impl OpenFile {
    /// Allocates blocks for the start of a hole, or returns `None` if no group can spare one.
    pub(super) fn fill_hole(&mut self, space: &mut Space<'_, impl BlockReader>, hole: &Hole, kind: NewBlocks) -> Result<Option<Extent>, Error> {
        let blocks = hole.blocks.min(u64::from(MAX_EXTENT_BLOCKS)) as u32;
        let Some(extent) = space.allocate(&self.request(hole.logical, blocks, kind))? else { return Ok(None) };
        self.insert(hole.index, extent);
        self.change_blocks(i64::from(extent.blocks))?;
        Ok(Some(extent))
    }

    /// Asks for blocks that continue those before `logical`.
    fn request(&self, logical: u64, blocks: u32, kind: NewBlocks) -> Request {
        let unwritten = matches!(kind, NewBlocks::Unwritten);
        let before = first_mapped(&self.extents, &(logical.saturating_sub(1)..logical));
        Request { inode: self.node.number, logical, blocks, unwritten, goal: before.map(|(_, before)| before.physical + 1) }
    }

    /// Replaces shared blocks with new ones, or returns `None` if no group can spare one.
    ///
    /// The new blocks can be fewer. The caller must fill them before the commit.
    fn unshare(&mut self, space: &mut Space<'_, impl BlockReader>, shared: &Extent) -> Result<Option<Extent>, Error> {
        let Some(new) = space.allocate(&self.request(shared.logical, shared.blocks, NewBlocks::Written))? else { return Ok(None) };
        let old = Extent { blocks: new.blocks, ..*shared };
        space.free(self.node.number, &old)?;
        self.replace(&new);
        Ok(Some(new))
    }

    /// Finds bytes in a range within one block that do not read as zeroes.
    fn stale_bytes(
        &self, superblock: &Superblock, device: &impl BlockReader, space: &mut Space<'_, impl BlockReader>, range: &Range<u64>,
    ) -> Result<Option<StaleBytes>, Error> {
        let block_size = u64::from(superblock.block_size);
        let logical = range.start / block_size;
        let mapped = first_mapped(&self.extents, &(logical..logical + 1)).filter(|(_, block)| !block.unwritten && !range.is_empty());
        let Some((_, block)) = mapped else { return Ok(None) };
        let contents = device.read_at(superblock.fsb_offset(block.physical)?, block_size as usize).ok_or(Error::Io)?;
        let within = |offset: u64| (offset - logical * block_size) as usize;
        let range = within(range.start)..within(range.end);
        if contents[range.clone()].iter().all(|byte| *byte == 0) { return Ok(None); }
        Ok(Some(StaleBytes { block, contents, range, is_shared: self.first_run(space, &block)?.1 }))
    }

    /// Returns the sectors to write to clear bytes, or `None` if they need a new block and no group can spare one.
    fn clear(
        &mut self, superblock: &Superblock, space: &mut Space<'_, impl BlockReader>, stale: StaleBytes,
    ) -> Result<Option<(u64, Vec<u8>)>, Error> {
        let StaleBytes { block, is_shared, mut contents, range } = stale;
        contents[range.clone()].fill(0);
        if is_shared {
            let Some(new) = self.unshare(space, &block)? else { return Ok(None) };
            return Ok(Some((superblock.fsb_offset(new.physical)?, contents)));
        }
        let start = range.start / SECTOR * SECTOR;
        let sectors = contents[start..range.end.next_multiple_of(SECTOR)].to_vec();
        Ok(Some((superblock.fsb_offset(block.physical)? + start as u64, sectors)))
    }

    /// Returns the first blocks of an extent that have the same number of owners, and whether other files share them.
    fn first_run(&self, space: &mut Space<'_, impl BlockReader>, extent: &Extent) -> Result<(Extent, bool), Error> {
        if self.shares_blocks()? { space.first_run(extent) } else { Ok((*extent, false)) }
    }

    /// Frees the last blocks of the file that have the same number of owners, except its first `end` blocks.
    pub(super) fn free_last(&mut self, space: &mut Space<'_, impl BlockReader>, end: u64) -> Result<(), Error> {
        let Some(removed) = self.extents.last().and_then(|last| part_after(last, end)) else { return Ok(()) };
        let removed = self.last_run(space, &removed)?;
        self.remove(self.extents.len() - 1, &removed);
        self.free_removed(space, &removed)
    }

    /// Frees one block of the file.
    pub(super) fn free_block(&mut self, space: &mut Space<'_, impl BlockReader>, logical: u64) -> Result<(), Error> {
        let (index, block) = first_mapped(&self.extents, &(logical..logical + 1)).ok_or(Error::Corrupt)?;
        self.remove(index, &block);
        self.free_removed(space, &block)
    }

    pub(super) fn free_removed(&mut self, space: &mut Space<'_, impl BlockReader>, removed: &Extent) -> Result<(), Error> {
        space.free(self.node.number, removed)?;
        self.change_blocks(-i64::from(removed.blocks))
    }

    /// Returns the last blocks of an extent that have the same number of owners.
    fn last_run(&self, space: &mut Space<'_, impl BlockReader>, extent: &Extent) -> Result<Extent, Error> {
        if self.shares_blocks()? { space.last_run(extent) } else { Ok(*extent) }
    }

    /// Whether other files can share blocks of this one. Linux marks every such file.
    pub(super) fn shares_blocks(&self) -> Result<bool, Error> { Ok(be64(&self.raw, 120)? & SHARED_EXTENTS != 0) }

    /// Stores changed extents in the inode and its tree. Returns `false` if the tree cannot grow because the volume is full.
    pub(super) fn store_extents(&mut self, space: &mut Space<'_, impl BlockReader>) -> Result<bool, Error> {
        if !self.has_new_extents { return Ok(true); }
        let old = self.tree.blocks().count() as i64;
        let Some(fork) = self.tree.update(&self.extents, space)? else { return Ok(false) };
        self.change_blocks(self.tree.blocks().count() as i64 - old)?;
        self.raw[5] = fork.format;
        store_extent_count(&mut self.raw, self.extents.len() as u64)?;
        self.fork = Some(fork);
        Ok(true)
    }

    /// Removes blocks from the extent that maps them and returns their position in the list.
    pub(super) fn remove(&mut self, index: usize, removed: &Extent) -> usize {
        self.has_new_extents = true;
        remove_blocks(&mut self.extents, index, removed)
    }

    pub(super) fn insert(&mut self, index: usize, extent: Extent) {
        self.has_new_extents = true;
        insert_extent(&mut self.extents, index, extent);
    }

    /// Maps blocks of one extent in a new way.
    fn replace(&mut self, new: &Extent) {
        let index = self.extents.partition_point(|extent| extent.logical + u64::from(extent.blocks) <= new.logical);
        let index = self.remove(index, new);
        self.insert(index, *new);
    }

    /// Changes the number of blocks that the file uses, with those of its tree.
    pub(super) fn change_blocks(&mut self, change: i64) -> Result<(), Error> {
        let blocks = be64(&self.raw, 64)?.checked_add_signed(change).ok_or(Error::Corrupt)?;
        self.raw[64..72].copy_from_slice(&blocks.to_be_bytes());
        Ok(())
    }
}

/// Changes the number of extents that an inode records.
pub(super) fn store_extent_count(raw: &mut [u8], count: u64) -> Result<(), Error> {
    if be64(raw, 120)? & LARGE_EXTENT_COUNTS != 0 { raw[24..32].copy_from_slice(&count.to_be_bytes()); }
    else { raw[76..80].copy_from_slice(&(count as u32).to_be_bytes()); }
    Ok(())
}

/// Returns the part of an extent that lies after the first `end` blocks of its file.
fn part_after(extent: &Extent, end: u64) -> Option<Extent> {
    let kept = end.saturating_sub(extent.logical);
    (kept < u64::from(extent.blocks)).then(|| Extent {
        logical: extent.logical + kept, physical: extent.physical + kept, blocks: extent.blocks - kept as u32, ..*extent
    })
}

/// Returns the first part of an extent in a range of file blocks, and the extent's position in the list.
pub(super) fn first_mapped(extents: &[Extent], range: &Range<u64>) -> Option<(usize, Extent)> {
    let index = extents.partition_point(|extent| extent.logical + u64::from(extent.blocks) <= range.start);
    let part = part_after(extents.get(index)?, range.start).filter(|part| part.logical < range.end)?;
    Some((index, Extent { blocks: u64::from(part.blocks).min(range.end - part.logical) as u32, ..part }))
}

/// Returns the first blocks between `start` and `end` that no extent maps.
pub(super) fn first_hole(extents: &[Extent], mut start: u64, end: u64) -> Option<Hole> {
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
