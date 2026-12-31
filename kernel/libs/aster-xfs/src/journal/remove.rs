// SPDX-License-Identifier: MPL-2.0

//! Removal of names, and of the files that have none left.

use alloc::{vec, vec::Vec};

use super::{
    AttributeChange, BIGTIME, INODE_LOCAL_ATTRIBUTES, InodeUpdate, Journal, JournalError, LARGE_EXTENT_COUNTS, LOCAL_FORMAT, SECTOR,
    create::PARENT_ATTRIBUTE, extent_tree::{BTREE_FORMAT, EXTENTS_FORMAT, ExtentTree, Fork},
    write::{APPEND_ONLY, IMMUTABLE, OpenFile, PreparedWrite, REALTIME},
};
use crate::{
    BlockReader, Error, Inode, SectorDevice, Timestamp, be16, be32, be64,
    directory::ShortDirectory,
    log::{LogHead, NEXT_UNLINKED},
    space::{NO_INODE, Space, SpaceUpdate, check_free_inode, delete_inode, free_inode},
};

/// A name to remove from a directory.
#[derive(Clone, Copy, Debug)]
pub struct RemovedName<'a> {
    pub directory: u64,
    pub name: &'a [u8],
    /// The file that has the name.
    pub inode: u64,
    /// The new change time of both, and the directory's new modification time.
    pub time: Timestamp,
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
    pub fn remove(&mut self, device: &mut impl SectorDevice, removal: RemovedName<'_>) -> Result<u32, JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        let (links, prepared) = self.prepare_removal(device, head, removal)?;
        self.commit(device, prepared)?;
        Ok(links)
    }

    fn prepare_removal(
        &self, device: &impl BlockReader, head: LogHead, removal: RemovedName<'_>,
    ) -> Result<(u32, PreparedWrite), JournalError> {
        let RemovedName { directory, name, inode, time } = removal;
        let superblock = &self.superblock;
        let (node, home, old) = self.read_file(device, directory)?;
        let (child, child_home, child_old) = self.read_file(device, inode)?;
        if !self.creates_inodes || node.mode & 0xf000 != 0x4000 || matches!(name, b"." | b"..") || directory == inode
            || (be16(&old, 90)? | be16(&child_old, 90)?) & (IMMUTABLE | APPEND_ONLY) != 0 {
            return Err(Error::Unsupported.into());
        }
        let (mut parent, entries) = self.open_directory(device, node, home, old)?;
        let mut space = Space::new(superblock, device);
        let mut buffers = self.remove_entry(&mut space, &mut parent, entries, name, inode)?;

        let links = if child.mode & 0xf000 == 0x4000 {
            // A directory whose entries are in blocks has too many for its inode.
            if child.format != LOCAL_FORMAT || !ShortDirectory::read(&child)?.is_empty() { return Err(JournalError::NotEmpty); }
            let parent_links = be32(&parent.raw, 16)?.checked_sub(1).filter(|links| *links >= 2).ok_or(Error::Corrupt)?;
            parent.raw[16..20].copy_from_slice(&parent_links.to_be_bytes());
            child.links.checked_sub(2).filter(|links| *links == 0)
        } else { child.links.checked_sub(1) }.ok_or(Error::Corrupt)?;

        let mut raw = child_old.clone();
        raw[16..20].copy_from_slice(&links.to_be_bytes());
        let attributes = if self.has_parent_pointers {
            Some(Fork { format: LOCAL_FORMAT, field: INODE_LOCAL_ATTRIBUTES, image: without_parent(&child, name, directory)? })
        } else { None };
        let mut next_deleted = None;
        if links == 0 {
            self.check_reclaim(device, inode)?;
            if be32(&child_old, NEXT_UNLINKED)? != NO_INODE { return Err(Error::Corrupt.into()); }
            let (list_buffers, next) = delete_inode(&space, inode)?;
            buffers.extend(list_buffers);
            next_deleted = Some(next).filter(|next| *next != NO_INODE);
        }
        let SpaceUpdate { buffers: space_buffers, freed_blocks } = space.into_update()?;
        buffers.extend(space_buffers);
        let core = self.log_dinode(&raw, inode, AttributeChange { ctime: Some(time), ..Default::default() })?;
        let child = InodeUpdate { number: inode, home: child_home, old: &child_old, core, forks: attributes.iter().collect(), next_deleted };
        let core = self.log_dinode(&parent.raw, directory, AttributeChange { mtime: Some(time), ctime: Some(time), ..Default::default() })?;
        let parent = InodeUpdate { number: directory, home, old: &parent.old, core, forks: parent.fork.iter().collect(), next_deleted: None };
        let free_blocks = superblock.free_blocks.checked_add_signed(freed_blocks).ok_or(Error::Corrupt)?;
        let publication = self.prepare_transaction(device, head, &buffers, &[child, parent])?;
        Ok((links, PreparedWrite { free_blocks, data: Vec::new(), publication }))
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
                previous = Some((number, home, self.log_dinode(&old, number, AttributeChange::default())?, old, next));
            }
            self.clear_inode(&mut file)?;
        }
        let SpaceUpdate { buffers: space_buffers, freed_blocks } = space.into_update()?;
        buffers.extend(space_buffers);
        let core = self.log_dinode(&file.raw, inode, AttributeChange::default())?;
        let mut updates = vec![InodeUpdate { number: inode, home: file.home, old: &file.old, core, forks: file.fork.iter().collect(), next_deleted }];
        if let Some((number, home, core, old, next)) = &previous {
            updates.push(InodeUpdate { number: *number, home: *home, old, core: *core, forks: Vec::new(), next_deleted: Some(*next) });
        }
        let free_blocks = self.superblock.free_blocks.checked_add_signed(freed_blocks).ok_or(Error::Corrupt)?;
        let publication = self.prepare_transaction(device, head, &buffers, &updates)?;
        Ok((PreparedWrite { free_blocks, data: Vec::new(), publication }, more))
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

/// Returns the attributes of a file without the one that records this name in this directory.
fn without_parent(file: &Inode, name: &[u8], directory: u64) -> Result<Vec<u8>, Error> {
    if file.attr_format != LOCAL_FORMAT { return Err(Error::Unsupported); }
    let size = usize::from(be16(&file.attr_fork, 0)?);
    let mut fork = file.attr_fork.get(..size).ok_or(Error::Corrupt)?.to_vec();
    let mut start = 4;
    for _ in 0..*fork.get(2).ok_or(Error::Corrupt)? {
        let [name_bytes, value_bytes, flags] = *fork.get(start..start + 3).and_then(|header| header.as_array()).ok_or(Error::Corrupt)?;
        let value = start + 3 + usize::from(name_bytes);
        let end = value + usize::from(value_bytes);
        let (found, parent) = (fork.get(start + 3..value).ok_or(Error::Corrupt)?, fork.get(value..end).ok_or(Error::Corrupt)?);
        if flags & PARENT_ATTRIBUTE != 0 && found == name && parent.starts_with(&directory.to_be_bytes()) {
            fork.drain(start..end);
            let size = fork.len() as u16;
            fork[..2].copy_from_slice(&size.to_be_bytes());
            fork[2] -= 1;
            return Ok(fork);
        }
        start = end;
    }
    Err(Error::Corrupt)
}
