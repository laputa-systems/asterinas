// SPDX-License-Identifier: MPL-2.0

use core::ops::Range;

use aster_block::{BlockDevice, access::{BlockAccess, BlockAccessGuard}, bio::BioStatus};
use aster_xfs::{
    BlockReader, Extent, FileMapping, Superblock, Timestamp,
    journal::{AttributeChange, FileClone, FileRange, FileResize, FileWrite, Journal, JournalError, NameChange, NewFile, NewKind, Rename, XattrChange},
    recovery::prepare_replay,
};

use super::{device::{DeviceReader, RecoveryDevice}, inode::XfsInode};
use crate::{
    fs::{InodeType, utils::NAME_MAX, vfs::{file_system::{FileSystem, FsEventSubscriberStats, FsFlags, SuperBlock}, inode::{Inode, MappedExtent}, xattr::XattrSetFlags}},
    prelude::*,
    time::FileTime,
};

pub(super) struct Xfs {
    device: Arc<dyn BlockDevice>,
    superblock: Superblock,
    root: Arc<XfsInode>,
    inodes: Mutex<BTreeMap<u64, Weak<XfsInode>>>,
    journal: Option<Mutex<Journal>>,
    events: FsEventSubscriberStats,
    access: BlockAccessGuard,
}

impl Xfs {
    pub(super) fn open(device: Arc<dyn BlockDevice>, flags: FsFlags) -> Result<Arc<Self>> {
        let reader = DeviceReader(device.clone());
        let (access, superblock, journal) = if flags.contains(FsFlags::RDONLY) {
            let (access, superblock) = open_read_only(&device, &reader)?;
            (access, superblock, None)
        } else {
            let (access, superblock, journal) = open_writable(&device, &reader)?;
            (access, superblock, Some(Mutex::new(journal)))
        };
        let root = superblock.read_root(&reader).map_err(format_error)?;
        Ok(Arc::new_cyclic(|weak| {
            let number = root.number;
            let root = Arc::new(XfsInode::new(weak.clone(), root));
            let inodes = Mutex::new(BTreeMap::from([(number, Arc::downgrade(&root))]));
            Self { device, superblock, root, inodes, journal, events: FsEventSubscriberStats::new(), access }
        }))
    }

    pub(super) fn inodes(&self) -> &Mutex<BTreeMap<u64, Weak<XfsInode>>> { &self.inodes }

    /// Durably changes attributes of an inode in one transaction.
    ///
    /// The change time becomes the current time unless the caller gives one,
    /// and each time becomes the closest one that the inode can store.
    /// Updates the cached attributes whenever the transaction is durable,
    /// even if writing the inode's home sector fails.
    pub(super) fn set_attributes(&self, inode: &XfsInode, change: AttributeChange) -> Result<()> {
        let journal = self.journal.as_ref().ok_or_else(|| errno!(EROFS, "xfs is mounted read-only"))?;
        self.publish_attributes(&mut journal.lock(), inode, change)
    }

    fn publish_attributes(&self, journal: &mut Journal, inode: &XfsInode, change: AttributeChange) -> Result<()> {
        let storable = |time| journal.storable_time(time);
        let change = AttributeChange {
            atime: change.atime.map(storable), mtime: change.mtime.map(storable),
            ctime: Some(storable(change.ctime.unwrap_or_else(now))), ..change
        };
        let reader = self.reader();
        let result = journal.set_attributes(&mut RecoveryDevice::new(&reader, &self.access), inode.ino(), change);
        if matches!(result, Ok(()) | Err(JournalError::Interrupted { committed: true })) {
            inode.apply_committed_attributes(change);
        }
        result.map_err(journal_error)
    }

    /// Durably changes an extended attribute, and other attributes, of an inode in one transaction.
    ///
    /// The change time becomes the current time. The removal of an attribute
    /// that the file does not have still changes the other attributes.
    ///
    /// # Errors
    /// Returns `ENODATA` if `flags` need an attribute that the file does
    /// not have, and `EEXIST` if they need that the file does not have it.
    pub(super) fn set_xattr(&self, inode: &XfsInode, change: AttributeChange, xattr: XattrChange, flags: XattrSetFlags) -> Result<()> {
        let journal = self.journal.as_ref().ok_or_else(|| errno!(EROFS, "xfs is mounted read-only"))?;
        let mut journal = journal.lock();
        let exists = inode.has_xattr(self, xattr.namespace, xattr.name)?;
        if exists && flags.contains(XattrSetFlags::CREATE_ONLY) { return Err(errno!(EEXIST)); }
        if !exists && flags.contains(XattrSetFlags::REPLACE_ONLY) { return Err(errno!(ENODATA)); }
        if !exists && xattr.value.is_none() { return self.publish_attributes(&mut journal, inode, change); }
        let change = AttributeChange { ctime: Some(journal.storable_time(now())), ..change };
        journal.set_xattr(&mut RecoveryDevice::new(&self.reader(), &self.access), inode.ino(), change, xattr).map_err(journal_error)?;
        let (raw, xattrs) = self.read_committed(&mut journal, inode, |_, raw| self.superblock.xattrs(&self.reader(), raw))?;
        inode.apply_committed_xattrs(&raw, xattrs);
        Ok(())
    }

    /// Durably writes file data and returns the number of bytes written.
    ///
    /// Updates the inode's attributes and mapping, but not its page cache.
    /// After an error, any part of the data can be on the disk.
    pub(super) fn write_file(&self, inode: &XfsInode, offset: u64, data: &[u8]) -> Result<usize> {
        let journal = self.journal.as_ref().ok_or_else(|| errno!(EROFS, "xfs is mounted read-only"))?;
        let mut journal = journal.lock();
        let reader = self.reader();
        let write = FileWrite { inode: inode.ino(), offset, data, permissions: inode.permissions(), time: now() };
        let written = journal.write(&mut RecoveryDevice::new(&reader, &self.access), write).map_err(journal_error)?;
        self.adopt(&mut journal, inode)?;
        Ok(written)
    }

    /// Durably gives blocks to the holes in a range of a file, which still reads as zeroes there.
    ///
    /// Updates the inode's attributes and mapping. An error leaves the file
    /// with the blocks that it already got.
    pub(super) fn preallocate_file(&self, inode: &XfsInode, offset: u64, length: u64) -> Result<()> {
        self.change_range(inode, offset, length, |journal, device, range| journal.preallocate(device, range))
    }

    /// Durably makes a range of a file read as zeroes and frees the blocks that it covers.
    ///
    /// Updates the inode's attributes and mapping, but not its page cache.
    /// An error can leave a part of the range changed.
    pub(super) fn punch_file(&self, inode: &XfsInode, offset: u64, length: u64) -> Result<()> {
        self.change_range(inode, offset, length, |journal, device, range| journal.punch(device, range))
    }

    /// Repeats a change of a range until a call reports that nothing is left to do.
    fn change_range(
        &self, inode: &XfsInode, offset: u64, length: u64,
        change: impl Fn(&mut Journal, &mut RecoveryDevice, FileRange) -> core::result::Result<bool, JournalError>,
    ) -> Result<()> {
        let journal = self.journal.as_ref().ok_or_else(|| errno!(EROFS, "xfs is mounted read-only"))?;
        let mut journal = journal.lock();
        let reader = self.reader();
        let range = FileRange { inode: inode.ino(), offset, length, permissions: inode.permissions(), time: now() };
        loop {
            let more = change(&mut journal, &mut RecoveryDevice::new(&reader, &self.access), range).map_err(journal_error)?;
            self.adopt(&mut journal, inode)?;
            if !more { return Ok(()); }
        }
    }

    /// Returns the extents of a file in a range of bytes, and whether other files share them.
    ///
    /// Calls `mapping` when no transaction can change the file.
    pub(super) fn mapped_extents(&self, range: Range<u64>, limit: usize, mapping: impl FnOnce() -> Arc<FileMapping>) -> Result<Vec<MappedExtent>> {
        self.check_running()?;
        let _journal = self.journal.as_ref().map(|journal| journal.lock());
        let mapping = mapping();
        let block_size = u64::from(self.superblock.block_size());
        let (start, end) = (range.start / block_size, range.end.div_ceil(block_size));
        let extents = mapping.extents().iter().filter_map(|extent| {
            let (first, last) = (extent.logical.max(start), (extent.logical + u64::from(extent.blocks)).min(end));
            (first < last).then(|| Extent {
                logical: first, physical: extent.physical + (first - extent.logical), blocks: (last - first) as u32, ..*extent
            })
        });
        let parts = self.superblock.shared_parts(&self.reader(), extents, limit).map_err(writer_error)?;
        parts.into_iter().map(|(extent, is_shared)| Ok(MappedExtent {
            offset: extent.logical * block_size,
            device_offset: self.superblock.fsb_offset(extent.physical).map_err(writer_error)?,
            length: u64::from(extent.blocks) * block_size,
            is_unwritten: extent.unwritten,
            is_shared,
        })).collect()
    }

    /// Returns whether a clone would change the destination, or an error if the files cannot share blocks.
    pub(super) fn check_clone(&self, source: &XfsInode, destination: &XfsInode) -> Result<bool> {
        if !self.superblock.shares_blocks() { return Err(errno!(EOPNOTSUPP, "the xfs volume has no reflink feature")); }
        let size = source.size();
        if size == 0 { return Ok(false); }
        if source.ino() == destination.ino() { return Err(errno!(EINVAL, "a file cannot share its own blocks")); }
        if size < destination.size() && !size.is_multiple_of(self.superblock.block_size() as usize) {
            return Err(errno!(EINVAL, "the source ends within a block of a longer file"));
        }
        Ok(true)
    }

    /// Durably makes a file share the blocks of another one, up to the end of the source.
    ///
    /// Updates the destination's attributes and mapping, but not its page cache.
    /// An error can leave a part of the destination changed.
    pub(super) fn clone_file(&self, source: &XfsInode, destination: &XfsInode) -> Result<()> {
        let journal = self.journal.as_ref().ok_or_else(|| errno!(EROFS, "xfs is mounted read-only"))?;
        let mut journal = journal.lock();
        // The sizes can have changed before this lock.
        if !self.check_clone(source, destination)? { return Ok(()); }
        let reader = self.reader();
        let clone = FileClone {
            source: source.ino(), destination: destination.ino(), permissions: destination.permissions(), time: now(),
        };
        loop {
            let more = journal.clone_file(&mut RecoveryDevice::new(&reader, &self.access), clone).map_err(journal_error)?;
            self.adopt(&mut journal, destination)?;
            if !more { return Ok(()); }
        }
    }

    /// Durably changes a file's size and frees the blocks after its end.
    ///
    /// Updates the inode's attributes and mapping, but not its page cache.
    /// The size can be the new one even after an error. Blocks that cannot be
    /// freed once the size changed stay with the file until its next resize.
    pub(super) fn resize_file(&self, inode: &XfsInode, size: u64) -> Result<()> {
        let journal = self.journal.as_ref().ok_or_else(|| errno!(EROFS, "xfs is mounted read-only"))?;
        let mut journal = journal.lock();
        let reader = self.reader();
        let resize = file_resize(inode, size);
        let mut resized = false;
        loop {
            match journal.resize(&mut RecoveryDevice::new(&reader, &self.access), resize) {
                Ok(more) => {
                    self.adopt(&mut journal, inode)?;
                    if !more { return Ok(()); }
                    resized = true;
                }
                Err(JournalError::Refused(_)) if resized => return Ok(()),
                Err(error) => return Err(journal_error(error)),
            }
        }
    }

    /// Fails if a file's size cannot change or if blocks after the new end cannot be freed.
    pub(super) fn check_resize(&self, inode: &XfsInode, size: u64) -> Result<()> {
        let journal = self.journal.as_ref().ok_or_else(|| errno!(EROFS, "xfs is mounted read-only"))?;
        journal.lock().check_resize(&self.reader(), file_resize(inode, size)).map_err(journal_error)
    }

    /// Durably creates a file in a directory and returns its inode number.
    ///
    /// Updates the directory's attributes and entries.
    pub(super) fn create_file(&self, directory: &XfsInode, name: &[u8], kind: NewKind, permissions: u16, uid: u32, gid: u32) -> Result<u64> {
        let journal = self.journal.as_ref().ok_or_else(|| errno!(EROFS, "xfs is mounted read-only"))?;
        let mut journal = journal.lock();
        let reader = self.reader();
        let file = NewFile { directory: directory.ino(), name, kind, permissions, uid, gid, time: journal.storable_time(now()) };
        let number = journal.create(&mut RecoveryDevice::new(&reader, &self.access), file).map_err(journal_error)?;
        self.adopt_names(&mut journal, directory)?;
        Ok(number)
    }

    /// Durably adds a name of a file to a directory.
    ///
    /// Updates the attributes of both and the directory's entries.
    pub(super) fn add_name(&self, directory: &XfsInode, name: &[u8], child: &XfsInode) -> Result<()> {
        self.change_name(directory, name, child, |journal, device, link| journal.link(device, link))
    }

    /// Durably removes a name of a file from a directory.
    ///
    /// Updates the attributes of both and the directory's entries.
    pub(super) fn remove_name(&self, directory: &XfsInode, name: &[u8], child: &XfsInode) -> Result<()> {
        self.change_name(directory, name, child, |journal, device, removal| journal.remove(device, removal).map(drop))
    }

    fn change_name(
        &self, directory: &XfsInode, name: &[u8], child: &XfsInode,
        change: impl FnOnce(&mut Journal, &mut RecoveryDevice, NameChange) -> core::result::Result<(), JournalError>,
    ) -> Result<()> {
        let journal = self.journal.as_ref().ok_or_else(|| errno!(EROFS, "xfs is mounted read-only"))?;
        let mut journal = journal.lock();
        let reader = self.reader();
        let names = NameChange { directory: directory.ino(), name, inode: child.ino(), time: journal.storable_time(now()) };
        change(&mut journal, &mut RecoveryDevice::new(&reader, &self.access), names).map_err(journal_error)?;
        self.adopt_names(&mut journal, child)?;
        self.adopt_names(&mut journal, directory)
    }

    /// Durably replaces a name of a file by another one, which another file can lose.
    ///
    /// Updates the attributes of all files and the entries of all directories.
    pub(super) fn rename(
        &self, (directory, name): (&XfsInode, &[u8]), file: &XfsInode, (new_directory, new_name): (&XfsInode, &[u8]), replaced: Option<&XfsInode>,
    ) -> Result<()> {
        let journal = self.journal.as_ref().ok_or_else(|| errno!(EROFS, "xfs is mounted read-only"))?;
        let mut journal = journal.lock();
        let rename = Rename {
            directory: directory.ino(), name, inode: file.ino(), new_directory: new_directory.ino(), new_name,
            replaced: replaced.map(XfsInode::ino), time: journal.storable_time(now()),
        };
        journal.rename(&mut RecoveryDevice::new(&self.reader(), &self.access), rename).map_err(|error| match error {
            // Linux reports this error for XFS, and ENOTEMPTY only for rmdir.
            JournalError::NotEmpty => errno!(EEXIST, "the replaced xfs directory is not empty"),
            error => journal_error(error),
        })?;
        for inode in [Some(file), replaced, Some(directory), Some(new_directory)].into_iter().flatten() {
            self.adopt_names(&mut journal, inode)?;
        }
        Ok(())
    }

    /// Gives a file the links, or a directory the entries, that a transaction committed.
    fn adopt_names(&self, journal: &mut Journal, inode: &XfsInode) -> Result<()> {
        if inode.type_() == InodeType::Dir {
            let (raw, entries) = self.read_committed(journal, inode, |journal, raw| journal.read_dir(&self.reader(), raw))?;
            inode.apply_committed_entries(&raw, entries);
        } else {
            let (raw, ()) = self.read_committed(journal, inode, |_, _| Ok(()))?;
            inode.apply_committed_links(&raw);
        }
        Ok(())
    }

    /// Durably frees a file that has no links and that nothing uses any more.
    pub(super) fn reclaim_file(&self, inode: u64) -> Result<()> {
        let journal = self.journal.as_ref().ok_or_else(|| errno!(EROFS, "xfs is mounted read-only"))?;
        let reader = self.reader();
        // Others can use the journal between the transactions of a large file.
        while journal.lock().reclaim(&mut RecoveryDevice::new(&reader, &self.access), inode).map_err(journal_error)? {}
        Ok(())
    }

    /// Gives the file the state that a transaction committed.
    fn adopt(&self, journal: &mut Journal, inode: &XfsInode) -> Result<()> {
        let (raw, mapping) = self.read_committed(journal, inode, |_, raw| self.superblock.file_mapping(&self.reader(), raw))?;
        inode.apply_committed_change(&raw, mapping);
        Ok(())
    }

    /// Reads an inode and its contents after a transaction changed them.
    fn read_committed<T>(
        &self, journal: &mut Journal, inode: &XfsInode,
        contents: impl FnOnce(&Journal, &aster_xfs::Inode) -> core::result::Result<T, aster_xfs::Error>,
    ) -> Result<(aster_xfs::Inode, T)> {
        self.superblock.read_inode(&self.reader(), inode.ino())
            .and_then(|raw| contents(journal, &raw).map(|contents| (raw, contents)))
            .map_err(|error| {
                // The change is durable, but this mount cannot show it.
                journal.shut_down();
                format_error(error)
            })
    }

    pub(super) fn is_writable(&self) -> bool { self.journal.is_some() }

    /// Fails after a failed publication shut the journal down.
    pub(super) fn check_running(&self) -> Result<()> {
        if self.journal.as_ref().is_some_and(|journal| journal.lock().is_shut_down()) {
            return Err(errno!(EIO, "xfs shut down after a failed metadata write"));
        }
        Ok(())
    }

    pub(super) fn device(&self) -> &Arc<dyn BlockDevice> { &self.device }
    pub(super) fn reader(&self) -> DeviceReader { DeviceReader(self.device.clone()) }
    pub(super) fn format(&self) -> &Superblock { &self.superblock }
    pub(super) fn block_size(&self) -> usize { self.superblock.block_size() as usize }
}

fn open_read_only(device: &Arc<dyn BlockDevice>, reader: &DeviceReader) -> Result<(BlockAccessGuard, Superblock)> {
    let access = BlockAccessGuard::acquire(device.as_ref(), BlockAccess::Shared)?;
    let superblock = read_superblock(reader)?;
    let needs_exclusive = prepare_replay(&superblock, reader).map_err(format_error)?.is_needed();
    let (access, superblock) = if needs_exclusive {
        drop(access);
        let access = BlockAccessGuard::acquire(device.as_ref(), BlockAccess::Exclusive)?;
        let superblock = recover_exclusively(reader, &access)?;
        (access, superblock)
    } else {
        (access, superblock)
    };
    validate_allocation_groups(&superblock, reader)?;
    Ok((access, superblock))
}

fn open_writable(device: &Arc<dyn BlockDevice>, reader: &DeviceReader) -> Result<(BlockAccessGuard, Superblock, Journal)> {
    let writer = cfg!(feature = "xfs_rw_experimental");
    let access = BlockAccessGuard::acquire(device.as_ref(), if writer { BlockAccess::Exclusive } else { BlockAccess::Shared })?;
    let superblock = read_superblock(reader)?;
    validate_allocation_groups(&superblock, reader)?;
    if !writer {
        return Err(errno!(EROFS, "xfs mounts are read-only"));
    }
    Journal::admit(&RecoveryDevice::new(reader, &access)).map_err(writer_error)?;
    let superblock = recover_exclusively(reader, &access)?;
    validate_allocation_groups(&superblock, reader)?;
    let journal = Journal::open(&RecoveryDevice::new(reader, &access)).map_err(writer_error)?;
    Ok((access, superblock, journal))
}

fn validate_allocation_groups(superblock: &Superblock, reader: &DeviceReader) -> Result<()> {
    let sector_size = usize::from(superblock.sector_size());
    for agno in 0..superblock.ag_count() {
        let base = u64::from(agno) * u64::from(superblock.ag_blocks()) * u64::from(superblock.block_size());
        let sector = u64::from(superblock.sector_size());
        let agf = reader.read_at(base + sector, sector_size).ok_or_else(|| errno!(EIO, "failed to read xfs agf"))?;
        let agi = reader.read_at(base + 2 * sector, sector_size).ok_or_else(|| errno!(EIO, "failed to read xfs agi"))?;
        let agfl = reader.read_at(base + 3 * sector, sector_size).ok_or_else(|| errno!(EIO, "failed to read xfs agfl"))?;
        superblock.validate_ag(agno, &agf, &agi, &agfl).map_err(|_| errno!(EIO, "invalid xfs allocation group header"))?;
    }
    Ok(())
}

/// Replays the log and frees the files that were deleted but still open at a crash, and the blocks of unfinished copies.
fn recover_exclusively(reader: &DeviceReader, access: &BlockAccessGuard) -> Result<Superblock> {
    let superblock = read_superblock(reader)?;
    let mut device = RecoveryDevice::new(reader, access);
    let replay = prepare_replay(&superblock, reader).map_err(format_error)?;
    replay.write_homes(&mut device).map_err(format_error)?;
    let superblock = read_superblock(reader)?;
    if superblock.deleted_inodes(reader).map_err(format_error)?.is_empty()
        && superblock.unfinished_copies(reader).map_err(format_error)?.is_empty() {
        replay.close_log(&mut device).map_err(format_error)?;
        return Ok(superblock);
    }
    let mut journal = match Journal::resume(&mut device) {
        Ok(journal) => journal,
        // The volume is consistent, but these blocks stay in use until `xfs_repair` frees them.
        Err(JournalError::Refused(aster_xfs::Error::Unsupported)) => {
            replay.close_log(&mut device).map_err(format_error)?;
            return Ok(superblock);
        }
        Err(error) => return Err(journal_error(error)),
    };
    journal.reclaim_deleted(&mut device)
        .and_then(|()| journal.free_unfinished_copies(&mut device))
        .and_then(|()| journal.close(&mut device))
        .map_err(journal_error)?;
    read_superblock(reader)
}

fn read_superblock(reader: &DeviceReader) -> Result<Superblock> {
    let first = reader.read_at(0, 512).ok_or_else(|| errno!(EIO, "failed to read xfs superblock"))?;
    if first.get(..4) != Some(b"XFSB") { return Err(errno!(EINVAL, "invalid xfs magic")); }
    let sector = first.get(102..104).ok_or_else(|| errno!(EUCLEAN, "invalid xfs superblock"))?;
    let sector_size = usize::from(u16::from_be_bytes([sector[0], sector[1]]));
    if !(512..=32768).contains(&sector_size) || !sector_size.is_power_of_two() { return Err(errno!(EUCLEAN, "invalid xfs sector size")); }
    let raw = reader.read_at(0, sector_size).ok_or_else(|| errno!(EIO, "failed to read xfs superblock"))?;
    Superblock::decode(&raw, aster_xfs::MountMode::ReadOnly).map_err(format_error)
}

/// Describes a resize that happens now.
fn file_resize(inode: &XfsInode, size: u64) -> FileResize {
    FileResize { inode: inode.ino(), size, permissions: inode.permissions(), time: now() }
}

fn now() -> Timestamp {
    let now = FileTime::now();
    Timestamp { seconds: now.sec(), nanoseconds: now.nsec() }
}

fn format_error(error: aster_xfs::Error) -> Error {
    match error {
        aster_xfs::Error::Io => errno!(EIO, "failed to read xfs metadata"),
        aster_xfs::Error::BadMagic => errno!(EINVAL, "invalid xfs magic"),
        aster_xfs::Error::Corrupt => errno!(EUCLEAN, "invalid xfs metadata"),
        aster_xfs::Error::NeedsRepair => errno!(EUCLEAN, "xfs filesystem requires repair"),
        aster_xfs::Error::Unsupported => errno!(EINVAL, "unsupported xfs feature"),
        aster_xfs::Error::NeedsRecovery => errno!(EINVAL, "xfs log requires recovery"),
    }
}

fn writer_error(error: aster_xfs::Error) -> Error {
    match error {
        aster_xfs::Error::Unsupported => errno!(EOPNOTSUPP, "xfs writer does not support this filesystem or device"),
        error => format_error(error),
    }
}

fn journal_error(error: JournalError) -> Error {
    match error {
        JournalError::Refused(error) => writer_error(error),
        JournalError::NoSpace => errno!(ENOSPC, "xfs has no blocks to spare"),
        JournalError::Exists => errno!(EEXIST, "the xfs directory already has this name"),
        JournalError::Missing => errno!(ENOENT, "the xfs directory does not have this name"),
        JournalError::NotEmpty => errno!(ENOTEMPTY, "the xfs directory is not empty"),
        JournalError::DataFailed => errno!(EIO, "failed to write xfs file data"),
        JournalError::ShutDown | JournalError::Interrupted { .. } => {
            errno!(EIO, "xfs shut down after a failed metadata write")
        }
    }
}

impl FileSystem for Xfs {
    fn name(&self) -> &'static str { "xfs" }
    fn sync(&self) -> Result<()> {
        self.check_running()?;
        if self.device.sync()? != BioStatus::Complete { return Err(errno!(EIO, "failed to flush block device")); }
        Ok(())
    }
    fn put_super(&self) -> Result<()> {
        let Some(journal) = &self.journal else { return Ok(()) };
        journal.lock().close(&mut RecoveryDevice::new(&self.reader(), &self.access)).map_err(journal_error)
    }
    fn root_inode(&self) -> Arc<dyn Inode> { self.root.clone() }
    fn sb(&self) -> SuperBlock {
        let (free_blocks, (inodes, free_inodes)) = match &self.journal {
            Some(journal) => {
                let journal = journal.lock();
                (journal.free_blocks(), journal.inode_capacity())
            }
            None => (self.superblock.free_blocks(), self.superblock.inode_capacity()),
        };
        SuperBlock {
            magic: u64::from(aster_xfs::MAGIC), bsize: self.block_size(), blocks: self.superblock.data_blocks() as usize,
            bfree: free_blocks as usize, bavail: free_blocks as usize,
            files: inodes as usize, ffree: free_inodes as usize,
            fsid: 0, namelen: NAME_MAX, frsize: self.block_size(), flags: 0, container_dev_id: self.device.id(),
        }
    }
    fn max_name_len(&self) -> usize { NAME_MAX }
    fn flags(&self) -> FsFlags { if self.journal.is_some() { FsFlags::empty() } else { FsFlags::RDONLY } }
    fn fs_event_subscriber_stats(&self) -> &FsEventSubscriberStats { &self.events }
}
