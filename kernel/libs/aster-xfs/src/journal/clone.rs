// SPDX-License-Identifier: MPL-2.0

//! Files that share the blocks of others.

use alloc::vec::Vec;
use core::ops::Range;

use super::{
    AttributeChange, InodeUpdate, Journal, JournalError,
    write::{OpenFile, PreparedWrite, SHARED_EXTENTS, first_mapped},
};
use crate::{BlockReader, Error, Extent, SectorDevice, Timestamp, be64, log::LogHead, space::{Space, SpaceUpdate}};

/// How many runs of blocks one transaction replaces, which keeps it small compared with the log.
const MAX_RUNS: usize = 32;

/// A regular file that gets the contents of another one.
#[derive(Clone, Copy, Debug)]
pub struct FileClone {
    pub source: u64,
    pub destination: u64,
    /// The destination's permission bits after the change.
    pub permissions: u16,
    /// The destination's new modification and change time.
    pub time: Timestamp,
}

/// The first blocks that two files map in different ways.
struct Difference {
    logical: u64,
    /// The written blocks of the source.
    new: Option<Extent>,
    /// The blocks of the destination.
    old: Option<Extent>,
    blocks: u64,
}

impl Journal {
    /// Durably makes a file share more blocks of another one, up to the end of the source.
    ///
    /// A call replaces a limited number of extents, so callers must repeat it
    /// until it returns `false`. Holes and unwritten blocks of the source become
    /// holes. The destination grows with the calls but never shrinks, and its
    /// blocks after the end of the source stay. After a crash, each of its blocks
    /// has the old or the new contents.
    ///
    /// # Errors
    /// Returns `NoSpace` if the extent list needs a new block that no group can
    /// spare, `Refused` for unsupported files and layouts and for a longer
    /// destination if the source ends within a block, `ShutDown` after an earlier
    /// failure, `Interrupted` when the transaction's publication fails, and
    /// `DataFailed` if a write before the transaction failed.
    pub fn clone_file(&mut self, device: &mut impl SectorDevice, clone: FileClone) -> Result<bool, JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        let prepared = self.prepare_clone(device, head, clone).map_err(JournalError::Refused)?;
        let (prepared, more) = prepared.ok_or(JournalError::NoSpace)?;
        self.commit(device, prepared)?;
        Ok(more)
    }

    /// Returns `None` if no allocation group can spare a block for the extent list.
    fn prepare_clone(
        &self, device: &impl BlockReader, head: LogHead, clone: FileClone,
    ) -> Result<Option<(PreparedWrite, bool)>, Error> {
        let FileClone { source, destination, permissions, time } = clone;
        if !self.superblock.reflink || source == destination { return Err(Error::Unsupported); }
        let source = self.open_file(device, source, 0, time)?;
        let mut file = self.open_file(device, destination, permissions, time)?;
        let block_size = u64::from(self.superblock.block_size);
        let (size, old_size) = (source.node.size, file.node.size);
        // The rest of the source's last block must not replace contents of the destination.
        if size < old_size && size % block_size != 0 { return Err(Error::Unsupported); }
        let end = size.div_ceil(block_size);
        let mut difference = Difference::first(&source.extents, &file.extents, 0..end);
        if difference.is_some() && !source.shares_blocks()? {
            return Ok(Some((self.mark_shared(device, head, source)?, true)));
        }
        let mut space = Space::new(&self.superblock, device);
        let mut same_end = 0;
        for _ in 0..MAX_RUNS {
            let Some(found) = difference else { break };
            same_end = file.adopt(&mut space, &source, found)?;
            difference = Difference::first(&source.extents, &file.extents, same_end..end);
        }
        let more = difference.is_some();
        if !file.store_extents(&mut space)? { return Ok(None); }
        let copied = if more { (same_end * block_size).min(size) } else { size };
        file.raw[56..64].copy_from_slice(&old_size.max(copied).to_be_bytes());
        Ok(Some((self.prepare_file(device, head, file, space, permissions, time)?, more)))
    }

    /// Durably frees the blocks that Linux allocated for copies that a crash interrupted. No program may use the volume yet.
    ///
    /// Blocks that the journal cannot free stay as they are.
    ///
    /// # Errors
    /// Returns `Refused` for invalid metadata or failed reads, `ShutDown` after
    /// an earlier failure, and `Interrupted` when a transaction's publication
    /// fails. Except after a corruption, the next mount can free the rest.
    pub fn free_unfinished_copies(&mut self, device: &mut impl SectorDevice) -> Result<(), JournalError> {
        for copy in self.superblock.unfinished_copies(device)? {
            let head = self.head.ok_or(JournalError::ShutDown)?;
            match self.prepare_free(device, head, &copy) {
                Ok(prepared) => self.commit(device, prepared)?,
                Err(Error::Unsupported) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    /// Prepares the transaction that frees the blocks of one unfinished copy.
    fn prepare_free(&self, device: &impl BlockReader, head: LogHead, copy: &Extent) -> Result<PreparedWrite, Error> {
        let mut space = Space::new(&self.superblock, device);
        space.free_unfinished_copy(copy)?;
        let SpaceUpdate { buffers, freed_blocks } = space.into_update()?;
        let free_blocks = self.superblock.free_blocks.checked_add_signed(freed_blocks).ok_or(Error::Corrupt)?;
        let publication = self.prepare_transaction(device, head, &buffers, &[])?;
        Ok(PreparedWrite { free_blocks, data: Vec::new(), publication, directories: Vec::new() })
    }

    /// Prepares the transaction that tells readers of a file's inode to look for other owners of its blocks.
    fn mark_shared(&self, device: &impl BlockReader, head: LogHead, file: OpenFile) -> Result<PreparedWrite, Error> {
        let mut raw = file.raw;
        mark_shared(&mut raw)?;
        let core = self.log_dinode(&raw, file.node.number, AttributeChange::default())?;
        let update = InodeUpdate { number: file.node.number, home: file.home, old: file.old, core, forks: Vec::new(), next_deleted: None };
        let publication = self.prepare_transaction(device, head, &[], &[update])?;
        Ok(PreparedWrite { free_blocks: self.superblock.free_blocks, data: Vec::new(), publication, directories: Vec::new() })
    }
}

impl OpenFile {
    /// Maps blocks as another file does and returns the first file block after them.
    ///
    /// Stops where the number of owners changes.
    fn adopt(&mut self, space: &mut Space<'_, impl BlockReader>, source: &Self, difference: Difference) -> Result<u64, Error> {
        let Difference { logical, new, old, mut blocks } = difference;
        for extent in new.iter().chain(&old) { blocks = blocks.min(u64::from(space.first_run(extent)?.0.blocks)); }
        if let (Some(new), Some(old)) = (new, old) {
            // Freeing some of the new blocks would change their number of owners.
            blocks = blocks.min(new.physical.abs_diff(old.physical));
            if blocks == 0 { return Err(Error::Corrupt); }
        }
        let shortened = |extent: Extent| Extent { blocks: u64::from(extent.blocks).min(blocks) as u32, ..extent };
        if let Some(old) = old.map(shortened) {
            let (index, _) = first_mapped(&self.extents, &(logical..logical + 1)).ok_or(Error::Corrupt)?;
            self.remove(index, &old);
            self.free_removed(space, &old)?;
        }
        if let Some(new) = new.map(shortened) {
            space.share(source.node.number, self.node.number, &new)?;
            let index = self.extents.partition_point(|extent| extent.logical < logical);
            self.insert(index, new);
            self.change_blocks(i64::from(new.blocks))?;
            mark_shared(&mut self.raw)?;
        }
        Ok(logical + blocks)
    }
}

impl Difference {
    /// Compares a range of blocks of two files.
    fn first(source: &[Extent], destination: &[Extent], range: Range<u64>) -> Option<Self> {
        let Range { start: mut logical, end } = range;
        while logical < end {
            let [(new, new_blocks), (old, old_blocks)] = [source, destination].map(|extents| match first_mapped(extents, &(logical..end)) {
                Some((_, extent)) if extent.logical == logical => (Some(extent), u64::from(extent.blocks)),
                Some((_, extent)) => (None, extent.logical - logical),
                None => (None, end - logical),
            });
            let new = new.filter(|new| !new.unwritten);
            let blocks = new_blocks.min(old_blocks);
            let place = |extent: Extent| (extent.physical, extent.unwritten);
            if new.map(place) != old.map(place) { return Some(Self { logical, new, old, blocks }); }
            logical += blocks;
        }
        None
    }
}

fn mark_shared(raw: &mut [u8]) -> Result<(), Error> {
    let flags = be64(raw, 120)? | SHARED_EXTENTS;
    raw[120..128].copy_from_slice(&flags.to_be_bytes());
    Ok(())
}
