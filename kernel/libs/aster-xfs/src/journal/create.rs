// SPDX-License-Identifier: MPL-2.0

//! Creation of files.

use alloc::{vec, vec::Vec};

use super::{
    AttributeChange, BIGTIME, InodeUpdate, Journal, JournalError, LARGE_EXTENT_COUNTS, LOCAL_FORMAT, INODE_DEVICE,
    INODE_EXTENTS, INODE_LOCAL, INODE_LOCAL_ATTRIBUTES, NULL_AGINO, entries::NewEntry, extent_tree::{EXTENTS_FORMAT, Fork}, log_timestamp,
    write::{PreparedWrite, store_extent_count},
};
use crate::{
    BlockReader, Error, SectorDevice, Timestamp, be16, be32, be64,
    data::{MAX_SYMLINK_BYTES, symlink_block},
    directory::ShortDirectory,
    log::LogHead,
    recovery::Staged,
    space::{CHUNK_INODES, LoggedBuffer, Request, Space, SpaceUpdate, TakenInode, take_inode},
};

/// A file to create.
#[derive(Clone, Copy, Debug)]
pub struct NewFile<'a> {
    pub directory: u64,
    pub name: &'a [u8],
    pub kind: NewKind<'a>,
    pub permissions: u16,
    pub uid: u32,
    pub gid: u32,
    /// The time of creation, which also changes the directory.
    pub time: Timestamp,
}

/// What to create, always without data.
///
/// A device has the major number in the bits from 18 on, and the minor number below.
#[derive(Clone, Copy, Debug)]
pub enum NewKind<'a> {
    Regular,
    Directory,
    /// A symbolic link with its target.
    Symlink(&'a [u8]),
    Fifo,
    Socket,
    CharDevice(u32),
    BlockDevice(u32),
}

const DEVICE_FORMAT: u8 = 0;

impl NewKind<'_> {
    fn mode(self) -> u16 {
        match self {
            Self::Fifo => 0x1000,
            Self::CharDevice(_) => 0x2000,
            Self::Directory => 0x4000,
            Self::BlockDevice(_) => 0x6000,
            Self::Regular => 0x8000,
            Self::Symlink(_) => 0xa000,
            Self::Socket => 0xc000,
        }
    }

    /// Returns the type that the directory entry records.
    fn entry_type(self) -> u8 {
        match self {
            Self::Regular => 1,
            Self::Directory => 2,
            Self::CharDevice(_) => 3,
            Self::BlockDevice(_) => 4,
            Self::Fifo => 5,
            Self::Socket => 6,
            Self::Symlink(_) => 7,
        }
    }
}

/// Marks an attribute that records a name of the file and the directory that has it.
pub(super) const PARENT_ATTRIBUTE: u8 = 8;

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
    /// Durably creates a file and returns its inode number.
    ///
    /// One transaction takes a free inode and adds the name to the directory,
    /// so a crash leaves both or neither. A long symbolic link gets a block in
    /// the same transaction. If the volume has no free inode, the
    /// same transaction adds 64.
    ///
    /// # Errors
    /// Returns `Exists` if the directory has the name, `Missing` if the directory itself was removed, `NoSpace` if the volume
    /// has no room for more inodes, `Refused` for unsupported volumes and
    /// directories, for a directory whose index does not fit in one block, and
    /// for a symbolic link that is empty or does not fit in one block,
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
        let NewFile { directory, name, kind, permissions, uid, gid, time } = file;
        let superblock = &self.superblock;
        let inode_size = usize::from(superblock.inode_size);
        if !self.creates_inodes || permissions & !0o7777 != 0 { return Err(Error::Unsupported.into()); }
        let (node, home, old) = self.read_file(device, directory)?;
        // A removed directory stays empty.
        if node.links == 0 { return Err(JournalError::Missing); }
        // The flags of a directory can ask for a behavior that its new files inherit.
        if node.mode & 0xf000 != 0x4000 || be16(&old, 90)? != 0
            || be64(&old, 120)? & !(BIGTIME | LARGE_EXTENT_COUNTS) != 0 {
            return Err(Error::Unsupported.into());
        }
        let (mut parent, entries) = self.open_directory(device, node, home, old)?;
        if entries.contains(name) { return Err(JournalError::Exists); }
        let can_grow = superblock.max_inodes().checked_sub(superblock.inode_count).is_some_and(|rest| rest >= u64::from(CHUNK_INODES));
        // The blocks can have held other inodes, whose handles must not find the new ones.
        let generation = time.nanoseconds ^ time.seconds as u32;
        let mut space = Space::new(superblock, device);
        let taken = take_inode(&mut space, directory, can_grow.then_some(generation))?;
        let TakenInode { number, mut buffers, chunk } = taken.ok_or(JournalError::NoSpace)?;
        if chunk.is_some() != (superblock.free_inodes == 0) { return Err(Error::Corrupt.into()); }
        let mut device = Staged::new(superblock, device);
        if let Some((offset, inodes)) = &chunk { device.stage(*offset, inodes)?; }
        let entry_buffers = self.add_entry(&mut space, &mut parent, entries, NewEntry { name, inode: number, file_type: kind.entry_type() })?;
        buffers.extend(entry_buffers);
        if matches!(kind, NewKind::Directory) {
            // The new directory has an entry for its parent.
            let links = be32(&parent.raw, 16)?.checked_add(1).filter(|links| *links <= i32::MAX as u32).ok_or(Error::Unsupported)?;
            parent.raw[16..20].copy_from_slice(&links.to_be_bytes());
        }
        let core = self.log_dinode(&parent.raw, directory, AttributeChange { mtime: Some(time), ctime: Some(time), ..Default::default() })?;
        let parent = InodeUpdate { number: directory, home: parent.home, old: &parent.old, core, forks: parent.fork.iter().collect(), next_deleted: None };

        let home = superblock.inode_offset(number)?;
        let old = device.read_at(home, inode_size).ok_or(Error::Io)?;
        if old.len() != inode_size || be16(&old, 2)? != 0 || be32(&old, 16)? != 0 || be64(&old, 64)? != 0 || be32(&old, 96)? != NULL_AGINO {
            return Err(Error::Corrupt.into());
        }
        let mut raw = vec![0; inode_size];
        raw[2..4].copy_from_slice(&(kind.mode() | permissions).to_be_bytes());
        raw[8..12].copy_from_slice(&uid.to_be_bytes());
        raw[12..16].copy_from_slice(&gid.to_be_bytes());
        raw[83] = EXTENTS_FORMAT;
        // A handle of the file that had the inode before must not find the new one.
        raw[92..96].copy_from_slice(&be32(&old, 92)?.wrapping_add(1).to_be_bytes());
        raw[120..128].copy_from_slice(&self.new_flags.to_be_bytes());
        let times = AttributeChange { atime: Some(time), mtime: Some(time), ctime: Some(time), ..Default::default() };
        let attributes = if self.has_parent_pointers {
            let image = parent_pointer(name, directory, be32(parent.old, 92)?)?;
            // A device number has a fixed room, also in files that are not devices but have the same format.
            let is_device = matches!(kind, NewKind::Fifo | NewKind::Socket | NewKind::CharDevice(_) | NewKind::BlockDevice(_));
            raw[82] = if is_device { 1 } else { (24).min((inode_size - 176 - image.len()) / 8) as u8 };
            raw[83] = LOCAL_FORMAT;
            Some(Fork { format: LOCAL_FORMAT, field: INODE_LOCAL_ATTRIBUTES, image })
        } else { None };
        let (fork, block) = self.new_contents(&mut space, &mut raw, number, file)?;
        buffers.extend(block);
        let SpaceUpdate { buffers: space_buffers, freed_blocks } = space.into_update()?;
        buffers.extend(space_buffers);
        let mut core = self.log_dinode(&raw, number, times)?;
        core[144..152].copy_from_slice(&log_timestamp(time, self.bigtime)?);
        let child = InodeUpdate { number, home, old: &old, core, forks: [&fork].into_iter().chain(&attributes).collect(), next_deleted: None };
        let free_blocks = superblock.free_blocks.checked_add_signed(freed_blocks).ok_or(Error::Corrupt)?;
        let publication = self.prepare_transaction(&device, head, &buffers, &[child, parent])?;
        Ok((number, PreparedWrite { free_blocks, data: chunk.into_iter().collect(), publication }))
    }

    /// Gives a new inode its size and links, and returns its data fork with the block of a long symbolic link.
    ///
    /// The inode must already have its attribute fork, which limits the room for data.
    fn new_contents(
        &self, space: &mut Space<'_, impl BlockReader>, raw: &mut [u8], number: u64, file: NewFile<'_>,
    ) -> Result<(Fork, Option<LoggedBuffer>), JournalError> {
        let superblock = &self.superblock;
        let room = if raw[82] == 0 { raw.len() - 176 } else { usize::from(raw[82]) * 8 };
        let local = |image| Fork { format: LOCAL_FORMAT, field: INODE_LOCAL, image };
        let (links, size, fork, block): (u32, _, _, _) = match file.kind {
            NewKind::Regular => (1, 0, Fork { format: EXTENTS_FORMAT, field: INODE_EXTENTS, image: Vec::new() }, None),
            NewKind::Directory => {
                let image = ShortDirectory::empty(file.directory).encode()?;
                (2, image.len(), local(image), None)
            }
            NewKind::Symlink(target) if target.is_empty() || target.len() > MAX_SYMLINK_BYTES => return Err(Error::Unsupported.into()),
            NewKind::Symlink(target) if target.len() <= room => (1, target.len(), local(target.to_vec()), None),
            NewKind::Symlink(target) => {
                let request = Request { inode: number, logical: 0, blocks: 1, unwritten: false, goal: None };
                let extent = space.allocate(&request)?.ok_or(JournalError::NoSpace)?;
                raw[64..72].copy_from_slice(&1u64.to_be_bytes());
                store_extent_count(raw, 1)?;
                let image = extent.encode().into_iter().flat_map(u64::to_be_bytes).collect();
                let block = symlink_block(superblock, number, superblock.fsb_offset(extent.physical)?, target)?;
                (1, target.len(), Fork { format: EXTENTS_FORMAT, field: INODE_EXTENTS, image }, Some(block))
            }
            NewKind::CharDevice(device) | NewKind::BlockDevice(device) => (1, 0, device_fork(device), None),
            NewKind::Fifo | NewKind::Socket => (1, 0, device_fork(0), None),
        };
        raw[5] = fork.format;
        raw[16..20].copy_from_slice(&links.to_be_bytes());
        raw[56..64].copy_from_slice(&(size as u64).to_be_bytes());
        Ok((fork, block))
    }
}

fn device_fork(device: u32) -> Fork { Fork { format: DEVICE_FORMAT, field: INODE_DEVICE, image: device.to_le_bytes().to_vec() } }
