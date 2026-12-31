// SPDX-License-Identifier: MPL-2.0

//! Creation of files.

use alloc::{vec, vec::Vec};

use super::{
    AttributeChange, BIGTIME, InodeUpdate, Journal, JournalError, LARGE_EXTENT_COUNTS, LOCAL_FORMAT, INODE_LOCAL, INODE_LOCAL_ATTRIBUTES, NULL_AGINO,
    extent_tree::{EXTENTS_FORMAT, Fork}, log_timestamp, write::PreparedWrite,
};
use crate::{
    BlockReader, Error, SectorDevice, Timestamp, be16, be32, be64,
    directory::{REGULAR_FILE, ShortDirectory},
    log::LogHead,
    recovery::Staged,
    space::{CHUNK_INODES, TakenInode, take_inode},
};

/// An empty regular file to create.
#[derive(Clone, Copy, Debug)]
pub struct NewFile<'a> {
    pub directory: u64,
    pub name: &'a [u8],
    pub permissions: u16,
    pub uid: u32,
    pub gid: u32,
    /// The time of creation, which also changes the directory.
    pub time: Timestamp,
}

/// Marks an attribute that records a name of the file and the directory that has it.
const PARENT_ATTRIBUTE: u8 = 8;

/// Returns an attribute fork that holds one parent pointer.
fn parent_pointer(name: &[u8], directory: u64, generation: u32) -> Result<Vec<u8>, Error> {
    let mut fork = vec![0, 0, 1, 0, u8::try_from(name.len()).map_err(|_| Error::Corrupt)?, 12, PARENT_ATTRIBUTE];
    fork.extend(name);
    fork.extend(directory.to_be_bytes());
    fork.extend(generation.to_be_bytes());
    let bytes = fork.len() as u16;
    fork[..2].copy_from_slice(&bytes.to_be_bytes());
    Ok(fork)
}

impl Journal {
    /// Durably creates an empty regular file and returns its inode number.
    ///
    /// One transaction takes a free inode and adds the name to the directory,
    /// so a crash leaves both or neither. If the volume has no free inode, the
    /// same transaction adds 64.
    ///
    /// # Errors
    /// Returns `Exists` if the directory has the name, `NoSpace` if the volume
    /// has no room for more inodes, `Refused` for unsupported volumes and
    /// directories and for a directory whose inode has no room for the entry,
    /// `DataFailed` if writing new inodes failed before the transaction,
    /// `ShutDown` after an earlier failure, and `Interrupted` when the
    /// transaction's publication fails.
    pub fn create(&mut self, device: &mut impl SectorDevice, file: NewFile<'_>) -> Result<u64, JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        let (inode, prepared) = self.prepare_creation(device, head, file)?;
        let added = if prepared.data.is_empty() { 0 } else { u64::from(CHUNK_INODES) };
        self.commit(device, prepared)?;
        self.superblock.inode_count += added;
        self.superblock.free_inodes = self.superblock.free_inodes + added - 1;
        Ok(inode)
    }

    fn prepare_creation(
        &self, device: &impl BlockReader, head: LogHead, file: NewFile<'_>,
    ) -> Result<(u64, PreparedWrite), JournalError> {
        let NewFile { directory, name, permissions, uid, gid, time } = file;
        let superblock = &self.superblock;
        let inode_size = usize::from(superblock.inode_size);
        if !self.creates_inodes || permissions & !0o7777 != 0 { return Err(Error::Unsupported.into()); }
        let node = superblock.read_inode(device, directory)?;
        let home = superblock.inode_offset(directory)?;
        let old = device.read_at(home, inode_size).ok_or(Error::Io)?;
        // The flags of a directory can ask for a behavior that its new files inherit.
        if node.mode & 0xf000 != 0x4000 || node.format != LOCAL_FORMAT || be16(&old, 90)? != 0
            || be64(&old, 120)? & !(BIGTIME | LARGE_EXTENT_COUNTS) != 0 {
            return Err(Error::Unsupported.into());
        }
        let mut entries = ShortDirectory::read(&node)?;
        if entries.contains(name) { return Err(JournalError::Exists); }
        let can_grow = superblock.max_inodes().checked_sub(superblock.inode_count).is_some_and(|rest| rest >= u64::from(CHUNK_INODES));
        // The blocks can have held other inodes, whose handles must not find the new ones.
        let generation = time.nanoseconds ^ time.seconds as u32;
        let taken = take_inode(superblock, device, directory, can_grow.then_some(generation))?;
        let TakenInode { number, buffers, freed_blocks, chunk } = taken.ok_or(JournalError::NoSpace)?;
        if chunk.is_some() != (superblock.free_inodes == 0) { return Err(Error::Corrupt.into()); }
        let mut device = Staged::new(superblock, device);
        if let Some((offset, inodes)) = &chunk { device.stage(*offset, inodes)?; }
        entries.insert(name, number, REGULAR_FILE, u64::from(superblock.block_size) << superblock.dir_block_log)?;
        let image = entries.encode()?;
        if image.len() > node.data_fork.len() { return Err(Error::Unsupported.into()); }
        let mut raw = old.clone();
        raw[56..64].copy_from_slice(&(image.len() as u64).to_be_bytes());
        let core = self.log_dinode(&raw, directory, AttributeChange { mtime: Some(time), ctime: Some(time), ..Default::default() })?;
        let fork = Fork { format: LOCAL_FORMAT, field: INODE_LOCAL, image };
        let parent = InodeUpdate { number: directory, home, old: &old, core, fork: Some(&fork) };

        let home = superblock.inode_offset(number)?;
        let old = device.read_at(home, inode_size).ok_or(Error::Io)?;
        if old.len() != inode_size || be16(&old, 2)? != 0 || be32(&old, 16)? != 0 || be64(&old, 64)? != 0 || be32(&old, 96)? != NULL_AGINO {
            return Err(Error::Corrupt.into());
        }
        let mut raw = vec![0; inode_size];
        raw[2..4].copy_from_slice(&(0x8000 | permissions).to_be_bytes());
        raw[5] = EXTENTS_FORMAT;
        raw[8..12].copy_from_slice(&uid.to_be_bytes());
        raw[12..16].copy_from_slice(&gid.to_be_bytes());
        raw[16..20].copy_from_slice(&1u32.to_be_bytes());
        raw[83] = EXTENTS_FORMAT;
        // A handle of the file that had the inode before must not find the new one.
        raw[92..96].copy_from_slice(&be32(&old, 92)?.wrapping_add(1).to_be_bytes());
        raw[120..128].copy_from_slice(&self.new_flags.to_be_bytes());
        let times = AttributeChange { atime: Some(time), mtime: Some(time), ctime: Some(time), ..Default::default() };
        let attributes = if self.has_parent_pointers {
            let image = parent_pointer(name, directory, be32(parent.old, 92)?)?;
            raw[82] = (24).min((inode_size - 176 - image.len()) / 8) as u8;
            raw[83] = LOCAL_FORMAT;
            Some(Fork { format: LOCAL_FORMAT, field: INODE_LOCAL_ATTRIBUTES, image })
        } else { None };
        let mut core = self.log_dinode(&raw, number, times)?;
        core[144..152].copy_from_slice(&log_timestamp(time, self.bigtime)?);
        let child = InodeUpdate { number, home, old: &old, core, fork: attributes.as_ref() };
        let free_blocks = superblock.free_blocks.checked_add_signed(freed_blocks).ok_or(Error::Corrupt)?;
        let publication = self.prepare_transaction(&device, head, &buffers, &[child, parent])?;
        Ok((number, PreparedWrite { free_blocks, data: chunk.into_iter().collect(), publication }))
    }
}
