// SPDX-License-Identifier: MPL-2.0

//! Further names of files.

use alloc::vec::Vec;

use super::{
    AttributeChange, InodeUpdate, Journal, JournalError, NameChange,
    create::entry_type, entries::NewEntry, xattrs::ShortAttributes, write::{APPEND_ONLY, IMMUTABLE, PreparedWrite},
};
use crate::{
    BlockReader, Error, SectorDevice, be16, be32,
    log::LogHead,
    space::{Space, SpaceUpdate},
};

impl Journal {
    /// Durably gives a file another name.
    ///
    /// # Errors
    /// Returns `Exists` if the directory has the name, `Missing` if the
    /// directory or the file was removed, `NoSpace` if the directory needs a
    /// block that no group can spare, `Refused` for unsupported volumes and
    /// directories, for a directory as the file, and for a file whose inode has
    /// no room to record the name, `ShutDown` after an earlier failure, and
    /// `Interrupted` when the transaction's publication fails.
    pub fn link(&mut self, device: &mut impl SectorDevice, link: NameChange<'_>) -> Result<(), JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        let prepared = self.prepare_link(device, head, link)?;
        self.commit(device, prepared)
    }

    fn prepare_link(&mut self, device: &impl BlockReader, head: LogHead, link: NameChange<'_>) -> Result<PreparedWrite, JournalError> {
        let NameChange { directory, name, inode, time } = link;
        let mut parent = self.open_parent(device, directory)?;
        if parent.contains(name) { return Err(JournalError::Exists); }
        let (mut child, home, old) = self.read_file(device, inode)?;
        if child.links == 0 { return Err(JournalError::Missing); }
        if child.mode & 0xf000 == 0x4000 || be16(&old, 90)? & (IMMUTABLE | APPEND_ONLY) != 0 { return Err(Error::Unsupported.into()); }
        let links = child.links.checked_add(1).filter(|links| *links <= i32::MAX as u32).ok_or(Error::Unsupported)?;
        let mut raw = old.clone();
        raw[16..20].copy_from_slice(&links.to_be_bytes());
        let attributes = if self.has_parent_pointers {
            let mut attributes = ShortAttributes::read(&child)?;
            attributes.add_parent(name, directory, be32(&parent.file.old, 92)?)?;
            attributes.make_room(&mut child, &mut raw)?;
            Some(attributes.into_fork())
        } else { None };

        let mut space = Space::new(&self.superblock, device);
        parent.insert(&self.superblock, NewEntry { name, inode, file_type: entry_type(child.mode) })?;
        let mut buffers = parent.store(&mut space)?;
        let SpaceUpdate { buffers: space_buffers, freed_blocks } = space.into_update()?;
        buffers.extend(space_buffers);
        let core = self.log_dinode(&raw, inode, AttributeChange { ctime: Some(time), ..Default::default() })?;
        let child = InodeUpdate { number: inode, home, old, core, forks: attributes.into_iter().collect(), next_deleted: None };
        let free_blocks = self.superblock.free_blocks.checked_add_signed(freed_blocks).ok_or(Error::Corrupt)?;
        let (parent, entries) = self.update_directory(parent, time)?;
        let publication = self.prepare_transaction(device, head, &buffers, &[child, parent])?;
        Ok(PreparedWrite { free_blocks, data: Vec::new(), publication, directories: entries.into_iter().collect() })
    }
}
