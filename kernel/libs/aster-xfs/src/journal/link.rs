// SPDX-License-Identifier: MPL-2.0

//! Further names of files, and the record of its names that a file keeps.

use alloc::{vec, vec::Vec};

use super::{
    AttributeChange, INODE_LOCAL_ATTRIBUTES, InodeUpdate, Journal, JournalError, LOCAL_FORMAT, NameChange,
    create::{DEVICE_FORMAT, entry_type}, entries::NewEntry, extent_tree::{EXTENTS_FORMAT, Fork},
    write::{APPEND_ONLY, IMMUTABLE, PreparedWrite},
};
use crate::{
    BlockReader, Error, Inode, SectorDevice, be16, be32,
    log::LogHead,
    space::{Space, SpaceUpdate},
};

/// Marks an attribute that records a name of the file and the directory that has it.
const PARENT_ATTRIBUTE: u8 = 8;
/// Linux keeps room for the root of an extent tree with two pointers.
const MIN_DATA_FORK: usize = 40;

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

    fn prepare_link(&self, device: &impl BlockReader, head: LogHead, link: NameChange<'_>) -> Result<PreparedWrite, JournalError> {
        let NameChange { directory, name, inode, time } = link;
        let superblock = &self.superblock;
        let (mut parent, entries) = self.open_parent(device, directory)?;
        if entries.contains(name) { return Err(JournalError::Exists); }
        let (child, child_home, child_old) = self.read_file(device, inode)?;
        if child.links == 0 { return Err(JournalError::Missing); }
        if child.mode & 0xf000 == 0x4000 || be16(&child_old, 90)? & (IMMUTABLE | APPEND_ONLY) != 0 { return Err(Error::Unsupported.into()); }
        let links = child.links.checked_add(1).filter(|links| *links <= i32::MAX as u32).ok_or(Error::Unsupported)?;
        let mut raw = child_old.clone();
        raw[16..20].copy_from_slice(&links.to_be_bytes());
        let attributes = if self.has_parent_pointers { Some(with_parent(&child, &mut raw, name, directory, be32(&parent.old, 92)?)?) } else { None };

        let mut space = Space::new(superblock, device);
        let mut buffers = self.add_entry(&mut space, &mut parent, entries, NewEntry { name, inode, file_type: entry_type(child.mode) })?;
        let SpaceUpdate { buffers: space_buffers, freed_blocks } = space.into_update()?;
        buffers.extend(space_buffers);
        let core = self.log_dinode(&raw, inode, AttributeChange { ctime: Some(time), ..Default::default() })?;
        let child = InodeUpdate { number: inode, home: child_home, old: &child_old, core, forks: attributes.iter().collect(), next_deleted: None };
        let core = self.log_dinode(&parent.raw, directory, AttributeChange { mtime: Some(time), ctime: Some(time), ..Default::default() })?;
        let parent = InodeUpdate { number: directory, home: parent.home, old: &parent.old, core, forks: parent.fork.iter().collect(), next_deleted: None };
        let free_blocks = superblock.free_blocks.checked_add_signed(freed_blocks).ok_or(Error::Corrupt)?;
        let publication = self.prepare_transaction(device, head, &buffers, &[child, parent])?;
        Ok(PreparedWrite { free_blocks, data: Vec::new(), publication })
    }
}

fn attribute_fork(image: Vec<u8>) -> Fork { Fork { format: LOCAL_FORMAT, field: INODE_LOCAL_ATTRIBUTES, image } }

/// Returns the attributes of a new file with this name in this directory.
pub(super) fn first_parent(name: &[u8], directory: u64, generation: u32) -> Result<Fork, Error> {
    let mut image = vec![0; 4];
    append_parent(&mut image, name, directory, generation)?;
    Ok(attribute_fork(image))
}

/// Returns the attributes of a file with a further name.
///
/// Takes room for them from the data fork in `raw` if necessary.
///
/// # Errors
/// Returns `Unsupported` if the inode has no room for them.
fn with_parent(file: &Inode, raw: &mut [u8], name: &[u8], directory: u64, generation: u32) -> Result<Fork, Error> {
    let mut image = short_attributes(file)?;
    append_parent(&mut image, name, directory, generation)?;
    if image.len() > file.attr_fork.len() {
        let used = match file.format {
            LOCAL_FORMAT => file.size as usize,
            EXTENTS_FORMAT => file.nextents as usize * 16,
            DEVICE_FORMAT => 4,
            _ => return Err(Error::Unsupported),
        };
        let units = (raw.len() - 176).checked_sub(image.len()).ok_or(Error::Unsupported)? / 8;
        if units * 8 < used.max(MIN_DATA_FORK) { return Err(Error::Unsupported); }
        raw[82] = units as u8;
    }
    Ok(attribute_fork(image))
}

/// Returns the attributes of a file without the one that records this name in this directory.
pub(super) fn without_parent(file: &Inode, name: &[u8], directory: u64) -> Result<Fork, Error> {
    let mut image = short_attributes(file)?;
    let mut start = 4;
    for _ in 0..image[2] {
        let [name_bytes, value_bytes, flags] = *image.get(start..start + 3).and_then(|header| header.as_array()).ok_or(Error::Corrupt)?;
        let value = start + 3 + usize::from(name_bytes);
        let end = value + usize::from(value_bytes);
        let (found, parent) = (image.get(start + 3..value).ok_or(Error::Corrupt)?, image.get(value..end).ok_or(Error::Corrupt)?);
        if flags & PARENT_ATTRIBUTE != 0 && found == name && parent.starts_with(&directory.to_be_bytes()) {
            image.drain(start..end);
            image[2] -= 1;
            store_length(&mut image);
            return Ok(attribute_fork(image));
        }
        start = end;
    }
    Err(Error::Corrupt)
}

/// Returns the attributes that a file has in its inode.
fn short_attributes(file: &Inode) -> Result<Vec<u8>, Error> {
    if file.attr_format != LOCAL_FORMAT { return Err(Error::Unsupported); }
    let size = usize::from(be16(&file.attr_fork, 0)?);
    if size < 4 { return Err(Error::Corrupt); }
    Ok(file.attr_fork.get(..size).ok_or(Error::Corrupt)?.to_vec())
}

fn append_parent(image: &mut Vec<u8>, name: &[u8], directory: u64, generation: u32) -> Result<(), Error> {
    image[2] = image[2].checked_add(1).ok_or(Error::Unsupported)?;
    image.extend([u8::try_from(name.len()).map_err(|_| Error::Corrupt)?, 12, PARENT_ATTRIBUTE]);
    image.extend(name);
    image.extend(directory.to_be_bytes());
    image.extend(generation.to_be_bytes());
    store_length(image);
    Ok(())
}

fn store_length(image: &mut [u8]) {
    let bytes = image.len() as u16;
    image[..2].copy_from_slice(&bytes.to_be_bytes());
}
