// SPDX-License-Identifier: MPL-2.0

//! Mount-time JBD2 recovery composition.
//!
//! Recovery is attempted only for images the format layer reports as
//! unclean or needing recovery. The filesystem state bits are cleared only
//! after the replayed image passes a fresh format analysis; a failed or
//! incomplete replay therefore never marks a broken filesystem clean.

extern crate alloc;

use alloc::vec::Vec;
use core::ops::Range;

use crate::{
    Admission, COMPAT_HAS_JOURNAL, Error, INCOMPAT_RECOVERY, RO_COMPAT_METADATA_CSUM, SB_CHECKSUM,
    SB_FEATURE_RO_COMPAT, STATE_CLEAN, SUPER_BLOCK_OFFSET, analyze, ext4_crc32c,
    jbd2::{self, JournalError, JournalSuperBlock, internal},
    reader::{
        BlockReader, BlockWriter, ROOT_INO, ReaderError, extent_tree_from, geometry_from,
        inode_offset_from, read_inode_with_checksum_from,
    },
    validate_superblock,
};

const MAX_INTERNAL_JOURNAL_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ORDERED_BLOCKS: usize = 1024;
const CHECKPOINT_SECTOR_SIZE: usize = 512;
const FILESYSTEM_SUPERBLOCK_SIZE: usize = 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplayError {
    Filesystem(Error),
    Read(ReaderError),
    Journal(internal::Error),
    NoPendingInternalJournal,
    UnsupportedJournalLayout,
    TargetInsideJournal,
    RecoveryMetadataChanged(u64),
    HomeWriteFailed(u64),
    HomeFlushFailed,
    CheckpointWriteFailed,
    CheckpointFlushFailed,
    InvalidRootDirectory,
    CleanSuperblockWriteFailed,
    CleanSuperblockFlushFailed,
    InvalidPublicationTarget(u64),
    PublicationSuperblockWriteFailed,
    PublicationFlushFailed,
    PublicationWriteFailed(u64),
}

impl core::fmt::Display for ReplayError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "ext4 journal recovery failed: {self:?}")
    }
}

impl core::error::Error for ReplayError {}

enum DirtyJournal {
    All,
    Windows(Vec<Range<usize>>),
}

/// A validated snapshot of the home-block writes selected from an internal journal.
pub struct PreparedInternalReplay {
    journal: Vec<u8>,
    writes: Vec<internal::Write>,
    block_size: usize,
    checkpoint: Option<(u64, [u8; CHECKPOINT_SECTOR_SIZE])>,
    recovery_metadata: [Range<u64>; 3],
    dirty: DirtyJournal,
}

impl core::fmt::Debug for PreparedInternalReplay {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PreparedInternalReplay")
            .field("block_size", &self.block_size)
            .field("write_count", &self.writes.len())
            .finish_non_exhaustive()
    }
}

impl PreparedInternalReplay {
    /// Iterates over destination byte offsets and full blocks in journal replay order.
    pub fn writes(&self) -> impl Iterator<Item = (u64, &[u8])> + '_ {
        let size = self.block_size;
        self.writes.iter().map(move |write| {
            let start = write.journal_block as usize * size;
            (write.fs_block * size as u64, &self.journal[start..start + size])
        })
    }
}

/// Prepares internal-journal home writes without changing the filesystem.
/// The caller must keep the device quiescent until the prepared writes are applied.
/// This does not prepare journal checkpoint or orphan cleanup writes.
///
/// # Errors
/// Rejects invalid metadata, unsupported journal mappings, and writes overlapping
/// the journal. The journal must use inline extents and fit
/// within 16 MiB.
pub fn prepare_internal_replay(
    reader: &dyn BlockReader,
) -> Result<PreparedInternalReplay, ReplayError> {
    prepare_internal_replay_with_buffer(reader, Vec::new(), None)
}

struct PublicationHint<'a> {
    header: &'a [u8],
    blocks: Vec<(u32, &'a [u8])>,
    block_size: usize,
    journal_size: usize,
}

fn prepare_internal_replay_with_buffer(
    reader: &dyn BlockReader,
    mut journal: Vec<u8>,
    hint: Option<&PublicationHint<'_>>,
) -> Result<PreparedInternalReplay, ReplayError> {
    let (info, uuid) = validate_superblock(reader, Admission::InspectJournal)
        .map_err(ReplayError::Filesystem)?;
    if info.features_incompat & INCOMPAT_RECOVERY == 0
        || info.features_compat & COMPAT_HAS_JOURNAL == 0
    {
        return Err(ReplayError::NoPendingInternalJournal);
    }
    let geometry = geometry_from(reader).map_err(ReplayError::Read)?;
    let inode = read_inode_with_checksum_from(
        reader, &geometry, info.journal_inum, info.metadata_checksum_seed,
    ).map_err(ReplayError::Read)?;
    let size = geometry.block_size;
    if inode.mode & 0xf000 != 0x8000 || inode.block_ptrs[6..8] != [0, 0]
        || inode.size == 0 || inode.size > MAX_INTERNAL_JOURNAL_BYTES
        || inode.size % size as u64 != 0
        || geometry.blocks_count.checked_mul(size as u64).is_none()
    {
        return Err(ReplayError::UnsupportedJournalLayout);
    }
    let extents = extent_tree_from(reader, &geometry, &inode).map_err(ReplayError::Read)?;
    let mut logical_end = 0;
    let mut physical_ranges = Vec::with_capacity(extents.len());
    for extent in &extents {
        if extent.unwritten || extent.logical_block != logical_end {
            return Err(ReplayError::UnsupportedJournalLayout);
        }
        logical_end += u64::from(extent.len);
        physical_ranges.push((extent.physical_block, extent.physical_block + u64::from(extent.len)));
    }
    physical_ranges.sort_unstable();
    if logical_end != inode.size / size as u64
        || physical_ranges.windows(2).any(|pair| pair[0].1 > pair[1].0)
    {
        return Err(ReplayError::UnsupportedJournalLayout);
    }

    let first_journal_offset = extents[0].physical_block * size as u64;
    journal.resize(inode.size as usize, 0);
    let mut matched = false;
    let mut observed = Vec::new();
    if let Some(hint) = hint.filter(|hint| hint.block_size == size && hint.journal_size == journal.len()) {
        matched = true;
        let mut seen = 0;
        for extent in &extents {
            let mut windows = Vec::new();
            let mut expected = Vec::new();
            if extent.logical_block == 0 {
                windows.push(0..FILESYSTEM_SUPERBLOCK_SIZE);
                expected.push((0usize, hint.header));
            }
            for &(logical, bytes) in &hint.blocks {
                let logical = u64::from(logical);
                if logical >= extent.logical_block && logical < extent.logical_block + u64::from(extent.len) {
                    let relative = (logical - extent.logical_block) as usize * size;
                    windows.push(relative..relative + size);
                    expected.push((logical as usize * size, bytes));
                }
            }
            let len = extent.len as usize * size;
            let parts = reader.read_sparse_windows(extent.physical_block * size as u64, len, &windows)
                .ok_or(ReplayError::Read(ReaderError::Truncated))?;
            if parts.len() != expected.len() { return Err(ReplayError::Read(ReaderError::Truncated)); }
            for ((offset, expected), part) in expected.into_iter().zip(parts) {
                if part.len() != expected.len() { return Err(ReplayError::Read(ReaderError::Truncated)); }
                matched &= part.as_slice() == expected;
                journal[offset..offset + part.len()].copy_from_slice(&part);
                observed.push((offset, part));
                seen += 1;
            }
        }
        matched &= seen == hint.blocks.len() + 1;
    }
    if !matched {
        let mut start = 0;
        for extent in &extents {
            let len = extent.len as usize * size;
            reader.read_into(extent.physical_block * size as u64, &mut journal[start..start + len])
                .ok_or(ReplayError::Read(ReaderError::Truncated))?;
            start += len;
        }
        if observed.iter().any(|(offset, part)| journal[*offset..*offset + part.len()] != part[..]) {
            return Err(ReplayError::Read(ReaderError::Truncated));
        }
    }
    let mut dirty = if matched {
        DirtyJournal::Windows(observed.iter().map(|(offset, part)| *offset..*offset + part.len()).collect())
    } else {
        DirtyJournal::All
    };
    let sb = jbd2::parse_internal_superblock(&journal, inode.size, &uuid)
        .map_err(|error| ReplayError::Journal(internal::Error::Superblock(error)))?;
    if sb.block_size as usize != size {
        return Err(ReplayError::UnsupportedJournalLayout);
    }
    let (writes, empty_header) = internal::prepare_checkpoint(&journal, &uuid, geometry.blocks_count)
        .map_err(ReplayError::Journal)?;
    for write in &writes {
        if physical_ranges.iter().any(|&(start, end)| (start..end).contains(&write.fs_block)) {
            return Err(ReplayError::TargetInsideJournal);
        }
        if write.escaped {
            let start = write.journal_block as usize * size;
            journal[start..start + 4].copy_from_slice(&jbd2::JBD2_MAGIC.to_be_bytes());
            if let DirtyJournal::Windows(windows) = &mut dirty { windows.push(start..start + 4); }
        }
    }
    let descriptor_start = geometry.group_desc_table as u64;
    let descriptor_end = info.group_count.checked_mul(geometry.group_desc_size)
        .and_then(|len| descriptor_start.checked_add(len as u64))
        .ok_or(ReplayError::UnsupportedJournalLayout)?;
    let inode_start = inode_offset_from(reader, &geometry, info.journal_inum)
        .map_err(ReplayError::Read)?;
    let recovery_metadata = [
        SUPER_BLOCK_OFFSET as u64..SUPER_BLOCK_OFFSET as u64 + 1024,
        descriptor_start..descriptor_end,
        inode_start..inode_start + geometry.inode_size as u64,
    ];
    let checkpoint = if sb.start == 0 {
        None
    } else {
        let sector = empty_header.get(..CHECKPOINT_SECTOR_SIZE)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(ReplayError::UnsupportedJournalLayout)?;
        Some((first_journal_offset, sector))
    };
    Ok(PreparedInternalReplay {
        journal, writes, block_size: size, checkpoint, recovery_metadata, dirty,
    })
}

/// Exclusive access to a filesystem device with ordered durable flushes.
pub trait ReplayDevice: BlockReader + BlockWriter {
    /// Persists all writes issued before the call.
    fn flush(&self) -> Option<()>;

    /// Replaces one aligned 512-byte sector atomically. Success makes the entire
    /// replacement visible. On error or interruption, the original or the entire
    /// replacement can survive. A successful flush makes the replacement durable.
    fn write_checkpoint_sector(
        &self,
        offset: u64,
        sector: &[u8; CHECKPOINT_SECTOR_SIZE],
    ) -> Option<()>;
}

struct Overlay<'a> {
    reader: &'a dyn BlockReader,
    blocks: &'a [(u64, &'a [u8])],
}

impl BlockReader for Overlay<'_> {
    fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        let mut data = self.reader.read_at(offset, len).filter(|data| data.len() == len)?;
        let end = offset.checked_add(len as u64)?;
        for &(start, block) in self.blocks {
            let block_end = start.checked_add(block.len() as u64)?;
            let begin = offset.max(start);
            let finish = end.min(block_end);
            if begin < finish {
                data[(begin - offset) as usize..(finish - offset) as usize]
                    .copy_from_slice(&block[(begin - start) as usize..(finish - start) as usize]);
            }
        }
        Some(data)
    }
}

fn valid_superblock_change(reader: &dyn BlockReader, blocks: &[(u64, &[u8])]) -> bool {
    let overlay = Overlay { reader, blocks };
    let sb_start = SUPER_BLOCK_OFFSET as u64;
    let sb_end = sb_start + FILESYSTEM_SUPERBLOCK_SIZE as u64;
    for &(offset, block) in blocks {
        let end = offset + block.len() as u64;
        if offset < sb_end && sb_start < end {
            let Some(original) = reader.read_at(offset, block.len()) else { return false };
            let before = (sb_start.saturating_sub(offset) as usize).min(block.len());
            let after = (sb_end.saturating_sub(offset) as usize).min(block.len());
            if original.len() != block.len() || original[..before] != block[..before]
                || original[after..] != block[after..] { return false; }
        }
    }
    let Some(old) = reader.read_at(SUPER_BLOCK_OFFSET as u64, FILESYSTEM_SUPERBLOCK_SIZE) else { return false };
    let Some(new) = overlay.read_at(SUPER_BLOCK_OFFSET as u64, FILESYSTEM_SUPERBLOCK_SIZE) else { return false };
    if old.len() != FILESYSTEM_SUPERBLOCK_SIZE || new.len() != FILESYSTEM_SUPERBLOCK_SIZE { return false; }
    for index in 0..FILESYSTEM_SUPERBLOCK_SIZE {
        if (0x0c..0x14).contains(&index) || (0x2c..0x38).contains(&index)
            || (0xe8..0xec).contains(&index) || (0x3fc..0x400).contains(&index) { continue; }
        let difference = old[index] ^ new[index];
        if index == SB_FEATURE_INCOMPAT {
            if difference & !(INCOMPAT_RECOVERY as u8) != 0 { return false; }
        } else if difference != 0 { return false; }
    }
    true
}

fn valid_descriptors(
    reader: &dyn BlockReader, blocks: &[(u64, &[u8])],
    geometry: &crate::reader::Geometry, info: &crate::Info,
) -> bool {
    let overlay = Overlay { reader, blocks };
    if validate_superblock(&overlay, Admission::InspectJournal).is_err() { return false; }
    for group in 0..info.group_count {
        let start = (geometry.group_desc_table + group * geometry.group_desc_size) as u64;
        let Some(old) = reader.read_at(start, geometry.group_desc_size) else { return false };
        let Some(new) = overlay.read_at(start, geometry.group_desc_size) else { return false };
        if old.len() != geometry.group_desc_size || new.len() != geometry.group_desc_size
            || old[..12] != new[..12] || old[20..24] != new[20..24]
            || (geometry.group_desc_size >= 64 && (old[32..44] != new[32..44]
                || old[52..56] != new[52..56] || old[60..] != new[60..])) {
            return false;
        }
        if let Some(seed) = info.metadata_checksum_seed {
            let flags = u16::from_le_bytes([new[18], new[19]]);
            for (field, high, len, uninit) in [(24, 56, geometry.blocks_per_group.div_ceil(8), 2),
                (26, 58, geometry.inodes_per_group.div_ceil(8), 1)] {
                if flags & uninit != 0 { continue; }
                let address = if field == 24 { 0 } else { 4 };
                let low = u32::from_le_bytes(new[address..address + 4].try_into().unwrap());
                let upper = if geometry.group_desc_size >= 64 {
                    u32::from_le_bytes(new[address + 32..address + 36].try_into().unwrap())
                } else { 0 };
                let Some(offset) = (u64::from(low) | (u64::from(upper) << 32)).checked_mul(geometry.block_size as u64) else { return false };
                let Some(bitmap) = overlay.read_at(offset, len) else { return false };
                let expected = u32::from(u16::from_le_bytes(new[field..field + 2].try_into().unwrap()))
                    | if geometry.group_desc_size >= 64 { u32::from(u16::from_le_bytes(new[high..high + 2].try_into().unwrap())) << 16 } else { 0 };
                let actual = ext4_crc32c(seed, &bitmap);
                if (if geometry.group_desc_size >= 64 { actual } else { actual & 0xffff }) != expected { return false; }
            }
        }
    }
    true
}

/// Persists the committed home blocks, then checkpoints the internal journal.
/// The caller must hold exclusive access to the device. The ext4 recovery flag
/// stays set for the subsequent filesystem recovery phases.
///
/// # Errors
/// Rejects invalid journal contents and changes to the metadata needed to locate
/// and validate the journal on a retry. Stops before
/// checkpointing on a failed home write or flush. A dirty image remains eligible
/// for another attempt when its journal is structurally intact.
pub fn replay_internal_journal(device: &dyn RecoveryDevice) -> Result<usize, ReplayError> {
    replay_internal_journal_with_buffer(device, Vec::new(), None).map(|(count, _)| count)
}

fn write_pending_blocks(device: &dyn RecoveryDevice, offset: &mut Option<u64>, data: &mut Vec<u8>) -> Result<(), u64> {
    if let Some(start) = offset.take() {
        device.write_at(start, data).ok_or(start)?;
        data.clear();
    }
    Ok(())
}

fn replay_internal_journal_with_buffer(device: &dyn RecoveryDevice, journal: Vec<u8>, hint: Option<&PublicationHint<'_>>) -> Result<(usize, Vec<u8>), ReplayError> {
    let plan = prepare_internal_replay_with_buffer(device, journal, hint)?;
    for (offset, block) in plan.writes() {
        for protected in [&plan.recovery_metadata[2]] {
            let start = offset.max(protected.start);
            let end = (offset + block.len() as u64).min(protected.end);
            if start >= end {
                continue;
            }
            let original = device.read_at(start, (end - start) as usize)
                .ok_or(ReplayError::Read(ReaderError::Truncated))?;
            if original != block[(start - offset) as usize..(end - offset) as usize] {
                return Err(ReplayError::RecoveryMetadataChanged(start));
            }
        }
    }
    let (info, _) = validate_superblock(device, Admission::InspectJournal).map_err(ReplayError::Filesystem)?;
    let geometry = geometry_from(device).map_err(ReplayError::Read)?;
    let writes: Vec<_> = plan.writes().collect();
    for &(offset, block) in &writes {
        if !valid_superblock_change(device, &[(offset, block)]) {
            return Err(ReplayError::RecoveryMetadataChanged(plan.recovery_metadata[0].start));
        }
    }
    if !valid_superblock_change(device, &writes) {
        return Err(ReplayError::RecoveryMetadataChanged(plan.recovery_metadata[0].start));
    }
    if !valid_descriptors(device, &writes, &geometry, &info) {
        return Err(ReplayError::RecoveryMetadataChanged(plan.recovery_metadata[1].start));
    }
    if let Some((checkpoint_offset, checkpoint)) = &plan.checkpoint {
        let mut batch = Vec::new();
        let mut batch_offset: Option<u64> = None;
        for (offset, block) in plan.writes() {
            let sb_start = SUPER_BLOCK_OFFSET as u64;
            if offset <= sb_start && sb_start + FILESYSTEM_SUPERBLOCK_SIZE as u64 <= offset + block.len() as u64 {
                write_pending_blocks(device, &mut batch_offset, &mut batch).map_err(ReplayError::HomeWriteFailed)?;
                let mut adjusted = block.to_vec();
                let start = (sb_start - offset) as usize;
                let sb = &mut adjusted[start..start + FILESYSTEM_SUPERBLOCK_SIZE];
                let incompat = u32::from_le_bytes(sb[SB_FEATURE_INCOMPAT..SB_FEATURE_INCOMPAT + 4].try_into().unwrap()) | INCOMPAT_RECOVERY;
                sb[SB_FEATURE_INCOMPAT..SB_FEATURE_INCOMPAT + 4].copy_from_slice(&incompat.to_le_bytes());
                if info.features_ro_compat & RO_COMPAT_METADATA_CSUM != 0 {
                    let checksum = ext4_crc32c(!0, &sb[..SB_CHECKSUM]);
                    sb[SB_CHECKSUM..].copy_from_slice(&checksum.to_le_bytes());
                }
                let superblock: &[u8; FILESYSTEM_SUPERBLOCK_SIZE] = (&*sb).try_into().map_err(|_| ReplayError::Read(ReaderError::Truncated))?;
                device.write_recovered_superblock(superblock).ok_or(ReplayError::HomeWriteFailed(sb_start))?;
            } else {
                if let Some(start) = batch_offset && start.checked_add(batch.len() as u64) != Some(offset) {
                    write_pending_blocks(device, &mut batch_offset, &mut batch).map_err(ReplayError::HomeWriteFailed)?;
                }
                if batch_offset.is_none() { batch_offset = Some(offset); }
                batch.extend_from_slice(block);
            }
        }
        write_pending_blocks(device, &mut batch_offset, &mut batch).map_err(ReplayError::HomeWriteFailed)?;
        device.flush().ok_or(ReplayError::HomeFlushFailed)?;
        device.write_checkpoint_sector(*checkpoint_offset, checkpoint)
            .ok_or(ReplayError::CheckpointWriteFailed)?;
    }
    device.flush().ok_or(ReplayError::CheckpointFlushFailed)?;
    let count = plan.writes.len();
    let mut journal = plan.journal;
    match plan.dirty {
        DirtyJournal::Windows(windows) => {
            for window in windows {
                journal.get_mut(window).ok_or(ReplayError::Read(ReaderError::Truncated))?.fill(0);
            }
        }
        DirtyJournal::All => journal.fill(0),
    }
    Ok((count, journal))
}

/// Validated journal mapping retained only while the device is exclusively owned.
pub struct JournalLayout {
    geometry: crate::reader::Geometry,
    uuid: [u8; 16],
    inode: crate::reader::Inode,
    extents: Vec<crate::reader::Extent>,
    inode_offset: u64,
    journal: Vec<u8>,
}

impl core::fmt::Debug for JournalLayout {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("JournalLayout")
            .field("geometry", &self.geometry)
            .field("inode", &self.inode)
            .field("extents", &self.extents)
            .field("inode_offset", &self.inode_offset)
            .field("journal_capacity", &self.journal.capacity())
            .finish_non_exhaustive()
    }
}

/// A device that can also finalize recovery on a checksummed ext4 image.
pub trait RecoveryDevice: ReplayDevice {
    /// Removes the cached mapping before publication. The device must discard it on
    /// every write, failed I/O, recovery, or loss of exclusive ownership. A cached
    /// mapping must never be transferred to a different device.
    fn take_journal_layout(&self) -> Option<JournalLayout> { None }

    /// Retains a mapping produced by a fully successful publication.
    fn put_journal_layout(&self, _layout: JournalLayout) {}

    /// Atomically replaces the primary filesystem superblock at byte offset 1024.
    ///
    /// Before the next successful flush, the complete old or complete new
    /// superblock may survive a failure or interruption. Partial replacement
    /// cannot survive. This includes the checksum at the end of the superblock.
    fn write_recovered_superblock(&self, data: &[u8; FILESYSTEM_SUPERBLOCK_SIZE]) -> Option<()>;
}

/// A complete filesystem block to persist before journal publication.
#[derive(Debug)]
pub struct OrderedBlock<'a> {
    pub fs_block: u64,
    pub data: &'a [u8],
}

#[derive(Debug)]
pub(crate) struct StagedJournal {
    pub credits: usize,
    pub checkpoint_offset: u64,
    geometry: crate::reader::Geometry,
    info: crate::Info,
    width: internal::TargetWidth,
    journal_ranges: Vec<Range<u64>>,
    journal_inode: Range<u64>,
}

impl StagedJournal {
    pub(crate) fn validate(&self, reader: &dyn BlockReader, blocks: &[(u64, &[u8])]) -> bool {
        for &(number, block) in blocks {
            if block.len() != self.geometry.block_size || number >= self.geometry.blocks_count
                || (self.width == internal::TargetWidth::Bits32 && number > u64::from(u32::MAX)) { return false; }
            let start = number * self.geometry.block_size as u64;
            let end = start + self.geometry.block_size as u64;
            if self.journal_ranges.iter().any(|range| start < range.end && range.start < end) { return false; }
            let lo = start.max(self.journal_inode.start);
            let hi = end.min(self.journal_inode.end);
            if lo < hi {
                let Some(original) = reader.read_at(lo, (hi - lo) as usize) else { return false };
                if original.as_slice() != &block[(lo - start) as usize..(hi - start) as usize] { return false; }
            }
        }
        let writes: Vec<_> = blocks.iter().map(|(number, block)| (number * self.geometry.block_size as u64, *block)).collect();
        valid_superblock_change(reader, &writes) && valid_descriptors(reader, &writes, &self.geometry, &self.info)
    }
}

// Inspects a clean journal and retains the limits needed for staging.
pub(crate) fn metadata_transaction_capacity(device: &dyn RecoveryDevice) -> Result<StagedJournal, ReplayError> {
    let (info, uuid) = validate_superblock(device, Admission::InspectJournal).map_err(ReplayError::Filesystem)?;
    if info.features_compat & COMPAT_HAS_JOURNAL == 0 || info.features_incompat & INCOMPAT_RECOVERY != 0 {
        return Err(ReplayError::UnsupportedJournalLayout);
    }
    let geometry = geometry_from(device).map_err(ReplayError::Read)?;
    let size = geometry.block_size;
    let inode = read_inode_with_checksum_from(device, &geometry, info.journal_inum, info.metadata_checksum_seed)
        .map_err(ReplayError::Read)?;
    if inode.mode & 0xf000 != 0x8000 || inode.block_ptrs[6..8] != [0, 0]
        || inode.size == 0 || inode.size > MAX_INTERNAL_JOURNAL_BYTES || inode.size % size as u64 != 0
        || geometry.blocks_count.checked_mul(size as u64).is_none() {
        return Err(ReplayError::UnsupportedJournalLayout);
    }
    let extents = extent_tree_from(device, &geometry, &inode).map_err(ReplayError::Read)?;
    let mut logical_end = 0;
    let mut ranges = Vec::new();
    let mut header = None;
    for extent in &extents {
        if extent.unwritten || extent.logical_block != logical_end { return Err(ReplayError::UnsupportedJournalLayout); }
        logical_end += u64::from(extent.len);
        let start = extent.physical_block * size as u64;
        let len = extent.len as usize * size;
        ranges.push(start..start + len as u64);
        let windows: &[Range<usize>] = if extent.logical_block == 0 { &[0..1024] } else { &[] };
        let parts = device.read_sparse_windows(start, len, windows).ok_or(ReplayError::Read(ReaderError::Truncated))?;
        if parts.len() != windows.len() { return Err(ReplayError::Read(ReaderError::Truncated)); }
        if let Some(first) = parts.into_iter().next() { header = Some(first); }
    }
    ranges.sort_unstable_by_key(|range| range.start);
    if logical_end != inode.size / size as u64 || ranges.windows(2).any(|pair| pair[0].end > pair[1].start) {
        return Err(ReplayError::UnsupportedJournalLayout);
    }
    let descriptor_start = geometry.group_desc_table as u64;
    let descriptor_end = info.group_count.checked_mul(geometry.group_desc_size)
        .and_then(|len| descriptor_start.checked_add(len as u64)).ok_or(ReplayError::UnsupportedJournalLayout)?;
    let inode_start = inode_offset_from(device, &geometry, info.journal_inum).map_err(ReplayError::Read)?;
    let inode_end = inode_start.checked_add(geometry.inode_size as u64).ok_or(ReplayError::UnsupportedJournalLayout)?;
    for protected in [SUPER_BLOCK_OFFSET as u64..SUPER_BLOCK_OFFSET as u64 + 1024, descriptor_start..descriptor_end, inode_start..inode_end] {
        if ranges.iter().any(|journal| protected.start < journal.end && journal.start < protected.end) {
            return Err(ReplayError::UnsupportedJournalLayout);
        }
    }
    let header = header.ok_or(ReplayError::UnsupportedJournalLayout)?;
    let sb = jbd2::parse_internal_superblock(&header, inode.size, &uuid)
        .map_err(|error| ReplayError::Journal(internal::Error::Superblock(error)))?;
    if sb.start != 0 || sb.errno != 0 || sb.block_size as usize != size || sb.feature_compat != 0
        || !matches!(sb.feature_incompat & !2, 0 | 16) {
        return Err(ReplayError::UnsupportedJournalLayout);
    }
    let width = if sb.feature_incompat & 2 != 0 { internal::TargetWidth::Bits64 } else { internal::TargetWidth::Bits32 };
    let ring_credits = (sb.max_len - sb.first).saturating_sub(3) as usize;
    let checkpoint_offset = extents.first().ok_or(ReplayError::UnsupportedJournalLayout)?.physical_block * size as u64;
    Ok(StagedJournal {
        credits: internal::metadata_capacity(size, width, sb.feature_incompat & 16 != 0).min(ring_credits),
        checkpoint_offset, geometry, info, width, journal_ranges: ranges, journal_inode: inode_start..inode_end,
    })
}

/// Publishes one ordered transaction on a quiescent, exclusively owned device.
/// The caller supplies complete blocks and must ensure their filesystem meaning is valid.
/// The caller must ensure the journal extents are allocated exclusively to the journal.
/// Ordered blocks may reach disk even when the metadata transaction is not published.
/// A failed call may have published the transaction; recover the device before reuse.
///
/// # Errors
/// Rejects unsupported layouts, overlapping targets, and I/O failures.
pub fn publish_internal_transaction(
    device: &dyn RecoveryDevice,
    ordered: &[OrderedBlock<'_>],
    metadata: &[internal::MetadataBlock<'_>],
) -> Result<MountOutcome, ReplayError> {
    let mut layout = device.take_journal_layout();
    let result = publish_internal_transaction_inner(device, ordered, metadata, &mut layout);
    if result.is_ok() {
        if let Some(layout) = layout { device.put_journal_layout(layout); }
    }
    result
}

fn publish_internal_transaction_inner(
    device: &dyn RecoveryDevice,
    ordered: &[OrderedBlock<'_>],
    metadata: &[internal::MetadataBlock<'_>],
    layout: &mut Option<JournalLayout>,
) -> Result<MountOutcome, ReplayError> {
    if ordered.len() > MAX_ORDERED_BLOCKS {
        return Err(ReplayError::Journal(internal::Error::LimitExceeded));
    }
    let (info, uuid) = validate_superblock(device, Admission::InspectJournal)
        .map_err(ReplayError::Filesystem)?;
    if info.features_compat & COMPAT_HAS_JOURNAL == 0
        || info.features_incompat & INCOMPAT_RECOVERY != 0
    {
        return Err(ReplayError::UnsupportedJournalLayout);
    }
    let geometry = geometry_from(device).map_err(ReplayError::Read)?;
    let size = geometry.block_size;
    let reusable = layout.as_ref().is_some_and(|cached| {
        cached.geometry == geometry && cached.uuid == uuid && cached.inode.number == info.journal_inum
    });
    if !reusable {
        let inode = read_inode_with_checksum_from(
            device, &geometry, info.journal_inum, info.metadata_checksum_seed,
        ).map_err(ReplayError::Read)?;
        if inode.mode & 0xf000 != 0x8000 || inode.block_ptrs[6..8] != [0, 0]
            || inode.size == 0 || inode.size > MAX_INTERNAL_JOURNAL_BYTES
            || inode.size % size as u64 != 0
            || geometry.blocks_count.checked_mul(size as u64).is_none()
        {
            return Err(ReplayError::UnsupportedJournalLayout);
        }
        let extents = extent_tree_from(device, &geometry, &inode).map_err(ReplayError::Read)?;
        let inode_offset = inode_offset_from(device, &geometry, info.journal_inum)
            .map_err(ReplayError::Read)?;
        *layout = Some(JournalLayout { geometry, uuid, inode, extents, inode_offset, journal: Vec::new() });
    }
    let mut journal = core::mem::take(&mut layout.as_mut().ok_or(ReplayError::UnsupportedJournalLayout)?.journal);
    let cached = layout.as_ref().ok_or(ReplayError::UnsupportedJournalLayout)?;
    let inode = cached.inode;
    let extents = &cached.extents;
    let mut logical_end = 0;
    let mut journal_ranges = Vec::new();
    journal.resize(inode.size as usize, 0);
    for extent in extents {
        if extent.unwritten || extent.logical_block != logical_end {
            return Err(ReplayError::UnsupportedJournalLayout);
        }
        logical_end += u64::from(extent.len);
        let start = extent.physical_block * size as u64;
        let end = start + u64::from(extent.len) * size as u64;
        journal_ranges.push(start..end);
        let windows: &[Range<usize>] = if extent.logical_block == 0 { &[0..1024] } else { &[] };
        let parts = device.read_sparse_windows(start, (end - start) as usize, windows)
            .ok_or(ReplayError::Read(ReaderError::Truncated))?;
        if parts.len() != windows.len() { return Err(ReplayError::Read(ReaderError::Truncated)); }
        if let Some(header) = parts.first() {
            if header.len() != 1024 { return Err(ReplayError::Read(ReaderError::Truncated)); }
            journal[..1024].copy_from_slice(header);
        }
    }
    journal_ranges.sort_unstable_by_key(|range| range.start);
    if logical_end != inode.size / size as u64
        || journal_ranges.windows(2).any(|ranges| ranges[0].end > ranges[1].start)
    {
        return Err(ReplayError::UnsupportedJournalLayout);
    }
    let journal_start = extents[0].physical_block * size as u64;
    let journal_offset = |logical: u32| {
        extents.iter().find(|extent| u64::from(logical) >= extent.logical_block
            && u64::from(logical) < extent.logical_block + u64::from(extent.len))
            .map(|extent| (extent.physical_block + u64::from(logical) - extent.logical_block) * size as u64)
    };
    let sb = jbd2::parse_internal_superblock(&journal, inode.size, &uuid)
        .map_err(|error| ReplayError::Journal(internal::Error::Superblock(error)))?;
    if sb.start != 0 || sb.errno != 0 || sb.block_size as usize != size
        || sb.feature_compat != 0 || !matches!(sb.feature_incompat & !2, 0 | 16)
    {
        return Err(ReplayError::UnsupportedJournalLayout);
    }
    let width = if sb.feature_incompat & 2 != 0 {
        internal::TargetWidth::Bits64
    } else {
        internal::TargetWidth::Bits32
    };
    let blocks = if sb.feature_incompat & 16 != 0 {
        internal::encode_v3_transaction(size, &uuid, sb.sequence, geometry.blocks_count, width, metadata)
    } else {
        internal::encode_unchecked_transaction(size, &uuid, sb.sequence, geometry.blocks_count, width, metadata)
    }.map_err(ReplayError::Journal)?;
    let ring_len = (sb.max_len - sb.first) as usize;
    if blocks.len() + 1 > ring_len {
        return Err(ReplayError::UnsupportedJournalLayout);
    }
    let descriptor_start = geometry.group_desc_table as u64;
    let descriptor_end = info.group_count.checked_mul(geometry.group_desc_size)
        .and_then(|len| descriptor_start.checked_add(len as u64))
        .ok_or(ReplayError::UnsupportedJournalLayout)?;
    let inode_start = cached.inode_offset;
    let journal_inode = inode_start..inode_start + geometry.inode_size as u64;
    let mut protected = Vec::new();
    if protected.iter().chain([&(SUPER_BLOCK_OFFSET as u64..SUPER_BLOCK_OFFSET as u64 + 1024), &(descriptor_start..descriptor_end), &journal_inode])
        .any(|range| journal_ranges.iter().any(|journal|
        range.start < journal.end && journal.start < range.end)) {
        return Err(ReplayError::UnsupportedJournalLayout);
    }
    protected.extend(journal_ranges);
    let mut targets = Vec::new();
    for (fs_block, data) in ordered.iter().map(|entry| (entry.fs_block, entry.data))
        .chain(metadata.iter().map(|entry| (entry.fs_block, entry.data))) {
        if data.len() != size || fs_block >= geometry.blocks_count
            || targets.contains(&fs_block)
        {
            return Err(ReplayError::InvalidPublicationTarget(fs_block));
        }
        let start = fs_block * size as u64;
        let end = start + size as u64;
        if protected.iter().any(|range| start < range.end && range.start < end) {
            return Err(ReplayError::InvalidPublicationTarget(fs_block));
        }
        device.read_at(start, size).filter(|bytes| bytes.len() == size)
            .ok_or(ReplayError::Read(ReaderError::Truncated))?;
        targets.push(fs_block);
    }
    for entry in ordered {
        let start = entry.fs_block * size as u64;
        if start < SUPER_BLOCK_OFFSET as u64 + 1024 && (SUPER_BLOCK_OFFSET as u64) < start + size as u64 {
            return Err(ReplayError::InvalidPublicationTarget(entry.fs_block));
        }
        if start < journal_inode.end && journal_inode.start < start + size as u64 {
            return Err(ReplayError::InvalidPublicationTarget(entry.fs_block));
        }
    }
    for entry in metadata {
        let start = entry.fs_block * size as u64;
        let begin = start.max(journal_inode.start);
        let end = (start + size as u64).min(journal_inode.end);
        if begin < end {
            let original = device.read_at(begin, (end - begin) as usize)
                .filter(|bytes| bytes.len() == (end - begin) as usize)
                .ok_or(ReplayError::Read(ReaderError::Truncated))?;
            if original != entry.data[(begin - start) as usize..(end - start) as usize] {
                return Err(ReplayError::InvalidPublicationTarget(entry.fs_block));
            }
        }
    }
    let descriptor_range = descriptor_start..descriptor_end;
    if ordered.iter().any(|entry| {
        let start = entry.fs_block * size as u64;
        start < descriptor_range.end && descriptor_range.start < start + size as u64
    }) { return Err(ReplayError::InvalidPublicationTarget(descriptor_start / size as u64)); }
    let writes: Vec<_> = metadata.iter().map(|entry| (entry.fs_block * size as u64, entry.data)).collect();
    if !valid_superblock_change(device, &writes) {
        return Err(ReplayError::InvalidPublicationTarget(SUPER_BLOCK_OFFSET as u64 / size as u64));
    }
    if !valid_descriptors(device, &writes, &geometry, &info) {
        return Err(ReplayError::InvalidPublicationTarget(descriptor_start / size as u64));
    }
    let mut fs_superblock: [u8; FILESYSTEM_SUPERBLOCK_SIZE] = device
        .read_at(SUPER_BLOCK_OFFSET as u64, FILESYSTEM_SUPERBLOCK_SIZE)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(ReplayError::Read(ReaderError::Truncated))?;
    let incompat = info.features_incompat | INCOMPAT_RECOVERY;
    fs_superblock[SB_FEATURE_INCOMPAT..SB_FEATURE_INCOMPAT + 4].copy_from_slice(&incompat.to_le_bytes());
    if info.features_ro_compat & RO_COMPAT_METADATA_CSUM != 0 {
        let checksum = ext4_crc32c(!0, &fs_superblock[..SB_CHECKSUM]);
        fs_superblock[SB_CHECKSUM..].copy_from_slice(&checksum.to_le_bytes());
    }
    let mut header = journal[..1024].to_vec();
    let start = sb.max_len - 1;
    header[0x1c..0x20].copy_from_slice(&start.to_be_bytes());
    if sb.feature_incompat & 16 != 0 {
        header[0xfc..0x100].fill(0);
        let checksum = ext4_crc32c(!0, &header);
        header[0xfc..0x100].copy_from_slice(&checksum.to_be_bytes());
    }
    let sector: &[u8; CHECKPOINT_SECTOR_SIZE] = header[..CHECKPOINT_SECTOR_SIZE].try_into().unwrap();
    let mut positions = Vec::with_capacity(blocks.len() + 1);
    let mut position = start;
    for _ in 0..=blocks.len() {
        positions.push((position, journal_offset(position).ok_or(ReplayError::UnsupportedJournalLayout)?));
        position = if position + 1 == sb.max_len { sb.first } else { position + 1 };
    }
    device.write_recovered_superblock(&fs_superblock).ok_or(ReplayError::PublicationSuperblockWriteFailed)?;
    device.flush().ok_or(ReplayError::PublicationFlushFailed)?;
    for entry in ordered {
        let offset = entry.fs_block * size as u64;
        device.write_at(offset, entry.data).ok_or(ReplayError::PublicationWriteFailed(offset))?;
    }
    let zero = alloc::vec![0; size];
    let mut batch = Vec::new();
    let mut batch_offset: Option<u64> = None;
    for (&(_, offset), block) in positions.iter().zip(blocks.iter().map(Vec::as_slice).chain(core::iter::once(zero.as_slice()))) {
        if let Some(start) = batch_offset && start.checked_add(batch.len() as u64) != Some(offset) {
            write_pending_blocks(device, &mut batch_offset, &mut batch).map_err(ReplayError::PublicationWriteFailed)?;
        }
        if batch_offset.is_none() { batch_offset = Some(offset); }
        batch.extend_from_slice(block);
    }
    write_pending_blocks(device, &mut batch_offset, &mut batch).map_err(ReplayError::PublicationWriteFailed)?;
    device.flush().ok_or(ReplayError::PublicationFlushFailed)?;
    device.write_checkpoint_sector(journal_start, sector).ok_or(ReplayError::CheckpointWriteFailed)?;
    device.flush().ok_or(ReplayError::PublicationFlushFailed)?;
    let hint = PublicationHint {
        header: &header,
        blocks: positions.iter().zip(blocks.iter().map(Vec::as_slice).chain(core::iter::once(zero.as_slice())))
            .map(|(&(logical, _), bytes)| (logical, bytes)).collect(),
        block_size: size,
        journal_size: journal.len(),
    };
    let (outcome, journal) = recover_internal_journal_with_buffer(device, journal, Some(&hint))?;
    layout.as_mut().ok_or(ReplayError::UnsupportedJournalLayout)?.journal = journal;
    Ok(outcome)
}

/// Finishes internal journal recovery once home blocks and an empty journal are durable.
/// The caller must hold exclusive access through the final flush.
///
/// # Errors
/// Refuses corrupt recovery metadata and propagates errors from home writes,
/// checkpoints, superblock replacement and flushes. Orphan cleanup is separate.
pub fn recover_internal_journal(device: &dyn RecoveryDevice) -> Result<MountOutcome, ReplayError> {
    recover_internal_journal_with_buffer(device, Vec::new(), None).map(|(outcome, _)| outcome)
}

fn recover_internal_journal_with_buffer(device: &dyn RecoveryDevice, journal: Vec<u8>, hint: Option<&PublicationHint<'_>>) -> Result<(MountOutcome, Vec<u8>), ReplayError> {
    match validate_superblock(device, Admission::InspectJournal) {
        Ok((info, _)) if info.features_incompat & INCOMPAT_RECOVERY == 0 => {
            device.flush().ok_or(ReplayError::CleanSuperblockFlushFailed)?;
            return Ok((MountOutcome::Clean, Vec::new()));
        }
        Err(error) if !needs_recovery(error) => return Err(ReplayError::Filesystem(error)),
        _ => {}
    }

    let (blocks_replayed, journal) = replay_internal_journal_with_buffer(device, journal, hint)?;
    let (info, _) = validate_superblock(device, Admission::InspectJournal)
        .map_err(ReplayError::Filesystem)?;
    let geom = geometry_from(device).map_err(ReplayError::Read)?;
    let root = read_inode_with_checksum_from(device, &geom, ROOT_INO, info.metadata_checksum_seed)
        .map_err(ReplayError::Read)?;
    if root.mode & 0xf000 != 0x4000 || root.links == 0 || root.size == 0 {
        return Err(ReplayError::InvalidRootDirectory);
    }
    extent_tree_from(device, &geom, &root).map_err(ReplayError::Read)?;
    let mut superblock: [u8; FILESYSTEM_SUPERBLOCK_SIZE] = device
        .read_at(SUPER_BLOCK_OFFSET as u64, FILESYSTEM_SUPERBLOCK_SIZE)
        .and_then(|data| data.try_into().ok())
        .ok_or(ReplayError::Read(ReaderError::Truncated))?;
    set_superblock_clean(&mut superblock);
    device.write_recovered_superblock(&superblock).ok_or(ReplayError::CleanSuperblockWriteFailed)?;
    device.flush().ok_or(ReplayError::CleanSuperblockFlushFailed)?;
    Ok((MountOutcome::Recovered { blocks_replayed }, journal))
}


pub const SB_STATE: usize = 0x3A;
pub const SB_FEATURE_INCOMPAT: usize = 0x60;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MountError {
    Unrecoverable(Error),
    Journal(JournalError),
    Orphan(crate::orphan::OrphanError),
    RecoveryDidNotClean,
}

impl From<crate::orphan::OrphanError> for MountError {
    fn from(error: crate::orphan::OrphanError) -> Self {
        MountError::Orphan(error)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MountOutcome {
    Clean,
    Recovered { blocks_replayed: usize },
}

fn set_clean(image: &mut [u8]) -> Result<(), MountError> {
    let sb: &mut [u8; FILESYSTEM_SUPERBLOCK_SIZE] = image
        .get_mut(SUPER_BLOCK_OFFSET..SUPER_BLOCK_OFFSET + FILESYSTEM_SUPERBLOCK_SIZE)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(MountError::Unrecoverable(Error::Truncated))?;
    set_superblock_clean(sb);
    Ok(())
}

fn set_superblock_clean(sb: &mut [u8; FILESYSTEM_SUPERBLOCK_SIZE]) {
    let state = u16::from_le_bytes([sb[SB_STATE], sb[SB_STATE + 1]]);
    let state = state | STATE_CLEAN;
    sb[SB_STATE..SB_STATE + 2].copy_from_slice(&state.to_le_bytes());
    let incompat = u32::from_le_bytes(
        sb[SB_FEATURE_INCOMPAT..SB_FEATURE_INCOMPAT + 4]
            .try_into()
            .unwrap(),
    );
    let incompat = incompat & !INCOMPAT_RECOVERY;
    sb[SB_FEATURE_INCOMPAT..SB_FEATURE_INCOMPAT + 4].copy_from_slice(&incompat.to_le_bytes());
    if crate::read_u32(sb, SB_FEATURE_RO_COMPAT).unwrap() & RO_COMPAT_METADATA_CSUM != 0 {
        let checksum = ext4_crc32c(!0, &sb[..SB_CHECKSUM]);
        sb[SB_CHECKSUM..].copy_from_slice(&checksum.to_le_bytes());
    }
}

fn needs_recovery(error: Error) -> bool {
    matches!(error, Error::NeedsRecovery | Error::Unclean)
}

/// Replays the journal once and returns the number of data blocks written.
/// Does not modify the filesystem state bits.
pub fn replay_once(image: &mut [u8], journal: &[u8]) -> Result<usize, MountError> {
    let sb: JournalSuperBlock = jbd2::parse_superblock(journal).map_err(MountError::Journal)?;
    let plan = jbd2::recovery_plan(journal, &sb).map_err(MountError::Journal)?;
    Ok(jbd2::apply_plan(image, journal, &plan))
}

/// Mount-time entry point: replays only when required, and marks the image
/// clean only after a fresh analysis succeeds.
pub fn mount(image: &mut [u8], journal: &[u8]) -> Result<MountOutcome, MountError> {
    match analyze(image) {
        Ok(_) => return Ok(MountOutcome::Clean),
        Err(error) if !needs_recovery(error) => return Err(MountError::Unrecoverable(error)),
        Err(_) => {}
    }

    let blocks_replayed = replay_once(image, journal)?;
    crate::orphan::cleanup_image(image)?;

    let mut probe = image.to_vec();
    set_clean(&mut probe)?;
    analyze(&probe).map_err(MountError::Unrecoverable)?;

    set_clean(image)?;
    analyze(image).map_err(|_| MountError::RecoveryDidNotClean)?;
    Ok(MountOutcome::Recovered { blocks_replayed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jbd2::{
        COMMIT_BLOCK, DESC_BLOCK, JOURNAL_BLOCK_SIZE, JBD2_MAGIC, TAG_LAST, TAG_SAME_UUID,
    };
    use std::{fs, path::PathBuf};

    fn fixture(name: &str) -> Vec<u8> {
        fixture_artifact(name, "ext4")
    }

    fn fixture_artifact(name: &str, suffix: &str) -> Vec<u8> {
        let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.pop();
        path.pop();
        path.pop();
        path.push("target/qualification/inputs/ext4");
        path.push(format!("{name}.{suffix}"));
        fs::read(path).unwrap()
    }

    #[test]
    #[ignore = "requires the independently generated fixtures from build-journal.sh"]
    fn prepares_home_writes_for_genuine_dirty_images() {
        use crate::reader::SliceReader;

        for (name, expected) in [
            ("journal-v1", &b"P"[..]),
            ("journal-v3-stream", &b"PR"[..]),
            ("journal-v3-revoke", &b""[..]),
            ("journal-v3-torn-revoke", &b"P"[..]),
            ("journal-v3-rewrite", &b"R"[..]),
        ] {
            let image = fixture(name);
            assert_eq!(analyze(&image), Err(Error::NeedsRecovery), "{name}");
            let replay = prepare_internal_replay(&SliceReader::new(&image)).unwrap();
            let writes: Vec<_> = replay.writes().collect();
            assert_eq!(writes.len(), expected.len(), "{name}");
            let target = if name == "journal-v1" { 1194 } else { 1195 };
            let mut candidate = image.clone();
            for ((offset, data), &marker) in writes.into_iter().zip(expected) {
                assert_eq!(offset, target * 4096, "{name}");
                assert_eq!(data.len(), 4096, "{name}");
                assert_eq!(data[0], marker, "{name}");
                assert_ne!(image[offset as usize], marker, "{name}");
                let start = offset as usize;
                candidate[start..start + data.len()].copy_from_slice(data);
            }
            let start = target as usize * 4096;
            assert_eq!(
                &candidate[start..start + 4096],
                fixture_artifact(name, "marker-block"),
                "{name}"
            );
            assert_eq!(analyze(&candidate), Err(Error::NeedsRecovery), "{name}");
            let repeat = prepare_internal_replay(&SliceReader::new(&candidate)).unwrap();
            assert!(repeat.writes().eq(replay.writes()), "{name}");

        }
        let image = fixture("large-address");
        assert!(matches!(
            prepare_internal_replay(&SliceReader::new(&image)),
            Err(ReplayError::NoPendingInternalJournal)
        ));
    }

    #[test]
    #[ignore = "requires the independently generated fixtures from build-journal.sh"]
    fn prepares_after_the_journal_is_emptied() {
        use crate::reader::SliceReader;

        let mut image = fixture("journal-v3-stream");
        let reader = SliceReader::new(&image);
        let plan = prepare_internal_replay(&reader).unwrap();
        let (info, uuid) = validate_superblock(&reader, Admission::InspectJournal).unwrap();
        let geometry = geometry_from(&reader).unwrap();
        let inode = read_inode_with_checksum_from(
            &reader, &geometry, info.journal_inum, info.metadata_checksum_seed,
        ).unwrap();
        let extents = extent_tree_from(&reader, &geometry, &inode).unwrap();
        let journal_offset = extents[0].physical_block as usize * geometry.block_size;

        for (offset, data) in plan.writes() {
            let start = offset as usize;
            image[start..start + data.len()].copy_from_slice(data);
        }
        let empty_superblock = fixture_artifact("journal-v3-stream", "empty-superblock");
        let header = jbd2::parse_internal_superblock(&empty_superblock, inode.size, &uuid).unwrap();
        assert_eq!(header.start, 0);
        let end = journal_offset + geometry.block_size;
        image[journal_offset..end].copy_from_slice(&empty_superblock);

        assert_eq!(analyze(&image), Err(Error::NeedsRecovery));
        let plan = prepare_internal_replay(&SliceReader::new(&image)).unwrap();
        assert_eq!(plan.writes().count(), 0);
        image[journal_offset + 0xfc] ^= 1;
        assert!(matches!(
            prepare_internal_replay(&SliceReader::new(&image)),
            Err(ReplayError::Journal(_))
        ));
        image[journal_offset + 0xfc] ^= 1;

        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/ext4/after-journal-checkpoint.ext4");
        fs::write(path, image).unwrap();
    }

    #[test]
    #[ignore = "requires the independently generated fixtures from build-journal.sh"]
    fn validates_checksummed_metadata_before_preparing_replay() {
        use crate::reader::{SliceReader, inode_offset_from};

        let mut image = fixture("journal-v3-stream");
        let reader = SliceReader::new(&image);
        let geometry = geometry_from(&reader).unwrap();
        let inode_at = inode_offset_from(&reader, &geometry, 8).unwrap() as usize;
        for (offset, expected) in [
            (SUPER_BLOCK_OFFSET + 0x78, ReplayError::Filesystem(Error::SuperblockChecksumMismatch)),
            (geometry.group_desc_table + 0x14, ReplayError::Filesystem(Error::GroupDescriptorChecksumMismatch(0))),
            (inode_at + 0x08, ReplayError::Read(ReaderError::InodeChecksumMismatch)),
        ] {
            image[offset] ^= 1;
            assert!(matches!(
                prepare_internal_replay(&SliceReader::new(&image)),
                Err(error) if error == expected
            ), "metadata mismatch at {offset:#x}");
            image[offset] ^= 1;
        }
    }

    #[test]
    #[ignore = "requires the independently generated fixtures from build-journal.sh"]
    fn rejects_a_hole_at_the_start_of_the_internal_journal() {
        use crate::reader::{INODE_BLOCK_PTRS_OFFSET, SliceReader, inode_offset_from};

        let mut image = fixture("journal-v1");
        let reader = SliceReader::new(&image);
        let geometry = geometry_from(&reader).unwrap();
        let inode = inode_offset_from(&reader, &geometry, 8).unwrap() as usize;
        let first_extent = inode + INODE_BLOCK_PTRS_OFFSET + crate::reader::EXTENT_HEADER_LEN;
        let extent_length = first_extent + 4;
        let len = u16::from_le_bytes(image[extent_length..extent_length + 2].try_into().unwrap());
        image[first_extent..first_extent + 4].copy_from_slice(&1u32.to_le_bytes());
        image[extent_length..extent_length + 2].copy_from_slice(&(len - 1).to_le_bytes());
        assert!(matches!(
            prepare_internal_replay(&SliceReader::new(&image)),
            Err(ReplayError::UnsupportedJournalLayout)
        ));
    }

    #[test]
    #[ignore = "requires the independently generated fixtures from build-journal.sh"]
    fn rejects_replay_into_the_journal() {
        use crate::reader::SliceReader;

        let mut image = fixture("journal-v3-stream");
        let reader = SliceReader::new(&image);
        let (info, uuid) = validate_superblock(&reader, Admission::InspectJournal).unwrap();
        let geometry = geometry_from(&reader).unwrap();
        let inode = read_inode_with_checksum_from(
            &reader, &geometry, info.journal_inum, info.metadata_checksum_seed,
        ).unwrap();
        let extents = extent_tree_from(&reader, &geometry, &inode).unwrap();
        let first_block = extents[0].physical_block;
        let data = [0xa5; 4096];
        let log = internal::encode_v3_transaction(
            4096, &uuid, 1, geometry.blocks_count, internal::TargetWidth::Bits64,
            &[internal::MetadataBlock { fs_block: first_block, data: &data }],
        ).unwrap();
        for (index, block) in log.into_iter().enumerate() {
            let start = (first_block as usize + 1 + index) * 4096;
            image[start..start + 4096].copy_from_slice(&block);
        }
        assert!(matches!(
            prepare_internal_replay(&SliceReader::new(&image)),
            Err(ReplayError::TargetInsideJournal)
        ));
    }

    #[test]
    #[ignore = "requires the independently generated fixtures from build-journal.sh"]
    fn rejects_unsupported_orphan_flags_during_journal_recovery() {
        use crate::reader::SliceReader;

        let mut image = fixture("journal-v1");
        for (field, flag) in [
            (SB_STATE, crate::STATE_ORPHAN_RECOVERY.to_le_bytes()[0]),
            (0x64 + 2, (crate::RO_COMPAT_ORPHAN_PRESENT >> 16) as u8),
        ] {
            image[SUPER_BLOCK_OFFSET + field] |= flag;
            assert_eq!(
                prepare_internal_replay(&SliceReader::new(&image)).unwrap_err(),
                ReplayError::Filesystem(Error::NeedsRecovery)
            );
            image[SUPER_BLOCK_OFFSET + field] &= !flag;
        }
        image[SUPER_BLOCK_OFFSET + crate::orphan::ORPHAN_HEAD_OFFSET] = 11;
        assert!(prepare_internal_replay(&SliceReader::new(&image)).is_ok());
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum Operation {
        Write(u64),
        Checkpoint(u64),
        CleanSuperblock,
        Flush,
    }

    struct ReplayImage {
        bytes: std::cell::RefCell<Vec<u8>>,
        durable: std::cell::RefCell<Vec<u8>>,
        operations: std::cell::RefCell<Vec<Operation>>,
        corrupt_next_window: std::cell::Cell<bool>,
        bytes_read: std::cell::Cell<usize>,
        reads: std::cell::Cell<usize>,
        capacity: std::cell::Cell<Option<u64>>,
        fail_sparse_after_checkpoint: std::cell::Cell<Option<usize>>,
        layout: std::cell::RefCell<Option<JournalLayout>>,
        layout_hits: std::cell::Cell<usize>,
        corrupt_write_offset: std::cell::Cell<Option<u64>>,
        fail_at: Option<usize>,
        failed_atomic_write_reaches_disk: bool,
        failed_write_prefix: Option<usize>,
    }

    impl ReplayImage {
        fn new(image: &[u8], fail_at: Option<usize>) -> Self {
            Self {
                bytes: std::cell::RefCell::new(image.to_vec()),
                durable: std::cell::RefCell::new(image.to_vec()),
                operations: std::cell::RefCell::new(Vec::new()),
                corrupt_next_window: std::cell::Cell::new(false),
                bytes_read: std::cell::Cell::new(0),
                reads: std::cell::Cell::new(0),
                capacity: std::cell::Cell::new(None),
                fail_sparse_after_checkpoint: std::cell::Cell::new(None),
                layout: std::cell::RefCell::new(None),
                layout_hits: std::cell::Cell::new(0),
                corrupt_write_offset: std::cell::Cell::new(None),
                fail_at,
                failed_atomic_write_reaches_disk: false,
                failed_write_prefix: None,
            }
        }

        fn operation(&self, operation: Operation) -> Option<()> {
            self.layout.borrow_mut().take();
            let mut operations = self.operations.borrow_mut();
            let succeeds = self.fail_at != Some(operations.len());
            operations.push(operation);
            succeeds.then_some(())
        }

        fn atomic_replace(&self, offset: u64, data: &[u8], operation: Operation) -> Option<()> {
            let result = self.operation(operation);
            let start = offset as usize;
            let end = start + data.len();
            if result.is_some() || self.failed_atomic_write_reaches_disk {
                self.bytes.borrow_mut()[start..end].copy_from_slice(data);
            }
            if result.is_none() && self.failed_atomic_write_reaches_disk {
                self.durable.borrow_mut()[start..end].copy_from_slice(data);
            }
            result
        }
    }

    impl BlockReader for ReplayImage {
        fn read_sparse_windows(&self, offset: u64, len: usize, windows: &[Range<usize>]) -> Option<Vec<Vec<u8>>> {
            if let Some(previous) = self.fail_sparse_after_checkpoint.get() {
                let checkpoints = self.operations.borrow().iter().filter(|op| matches!(op, Operation::Checkpoint(_))).count();
                if checkpoints > previous {
                    self.fail_sparse_after_checkpoint.set(None);
                    return None;
                }
            }
            let capacity = self.capacity.get().unwrap_or(self.bytes.borrow().len() as u64);
            let mut parts = crate::reader::read_sparse_windows(self, offset, len, capacity, windows)?;
            if self.corrupt_next_window.get() && self.operations.borrow().iter().any(|op| matches!(op, Operation::Checkpoint(_))) {
                self.corrupt_next_window.set(false);
                let first = parts.iter_mut().find(|part| !part.is_empty())?;
                first[0] ^= 1;
            }
            Some(parts)
        }

        fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
            self.bytes_read.set(self.bytes_read.get() + len);
            self.reads.set(self.reads.get() + 1);
            crate::reader::SliceReader::new(&self.bytes.borrow()).read_at(offset, len)
        }

        fn read_windows(&self, offset: u64, len: usize, windows: &[Range<usize>]) -> Option<Vec<Vec<u8>>> {
            let mut parts = crate::reader::SliceReader::new(&self.bytes.borrow()).read_windows(offset, len, windows)?;
            if self.corrupt_next_window.get() && self.operations.borrow().iter().any(|op| matches!(op, Operation::Checkpoint(_))) {
                self.corrupt_next_window.set(false);
                let first = parts.iter_mut().find(|part| !part.is_empty())?;
                first[0] ^= 1;
            }
            Some(parts)
        }
    }

    impl BlockWriter for ReplayImage {
        fn write_at(&self, offset: u64, data: &[u8]) -> Option<()> {
            let result = self.operation(Operation::Write(offset));
            let start = usize::try_from(offset).ok()?;
            let end = start.checked_add(data.len())?;
            if result.is_none() {
                let written = self.failed_write_prefix.unwrap_or_else(|| {
                    if self.failed_atomic_write_reaches_disk { data.len() / 2 } else { 0 }
                }).min(data.len());
                if written != 0 {
                    self.durable.borrow_mut().get_mut(start..start + written)?.copy_from_slice(&data[..written]);
                }
                return None;
            }
            self.bytes.borrow_mut().get_mut(start..end)?.copy_from_slice(data);
            if self.corrupt_write_offset.get() == Some(offset) {
                self.bytes.borrow_mut()[start] ^= 1;
                self.corrupt_write_offset.set(None);
            }
            Some(())
        }
    }

    impl ReplayDevice for ReplayImage {
        fn flush(&self) -> Option<()> {
            self.operation(Operation::Flush)?;
            self.durable.borrow_mut().clone_from(&self.bytes.borrow());
            Some(())
        }

        fn write_checkpoint_sector(
            &self,
            offset: u64,
            data: &[u8; CHECKPOINT_SECTOR_SIZE],
        ) -> Option<()> {
            assert_eq!(offset % CHECKPOINT_SECTOR_SIZE as u64, 0);
            self.atomic_replace(offset, data, Operation::Checkpoint(offset))
        }
    }

    impl RecoveryDevice for ReplayImage {
        fn take_journal_layout(&self) -> Option<JournalLayout> {
            let layout = self.layout.borrow_mut().take();
            if layout.is_some() { self.layout_hits.set(self.layout_hits.get() + 1); }
            layout
        }

        fn put_journal_layout(&self, layout: JournalLayout) {
            *self.layout.borrow_mut() = Some(layout);
        }

        fn write_recovered_superblock(
            &self,
            data: &[u8; FILESYSTEM_SUPERBLOCK_SIZE],
        ) -> Option<()> {
            self.atomic_replace(SUPER_BLOCK_OFFSET as u64, data, Operation::CleanSuperblock)
        }
    }

    fn present(device: &ReplayImage, count: usize) -> usize {
        let geometry = geometry_from(device).unwrap();
        let root = crate::reader::read_inode_from(device, &geometry, 2).unwrap();
        (0..count).filter(|i| crate::reader::lookup_from(device, &geometry, &root, format!("batch{i:02}").as_bytes()).is_some()).count()
    }

    struct PendingRead<'a> {
        device: &'a ReplayImage,
        pending: &'a crate::orphan_tx::PendingCreates,
    }
    impl BlockReader for PendingRead<'_> {
        fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
            let mut data = self.device.read_at(offset, len)?;
            self.pending.overlay(offset, &mut data)?;
            Some(data)
        }
    }

    #[test]
    fn pending_create_window_overlay_copies_only_selected_bytes() {
        let image = fixture("basic");
        let device = ReplayImage::new(&image, None);
        let mut pending = crate::orphan_tx::PendingCreates::new(&device).unwrap();
        let windows = [0..0, 1024..1088, 4096..4128];
        let selected = |image: &[u8]| windows.iter().map(|range| image[range.clone()].to_vec()).collect::<Vec<_>>();
        let mut parts = selected(&image);
        let pointers: Vec<_> = parts.iter().map(Vec::as_ptr).collect();
        assert_eq!(pending.overlay_windows(0, &windows, &mut parts), Some(()));
        assert_eq!(parts, selected(&image));
        assert_eq!(parts.iter().map(Vec::as_ptr).collect::<Vec<_>>(), pointers);
        pending.create(&device, 2, b"window-test", 0o644).unwrap();
        let debug = format!("{pending:?}");
        assert!(debug.contains("blocks:"));
        assert!(!debug.contains('['));
        let view = PendingRead { device: &device, pending: &pending };
        let expected: Vec<_> = windows.iter().map(|range| view.read_at(range.start as u64, range.len()).unwrap()).collect();
        assert_ne!(expected[1], image[windows[1].clone()]);
        let mut parts = selected(&image);
        let pointers: Vec<_> = parts.iter().map(Vec::as_ptr).collect();
        assert_eq!(pending.overlay_windows(0, &windows, &mut parts), Some(()));
        assert_eq!(parts, expected);
        assert_eq!(parts.iter().map(Vec::as_ptr).collect::<Vec<_>>(), pointers);
        assert_eq!(parts.iter().map(Vec::len).sum::<usize>(), 96);
        assert!(image.len() > 16_000_000);
        assert_eq!(pending.overlay_windows(0, &windows, &mut parts[..2]), None);
        assert_eq!(pending.overlay_windows(u64::MAX, &windows, &mut parts), None);
    }

    #[test]
    fn pending_creates_production_capacity_and_visibility() {
        use crate::orphan_tx::{PendingCreates, StageError};
        let image = fixture("basic");
        let device = ReplayImage::new(&image, None);
        let mut pending = PendingCreates::new(&device).unwrap();
        let setup_reads = device.reads.get();
        device.reads.set(0);
        for i in 0..16 { pending.create(&device, 2, format!("batch{i:02}").as_bytes(), 0o644).unwrap(); }
        let stage_reads = device.reads.get();
        assert!(device.operations.borrow().is_empty());
        assert_eq!(present(&device, 16), 0);
        let view = PendingRead { device: &device, pending: &pending };
        let geometry = geometry_from(&view).unwrap();
        let root = crate::reader::read_inode_from(&view, &geometry, 2).unwrap();
        for i in 0..16 {
            let name = format!("batch{i:02}");
            let number = crate::reader::lookup_from(&view, &geometry, &root, name.as_bytes()).unwrap();
            assert_eq!(crate::reader::read_inode_from(&view, &geometry, number).unwrap().mode, 0x81a4);
        }
        assert_eq!(pending.create(&device, 2, b"batch00", 0o644), Err(StageError::Create(crate::orphan_tx::Error::NameExists)));
        device.reads.set(0);
        pending.publish(&device).unwrap();
        let ops = device.operations.borrow();
        std::println!("production setup_reads={setup_reads} stage_reads={stage_reads} publish_reads={} writes={} flushes={}", device.reads.get(), ops.iter().filter(|op| !matches!(op, Operation::Flush)).count(), ops.iter().filter(|op| matches!(op, Operation::Flush)).count());
        drop(ops);
        assert!(pending.is_empty());
        assert_eq!(present(&device, 16), 16);
        let rebooted = ReplayImage::new(&device.durable.borrow(), None);
        recover_internal_journal(&rebooted).unwrap();
        assert_eq!(present(&rebooted, 16), 16);
        pending.publish(&device).unwrap();
        let immediate = ReplayImage::new(&image, None);
        immediate.reads.set(0);
        for i in 0..16 {
            crate::orphan_tx::create(&immediate, 2, format!("batch{i:02}").as_bytes(), crate::orphan_tx::NewInode::File(0o644)).unwrap();
        }
        let ops = immediate.operations.borrow();
        std::println!("immediate reads={} writes={} flushes={}", immediate.reads.get(), ops.iter().filter(|op| !matches!(op, Operation::Flush)).count(), ops.iter().filter(|op| matches!(op, Operation::Flush)).count());
        assert_eq!(ops.iter().filter(|op| matches!(op, Operation::Flush)).count(), 96);
        assert_eq!(present(&immediate, 16), 16);
    }

    #[test]
    fn pending_creates_rejects_short_journal_mapping_before_staging() {
        let image = fixture("basic");
        let device = ReplayImage::new(&image, None);
        let (info, _) = validate_superblock(&device, Admission::InspectJournal).unwrap();
        let geometry = geometry_from(&device).unwrap();
        let inode = read_inode_with_checksum_from(&device, &geometry, info.journal_inum, info.metadata_checksum_seed).unwrap();
        let extent = extent_tree_from(&device, &geometry, &inode).unwrap()[0];
        let start = extent.physical_block * geometry.block_size as u64;
        device.capacity.set(Some(start + 1024));
        assert!(crate::orphan_tx::PendingCreates::new(&device).is_err());
        assert!(device.operations.borrow().is_empty());
    }

    #[test]
    fn pending_creates_rejects_allocating_the_journal_inode() {
        use crate::orphan_tx::{Error, PendingCreates, StageError};
        let mut image = fixture("basic");
        let source = crate::reader::SliceReader::new(&image);
        let (info, _) = validate_superblock(&source, Admission::InspectJournal).unwrap();
        let geometry = geometry_from(&source).unwrap();
        let (group, index) = crate::reader::inode_number_to_group(&geometry, info.journal_inum);
        let bitmap = crate::reader::inode_bitmap_offset_from(&source, &geometry, group).unwrap() as usize;
        image[bitmap + index / 8] &= !(1 << (index % 8));
        let device = ReplayImage::new(&image, None);
        let mut pending = PendingCreates::new(&device).unwrap();
        assert_eq!(pending.create(&device, 2, b"invalid", 0o644), Err(StageError::Create(Error::Publication)));
        assert!(pending.is_empty());
        assert_eq!(pending.publish(&device), Err(Error::Publication));
        assert_eq!(pending.create(&device, 2, b"after", 0o644), Err(StageError::Create(Error::Publication)));
        assert!(device.operations.borrow().is_empty());
    }

    #[test]
    fn pending_creates_rejects_allocating_a_journal_block() {
        use crate::orphan_tx::{Error, PendingCreates, StageError};
        let mut image = fixture("basic");
        let source = crate::reader::SliceReader::new(&image);
        let (info, _) = validate_superblock(&source, Admission::InspectJournal).unwrap();
        let geometry = geometry_from(&source).unwrap();
        let root = crate::reader::read_inode_from(&source, &geometry, 2).unwrap();
        let root_extent = extent_tree_from(&source, &geometry, &root).unwrap()[0];
        let journal = read_inode_with_checksum_from(&source, &geometry, info.journal_inum, info.metadata_checksum_seed).unwrap();
        let journal_block = extent_tree_from(&source, &geometry, &journal).unwrap()[0].physical_block;
        let bitmap = crate::reader::block_bitmap_offset_from(&source, &geometry, 0).unwrap() as usize;
        let mut data = crate::reader::read_file_from(&source, &geometry, &root).unwrap();
        let mut i = 0;
        let next_name = loop {
            let name = format!("pad{i:05}");
            let next = crate::dir_edit::add(&data, 13, name.as_bytes(), 1, geometry.block_size).unwrap();
            if next.len() > data.len() { break name; }
            data = next;
            i += 1;
        };
        let offset = root_extent.physical_block as usize * geometry.block_size;
        image[offset..offset + data.len()].copy_from_slice(&data);
        image[bitmap..bitmap + geometry.block_size].fill(0xff);
        let bit = (journal_block - geometry.first_data_block) as usize;
        image[bitmap + bit / 8] &= !(1 << (bit % 8));
        let device = ReplayImage::new(&image, None);
        let mut pending = PendingCreates::new(&device).unwrap();
        assert_eq!(pending.create(&device, 2, next_name.as_bytes(), 0o644), Err(StageError::Create(Error::Publication)));
        assert!(pending.is_empty());
        assert!(device.operations.borrow().is_empty());
    }

    #[test]
    fn pending_creates_cross_operation_after_publication() {
        use crate::orphan_tx::{self, PendingCreates};
        let device = ReplayImage::new(&fixture("basic"), None);
        let mut pending = PendingCreates::new(&device).unwrap();
        let first = pending.create(&device, 2, b"batch00", 0o644).unwrap();
        let second = pending.create(&device, 2, b"batch01", 0o600).unwrap();
        pending.publish(&device).unwrap();
        orphan_tx::rename_move(&device, 2, b"batch01", 2, b"moved", second).unwrap();
        orphan_tx::unlink(&device, 2, b"batch00", first).unwrap();
        orphan_tx::reclaim(&device, first).unwrap();
        pending.create(&device, 2, b"batch02", 0o644).unwrap();
        pending.publish(&device).unwrap();
        let geometry = geometry_from(&device).unwrap();
        let root = crate::reader::read_inode_from(&device, &geometry, 2).unwrap();
        assert!(crate::reader::lookup_from(&device, &geometry, &root, b"batch00").is_none());
        assert!(crate::reader::lookup_from(&device, &geometry, &root, b"batch01").is_none());
        assert_eq!(crate::reader::lookup_from(&device, &geometry, &root, b"moved"), Some(second));
        assert!(crate::reader::lookup_from(&device, &geometry, &root, b"batch02").is_some());
    }

    #[test]
    fn pending_creates_inode_enospc_preserves_prior_create() {
        use crate::orphan_tx::{Error, PendingCreates, StageError};
        let mut image = fixture("basic");
        let source = crate::reader::SliceReader::new(&image);
        let geometry = geometry_from(&source).unwrap();
        assert!(geometry.inodes_count as usize <= geometry.inodes_per_group);
        let bitmap_offset = crate::reader::inode_bitmap_offset_from(&source, &geometry, 0).unwrap() as usize;
        let bitmap_bytes = (geometry.inodes_count as usize).div_ceil(8);
        let free = (0..geometry.inodes_count as usize).find(|bit| image[bitmap_offset + bit / 8] & (1 << (bit % 8)) == 0).unwrap();
        image[bitmap_offset..bitmap_offset + bitmap_bytes].fill(0xff);
        image[bitmap_offset + free / 8] &= !(1 << (free % 8));
        image[SUPER_BLOCK_OFFSET + 16..SUPER_BLOCK_OFFSET + 20].copy_from_slice(&1u32.to_le_bytes());
        let desc = geometry.group_desc_table;
        image[desc + 14..desc + 16].copy_from_slice(&1u16.to_le_bytes());
        let device = ReplayImage::new(&image, None);
        let mut pending = PendingCreates::new(&device).unwrap();
        pending.create(&device, 2, b"batch00", 0o644).unwrap();
        assert_eq!(pending.create(&device, 2, b"batch01", 0o644), Err(StageError::Create(Error::NoSpace)));
        let view = PendingRead { device: &device, pending: &pending };
        let root = crate::reader::read_inode_from(&view, &geometry, 2).unwrap();
        assert!(crate::reader::lookup_from(&view, &geometry, &root, b"batch00").is_some());
        assert!(crate::reader::lookup_from(&view, &geometry, &root, b"batch01").is_none());
        assert!(device.operations.borrow().is_empty());
        pending.publish(&device).unwrap();
        assert_eq!(present(&device, 2), 1);
    }

    #[test]
    fn pending_creates_respect_actual_journal_ring_credits() {
        use crate::orphan_tx::{PendingCreates, StageError};
        let mut image = fixture("basic");
        let source = crate::reader::SliceReader::new(&image);
        let (info, _) = validate_superblock(&source, Admission::InspectJournal).unwrap();
        let geometry = geometry_from(&source).unwrap();
        let inode = read_inode_with_checksum_from(&source, &geometry, info.journal_inum, info.metadata_checksum_seed).unwrap();
        let extent = extent_tree_from(&source, &geometry, &inode).unwrap()[0];
        let offset = extent.physical_block as usize * geometry.block_size;
        let first = u32::from_be_bytes(image[offset + 0x14..offset + 0x18].try_into().unwrap());
        image[offset + 0x10..offset + 0x14].copy_from_slice(&(first + 8).to_be_bytes());
        let device = ReplayImage::new(&image, None);
        assert_eq!(metadata_transaction_capacity(&device).unwrap().credits, 5);
        let mut pending = PendingCreates::new(&device).unwrap();
        let mut accepted = 0;
        loop {
            let name = format!("batch{accepted:02}");
            match pending.create(&device, 2, name.as_bytes(), 0o644) {
                Ok(_) => accepted += 1,
                Err(StageError::Full) => break,
                Err(error) => panic!("unexpected stage error: {error:?}"),
            }
            assert!(accepted < 100);
        }
        assert!(accepted > 0);
        assert!(device.operations.borrow().is_empty());
        pending.publish(&device).unwrap();
        assert_eq!(present(&device, accepted), accepted);
        pending.create(&device, 2, b"after-full", 0o644).unwrap();
    }

    #[test]
    fn pending_creates_production_failure_cuts_are_sticky_and_atomic() {
        use crate::orphan_tx::{Error, PendingCreates, StageError};
        let image = fixture("basic");
        let probe = ReplayImage::new(&image, None);
        let mut pending = PendingCreates::new(&probe).unwrap();
        for i in 0..16 { pending.create(&probe, 2, format!("batch{i:02}").as_bytes(), 0o644).unwrap(); }
        pending.publish(&probe).unwrap();
        let cuts = probe.operations.borrow().len();
        for cut in 0..cuts {
            for atomic_reaches_disk in [false, true] {
                let mut device = ReplayImage::new(&image, Some(cut));
                device.failed_atomic_write_reaches_disk = atomic_reaches_disk;
                let mut pending = PendingCreates::new(&device).unwrap();
                for i in 0..16 { pending.create(&device, 2, format!("batch{i:02}").as_bytes(), 0o644).unwrap(); }
                assert_eq!(pending.publish(&device), Err(Error::Publication));
                assert_eq!(pending.publish(&device), Err(Error::Publication));
                assert_eq!(pending.create(&device, 2, b"after", 0o644), Err(StageError::Create(Error::Publication)));
                assert_eq!(pending.overlay(0, &mut [0]), None);
                let retry = ReplayImage::new(&device.durable.borrow(), None);
                recover_internal_journal(&retry).unwrap();
                let visible = present(&retry, 16);
                assert!(visible == 0 || visible == 16, "cut={cut} atomic={atomic_reaches_disk} visible={visible}");
            }
        }
    }

    #[test]
    #[ignore = "requires the adapter image generated by qualification lock --update"]
    fn rename_without_replacement_publishes_the_new_name() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/cache/adapter-disk.ext4");
        let image = fs::read(path).unwrap();
        let device = ReplayImage::new(&image, None);
        let geom = geometry_from(&device).unwrap();
        crate::orphan_tx::rename_move(&device, 2, b"marker.txt", 2, b"moved", 13).unwrap();
        let root = crate::reader::read_inode_from(&device, &geom, 2).unwrap();
        assert_eq!(crate::reader::lookup_from(&device, &geom, &root, b"moved"), Some(13));
        assert_eq!(crate::reader::lookup_from(&device, &geom, &root, b"marker.txt"), None);
        assert!(crate::orphan::collect(&device, &geom).unwrap().is_empty());
    }

    #[test]
    #[ignore = "requires the adapter image generated by qualification lock --update"]
    fn exchange_swaps_two_directory_entries_without_changing_links() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/cache/adapter-disk.ext4");
        let image = fs::read(path).unwrap();
        let device = ReplayImage::new(&image, None);
        let geom = geometry_from(&device).unwrap();
        let inode_offset = inode_offset_from(&device, &geom, 14).unwrap();
        let mut raw = vec![0; geom.inode_size];
        raw[0..2].copy_from_slice(&0x81a4u16.to_le_bytes());
        raw[0x1a..0x1c].copy_from_slice(&1u16.to_le_bytes());
        device.write_at(inode_offset, &raw).unwrap();
        let root = crate::reader::read_inode_from(&device, &geom, 2).unwrap();
        let data = crate::reader::read_file_from(&device, &geom, &root).unwrap();
        let data = crate::dir_edit::add(&data, 14, b"second", 1, geom.block_size).unwrap();
        let block = extent_tree_from(&device, &geom, &root).unwrap()[0].physical_block;
        device.write_at(block * geom.block_size as u64, &data).unwrap();

        crate::orphan_tx::exchange(&device, 2, b"marker.txt", 13, 2, b"second", 14).unwrap();
        let root = crate::reader::read_inode_from(&device, &geom, 2).unwrap();
        assert_eq!(crate::reader::lookup_from(&device, &geom, &root, b"marker.txt"), Some(14));
        assert_eq!(crate::reader::lookup_from(&device, &geom, &root, b"second"), Some(13));
        assert_eq!(crate::reader::read_inode_from(&device, &geom, 13).unwrap().links, 1);
        assert_eq!(crate::reader::read_inode_from(&device, &geom, 14).unwrap().links, 1);
    }

    #[test]
    #[ignore = "requires the adapter image generated by qualification lock --update"]
    fn whiteout_rename_keeps_source_as_a_character_device() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/cache/adapter-disk.ext4");
        let image = fs::read(path).unwrap();
        let device = ReplayImage::new(&image, None);
        let geom = geometry_from(&device).unwrap();
        let owner = crate::orphan_tx::WhiteoutOwner { uid: 123, gid: 456 };
        crate::orphan_tx::rename_whiteout(&device, 2, b"marker.txt", 2, b"moved", 13, None, owner).unwrap();
        let parent = crate::reader::read_inode_from(&device, &geom, 2).unwrap();
        let whiteout = crate::reader::lookup_from(&device, &geom, &parent, b"marker.txt").unwrap();
        assert_ne!(whiteout, 13);
        assert_eq!(crate::reader::lookup_from(&device, &geom, &parent, b"moved"), Some(13));
        let inode = crate::reader::read_inode_from(&device, &geom, whiteout).unwrap();
        assert_eq!(inode.mode, 0x2000);
        assert_eq!(inode.uid, 123);
        assert_eq!(inode.gid, 456);
        assert_eq!(inode.links, 1);
        assert!(inode.block_ptrs.iter().all(|byte| *byte == 0));
    }

    #[test]
    #[ignore = "requires the adapter image generated by qualification lock --update"]
    fn linking_into_a_full_directory_allocates_a_block_with_accounting() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/cache/adapter-disk.ext4");
        let image = fs::read(path).unwrap();
        let device = ReplayImage::new(&image, None);
        let geom = geometry_from(&device).unwrap();
        let root = crate::reader::read_inode_from(&device, &geom, 2).unwrap();
        let mut data = crate::reader::read_file_from(&device, &geom, &root).unwrap();
        let mut index = 0;
        let name = loop {
            let name = format!("entry-{index:04}-{}", "a".repeat(200));
            let next = crate::dir_edit::add(&data, 13, name.as_bytes(), 1, geom.block_size).unwrap();
            if next.len() > data.len() { break name; }
            data = next;
            index += 1;
        };
        let root_block = extent_tree_from(&device, &geom, &root).unwrap()[0].physical_block;
        device.write_at(root_block * geom.block_size as u64, &data).unwrap();
        let before = device.read_at(SUPER_BLOCK_OFFSET as u64 + 12, 4).unwrap();
        let free_before = u32::from_le_bytes(before.try_into().unwrap());

        crate::orphan_tx::link(&device, 2, name.as_bytes(), 13, 1).unwrap();
        let updated = crate::reader::read_inode_from(&device, &geom, 2).unwrap();
        assert_eq!(updated.size, root.size + geom.block_size as u64);
        assert_eq!(updated.blocks, root.blocks + (geom.block_size / 512) as u32);
        assert_eq!(crate::reader::lookup_from(&device, &geom, &updated, name.as_bytes()), Some(13));
        let after = device.read_at(SUPER_BLOCK_OFFSET as u64 + 12, 4).unwrap();
        assert_eq!(u32::from_le_bytes(after.try_into().unwrap()), free_before - 1);
    }

    #[test]
    #[ignore = "requires the adapter image generated by qualification lock --update"]
    fn directory_growth_preserves_the_metadata_reserve() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/cache/adapter-disk.ext4");
        let device = ReplayImage::new(&fs::read(path).unwrap(), None);
        let geom = geometry_from(&device).unwrap();
        let root = crate::reader::read_inode_from(&device, &geom, 2).unwrap();
        let mut data = crate::reader::read_file_from(&device, &geom, &root).unwrap();
        let mut index = 0;
        let name = loop {
            let name = format!("entry-{index:04}-{}", "a".repeat(200));
            let next = crate::dir_edit::add(&data, 13, name.as_bytes(), 1, geom.block_size).unwrap();
            if next.len() > data.len() { break name; }
            data = next;
            index += 1;
        };
        let block = extent_tree_from(&device, &geom, &root).unwrap()[0].physical_block;
        device.write_at(block * geom.block_size as u64, &data).unwrap();
        let reserve = (geom.blocks_count / 50).min(4096) as u32;
        device.write_at(SUPER_BLOCK_OFFSET as u64 + 12, &reserve.to_le_bytes()).unwrap();
        let before = device.bytes.borrow().clone();
        assert_eq!(crate::orphan_tx::link(&device, 2, name.as_bytes(), 13, 1),
            Err(crate::orphan_tx::Error::NoSpace));
        assert_eq!(*device.bytes.borrow(), before);
    }

    #[test]
    #[ignore = "requires the adapter image generated by qualification lock --update"]
    fn creating_a_directory_updates_parent_and_group_accounting() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/cache/adapter-disk.ext4");
        let image = fs::read(path).unwrap();
        let device = ReplayImage::new(&image, None);
        let geom = geometry_from(&device).unwrap();
        let parent = crate::reader::read_inode_from(&device, &geom, 2).unwrap();
        let desc = geom.group_desc_table as u64;
        let before = device.read_at(desc + 16, 2).unwrap();
        let used_dirs = u16::from_le_bytes(before.try_into().unwrap());

        let number = crate::orphan_tx::create(&device, 2, b"child", crate::orphan_tx::NewInode::Directory(0o755)).unwrap();
        let parent_after = crate::reader::read_inode_from(&device, &geom, 2).unwrap();
        let child = crate::reader::read_inode_from(&device, &geom, number).unwrap();
        assert_eq!(parent_after.links, parent.links + 1);
        assert_eq!(child.links, 2);
        assert_eq!(crate::reader::lookup_from(&device, &geom, &parent_after, b"child"), Some(number));
        assert_eq!(crate::reader::lookup_from(&device, &geom, &child, b".."), Some(2));
        let after = device.read_at(desc + 16, 2).unwrap();
        assert_eq!(u16::from_le_bytes(after.try_into().unwrap()), used_dirs + 1);
        crate::orphan_tx::remove_directory(&device, 2, b"child", number).unwrap();
        crate::orphan_tx::reclaim(&device, number).unwrap();
        let after_removal = device.read_at(desc + 16, 2).unwrap();
        assert_eq!(u16::from_le_bytes(after_removal.try_into().unwrap()), used_dirs);
    }

    #[test]
    #[ignore = "requires the adapter image generated by qualification lock --update"]
    fn moving_a_directory_updates_parent_links_and_dotdot() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/cache/adapter-disk.ext4");
        let image = fs::read(path).unwrap();
        let device = ReplayImage::new(&image, None);
        let geom = geometry_from(&device).unwrap();
        let bitmap = crate::reader::read_block_bitmap_from(&device, &geom, 0).unwrap();
        let free: Vec<_> = (0..geom.usable_blocks(0))
            .filter(|bit| bitmap[bit / 8] & (1 << (bit % 8)) == 0)
            .take(2).collect();
        assert_eq!(free.len(), 2);
        for (index, ino) in [14u32, 15].iter().enumerate() {
            let block = geom.first_data_block + free[index] as u64;
            let mut raw = vec![0; geom.inode_size];
            raw[0..2].copy_from_slice(&0x41edu16.to_le_bytes());
            raw[4..8].copy_from_slice(&(geom.block_size as u32).to_le_bytes());
            raw[0x1a..0x1c].copy_from_slice(&2u16.to_le_bytes());
            raw[0x1c..0x20].copy_from_slice(&((geom.block_size / 512) as u32).to_le_bytes());
            raw[0x20..0x24].copy_from_slice(&crate::reader::INODE_EXTENTS_FLAG.to_le_bytes());
            raw[0x28..0x2a].copy_from_slice(&crate::reader::EXTENT_MAGIC.to_le_bytes());
            raw[0x2a..0x2c].copy_from_slice(&1u16.to_le_bytes());
            raw[0x2c..0x2e].copy_from_slice(&4u16.to_le_bytes());
            raw[0x38..0x3a].copy_from_slice(&1u16.to_le_bytes());
            raw[0x3a..0x3c].copy_from_slice(&((block >> 32) as u16).to_le_bytes());
            raw[0x3c..0x40].copy_from_slice(&(block as u32).to_le_bytes());
            let offset = inode_offset_from(&device, &geom, *ino).unwrap();
            device.write_at(offset, &raw).unwrap();
            let data = crate::dir_edit::add(&vec![0; geom.block_size], *ino, b".", 2, geom.block_size).unwrap();
            let data = crate::dir_edit::add(&data, 2, b"..", 2, geom.block_size).unwrap();
            device.write_at(block * geom.block_size as u64, &data).unwrap();
        }
        let root = crate::reader::read_inode_from(&device, &geom, 2).unwrap();
        let root_offset = inode_offset_from(&device, &geom, 2).unwrap();
        device.write_at(root_offset + 0x1a, &(root.links + 2).to_le_bytes()).unwrap();
        let data = crate::reader::read_file_from(&device, &geom, &root).unwrap();
        let data = crate::dir_edit::add(&data, 14, b"destination", 2, geom.block_size).unwrap();
        let data = crate::dir_edit::add(&data, 15, b"child", 2, geom.block_size).unwrap();
        let root_block = extent_tree_from(&device, &geom, &root).unwrap()[0].physical_block;
        device.write_at(root_block * geom.block_size as u64, &data).unwrap();

        crate::orphan_tx::rename_move(&device, 2, b"child", 14, b"moved", 15).unwrap();
        let old_parent = crate::reader::read_inode_from(&device, &geom, 2).unwrap();
        let new_parent = crate::reader::read_inode_from(&device, &geom, 14).unwrap();
        let child = crate::reader::read_inode_from(&device, &geom, 15).unwrap();
        assert_eq!(old_parent.links, root.links + 1);
        assert_eq!(new_parent.links, 3);
        assert_eq!(crate::reader::lookup_from(&device, &geom, &old_parent, b"child"), None);
        assert_eq!(crate::reader::lookup_from(&device, &geom, &new_parent, b"moved"), Some(15));
        assert_eq!(crate::reader::lookup_from(&device, &geom, &child, b".."), Some(14));

        crate::orphan_tx::exchange(&device, 2, b"marker.txt", 13, 14, b"moved", 15).unwrap();
        let old_parent = crate::reader::read_inode_from(&device, &geom, 2).unwrap();
        let new_parent = crate::reader::read_inode_from(&device, &geom, 14).unwrap();
        let child = crate::reader::read_inode_from(&device, &geom, 15).unwrap();
        assert_eq!(old_parent.links, root.links + 2);
        assert_eq!(new_parent.links, 2);
        assert_eq!(crate::reader::lookup_from(&device, &geom, &old_parent, b"marker.txt"), Some(15));
        assert_eq!(crate::reader::lookup_from(&device, &geom, &new_parent, b"moved"), Some(13));
        assert_eq!(crate::reader::lookup_from(&device, &geom, &child, b".."), Some(2));
    }

    #[test]
    #[ignore = "requires the adapter image generated by qualification lock --update"]
    fn rename_replacement_keeps_the_replaced_inode_until_reclaim() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/cache/adapter-disk.ext4");
        let image = fs::read(path).unwrap();
        let device = ReplayImage::new(&image, None);
        let geom = geometry_from(&device).unwrap();
        let inode_offset = inode_offset_from(&device, &geom, 14).unwrap();
        let mut raw = vec![0; geom.inode_size];
        raw[0..2].copy_from_slice(&0x81a4u16.to_le_bytes());
        raw[0x1a..0x1c].copy_from_slice(&1u16.to_le_bytes());
        raw[0x20..0x24].copy_from_slice(&crate::reader::INODE_EXTENTS_FLAG.to_le_bytes());
        raw[0x28..0x2a].copy_from_slice(&crate::reader::EXTENT_MAGIC.to_le_bytes());
        raw[0x2c..0x2e].copy_from_slice(&4u16.to_le_bytes());
        device.write_at(inode_offset, &raw).unwrap();
        let bitmap_offset = crate::reader::inode_bitmap_offset_from(&device, &geom, 0).unwrap();
        let mut bitmap = device.read_at(bitmap_offset, geom.block_size).unwrap();
        assert_eq!(bitmap[1] & 32, 0);
        bitmap[1] |= 32;
        device.write_at(bitmap_offset, &bitmap).unwrap();
        let root = crate::reader::read_inode_from(&device, &geom, 2).unwrap();
        let old = crate::reader::read_file_from(&device, &geom, &root).unwrap();
        let new = crate::dir_edit::add(&old, 14, b"replacement", 1, geom.block_size).unwrap();
        let extent = extent_tree_from(&device, &geom, &root).unwrap()[0];
        device.write_at(extent.physical_block * geom.block_size as u64, &new).unwrap();
        crate::orphan_tx::rename_replace(&device, 2, b"marker.txt", 2, b"replacement", 13, 14).unwrap();
        let root = crate::reader::read_inode_from(&device, &geom, 2).unwrap();
        assert_eq!(crate::reader::lookup_from(&device, &geom, &root, b"replacement"), Some(13));
        assert_eq!(crate::reader::lookup_from(&device, &geom, &root, b"marker.txt"), None);
        assert_eq!(crate::orphan::collect(&device, &geom).unwrap(), [14]);
        assert_eq!(crate::reader::read_inode_from(&device, &geom, 14).unwrap().links, 0);
    }

    #[test]
    #[ignore = "requires the adapter image generated by qualification lock --update"]
    fn orphan_head_survives_publication_and_each_recovery_cut() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/cache/adapter-disk.ext4");
        let image = fs::read(path).unwrap();
        let mut block = image[..4096].to_vec();
        let head = SUPER_BLOCK_OFFSET + crate::orphan::ORPHAN_HEAD_OFFSET;
        block[head..head + 4].copy_from_slice(&13u32.to_le_bytes());
        let metadata = [internal::MetadataBlock { fs_block: 0, data: &block }];
        let success = ReplayImage::new(&image, None);
        publish_internal_transaction(&success, &[], &metadata).unwrap();
        assert_eq!(&success.durable.borrow()[head..head + 4], &13u32.to_le_bytes());
        let operations = success.operations.borrow().clone();
        for cut in 0..operations.len() {
            for atomic_reaches_disk in [false, true] {
                let mut device = ReplayImage::new(&image, Some(cut));
                device.failed_atomic_write_reaches_disk = atomic_reaches_disk;
                assert!(publish_internal_transaction(&device, &[], &metadata).is_err());
                let retry = ReplayImage::new(&device.durable.borrow(), None);
                recover_internal_journal(&retry).unwrap();
                let durable = retry.durable.borrow();
                let actual = u32::from_le_bytes(durable[head..head + 4].try_into().unwrap());
                assert!(actual == 0 || actual == 13, "cut {cut} atomic {atomic_reaches_disk}: {actual}");
                if cut >= operations.len() - 4 { assert_eq!(actual, 13); }
            }
        }
    }

    #[test]
    #[ignore = "requires the adapter image generated by qualification lock --update"]
    fn unlink_retains_data_until_reclaim_and_restores_accounting() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/cache/adapter-disk.ext4");
        let image = fs::read(path).unwrap();
        let device = ReplayImage::new(&image, None);
        let geometry = geometry_from(&device).unwrap();
        let before = crate::analyze_from(&device).unwrap();
        let inode = crate::reader::read_inode_from(&device, &geometry, 13).unwrap();
        let data = crate::reader::read_file_from(&device, &geometry, &inode).unwrap();
        crate::orphan_tx::unlink(&device, 2, b"marker.txt", 13).unwrap();
        assert_eq!(crate::orphan::collect(&device, &geometry).unwrap(), [13]);
        let unlinked = crate::reader::read_inode_from(&device, &geometry, 13).unwrap();
        assert_eq!(unlinked.links, 0);
        assert_eq!(crate::reader::read_file_from(&device, &geometry, &unlinked).unwrap(), data);
        crate::orphan_tx::reclaim(&device, 13).unwrap();
        assert!(crate::orphan::collect(&device, &geometry).unwrap().is_empty());
        let after = crate::analyze_from(&device).unwrap();
        assert_eq!(after.free_inodes_count, before.free_inodes_count + 1);
        assert_eq!(after.free_blocks_count, before.free_blocks_count + u64::from(inode.blocks) / (geometry.block_size / 512) as u64);
        let root = crate::reader::read_inode_from(&device, &geometry, 2).unwrap();
        assert!(crate::reader::lookup_from(&device, &geometry, &root, b"marker.txt").is_none());
    }

    #[test]
    #[ignore = "requires the adapter image generated by qualification lock --update"]
    fn publication_fails_before_writes_when_atomic_superblock_replacement_is_unavailable() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/cache/adapter-disk.ext4");
        let image = fs::read(path).unwrap();
        let source = crate::reader::SliceReader::new(&image);
        let geometry = geometry_from(&source).unwrap();
        let offset = inode_offset_from(&source, &geometry, 13).unwrap();
        let block_offset = offset / geometry.block_size as u64 * geometry.block_size as u64;
        let block = source.read_at(block_offset, geometry.block_size).unwrap();
        let metadata = [internal::MetadataBlock { fs_block: block_offset / geometry.block_size as u64, data: &block }];
        let device = ReplayImage::new(&image, Some(0));
        assert_eq!(publish_internal_transaction(&device, &[], &metadata),
            Err(ReplayError::PublicationSuperblockWriteFailed));
        assert_eq!(*device.operations.borrow(), [Operation::CleanSuperblock]);
        assert_eq!(*device.durable.borrow(), image);
    }

    #[test]
    fn publication_reads_only_a_small_fraction_of_the_journal() {
        let image = fixture("basic");
        let source = crate::reader::SliceReader::new(&image);
        let (info, _) = validate_superblock(&source, Admission::InspectJournal).unwrap();
        let geometry = geometry_from(&source).unwrap();
        let journal = read_inode_with_checksum_from(&source, &geometry, info.journal_inum, info.metadata_checksum_seed).unwrap();
        let inode_offset = inode_offset_from(&source, &geometry, 13).unwrap();
        let block_offset = inode_offset / geometry.block_size as u64 * geometry.block_size as u64;
        let mut block = source.read_at(block_offset, geometry.block_size).unwrap();
        block[(inode_offset - block_offset) as usize + 0x64] ^= 1;
        let metadata = [internal::MetadataBlock { fs_block: block_offset / geometry.block_size as u64, data: &block }];
        let device = ReplayImage::new(&image, None);
        publish_internal_transaction(&device, &[], &metadata).unwrap();
        assert!(journal.size >= 64 * geometry.block_size as u64);
        assert!(device.bytes_read.get() < journal.size as usize / 8,
            "publication read {} bytes of a {}-byte journal", device.bytes_read.get(), journal.size);
    }

    #[test]
    fn successful_publications_reuse_a_zeroed_journal_buffer() {
        let image = fixture("basic");
        let source = crate::reader::SliceReader::new(&image);
        let geometry = geometry_from(&source).unwrap();
        let inode_offset = inode_offset_from(&source, &geometry, 13).unwrap();
        let block_offset = inode_offset / geometry.block_size as u64 * geometry.block_size as u64;
        let mut block = source.read_at(block_offset, geometry.block_size).unwrap();
        block[(inode_offset - block_offset) as usize + 0x64] ^= 1;
        let metadata = [internal::MetadataBlock { fs_block: block_offset / geometry.block_size as u64, data: &block }];
        let device = ReplayImage::new(&image, None);
        publish_internal_transaction(&device, &[], &metadata).unwrap();
        let first = device.layout.borrow();
        let journal = &first.as_ref().unwrap().journal;
        assert!(!journal.is_empty());
        assert!(journal.iter().all(|byte| *byte == 0));
        let address = journal.as_ptr();
        drop(first);
        publish_internal_transaction(&device, &[], &metadata).unwrap();
        let second = device.layout.borrow();
        let journal = &second.as_ref().unwrap().journal;
        assert_eq!(journal.as_ptr(), address);
        assert!(journal.iter().all(|byte| *byte == 0));
    }

    #[test]
    #[ignore = "requires the independently generated fixtures from build-journal.sh"]
    fn cached_journal_is_zero_after_escaped_block_replay() {
        let image = fixture("candidate-journal-recovered");
        let source = crate::reader::SliceReader::new(&image);
        let geometry = geometry_from(&source).unwrap();
        let offset = 1195 * geometry.block_size;
        let mut block = source.read_at(offset as u64, geometry.block_size).unwrap();
        block[..4].copy_from_slice(&JBD2_MAGIC.to_be_bytes());
        let metadata = [internal::MetadataBlock { fs_block: 1195, data: &block }];
        let device = ReplayImage::new(&image, None);
        for _ in 0..2 {
            publish_internal_transaction(&device, &[], &metadata).unwrap();
            assert_eq!(&device.durable.borrow()[offset..offset + 4], &block[..4]);
            assert!(device.layout.borrow().as_ref().unwrap().journal.iter().all(|byte| *byte == 0));
        }
    }

    #[test]
    #[ignore = "requires the independently generated fixtures from build-journal.sh"]
    fn full_journal_fallback_clears_the_entire_replay_buffer() {
        let image = fixture("journal-v3-stream");
        let source = crate::reader::SliceReader::new(&image);
        let (info, _) = validate_superblock(&source, Admission::InspectJournal).unwrap();
        let geometry = geometry_from(&source).unwrap();
        let inode = read_inode_with_checksum_from(&source, &geometry, info.journal_inum, info.metadata_checksum_seed).unwrap();
        let extents = extent_tree_from(&source, &geometry, &inode).unwrap();
        let mut header = source.read_at(extents[0].physical_block * geometry.block_size as u64, 1024).unwrap();
        header[0] ^= 1;
        let hint = PublicationHint { header: &header, blocks: Vec::new(), block_size: geometry.block_size, journal_size: inode.size as usize };
        let device = ReplayImage::new(&image, None);
        let (count, journal) = replay_internal_journal_with_buffer(&device, Vec::new(), Some(&hint)).unwrap();
        assert!(count > 0);
        assert_eq!(journal.len(), inode.size as usize);
        assert!(journal.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn publication_reuses_layout_and_discards_it_after_failure() {
        let image = fixture("basic");
        let source = crate::reader::SliceReader::new(&image);
        let geometry = geometry_from(&source).unwrap();
        let inode_offset = inode_offset_from(&source, &geometry, 13).unwrap();
        let block_offset = inode_offset / geometry.block_size as u64 * geometry.block_size as u64;
        let mut block = source.read_at(block_offset, geometry.block_size).unwrap();
        block[(inode_offset - block_offset) as usize + 0x64] ^= 1;
        let metadata = [internal::MetadataBlock { fs_block: block_offset / geometry.block_size as u64, data: &block }];
        let mut device = ReplayImage::new(&image, None);
        publish_internal_transaction(&device, &[], &metadata).unwrap();
        assert!(device.layout.borrow().is_some());
        publish_internal_transaction(&device, &[], &metadata).unwrap();
        assert_eq!(device.layout_hits.get(), 1);
        assert!(device.layout.borrow().is_some());
        device.fail_at = Some(device.operations.borrow().len());
        assert!(publish_internal_transaction(&device, &[], &metadata).is_err());
        assert_eq!(device.layout_hits.get(), 2);
        assert!(device.layout.borrow().is_none());
    }

    #[test]
    fn cached_publication_rejects_a_truncated_journal_mapping_before_writing() {
        let image = fixture("basic");
        let source = crate::reader::SliceReader::new(&image);
        let (info, _) = validate_superblock(&source, Admission::InspectJournal).unwrap();
        let geometry = geometry_from(&source).unwrap();
        let journal = read_inode_with_checksum_from(&source, &geometry, info.journal_inum, info.metadata_checksum_seed).unwrap();
        let extents = extent_tree_from(&source, &geometry, &journal).unwrap();
        let journal_end = extents.iter().map(|extent| (extent.physical_block + u64::from(extent.len)) * geometry.block_size as u64).max().unwrap();
        let inode_offset = inode_offset_from(&source, &geometry, 13).unwrap();
        let block_offset = inode_offset / geometry.block_size as u64 * geometry.block_size as u64;
        let mut block = source.read_at(block_offset, geometry.block_size).unwrap();
        block[(inode_offset - block_offset) as usize + 0x64] ^= 1;
        let metadata = [internal::MetadataBlock { fs_block: block_offset / geometry.block_size as u64, data: &block }];
        let device = ReplayImage::new(&image, None);
        publish_internal_transaction(&device, &[], &metadata).unwrap();
        let operations = device.operations.borrow().len();
        device.capacity.set(Some(journal_end - 1));
        assert_eq!(publish_internal_transaction(&device, &[], &metadata), Err(ReplayError::Read(ReaderError::Truncated)));
        assert_eq!(device.operations.borrow().len(), operations);
        assert!(device.layout.borrow().is_none());
    }

    #[test]
    fn cached_publication_recovers_after_committed_journal_read_fails() {
        let image = fixture("basic");
        let source = crate::reader::SliceReader::new(&image);
        let geometry = geometry_from(&source).unwrap();
        let inode_offset = inode_offset_from(&source, &geometry, 13).unwrap();
        let block_offset = inode_offset / geometry.block_size as u64 * geometry.block_size as u64;
        let mut block = source.read_at(block_offset, geometry.block_size).unwrap();
        let byte = (inode_offset - block_offset) as usize + 0x64;
        block[byte] ^= 1;
        let first = [internal::MetadataBlock { fs_block: block_offset / geometry.block_size as u64, data: &block }];
        let device = ReplayImage::new(&image, None);
        publish_internal_transaction(&device, &[], &first).unwrap();
        let checkpoints = device.operations.borrow().iter().filter(|op| matches!(op, Operation::Checkpoint(_))).count();
        device.fail_sparse_after_checkpoint.set(Some(checkpoints));
        block[byte] ^= 2;
        let second = [internal::MetadataBlock { fs_block: block_offset / geometry.block_size as u64, data: &block }];
        assert_eq!(publish_internal_transaction(&device, &[], &second), Err(ReplayError::Read(ReaderError::Truncated)));
        assert!(device.layout.borrow().is_none());
        let retry = ReplayImage::new(&device.durable.borrow(), None);
        recover_internal_journal(&retry).unwrap();
        assert_eq!(retry.durable.borrow()[inode_offset as usize + 0x64], block[byte]);
    }

    #[test]
    fn cached_publication_recovers_every_failure_cut() {
        let image = fixture("basic");
        let source = crate::reader::SliceReader::new(&image);
        let geometry = geometry_from(&source).unwrap();
        let inode_offset = inode_offset_from(&source, &geometry, 13).unwrap();
        let block_offset = inode_offset / geometry.block_size as u64 * geometry.block_size as u64;
        let mut first = source.read_at(block_offset, geometry.block_size).unwrap();
        let byte = (inode_offset - block_offset) as usize + 0x64;
        first[byte] ^= 1;
        let mut second = first.clone();
        second[byte] ^= 2;
        let first_entry = [internal::MetadataBlock { fs_block: block_offset / geometry.block_size as u64, data: &first }];
        let second_entry = [internal::MetadataBlock { fs_block: block_offset / geometry.block_size as u64, data: &second }];
        let probe = ReplayImage::new(&image, None);
        publish_internal_transaction(&probe, &[], &first_entry).unwrap();
        let start = probe.operations.borrow().len();
        publish_internal_transaction(&probe, &[], &second_entry).unwrap();
        let cuts = probe.operations.borrow().len() - start;
        assert!(cuts > 0);
        for cut in 0..cuts {
            for atomic_reaches_disk in [false, true] {
                let mut device = ReplayImage::new(&image, None);
                publish_internal_transaction(&device, &[], &first_entry).unwrap();
                device.fail_at = Some(device.operations.borrow().len() + cut);
                device.failed_atomic_write_reaches_disk = atomic_reaches_disk;
                assert!(publish_internal_transaction(&device, &[], &second_entry).is_err());
                assert!(device.layout.borrow().is_none());
                let retry = ReplayImage::new(&device.durable.borrow(), None);
                recover_internal_journal(&retry).unwrap();
                let actual = retry.durable.borrow()[inode_offset as usize + 0x64];
                assert!(actual == first[byte] || actual == second[byte], "cut {cut}: {actual}");
            }
        }
    }

    #[test]
    fn publishes_other_inodes_in_the_journal_inode_block_without_changing_the_journal_inode() {
        let image = fixture("basic");
        let source = crate::reader::SliceReader::new(&image);
        let (info, _) = validate_superblock(&source, Admission::InspectJournal).unwrap();
        let geometry = geometry_from(&source).unwrap();
        let inode_offset = inode_offset_from(&source, &geometry, info.journal_inum).unwrap();
        let block_size = geometry.block_size;
        let block_offset = inode_offset / block_size as u64 * block_size as u64;
        let mut block = source.read_at(block_offset, block_size).unwrap();
        let journal_index = (inode_offset - block_offset) as usize;
        let neighbor = journal_index + geometry.inode_size;
        assert!(neighbor + geometry.inode_size <= block_size);
        block[neighbor + 0x64] ^= 1;
        let device = ReplayImage::new(&image, None);
        let metadata = [internal::MetadataBlock { fs_block: block_offset / block_size as u64, data: &block }];
        assert!(publish_internal_transaction(&device, &[], &metadata).is_ok());
        block[journal_index + 0x64] ^= 1;
        let device = ReplayImage::new(&image, None);
        let metadata = [internal::MetadataBlock { fs_block: block_offset / block_size as u64, data: &block }];
        assert_eq!(publish_internal_transaction(&device, &[], &metadata),
            Err(ReplayError::InvalidPublicationTarget(block_offset / block_size as u64)));
        assert!(device.operations.borrow().is_empty());
    }

    #[test]
    fn superblock_rule_allows_orphan_head_and_rejects_geometry_changes() {
        let image = fixture("basic");
        let reader = crate::reader::SliceReader::new(&image);
        let mut block = image[..4096].to_vec();
        block[SUPER_BLOCK_OFFSET + crate::orphan::ORPHAN_HEAD_OFFSET] = 11;
        assert!(valid_superblock_change(&reader, &[(0, &block)]));
        for offset in [0x18, 0xe0] {
            block[SUPER_BLOCK_OFFSET + offset] ^= 1;
            assert!(!valid_superblock_change(&reader, &[(0, &block)]));
            block[SUPER_BLOCK_OFFSET + offset] ^= 1;
        }
    }

    #[test]
    #[ignore = "requires the independently generated fixtures from build-journal.sh"]
    fn recovers_partially_written_adjacent_home_blocks() {
        let image = fixture("candidate-journal-recovered");
        let block_size = 4096;
        let first = 1195usize * block_size;
        let second = first + block_size;
        let mut first_data = image[first..second].to_vec();
        let mut second_data = image[second..second + block_size].to_vec();
        first_data[0] ^= 0x5a;
        second_data[0] ^= 0xa5;
        let metadata = [
            internal::MetadataBlock { fs_block: 1195, data: &first_data },
            internal::MetadataBlock { fs_block: 1196, data: &second_data },
        ];
        let successful = ReplayImage::new(&image, None);
        publish_internal_transaction(&successful, &[], &metadata).unwrap();
        let operations = successful.operations.borrow();
        let home_write = operations.iter().position(|op| *op == Operation::Write(first as u64)).unwrap();
        assert!(!operations.contains(&Operation::Write(second as u64)));
        for prefix in (0..=2 * block_size).step_by(512) {
            let mut device = ReplayImage::new(&image, Some(home_write));
            device.failed_write_prefix = Some(prefix);
            assert!(publish_internal_transaction(&device, &[], &metadata).is_err());
            let retry = ReplayImage::new(&device.durable.borrow(), None);
            assert!(recover_internal_journal(&retry).is_ok(), "home prefix {prefix}");
            let durable = retry.durable.borrow();
            assert_eq!(&durable[first..second], first_data);
            assert_eq!(&durable[second..second + block_size], second_data);
        }
    }

    #[test]
    #[ignore = "requires the independently generated fixtures from build-journal.sh"]
    fn publishes_ordered_transaction_and_recovers_each_failure_cut() {
        let mut image = fixture("candidate-journal-recovered");
        let source = crate::reader::SliceReader::new(&image);
        let (info, uuid) = validate_superblock(&source, Admission::InspectJournal).unwrap();
        let geometry = geometry_from(&source).unwrap();
        let inode = read_inode_with_checksum_from(&source, &geometry, info.journal_inum, info.metadata_checksum_seed).unwrap();
        let extents = extent_tree_from(&source, &geometry, &inode).unwrap();
        let journal_start = extents[0].physical_block as usize * geometry.block_size;
        let journal = &image[journal_start..journal_start + inode.size as usize];
        let sb = jbd2::parse_internal_superblock(journal, inode.size, &uuid).unwrap();
        let old_payload = [b'X'; 4096];
        let old = internal::encode_v3_transaction(4096, &uuid, sb.sequence.wrapping_add(1),
            info.blocks_count, internal::TargetWidth::Bits64,
            &[internal::MetadataBlock { fs_block: 1195, data: &old_payload }]).unwrap();
        for (index, block) in old.iter().enumerate() {
            let offset = journal_start + (sb.first as usize + 2 + index) * 4096;
            image[offset..offset + 4096].copy_from_slice(block);
        }
        let target = 1195usize * 4096;
        let ordered_target = 1196usize * 4096;
        let mut payload = image[target..target + 4096].to_vec();
        payload[0] = b'Q';
        let mut ordered_payload = image[ordered_target..ordered_target + 4096].to_vec();
        ordered_payload[0] ^= 1;
        let ordered = [OrderedBlock { fs_block: 1196, data: &ordered_payload }];
        let metadata = [internal::MetadataBlock { fs_block: 1195, data: &payload }];
        let successful = ReplayImage::new(&image, None);
        assert_eq!(publish_internal_transaction(&successful, &ordered, &metadata),
            Ok(MountOutcome::Recovered { blocks_replayed: 1 }));
        let inconsistent = ReplayImage::new(&image, None);
        inconsistent.corrupt_next_window.set(true);
        assert_eq!(publish_internal_transaction(&inconsistent, &ordered, &metadata),
            Err(ReplayError::Read(ReaderError::Truncated)));
        let retry = ReplayImage::new(&inconsistent.durable.borrow(), None);
        assert!(recover_internal_journal(&retry).is_ok());
        assert_eq!(retry.durable.borrow()[target], b'Q');
        let operations = successful.operations.borrow().clone();
        assert_eq!(operations.len(), 14);
        let checkpoint = match operations[6] { Operation::Checkpoint(offset) => offset, _ => panic!() };
        assert_eq!(operations[0..3], [Operation::CleanSuperblock, Operation::Flush, Operation::Write(ordered_target as u64)]);
        let offset = |logical: u32| {
            let extent = extents.iter().find(|extent| u64::from(logical) >= extent.logical_block
                && u64::from(logical) < extent.logical_block + u64::from(extent.len)).unwrap();
            (extent.physical_block + u64::from(logical) - extent.logical_block) * 4096
        };
        let corrupted = ReplayImage::new(&image, None);
        corrupted.corrupt_write_offset.set(Some(offset(sb.first)));
        assert_eq!(publish_internal_transaction(&corrupted, &ordered, &metadata),
            Err(ReplayError::Journal(internal::Error::Checksum)));
        assert_eq!(corrupted.durable.borrow()[target], image[target]);
        assert_eq!(operations[3..5], [Operation::Write(offset(sb.max_len - 1)), Operation::Write(offset(sb.first))]);
        assert_eq!(operations[5..], [
            Operation::Flush, Operation::Checkpoint(checkpoint), Operation::Flush,
            Operation::Write(target as u64), Operation::Flush, Operation::Checkpoint(checkpoint),
            Operation::Flush, Operation::CleanSuperblock, Operation::Flush,
        ]);
        for cut in 0..operations.len() {
            for atomic_reaches_disk in [false, true] {
                let mut device = ReplayImage::new(&image, Some(cut));
                device.failed_atomic_write_reaches_disk = atomic_reaches_disk;
                assert!(publish_internal_transaction(&device, &ordered, &metadata).is_err());
                assert_eq!(*device.operations.borrow(), operations[..=cut]);
                let durable = device.durable.borrow();
                let published = cut > 7 || (cut == 6 && atomic_reaches_disk);
                if published {
                    assert_eq!(&durable[ordered_target..ordered_target + 4096], ordered_payload);
                }
                let retry = ReplayImage::new(&durable, None);
                assert!(recover_internal_journal(&retry).is_ok(), "cut {cut} atomic {atomic_reaches_disk}");
                assert_eq!(retry.durable.borrow()[target], if published { b'Q' } else { image[target] });
                if cut == 8 && !atomic_reaches_disk {
                    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                        .join("../../../target/qualification/inputs/ext4/candidate-journal-published.ext4");
                    fs::write(path, &*durable).unwrap();
                }
            }
        }
        for prefix in (0..=3 * geometry.block_size).step_by(512) {
            let mut device = ReplayImage::new(&image, Some(4));
            device.failed_write_prefix = Some(prefix);
            assert!(publish_internal_transaction(&device, &ordered, &metadata).is_err());
            let retry = ReplayImage::new(&device.durable.borrow(), None);
            assert!(recover_internal_journal(&retry).is_ok(), "journal prefix {prefix}");
            assert_eq!(retry.durable.borrow()[target], image[target]);
        }
        let mut wrapped = image.clone();
        let header = &mut wrapped[journal_start..journal_start + 1024];
        header[0x18..0x1c].copy_from_slice(&u32::MAX.to_be_bytes());
        header[0xfc..0x100].fill(0);
        let checksum = ext4_crc32c(!0, header);
        header[0xfc..0x100].copy_from_slice(&checksum.to_be_bytes());
        let old = internal::encode_v3_transaction(4096, &uuid, 0, info.blocks_count,
            internal::TargetWidth::Bits64,
            &[internal::MetadataBlock { fs_block: 1195, data: &old_payload }]).unwrap();
        for (index, block) in old.iter().enumerate() {
            let offset = journal_start + (sb.first as usize + 2 + index) * 4096;
            wrapped[offset..offset + 4096].copy_from_slice(block);
        }
        let wrapped = ReplayImage::new(&wrapped, None);
        assert_eq!(publish_internal_transaction(&wrapped, &ordered, &metadata),
            Ok(MountOutcome::Recovered { blocks_replayed: 1 }));
        assert_eq!(wrapped.durable.borrow()[target], b'Q');
        let device = ReplayImage::new(&image, None);
        let mut changed_superblock = image[..4096].to_vec();
        changed_superblock[SUPER_BLOCK_OFFSET + 0x78] ^= 1;
        let protected = [internal::MetadataBlock { fs_block: 0, data: &changed_superblock }];
        assert_eq!(publish_internal_transaction(&device, &ordered, &protected),
            Err(ReplayError::InvalidPublicationTarget(0)));
        assert!(device.operations.borrow().is_empty());
        for target in [extents[0].physical_block, geometry.group_desc_table as u64 / 4096,
            inode_offset_from(&crate::reader::SliceReader::new(&image), &geometry, info.journal_inum).unwrap() / 4096]
        {
            let invalid = [OrderedBlock { fs_block: target, data: &payload }];
            assert_eq!(publish_internal_transaction(&device, &invalid, &metadata),
                Err(ReplayError::InvalidPublicationTarget(target)));
            assert!(device.operations.borrow().is_empty());
        }
        let duplicate = [internal::MetadataBlock { fs_block: 1196, data: &payload }];
        assert_eq!(publish_internal_transaction(&device, &ordered, &duplicate),
            Err(ReplayError::InvalidPublicationTarget(1196)));
        assert!(device.operations.borrow().is_empty());
        let outside = [internal::MetadataBlock { fs_block: info.blocks_count, data: &payload }];
        assert_eq!(publish_internal_transaction(&device, &ordered, &outside),
            Err(ReplayError::Journal(internal::Error::Invalid)));
        assert!(device.operations.borrow().is_empty());
        let mut small = image.clone();
        let header = &mut small[journal_start..journal_start + 1024];
        header[0x10..0x14].copy_from_slice(&4u32.to_be_bytes());
        header[0xfc..0x100].fill(0);
        let checksum = ext4_crc32c(!0, header);
        header[0xfc..0x100].copy_from_slice(&checksum.to_be_bytes());
        let device = ReplayImage::new(&small, None);
        assert_eq!(publish_internal_transaction(&device, &ordered, &metadata),
            Err(ReplayError::UnsupportedJournalLayout));
        assert!(device.operations.borrow().is_empty());
    }

    #[test]
    #[ignore = "requires the independently generated fixtures from build-journal.sh"]
    fn replays_home_blocks_before_checkpointing_and_retries_each_cut() {
        let image = fixture("journal-v3-stream");
        let original = ReplayImage::new(&image, None);
        let plan = prepare_internal_replay(&original).unwrap();
        let checkpoint = plan.checkpoint.unwrap().0;
        let target = 1195 * 4096;
        let expected = [
            Operation::Write(target), Operation::Write(target), Operation::Flush,
            Operation::Checkpoint(checkpoint), Operation::Flush,
        ];

        for cut in 0..expected.len() {
            let device = ReplayImage::new(&image, Some(cut));
            assert!(replay_internal_journal(&device).is_err());
            assert_eq!(*device.operations.borrow(), expected[..=cut]);
            assert_eq!(analyze(&device.durable.borrow()), Err(Error::NeedsRecovery));
            let retry = ReplayImage::new(&device.durable.borrow(), None);
            assert_eq!(replay_internal_journal(&retry), Ok(2));
            assert_eq!(*retry.operations.borrow(), expected);
        }

        let mut device = ReplayImage::new(&image, Some(3));
        device.failed_atomic_write_reaches_disk = true;
        assert_eq!(replay_internal_journal(&device), Err(ReplayError::CheckpointWriteFailed));
        assert_eq!(*device.operations.borrow(), expected[..4]);
        let retry = ReplayImage::new(&device.durable.borrow(), None);
        assert_eq!(replay_internal_journal(&retry), Ok(0));
        assert_eq!(*retry.operations.borrow(), [Operation::Flush]);

        assert_eq!(replay_internal_journal(&original), Ok(2));
        assert_eq!(*original.operations.borrow(), expected);
        let durable = original.durable.borrow();
        assert_eq!(analyze(&durable), Err(Error::NeedsRecovery));
        let start = target as usize;
        assert_eq!(&durable[start..start + 4096], fixture_artifact("journal-v3-stream", "marker-block"));
        let retry = ReplayImage::new(&durable, None);
        assert_eq!(replay_internal_journal(&retry), Ok(0));
        assert_eq!(*retry.operations.borrow(), [Operation::Flush]);
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/ext4/candidate-journal-checkpoint.ext4");
        fs::write(path, &*durable).unwrap();
    }

    #[test]
    #[ignore = "requires the independently generated fixtures from build-journal.sh"]
    fn marks_checksumming_filesystem_clean_after_durable_checkpoint() {
        let image = fixture("journal-v3-stream");
        let successful = ReplayImage::new(&image, None);
        assert_eq!(
            recover_internal_journal(&successful),
            Ok(MountOutcome::Recovered { blocks_replayed: 2 })
        );
        let operations = successful.operations.borrow();
        assert_eq!(operations[4..], [Operation::Flush, Operation::CleanSuperblock, Operation::Flush]);
        let durable = successful.durable.borrow();
        assert!(analyze(&durable).is_ok());

        for cut in 0..operations.len() {
            for failed_atomic_write_reaches_disk in [false, true] {
                let mut device = ReplayImage::new(&image, Some(cut));
                device.failed_atomic_write_reaches_disk = failed_atomic_write_reaches_disk;
                assert!(recover_internal_journal(&device).is_err());
                assert_eq!(*device.operations.borrow(), operations[..=cut]);
                let bytes = device.durable.borrow();
                if cut == 5 && failed_atomic_write_reaches_disk {
                    assert_eq!(*bytes, *durable);
                } else {
                    assert_eq!(analyze(&bytes), Err(Error::NeedsRecovery));
                }
                let retry = ReplayImage::new(&bytes, None);
                assert!(recover_internal_journal(&retry).is_ok());
                assert_eq!(*retry.durable.borrow(), *durable);
            }
        }

        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/ext4/candidate-journal-recovered.ext4");
        fs::write(path, &*durable).unwrap();
    }

    #[test]
    #[ignore = "requires the independently generated fixtures from build-journal.sh"]
    fn rejects_changing_recovery_metadata_before_writing() {
        use crate::reader::SliceReader;

        let mut image = fixture("journal-v3-stream");
        let source = SliceReader::new(&image);
        let (info, uuid) = validate_superblock(&source, Admission::InspectJournal).unwrap();
        let offset = prepare_internal_replay(&source).unwrap().checkpoint.unwrap().0 as usize;
        let mut altered = image[..4096].to_vec();
        altered[SUPER_BLOCK_OFFSET + 0x78] ^= 1;
        let log = internal::encode_v3_transaction(
            4096, &uuid, 1, info.blocks_count, internal::TargetWidth::Bits64,
            &[internal::MetadataBlock { fs_block: 0, data: &altered }],
        ).unwrap();
        for (index, block) in log.into_iter().enumerate() {
            let start = offset + (index + 1) * 4096;
            image[start..start + 4096].copy_from_slice(&block);
        }
        let device = ReplayImage::new(&image, None);
        assert_eq!(
            replay_internal_journal(&device),
            Err(ReplayError::RecoveryMetadataChanged(SUPER_BLOCK_OFFSET as u64))
        );
        assert!(device.operations.borrow().is_empty());
    }

    fn mark_needs_recovery(image: &mut [u8]) {
        let sb = &mut image[SUPER_BLOCK_OFFSET..SUPER_BLOCK_OFFSET + 1024];
        let state = u16::from_le_bytes([sb[SB_STATE], sb[SB_STATE + 1]]) & !STATE_CLEAN;
        sb[SB_STATE..SB_STATE + 2].copy_from_slice(&state.to_le_bytes());
        let incompat = u32::from_le_bytes(
            sb[SB_FEATURE_INCOMPAT..SB_FEATURE_INCOMPAT + 4]
                .try_into()
                .unwrap(),
        ) | INCOMPAT_RECOVERY;
        sb[SB_FEATURE_INCOMPAT..SB_FEATURE_INCOMPAT + 4]
            .copy_from_slice(&incompat.to_le_bytes());
    }

    fn valid_journal() -> Vec<u8> {
        let mut journal = vec![0u8; JOURNAL_BLOCK_SIZE * 4];
        let sb = &mut journal[1024..2048];
        sb[0..4].copy_from_slice(&JBD2_MAGIC.to_be_bytes());
        sb[4..8].copy_from_slice(&1u32.to_be_bytes());
        sb[8..12].copy_from_slice(&1u32.to_be_bytes());
        sb[12..16].copy_from_slice(&(JOURNAL_BLOCK_SIZE as u32).to_be_bytes());
        let desc = JOURNAL_BLOCK_SIZE;
        journal[desc..desc + 4].copy_from_slice(&DESC_BLOCK.to_be_bytes());
        journal[desc + 12] = TAG_LAST | TAG_SAME_UUID;
        journal[desc + 13..desc + 17].copy_from_slice(&10u32.to_be_bytes());
        let commit = JOURNAL_BLOCK_SIZE * 3;
        journal[commit..commit + 4].copy_from_slice(&COMMIT_BLOCK.to_be_bytes());
        let checksum = crate::crc32c(!0, &journal[commit..commit + JOURNAL_BLOCK_SIZE - 4]);
        journal[commit + JOURNAL_BLOCK_SIZE - 4..commit + JOURNAL_BLOCK_SIZE]
            .copy_from_slice(&checksum.to_be_bytes());
        journal
    }

    #[test]
    fn clean_fixture_needs_no_recovery() {
        let mut image = fixture("basic");
        assert_eq!(mount(&mut image, &[]), Ok(MountOutcome::Clean));
    }

    #[test]
    fn replays_and_marks_clean() {
        let mut image = fixture("basic");
        mark_needs_recovery(&mut image);
        assert!(analyze(&image).is_err());
        let journal = valid_journal();
        assert_eq!(
            mount(&mut image, &journal),
            Ok(MountOutcome::Recovered { blocks_replayed: 1 })
        );
        assert!(analyze(&image).is_ok());
        assert_eq!(mount(&mut image, &journal), Ok(MountOutcome::Clean));
    }

    #[test]
    fn interrupted_replay_survives_mount() {
        let mut image = fixture("basic");
        mark_needs_recovery(&mut image);
        let journal = valid_journal();
        let sb = jbd2::parse_superblock(&journal).unwrap();
        let plan = jbd2::recovery_plan(&journal, &sb).unwrap();
        jbd2::apply_plan(&mut image, &journal, &plan);
        jbd2::apply_plan(&mut image, &journal, &plan);
        assert_eq!(
            mount(&mut image, &journal),
            Ok(MountOutcome::Recovered { blocks_replayed: 1 })
        );
        assert!(analyze(&image).is_ok());
    }

    #[test]
    fn mount_cleans_orphans_after_replay() {
        let mut image = fixture("basic");
        mark_needs_recovery(&mut image);
        let head = SUPER_BLOCK_OFFSET + crate::orphan::ORPHAN_HEAD_OFFSET;
        image[head..head + 4].copy_from_slice(&11u32.to_le_bytes());
        let journal = valid_journal();
        assert_eq!(
            mount(&mut image, &journal),
            Ok(MountOutcome::Recovered { blocks_replayed: 1 })
        );
        assert_eq!(&image[head..head + 4], &0u32.to_le_bytes());
        assert!(analyze(&image).is_ok());
    }

    #[test]
    fn failed_replay_never_marks_clean() {
        let mut image = fixture("basic");
        mark_needs_recovery(&mut image);
        let mut journal = valid_journal();
        let commit = JOURNAL_BLOCK_SIZE * 3;
        journal[commit + JOURNAL_BLOCK_SIZE - 1] ^= 0xFF;
        assert!(mount(&mut image, &journal).is_err());
        assert!(analyze(&image).is_err());
    }

    #[test]
    fn missing_journal_never_marks_clean() {
        let mut image = fixture("basic");
        mark_needs_recovery(&mut image);
        assert!(matches!(
            mount(&mut image, &[]),
            Err(MountError::Journal(JournalError::Truncated))
        ));
        assert!(analyze(&image).is_err());
    }
}
