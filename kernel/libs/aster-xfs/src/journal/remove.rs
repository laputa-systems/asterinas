// SPDX-License-Identifier: MPL-2.0

//! Removal of names, and of the files that have none left.

use alloc::{vec, vec::Vec};

use super::{
    AttributeChange, BIGTIME, InodeUpdate, Journal, JournalError, LARGE_EXTENT_COUNTS, LOCAL_FORMAT, SECTOR,
    extent_tree::{BTREE_FORMAT, EXTENTS_FORMAT, ExtentTree}, xattrs::ShortAttributes,
    write::{APPEND_ONLY, IMMUTABLE, OpenFile, PreparedWrite, REALTIME},
};
use crate::{
    BlockReader, Error, SectorDevice, Timestamp, be16, be32, be64,
    directory::ShortDirectory,
    log::{LogHead, NEXT_UNLINKED},
    space::{LoggedBuffer, NO_INODE, Space, SpaceUpdate, check_free_inode, delete_inode, free_inode},
};

/// A name of a file, to add to a directory or to remove from it.
#[derive(Clone, Copy, Debug)]
pub struct NameChange<'a> {
    pub directory: u64,
    pub name: &'a [u8],
    /// The file that gets or loses the name.
    pub inode: u64,
    /// The new change time of both, and the directory's new modification time.
    pub time: Timestamp,
}

/// A file that lost a name.
pub(super) struct LostName {
    pub(super) links: u32,
    pub(super) was_directory: bool,
    pub(super) file: InodeUpdate,
    /// The changed blocks with the lists of deleted files.
    pub(super) buffers: Vec<LoggedBuffer>,
}

impl Journal {
    /// Durably removes a name of a file and returns how many links the file has left.
    ///
    /// The file can be an empty directory. A file without links keeps its
    /// inode and blocks, so that programs can still use it, until
    /// [`Journal::reclaim`] frees them. After a crash,
    /// [`Journal::reclaim_deleted`] finds it.
    ///
    /// # Errors
    /// Returns `Missing` if the directory does not have the name for this inode,
    /// `NotEmpty` for a directory with entries, `Refused` for unsupported
    /// volumes and directories and for a file that could not be freed later,
    /// `ShutDown` after an earlier failure, and `Interrupted` when the
    /// transaction's publication fails.
    pub fn remove(&mut self, device: &mut impl SectorDevice, removal: NameChange<'_>) -> Result<u32, JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        let (links, prepared) = self.prepare_removal(device, head, removal)?;
        self.commit(device, prepared)?;
        Ok(links)
    }

    fn prepare_removal(
        &mut self, device: &impl BlockReader, head: LogHead, removal: NameChange<'_>,
    ) -> Result<(u32, PreparedWrite), JournalError> {
        let NameChange { directory, name, inode, time } = removal;
        let (node, home, old) = self.read_file(device, directory)?;
        if !self.creates_inodes || node.mode & 0xf000 != 0x4000 || matches!(name, b"." | b"..") || directory == inode
            || be16(&old, 90)? & (IMMUTABLE | APPEND_ONLY) != 0 {
            return Err(Error::Unsupported.into());
        }
        let known = self.take_known(directory);
        let mut parent = self.open_directory(device, node, home, old, known)?;
        if !parent.remove(name, inode) { return Err(JournalError::Missing); }
        let mut space = Space::new(&self.superblock, device);
        let LostName { links, was_directory, file, mut buffers } = self.lose_name(device, &space, removal)?;
        buffers.extend(parent.store(&mut space)?);
        if was_directory { parent.remove_link()?; }
        let SpaceUpdate { buffers: space_buffers, freed_blocks } = space.into_update()?;
        buffers.extend(space_buffers);
        let free_blocks = self.superblock.free_blocks.checked_add_signed(freed_blocks).ok_or(Error::Corrupt)?;
        let (parent, entries) = self.update_directory(parent, time)?;
        let publication = self.prepare_transaction(device, head, &buffers, &[file, parent])?;
        Ok((links, PreparedWrite { free_blocks, data: Vec::new(), publication, directories: entries.into_iter().collect() }))
    }

    /// Takes a name from a file, which becomes a deleted one if it was the last.
    ///
    /// # Errors
    /// Returns `NotEmpty` for a directory with entries, and `Refused` for a file
    /// that could not be freed later, for invalid metadata, and for failed reads.
    pub(super) fn lose_name<D: BlockReader>(&self, device: &D, space: &Space<'_, D>, removal: NameChange<'_>) -> Result<LostName, JournalError> {
        let NameChange { directory, name, inode, time } = removal;
        let (node, home, old) = self.read_file(device, inode)?;
        if be16(&old, 90)? & (IMMUTABLE | APPEND_ONLY) != 0 { return Err(Error::Unsupported.into()); }
        let was_directory = node.mode & 0xf000 == 0x4000;
        // A directory whose entries are in blocks has too many for its inode.
        if was_directory && (node.format != LOCAL_FORMAT || !ShortDirectory::read(&node)?.is_empty()) { return Err(JournalError::NotEmpty); }
        let links = node.links.checked_sub(if was_directory { 2 } else { 1 }).filter(|links| !was_directory || *links == 0).ok_or(Error::Corrupt)?;
        let mut raw = old.clone();
        raw[16..20].copy_from_slice(&links.to_be_bytes());
        let attributes = if self.has_parent_pointers {
            let mut attributes = ShortAttributes::read(&node)?;
            attributes.remove_parent(name, directory)?;
            Some(attributes.into_fork())
        } else { None };
        let mut buffers = Vec::new();
        let mut next_deleted = None;
        if links == 0 {
            self.check_reclaim(device, inode)?;
            if be32(&old, NEXT_UNLINKED)? != NO_INODE { return Err(Error::Corrupt.into()); }
            let (list_buffers, next) = delete_inode(space, inode)?;
            buffers.extend(list_buffers);
            next_deleted = Some(next).filter(|next| *next != NO_INODE);
        }
        let core = self.log_dinode(&raw, inode, AttributeChange { ctime: Some(time), ..Default::default() })?;
        let file = InodeUpdate { number: inode, home, old, core, forks: attributes.into_iter().collect(), next_deleted };
        Ok(LostName { links, was_directory, file, buffers })
    }

    /// Durably frees a part of a file without links, and returns whether the file still exists.
    ///
    /// Each call frees at most one extent, the last, so callers must repeat
    /// the call until it returns `false`. The call that frees the last extent
    /// also frees the inode. No program may use the file any more.
    ///
    /// # Errors
    /// Returns `Refused` for a file that has links or that the journal cannot
    /// free, `ShutDown` after an earlier failure, and `Interrupted` when the
    /// transaction's publication fails. Except after a corruption, the next
    /// mount can free the rest.
    pub fn reclaim(&mut self, device: &mut impl SectorDevice, inode: u64) -> Result<bool, JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        let (prepared, more) = self.prepare_reclaim(device, head, inode).map_err(JournalError::Refused)?;
        self.commit(device, prepared)?;
        if !more { self.superblock.free_inodes += 1; }
        Ok(more)
    }

    fn prepare_reclaim(&self, device: &impl BlockReader, head: LogHead, inode: u64) -> Result<(PreparedWrite, bool), Error> {
        let mut file = self.open_deleted(device, inode)?;
        if file.node.links != 0 { return Err(Error::Unsupported); }
        let mut space = Space::new(&self.superblock, device);
        file.free_last(&mut space, 0)?;
        // The tree only shrinks, so it needs no new block.
        if !file.store_extents(&mut space)? { return Err(Error::Corrupt); }
        let mut buffers = file.tree.buffers(&self.superblock)?;
        let more = !file.extents.is_empty();
        let mut next_deleted = None;
        let mut previous = None;
        if more {
            // Linux refuses to free a symbolic link without a size.
            if file.node.mode & 0xf000 == 0x8000 { file.raw[56..64].fill(0); }
        } else {
            let next = be32(&file.old, NEXT_UNLINKED)?;
            let (list_buffers, before) = free_inode(&mut space, inode, next)?;
            buffers.extend(list_buffers);
            next_deleted = Some(NO_INODE).filter(|_| next != NO_INODE);
            if let Some(number) = before {
                let (_, home, old) = self.read_file(device, number)?;
                let core = self.log_dinode(&old, number, AttributeChange::default())?;
                previous = Some(InodeUpdate { number, home, old, core, forks: Vec::new(), next_deleted: Some(next) });
            }
            self.clear_inode(&mut file)?;
        }
        let SpaceUpdate { buffers: space_buffers, freed_blocks } = space.into_update()?;
        buffers.extend(space_buffers);
        let core = self.log_dinode(&file.raw, inode, AttributeChange::default())?;
        let mut updates = vec![InodeUpdate { number: inode, home: file.home, old: file.old, core, forks: file.fork.into_iter().collect(), next_deleted }];
        updates.extend(previous);
        let free_blocks = self.superblock.free_blocks.checked_add_signed(freed_blocks).ok_or(Error::Corrupt)?;
        let publication = self.prepare_transaction(device, head, &buffers, &updates)?;
        Ok((PreparedWrite { free_blocks, data: Vec::new(), publication, directories: Vec::new() }, more))
    }

    /// Makes an inode without blocks free.
    fn clear_inode(&self, file: &mut OpenFile) -> Result<(), Error> {
        let raw = &mut file.raw;
        if be64(raw, 64)? != 0 { return Err(Error::Corrupt); }
        // The old times stay, in the format that this flag stands for.
        let flags = be64(raw, 120)? & BIGTIME | self.new_flags & LARGE_EXTENT_COUNTS;
        let generation = be32(raw, 92)?.wrapping_add(1);
        for cleared in [2..4, 24..32, 56..64, 72..83, 90..92, 128..132] { raw[cleared].fill(0); }
        (raw[5], raw[83]) = (EXTENTS_FORMAT, EXTENTS_FORMAT);
        raw[92..96].copy_from_slice(&generation.to_be_bytes());
        raw[120..128].copy_from_slice(&flags.to_be_bytes());
        file.fork = None;
        Ok(())
    }

    /// Checks, without writing, that a file can be freed once it has no links.
    ///
    /// # Errors
    /// Returns `Unsupported` for files that the journal cannot free, and other
    /// errors for invalid metadata or failed reads.
    pub(crate) fn check_reclaim(&self, device: &impl BlockReader, inode: u64) -> Result<(), Error> {
        let file = self.open_deleted(device, inode)?;
        let mut space = Space::new(&self.superblock, device);
        self.free_all_after(&mut space, &file, 0)?;
        // One transaction per extent frees the file, so the changes for all of them need not fit into one.
        check_free_inode(&mut space, inode)
    }

    /// Durably frees all files without links. No program may use one of them.
    ///
    /// Files that the journal cannot free stay as they are.
    ///
    /// # Errors
    /// Returns the errors of [`Journal::reclaim`], but `Refused` only for
    /// invalid metadata or failed reads.
    pub fn reclaim_deleted(&mut self, device: &mut impl SectorDevice) -> Result<(), JournalError> {
        for inode in self.superblock.deleted_inodes(device)? {
            loop {
                match self.reclaim(device, inode) {
                    Ok(true) => {}
                    Ok(false) | Err(JournalError::Refused(Error::Unsupported)) => break,
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(())
    }

    /// Reads a file of any kind and refuses those that the journal cannot free.
    fn open_deleted(&self, device: &impl BlockReader, inode: u64) -> Result<OpenFile, Error> {
        let (node, home, old) = self.read_file(device, inode)?;
        if !self.creates_inodes || be16(&old, 90)? & REALTIME != 0
            // Moving extents back into an inode of several sectors changes more than one of them, which a transaction refuses.
            || node.format == BTREE_FORMAT && old.len() != SECTOR
            // Attributes can have blocks of their own.
            || !matches!((node.attr_format, node.attr_nextents), (LOCAL_FORMAT | EXTENTS_FORMAT, 0)) {
            return Err(Error::Unsupported);
        }
        let (extents, tree) = if matches!(node.format, EXTENTS_FORMAT | BTREE_FORMAT) { ExtentTree::read(&self.superblock, device, &node)? }
            else { (Vec::new(), ExtentTree::empty(&self.superblock, &node)) };
        Ok(OpenFile { home, node, raw: old.clone(), old, extents, tree, has_new_extents: false, fork: None })
    }
}
