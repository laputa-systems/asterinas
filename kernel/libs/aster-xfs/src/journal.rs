// SPDX-License-Identifier: MPL-2.0

//! Synchronous transactions for writable mounts.
//!
//! Each transaction publishes its log records, then its home sectors, flushing
//! after each step, so replay never needs an older transaction than the last one.
//! File data becomes durable before the transaction that makes it visible.
//! Closing the journal records a clean unmount. After any failed write or
//! flush the journal accepts no further updates, and log recovery completes
//! or discards the interrupted transaction.

use alloc::{vec, vec::Vec};

use crate::{
    SectorDevice, BlockReader, Error, MountMode, Superblock, Timestamp, be16, be32, be64, crc32c, directory::BlockDirectory,
    log::{self, EncodedRecord, LogHead, LogItem, LogOperation, LogState},
    recovery::read_log,
    space::{AGF_BUFFER, LoggedBuffer},
    timestamp, write_durably,
};

mod clone;
mod create;
mod entries;
mod extent_tree;
mod link;
mod remove;
mod rename;
mod write;
mod xattrs;

use extent_tree::Fork;
#[doc(inline)]
pub use clone::FileClone;
#[doc(inline)]
pub use create::{NewFile, NewKind};
#[doc(inline)]
pub use remove::NameChange;
#[doc(inline)]
pub use rename::Rename;
#[doc(inline)]
pub use write::{FileRange, FileResize, FileWrite};
#[doc(inline)]
pub use xattrs::{XattrChange, XattrNamespace};

const SECTOR: usize = 512;
const INODE_ITEM: u16 = 0x123b;
const INODE_CORE: u32 = 1;
const INODE_LOCAL: u32 = 2;
const INODE_LOCAL_ATTRIBUTES: u32 = 0x40;
const INODE_EXTENTS: u32 = 4;
const INODE_BTREE: u32 = 8;
const INODE_DEVICE: u32 = 0x10;
/// The format of a fork that the inode holds.
const LOCAL_FORMAT: u8 = 1;
const TRANSACTION_CLIENT: u8 = 0x69;
const START: u8 = 1;
const COMMIT: u8 = 2;
const TRANSACTION_MAGIC: u32 = 0x5452_414e;
const CHECKPOINT_TRANSACTION: u32 = 40;
const REALTIME_INHERIT: u16 = 0x100;
const EXTENT_SIZE: u16 = 0x800;
const EXTENT_SIZE_INHERIT: u16 = 0x1000;
const COW_EXTENT_SIZE: u64 = 4;
const FILE_TYPE_FEATURE: u32 = 1;
const SPARSE_INODES_FEATURE: u32 = 2;
const BIGTIME_FEATURE: u32 = 8;
const LARGE_COUNTS_FEATURE: u32 = 0x20;
const PARENT_POINTERS_FEATURE: u32 = 0x80;
const FREE_INODE_TREE_FEATURE: u32 = 1;
/// The version flag of a volume whose names differ in more than case.
const IGNORES_CASE: u16 = 0x4000;
/// The version flag of a volume with extended attributes.
const HAS_XATTRS: u16 = 0x10;
const BIGTIME: u64 = 8;
const LARGE_EXTENT_COUNTS: u64 = 16;
const NULL_AGINO: u32 = u32::MAX;
/// The first and the last second that Linux accepts for a timestamp in the bigtime format.
const BIGTIME_SECONDS: (i64, i64) = (-(1 << 31), 16_299_260_424);

/// A journaled update that did not complete.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JournalError {
    /// The update was refused before any write.
    Refused(Error),
    /// An earlier publication failed, so no further updates are accepted.
    ShutDown,
    /// No allocation group has blocks to spare, or the volume has as many inodes as it can have.
    NoSpace,
    /// The directory already has an entry with this name.
    Exists,
    /// The directory has no entry with this name for this inode.
    Missing,
    /// The directory to remove still has entries.
    NotEmpty,
    /// Writing file data failed. The filesystem's metadata did not change.
    DataFailed,
    /// A write or flush failed and the journal shut down.
    ///
    /// With `committed: true`, the transaction was durable before the failure.
    /// With `committed: false`, the outcome is unknown; the record may still replay.
    Interrupted { committed: bool },
}

impl core::fmt::Display for JournalError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Refused(error) => write!(f, "journal update refused: {error}"),
            Self::ShutDown => f.write_str("journal shut down after a publication failure"),
            Self::NoSpace => f.write_str("no free blocks or inodes"),
            Self::Exists => f.write_str("the directory already has this name"),
            Self::Missing => f.write_str("the directory does not have this name"),
            Self::NotEmpty => f.write_str("the directory is not empty"),
            Self::DataFailed => f.write_str("writing file data failed"),
            Self::Interrupted { committed: true } => {
                f.write_str("journal publication failed after commit")
            }
            Self::Interrupted { committed: false } => {
                f.write_str("journal publication failed with unknown commit outcome")
            }
        }
    }
}

impl From<Error> for JournalError {
    fn from(error: Error) -> Self { Self::Refused(error) }
}

impl core::error::Error for JournalError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Refused(error) => Some(error),
            Self::ShutDown | Self::NoSpace | Self::Exists | Self::Missing | Self::NotEmpty | Self::DataFailed | Self::Interrupted { .. } => None,
        }
    }
}

/// New values for some attributes of an inode. The others stay as they are.
#[derive(Clone, Copy, Debug, Default)]
pub struct AttributeChange {
    pub permissions: Option<u16>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub atime: Option<Timestamp>,
    pub mtime: Option<Timestamp>,
    pub ctime: Option<Timestamp>,
}

/// The writer of a clean XFS log on an exclusively held device.
#[derive(Debug)]
pub struct Journal {
    superblock: Superblock,
    clusters: InodeClusters,
    bigtime: bool,
    /// Whether the volume has the features that the creation and removal of inodes need, and no others that concern it.
    creates_inodes: bool,
    /// Whether each file records its names and their directories.
    has_parent_pointers: bool,
    /// Whether a file can have extended attributes.
    has_xattrs: bool,
    /// The second flags field of new inodes.
    new_flags: u64,
    realtime_extent_blocks: u32,
    log_offset: u64,
    log_blocks: usize,
    head: Option<LogHead>,
    /// The LSN of the last transaction, unless an unmount record follows it.
    last_transaction: Option<u64>,
    /// Directories with entries in blocks as they are on disk, with the last changed one first.
    known_directories: Vec<BlockDirectory>,
}

#[derive(Clone, Copy, Debug)]
struct InodeClusters {
    blocks: u64,
    alignment_mask: u64,
}

struct Publication {
    /// The transaction, whose last record commits it.
    records: Vec<EncodedRecord>,
    /// Zeroes for the first sectors of blocks that the transaction starts to use. Replay skips
    /// a block that seems to be newer, so old contents must not look like one.
    unused: Vec<(u64, [u8; SECTOR])>,
    /// The changed sectors without a metadata object's LSN.
    bodies: Vec<(u64, [u8; SECTOR])>,
    /// The sectors that hold each object's LSN. Linux does not replay an
    /// object whose LSN is current, so these must become durable last.
    headers: Vec<(u64, [u8; SECTOR])>,
}

/// The new contents of an inode's core and forks.
struct InodeUpdate {
    number: u64,
    home: u64,
    /// The inode on disk.
    old: Vec<u8>,
    core: [u8; 176],
    /// The forks that change, with the data fork first.
    forks: Vec<Fork>,
    /// The inode that follows this one in a list of deleted files, if that changes.
    next_deleted: Option<u32>,
}

impl InodeUpdate {
    /// Returns the forks to log. Linux logs no data fork for a file without extents.
    fn logged_forks(&self) -> impl Iterator<Item = &Fork> { self.forks.iter().filter(|fork| !fork.image.is_empty()) }
}

impl Journal {
    /// Checks, without writing, that the journal can open on this device.
    ///
    /// Admission does not depend on the log, so it can refuse a writable
    /// mount before log recovery writes anything.
    ///
    /// # Errors
    /// Returns `Unsupported` for unsupported writable features or geometry,
    /// and other errors for invalid metadata or failed reads.
    pub fn admit(device: &impl SectorDevice) -> Result<(), Error> { Self::describe(device).map(drop) }

    /// Opens the journal at the head of a clean log.
    ///
    /// Log recovery must already be complete. The device must stay
    /// exclusively held and unchanged by other writers while the journal is
    /// open.
    ///
    /// # Errors
    /// Returns the errors of [`Journal::admit`], `NeedsRecovery` for a dirty
    /// log or one with torn records after its head, and `Corrupt` for an invalid clean log.
    pub fn open(device: &impl SectorDevice) -> Result<Self, Error> {
        let (journal, is_clean) = Self::at_head(device)?;
        if is_clean { Ok(journal) } else { Err(Error::NeedsRecovery) }
    }

    /// Opens the journal after [`PreparedReplay::write_homes`], to free deleted files and the blocks of unfinished copies.
    ///
    /// Linux frees those only when it recovers a log. So this keeps a dirty
    /// log dirty, with one transaction that changes nothing in place of the
    /// replayed ones. The device must meet the conditions of [`Journal::open`].
    ///
    /// # Errors
    /// Returns `Refused` with the errors of [`Journal::open`], and `Interrupted` if the transaction fails.
    ///
    /// [`PreparedReplay::write_homes`]: crate::recovery::PreparedReplay::write_homes
    pub fn resume(device: &mut impl SectorDevice) -> Result<Self, JournalError> {
        let (mut journal, is_clean) = Self::at_head(device).map_err(JournalError::Refused)?;
        if !is_clean {
            let publication = journal.prepare_unchanged(device).map_err(JournalError::Refused)?;
            journal.publish(device, publication)?;
        }
        Ok(journal)
    }

    /// Prepares a transaction that logs the first group's header as it is.
    fn prepare_unchanged(&self, device: &impl BlockReader) -> Result<Publication, Error> {
        let head = self.head.ok_or(Error::NeedsRecovery)?;
        let offset = SECTOR as u64;
        let image = device.read_at(offset, SECTOR).ok_or(Error::Io)?;
        self.prepare_transaction(device, head, &[LoggedBuffer { offset, kind: AGF_BUFFER, image, replaces_unused: false }], &[])
    }

    /// Returns a journal at the head of the log, and whether the log is clean.
    fn at_head(device: &impl SectorDevice) -> Result<(Self, bool), Error> {
        let mut journal = Self::describe(device)?;
        let superblock = &journal.superblock;
        let (head, is_clean) = match superblock.check_clean_log(device) {
            Ok(()) => (LogHead { block: 2, cycle: 1, previous: 0 }, true),
            Err(Error::NeedsRecovery) => {
                let log = read_log(superblock, device, journal.log_offset)?;
                let state = log::discover(&log, &superblock.filesystem_uuid)?;
                let head = log::head_after(&log, state.head())?;
                if !log::stale_sectors(&log, head)?.is_empty() { return Err(Error::NeedsRecovery); }
                (head, matches!(state, LogState::Clean { .. }))
            }
            Err(error) => return Err(error),
        };
        journal.head = Some(head);
        Ok((journal, is_clean))
    }

    pub(crate) fn describe(device: &impl BlockReader) -> Result<Self, Error> {
        let sector = device.read_at(0, SECTOR).ok_or(Error::Io)?;
        let superblock = Superblock::decode(&sector, MountMode::ReadWrite)?;
        let realtime_extent_blocks = be32(&sector, 80)?;
        if usize::from(superblock.sector_size) != SECTOR
            || !matches!((sector[193], be16(&sector, 194)?), (0, 0) | (9, 512))
            || !matches!(be32(&sector, 196)?, 0 | 1 | 512) || realtime_extent_blocks == 0
            // Linux would trust quota usage that the writer does not update.
            || be16(&sector, 176)? != 0 {
            return Err(Error::Unsupported);
        }
        let clusters = InodeClusters::new(&superblock, be16(&sector, 100)? & 0x80 != 0)?;
        let log_offset = superblock.fsb_offset(superblock.log_start)?;
        let log_bytes = u64::from(superblock.log_blocks) * u64::from(superblock.block_size);
        let log_blocks = usize::try_from(log_bytes / SECTOR as u64).map_err(|_| Error::Unsupported)?;
        let features = be32(&sector, 216)?;
        let bigtime = features & BIGTIME_FEATURE != 0;
        let new_flags = if bigtime { BIGTIME } else { 0 } | if features & LARGE_COUNTS_FEATURE != 0 { LARGE_EXTENT_COUNTS } else { 0 };
        let needed = FILE_TYPE_FEATURE | SPARSE_INODES_FEATURE;
        let creates_inodes = features & needed == needed && be32(&sector, 212)? & FREE_INODE_TREE_FEATURE != 0
            && be16(&sector, 100)? & IGNORES_CASE == 0;
        Ok(Self {
            superblock, clusters, bigtime, creates_inodes, has_parent_pointers: features & PARENT_POINTERS_FEATURE != 0,
            has_xattrs: be16(&sector, 100)? & HAS_XATTRS != 0, new_flags, realtime_extent_blocks, log_offset,
            log_blocks, head: None, last_transaction: None, known_directories: Vec::new(),
        })
    }

    /// Refuses all further updates and leaves the log for recovery.
    pub fn shut_down(&mut self) { self.head = None; }

    /// Reports whether the journal stopped accepting updates, after a failed publication or a close.
    pub fn is_shut_down(&self) -> bool { self.head.is_none() }

    /// Durably changes attributes of an inode in one transaction.
    ///
    /// The inode core is logged with its change counter incremented, as
    /// Linux logs such a change. Success means that the transaction and the
    /// inode's home sector are durable.
    ///
    /// # Errors
    /// Returns `Refused` for invalid or unsupported updates,
    /// `ShutDown` after an earlier failure, and `Interrupted` when this publication fails.
    pub fn set_attributes(
        &mut self, device: &mut impl SectorDevice, inode: u64, change: AttributeChange,
    ) -> Result<(), JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        let publication = self.prepare_attributes(device, head, inode, change).map_err(JournalError::Refused)?;
        self.publish(device, publication)
    }

    fn prepare_attributes(
        &self, device: &impl BlockReader, head: LogHead, inode: u64, change: AttributeChange,
    ) -> Result<Publication, Error> {
        let inode_size = usize::from(self.superblock.inode_size);
        let home = self.superblock.inode_offset(inode)?;
        let old = device.read_at(home, inode_size).ok_or(Error::Io)?;
        if old.len() != inode_size { return Err(Error::Io); }
        let core = self.log_dinode(&old, inode, change)?;
        self.prepare_transaction(device, head, &[], &[InodeUpdate { number: inode, home, old, core, forks: Vec::new(), next_deleted: None }])
    }

    /// Returns the time closest to `time` that an inode can store.
    pub fn storable_time(&self, time: Timestamp) -> Timestamp {
        let (first, last) = if self.bigtime { BIGTIME_SECONDS } else { (i64::from(i32::MIN), i64::from(i32::MAX)) };
        // Linux drops the nanoseconds at both ends of the range.
        if time.seconds <= first { return Timestamp { seconds: first, nanoseconds: 0 }; }
        if time.seconds >= last { return Timestamp { seconds: last, nanoseconds: 0 }; }
        time
    }

    /// Prepares one transaction that logs whole buffers and inodes.
    fn prepare_transaction(
        &self, device: &impl BlockReader, head: LogHead, buffers: &[LoggedBuffer], inodes: &[InodeUpdate],
    ) -> Result<Publication, Error> {
        let mut items = Vec::new();
        for buffer in buffers { items.push(log::full_buffer_item(buffer.offset, buffer.kind, &buffer.image)?); }
        for inode in inodes {
            let mut regions = vec![self.clusters.format(&self.superblock, inode)?.to_vec(), inode.core.to_vec()];
            regions.extend(inode.logged_forks().filter(|fork| fork.field != INODE_DEVICE).map(|fork| {
                let mut region = fork.image.clone();
                region.resize(region.len().next_multiple_of(4), 0);
                region
            }));
            items.push(LogItem { regions });
        }
        // Replay changes the lists after the inodes.
        for inode in inodes {
            let Some(next) = inode.next_deleted else { continue };
            items.push(log::next_unlinked_item(&self.clusters.format(&self.superblock, inode)?, &inode.old, next)?);
        }
        let transaction = u32::try_from(head.block).map_err(|_| Error::Corrupt)?.wrapping_add(1);
        let mut header = [0; 16];
        header[0..4].copy_from_slice(&TRANSACTION_MAGIC.to_le_bytes());
        header[4..8].copy_from_slice(&CHECKPOINT_TRANSACTION.to_le_bytes());
        header[8..12].copy_from_slice(&transaction.to_le_bytes());
        let region_count: usize = items.iter().map(|item| item.regions.len()).sum();
        header[12..16].copy_from_slice(&u32::try_from(region_count).map_err(|_| Error::Unsupported)?.to_le_bytes());
        let operation = |flags, region| LogOperation { transaction, client: TRANSACTION_CLIENT, flags, region };
        let mut operations = vec![operation(START, &[]), operation(0, &header)];
        operations.extend(items.iter().flat_map(|item| &item.regions).map(|region| operation(0, region)));
        operations.push(operation(COMMIT, &[]));
        let uuid = &self.superblock.filesystem_uuid;
        let records = log::encode_transaction(self.log_blocks, head, uuid, &operations)?;
        let lsn = head.lsn();

        let (buffer_items, inode_items) = items.split_at(buffers.len());
        let mut publication = Publication { records, unused: Vec::new(), bodies: Vec::new(), headers: Vec::new() };
        for (item, inode) in inode_items.iter().zip(inodes) {
            let mut image = log::prepare_inode_update(&self.superblock, item, &inode.old, lsn)?;
            if image.get(2..4) != Some(&[inode.core[3], inode.core[2]]) || be64(&image, 112)? != lsn {
                return Err(Error::Corrupt);
            }
            if let Some(next) = inode.next_deleted { log::set_next_unlinked(&mut image, next); }
            // Replay rebuilds an inode only from an intact old one.
            let sectors = changed_sectors(device, inode.home, &image)?;
            if sectors.len() != 1 { return Err(Error::Unsupported); }
            publication.headers.extend(sectors);
        }
        for (item, buffer) in buffer_items.iter().zip(buffers) {
            let mut old = device.read_at(buffer.offset, buffer.image.len()).ok_or(Error::Io)?;
            if buffer.replaces_unused {
                old[..SECTOR].fill(0);
                publication.unused.push((buffer.offset, [0; SECTOR]));
            }
            let image = log::prepare_buffer_update(&self.superblock, item, &old, lsn)?;
            // Replay keeps a block whose LSN is newer than the log, and would so undo this update.
            if image == old { return Err(Error::Corrupt); }
            for (offset, sector) in changed_sectors(device, buffer.offset, &image)? {
                // The LSN of an AGF and of a B-tree block is in the first sector.
                let group = if offset == buffer.offset { &mut publication.headers } else { &mut publication.bodies };
                group.push((offset, sector));
            }
        }
        Ok(publication)
    }

    fn log_dinode(
        &self, old: &[u8], inode: u64, change: AttributeChange,
    ) -> Result<[u8; 176], Error> {
        let AttributeChange { permissions, uid, gid, atime, mtime, ctime } = change;
        let old_mode = be16(old, 2)?;
        let mode = permissions.map_or(old_mode, |permissions| old_mode & 0xf000 | permissions);
        if permissions.is_some_and(|permissions| permissions & !0o7777 != 0)
            || [atime, mtime, ctime].iter().flatten().any(|time| time.nanoseconds >= 1_000_000_000) {
            return Err(Error::Unsupported);
        }
        let mut flags = be16(old, 90)?;
        let mut flags2 = be64(old, 120)?;
        let mut extent_size = be32(old, 72)?;
        let mut cow_extent_size = be32(old, 128)?;
        let disk_bigtime = flags2 & BIGTIME != 0;
        if self.bigtime { flags2 |= BIGTIME; }
        if flags & REALTIME_INHERIT != 0 {
            if flags & EXTENT_SIZE_INHERIT != 0 && extent_size % self.realtime_extent_blocks != 0 {
                flags &= !(EXTENT_SIZE | EXTENT_SIZE_INHERIT);
                extent_size = 0;
            }
            if flags2 & COW_EXTENT_SIZE != 0 && cow_extent_size % self.realtime_extent_blocks != 0 {
                flags2 &= !COW_EXTENT_SIZE;
                cow_extent_size = 0;
            }
        }
        let large_counts = flags2 & LARGE_EXTENT_COUNTS != 0;
        let mut core = [0; 176];
        core[0..2].copy_from_slice(&0x494eu16.to_le_bytes());
        core[2..4].copy_from_slice(&mode.to_le_bytes());
        core[4] = 3;
        core[5] = old[5];
        for offset in [20, 22, 88] {
            core[offset..offset + 2].copy_from_slice(&be16(old, offset)?.to_le_bytes());
        }
        core[8..12].copy_from_slice(&uid.map_or_else(|| be32(old, 8), Ok)?.to_le_bytes());
        core[12..16].copy_from_slice(&gid.map_or_else(|| be32(old, 12), Ok)?.to_le_bytes());
        for offset in [16, 76, 84, 92] {
            core[offset..offset + 4].copy_from_slice(&be32(old, offset)?.to_le_bytes());
        }
        for offset in [56, 64] {
            core[offset..offset + 8].copy_from_slice(&be64(old, offset)?.to_le_bytes());
        }
        if large_counts {
            core[24..32].copy_from_slice(&be64(old, 24)?.to_le_bytes());
        } else {
            core[80..82].copy_from_slice(&be16(old, 80)?.to_le_bytes());
        }
        for (offset, new) in [(32, atime), (40, mtime), (48, ctime), (144, None)] {
            let time = new.map_or_else(|| timestamp(old, offset, disk_bigtime), Ok)?;
            core[offset..offset + 8].copy_from_slice(&log_timestamp(time, flags2 & BIGTIME != 0)?);
        }
        core[72..76].copy_from_slice(&extent_size.to_le_bytes());
        core[82] = old[82];
        core[83] = old[83];
        core[90..92].copy_from_slice(&flags.to_le_bytes());
        core[96..100].copy_from_slice(&NULL_AGINO.to_le_bytes());
        core[104..112].copy_from_slice(&be64(old, 104)?.wrapping_add(1).to_le_bytes());
        core[120..128].copy_from_slice(&flags2.to_le_bytes());
        core[128..132].copy_from_slice(&cow_extent_size.to_le_bytes());
        core[152..160].copy_from_slice(&inode.to_le_bytes());
        core[160..176].copy_from_slice(&self.superblock.uuid);
        Ok(core)
    }

    fn publish(&mut self, device: &mut impl SectorDevice, publication: Publication) -> Result<(), JournalError> {
        let Publication { records, bodies, headers, .. } = publication;
        let first = self.head.take().ok_or(JournalError::ShutDown)?;
        let mut next = first;
        for record in records {
            next = record.next;
            write_durably(device, &log::device_sectors(self.log_offset, record.sectors))
                .map_err(|_| JournalError::Interrupted { committed: false })?;
        }
        for group in [bodies, headers] {
            if group.is_empty() { continue; }
            write_durably(device, &group).map_err(|_| JournalError::Interrupted { committed: true })?;
        }
        self.head = Some(next);
        self.last_transaction = Some(first.lsn());
        Ok(())
    }

    /// Returns the number of free blocks after the last transaction.
    pub fn free_blocks(&self) -> u64 { self.superblock.free_blocks }

    /// Returns [`Superblock::inode_capacity`] after the last transaction.
    pub fn inode_capacity(&self) -> (u64, u64) { self.superblock.inode_capacity() }

    /// Stores the inode and free block counts in the superblock.
    ///
    /// Transactions leave them alone: after a crash, both Asterinas and Linux
    /// recompute them from the allocation groups. A clean mount trusts them.
    fn write_counters(&self, device: &mut impl SectorDevice) -> Result<(), Error> {
        change_superblock(device, |sector| {
            sector[128..136].copy_from_slice(&self.superblock.inode_count.to_be_bytes());
            sector[136..144].copy_from_slice(&self.superblock.free_inodes.to_be_bytes());
            sector[144..152].copy_from_slice(&self.superblock.free_blocks.to_be_bytes());
        })
    }

    /// Records a clean unmount, so that the next mount has nothing to replay.
    ///
    /// Writes nothing if there was no transaction since the log was last
    /// clean. The journal accepts no updates afterwards.
    ///
    /// # Errors
    /// Returns `ShutDown` after an earlier failure or close, and
    /// `Interrupted` if the record may not be durable. The next mount then
    /// replays the last transaction again.
    pub fn close(&mut self, device: &mut impl SectorDevice) -> Result<(), JournalError> {
        let head = self.head.take().ok_or(JournalError::ShutDown)?;
        let Some(tail) = self.last_transaction else { return Ok(()) };
        let record = log::encode_unmount_record(self.log_blocks, head, tail, &self.superblock.filesystem_uuid)
            .map_err(JournalError::Refused)?;
        self.write_counters(device).map_err(|_| JournalError::Interrupted { committed: true })?;
        write_durably(device, &log::device_sectors(self.log_offset, record.sectors))
            .map_err(|_| JournalError::Interrupted { committed: true })
    }
}

impl InodeClusters {
    fn new(superblock: &Superblock, aligned: bool) -> Result<Self, Error> {
        let block_size = u64::from(superblock.block_size);
        let alignment = u64::from(superblock.inode_alignment);
        let scaled = 8192 * u64::from(superblock.inode_size) / 256;
        let bytes = if alignment >= scaled / block_size { scaled } else { 8192 };
        let blocks = if bytes > block_size { bytes / block_size } else { 1 };
        let cluster_alignment = if aligned && alignment >= blocks { alignment } else { 1 };
        if !cluster_alignment.is_power_of_two() || blocks > 1 && cluster_alignment == 1 {
            return Err(Error::Unsupported);
        }
        Ok(Self { blocks, alignment_mask: cluster_alignment - 1 })
    }

    fn format(&self, superblock: &Superblock, update: &InodeUpdate) -> Result<[u8; 56], Error> {
        let InodeUpdate { number: inode, home, .. } = *update;
        let shift = u32::from(superblock.inodes_per_block_log);
        let block = inode >> shift;
        let agno = block >> superblock.ag_block_log;
        let agbno = block & ((1u64 << superblock.ag_block_log) - 1);
        let cluster = if self.blocks == 1 { agbno } else {
            let offset = agbno & self.alignment_mask;
            agbno - offset + offset / self.blocks * self.blocks
        };
        let index = ((agbno - cluster) << shift) | (inode & ((1u64 << shift) - 1));
        let sectors_per_block = u64::from(superblock.block_size) / SECTOR as u64;
        let daddr = agno.checked_mul(u64::from(superblock.ag_blocks)).and_then(|first| first.checked_add(cluster))
            .and_then(|block| block.checked_mul(sectors_per_block)).ok_or(Error::Corrupt)?;
        let offset = index * u64::from(superblock.inode_size);
        if daddr.checked_mul(SECTOR as u64).and_then(|start| start.checked_add(offset)) != Some(home) {
            return Err(Error::Corrupt);
        }
        let length = u32::try_from(self.blocks * sectors_per_block).map_err(|_| Error::Unsupported)?;
        let mut format = [0; 56];
        format[0..2].copy_from_slice(&INODE_ITEM.to_le_bytes());
        let (mut regions, mut fields) = (2u16, INODE_CORE);
        for fork in update.logged_forks() {
            fields |= fork.field;
            // The format itself holds a device number.
            if fork.field == INODE_DEVICE { format[24..28].copy_from_slice(&fork.image); continue; }
            regions += 1;
            let at = if fork.field == INODE_LOCAL_ATTRIBUTES { 8 } else { 10 };
            format[at..at + 2].copy_from_slice(&u16::try_from(fork.image.len()).map_err(|_| Error::Unsupported)?.to_le_bytes());
        }
        format[2..4].copy_from_slice(&regions.to_le_bytes());
        format[4..8].copy_from_slice(&fields.to_le_bytes());
        format[16..24].copy_from_slice(&inode.to_le_bytes());
        format[40..48].copy_from_slice(&daddr.to_le_bytes());
        format[48..52].copy_from_slice(&length.to_le_bytes());
        format[52..56].copy_from_slice(&u32::try_from(offset).map_err(|_| Error::Corrupt)?.to_le_bytes());
        Ok(format)
    }
}

/// Returns the sectors that differ on the device once `image` is written at `offset`.
fn changed_sectors(
    device: &impl BlockReader, offset: u64, image: &[u8],
) -> Result<Vec<(u64, [u8; SECTOR])>, Error> {
    let first = offset - offset % SECTOR as u64;
    let start = (offset - first) as usize;
    let old = device.read_at(first, (start + image.len()).next_multiple_of(SECTOR)).ok_or(Error::Io)?;
    let mut new = old.clone();
    new[start..start + image.len()].copy_from_slice(image);
    Ok(new.as_chunks::<SECTOR>().0.iter().zip(old.as_chunks::<SECTOR>().0).enumerate()
        .filter(|(_, (new, old))| new != old)
        .map(|(index, (new, _))| (first + (index * SECTOR) as u64, *new)).collect())
}

fn log_timestamp(time: Timestamp, bigtime: bool) -> Result<[u8; 8], Error> {
    if bigtime {
        let seconds = time.seconds.checked_add(1 << 31).and_then(|seconds| u64::try_from(seconds).ok());
        let value = seconds.and_then(|seconds| seconds.checked_mul(1_000_000_000))
            .and_then(|value| value.checked_add(u64::from(time.nanoseconds))).ok_or(Error::Unsupported)?;
        return Ok(value.to_le_bytes());
    }
    let seconds = i32::try_from(time.seconds).map_err(|_| Error::Unsupported)?;
    let mut bytes = [0; 8];
    bytes[..4].copy_from_slice(&seconds.to_le_bytes());
    bytes[4..].copy_from_slice(&time.nanoseconds.to_le_bytes());
    Ok(bytes)
}

/// Changes the superblock without a transaction, as one sector is written completely or not at all.
fn change_superblock(device: &mut impl SectorDevice, change: impl FnOnce(&mut [u8; SECTOR])) -> Result<(), Error> {
    let old: [u8; SECTOR] = device.read_at(0, SECTOR).ok_or(Error::Io)?.try_into().map_err(|_| Error::Io)?;
    let mut sector = old;
    change(&mut sector);
    if sector == old { return Ok(()); }
    sector[224..228].fill(0);
    let crc = crc32c(0, &sector);
    sector[224..228].copy_from_slice(&crc.to_le_bytes());
    write_durably(device, &[(0, sector)])
}

#[cfg(test)]
mod tests;
