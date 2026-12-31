// SPDX-License-Identifier: MPL-2.0

//! Renames of files and directories.

use alloc::vec::Vec;

use super::{
    AttributeChange, InodeUpdate, Journal, JournalError, NameChange,
    create::entry_type, entries::NewEntry, xattrs::ShortAttributes, remove::LostName, write::{APPEND_ONLY, IMMUTABLE, PreparedWrite},
};
use crate::{
    BlockReader, Error, SectorDevice, Timestamp, be16, be32,
    directory::DIRECTORY,
    log::LogHead,
    space::{Space, SpaceUpdate},
};

/// A name of a file to replace by another one.
#[derive(Clone, Copy, Debug)]
pub struct Rename<'a> {
    pub directory: u64,
    pub name: &'a [u8],
    /// The file that has the name.
    pub inode: u64,
    pub new_directory: u64,
    pub new_name: &'a [u8],
    /// The file that loses the new name to this one.
    pub replaced: Option<u64>,
    /// The new change time of the files and the directories, and the directories' new modification time.
    pub time: Timestamp,
}

impl Journal {
    /// Durably replaces a name of a file by another one, possibly in another directory.
    ///
    /// The new name can belong to another file, which then loses it as
    /// [`Journal::remove`] describes. At any crash the file has exactly one of
    /// the two names. The caller must not move a directory into itself.
    ///
    /// # Errors
    /// Returns `Missing` if a directory was removed or does not have the name
    /// for the file, `Exists` if the new name belongs to a file that the
    /// request does not replace, `NotEmpty` if it replaces a directory with
    /// entries, `NoSpace` if a directory needs a block that no group can spare,
    /// `Refused` for unsupported volumes and directories, for a file whose
    /// inode has no room to record the name, for a replaced file that could not
    /// be freed later or is a directory when the other is not, `ShutDown`
    /// after an earlier failure, and `Interrupted` when the transaction's
    /// publication fails.
    pub fn rename(&mut self, device: &mut impl SectorDevice, rename: Rename<'_>) -> Result<(), JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        let prepared = self.prepare_rename(device, head, rename)?;
        self.commit(device, prepared)
    }

    fn prepare_rename(&mut self, device: &impl BlockReader, head: LogHead, rename: Rename<'_>) -> Result<PreparedWrite, JournalError> {
        let Rename { directory, name, inode, new_directory, new_name, replaced, time } = rename;
        if [name, new_name].iter().any(|name| matches!(*name, b"." | b"..")) || replaced == Some(inode) || [directory, new_directory].contains(&inode) {
            return Err(Error::Unsupported.into());
        }
        let mut source = self.open_parent(device, directory)?;
        let mut other = if new_directory == directory { None } else { Some(self.open_parent(device, new_directory)?) };
        let known = self.take_known(inode);
        let mut space = Space::new(&self.superblock, device);
        let (mut child, home, old) = self.read_file(device, inode)?;
        if be16(&old, 90)? & (IMMUTABLE | APPEND_ONLY) != 0 { return Err(Error::Unsupported.into()); }
        let is_directory = child.mode & 0xf000 == 0x4000;

        let target = other.as_mut().unwrap_or(&mut source);
        let generation = be32(&target.file.old, 92)?;
        let new = NewEntry { name: new_name, inode, file_type: entry_type(child.mode) };
        let mut updates = Vec::new();
        let mut buffers = Vec::new();
        if let Some(replaced) = replaced {
            if !target.replace(replaced, new) { return Err(JournalError::Missing); }
            let removal = NameChange { directory: new_directory, name: new_name, inode: replaced, time };
            let LostName { was_directory, file, buffers: list_buffers, .. } = self.lose_name(device, &space, removal)?;
            if was_directory != is_directory { return Err(Error::Unsupported.into()); }
            if was_directory { target.remove_link()?; }
            updates.push(file);
            buffers.extend(list_buffers);
        } else {
            if target.contains(new_name) { return Err(JournalError::Exists); }
            target.insert(&self.superblock, new)?;
        }
        if !source.remove(name, inode) { return Err(JournalError::Missing); }

        let mut raw = old.clone();
        let attributes = if self.has_parent_pointers {
            let mut attributes = ShortAttributes::read(&child)?;
            attributes.remove_parent(name, directory)?;
            attributes.add_parent(new_name, new_directory, generation)?;
            attributes.make_room(&mut child, &mut raw)?;
            Some(attributes.into_fork())
        } else { None };
        let mut entries = None;
        if is_directory && let Some(other) = &mut other {
            source.remove_link()?;
            other.add_link()?;
            let mut moved = self.open_directory(device, child, home, old.clone(), known)?;
            moved.file.raw = raw;
            if !moved.replace(directory, NewEntry { name: b"..", inode: new_directory, file_type: DIRECTORY }) { return Err(Error::Corrupt.into()); }
            buffers.extend(moved.store(&mut space)?);
            raw = moved.file.raw;
            entries = moved.file.fork;
        }
        let core = self.log_dinode(&raw, inode, AttributeChange { ctime: Some(time), ..Default::default() })?;
        updates.push(InodeUpdate { number: inode, home, old, core, forks: entries.into_iter().chain(attributes).collect(), next_deleted: None });
        let mut directories = Vec::new();
        for mut parent in [Some(source), other].into_iter().flatten() {
            buffers.extend(parent.store(&mut space)?);
            let (parent, entries) = self.update_directory(parent, time)?;
            updates.push(parent);
            directories.extend(entries);
        }
        let SpaceUpdate { buffers: space_buffers, freed_blocks } = space.into_update()?;
        buffers.extend(space_buffers);
        let free_blocks = self.superblock.free_blocks.checked_add_signed(freed_blocks).ok_or(Error::Corrupt)?;
        let publication = self.prepare_transaction(device, head, &buffers, &updates)?;
        Ok(PreparedWrite { free_blocks, data: Vec::new(), publication, directories })
    }
}
