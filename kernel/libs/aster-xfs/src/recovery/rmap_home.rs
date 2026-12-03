// SPDX-License-Identifier: MPL-2.0

use alloc::vec::Vec;
use core::{fmt, ops::Range};

use crate::{BlockReader, Error, Superblock, be32, be64};
use crate::log::{self, BufferAction, ReplayDisposition, Transaction};

use super::{ReverseMapReplay, SECTOR_SIZE, Staged, read_log, rmap, rmap_recovery_superblock, stage_transactions};

const RMAP_MAGIC: u32 = 0x524d_4233;
const RMAP_LSN: Range<usize> = 24..32;
const RMAP_CHECKSUM: Range<usize> = 52..56;

/// An exclusively held device that can publish atomic reverse-map sectors.
///
/// All offsets are byte offsets aligned to 512 bytes. A flush that succeeds
/// makes preceding writes durable, including writes from an earlier attempt.
pub trait RmapHomeDevice: BlockReader {
    /// Reports whether an atomic sector write is supported at this offset.
    fn supports_atomic_sector(&self, offset: u64) -> bool;

    /// Writes a single sector atomically even if power fails or the write errors.
    ///
    /// # Errors
    /// Returns an error when the write fails. Its durability may be unknown.
    fn write_atomic_sector(&mut self, offset: u64, bytes: &[u8; SECTOR_SIZE]) -> Result<(), Error>;

    /// Makes preceding writes durable.
    ///
    /// # Errors
    /// Returns an error when durability could not be established.
    fn flush(&mut self) -> Result<(), Error>;
}

#[derive(Debug)]
struct SectorWrite {
    offset: u64,
    bytes: [u8; SECTOR_SIZE],
}

/// An independently validated plan to publish one full reverse-map home block.
///
/// The plan keeps the device borrowed until publication or abandonment. Its
/// log must remain available and durable until the filesystem checkpoints.
pub struct PreparedRmapHome<'a, D> {
    device: &'a mut D,
    body: Vec<SectorWrite>,
    header: Option<SectorWrite>,
}

impl<D> fmt::Debug for PreparedRmapHome<'_, D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedRmapHome")
            .field("body_sectors", &self.body.len())
            .field("header_pending", &self.header.is_some())
            .finish_non_exhaustive()
    }
}

impl<D: RmapHomeDevice> PreparedRmapHome<'_, D> {
    /// Makes the body durable before atomically publishing the home header.
    ///
    /// The operation stops at the first error. Reprepare from the current
    /// device before retrying. Successful publication only covers this block.
    ///
    /// # Errors
    /// Returns the first write or flush error.
    pub fn publish(self) -> Result<(), Error> {
        for sector in self.body {
            self.device.write_atomic_sector(sector.offset, &sector.bytes)?;
        }
        self.device.flush()?;
        if let Some(sector) = self.header {
            self.device.write_atomic_sector(sector.offset, &sector.bytes)?;
            self.device.flush()?;
        }
        Ok(())
    }
}

/// Prepares ordered publication of the last durable full reverse-map redo.
///
/// This proof covers one AG root leaf, a first-cycle v2 log with 512-byte
/// log sectors, and earlier partial writes to the same leaf. Intent-bearing
/// logs require durable semantic evidence and are refused. The caller must
/// hold the device exclusively and establish durability of the input log
/// before preparing the plan. The operation leaves the log and other home
/// objects for the enclosing recovery sequence.
///
/// # Errors
/// Returns an error for unreadable or invalid metadata, missing or
/// incompatible redo evidence, unsupported geometry, or unavailable atomic writes.
pub fn prepare_rmap_home<D: RmapHomeDevice>(device: &mut D) -> Result<PreparedRmapHome<'_, D>, Error> {
    let superblock = rmap_recovery_superblock(device)?;
    let log_offset = superblock.fsb_offset(superblock.log_start)?;
    let raw = read_log(&superblock, device, log_offset)?;
    let uuid = &superblock.filesystem_uuid;
    let (head, checkpoint) = log::prepare_clean_checkpoint(&raw, uuid)?.ok_or(Error::Unsupported)?;
    let transactions = log::transactions(&raw, uuid)?;
    let last = transactions.last().ok_or(Error::Unsupported)?;
    let last_block = last.lsn as u32 as usize;
    let record = log::decode_record(&raw, last_block, uuid)?;
    let operations = record.operations()?;
    if last.lsn >> 32 != 1 || record.tail_lsn >> 32 != 1
        || usize::try_from(be32(&checkpoint, 36)?).map_err(|_| Error::Corrupt)? != last_block
        || be32(&raw, last_block * SECTOR_SIZE + 8)? != 2
        || !operations.iter().map(|op| op.flags).eq([1, 0, 0, 0, 2])
        || operations.iter().any(|op| op.transaction != operations[0].transaction || op.client != 0x69)
    {
        return Err(Error::Unsupported);
    }
    let [item] = last.items.as_slice() else { return Err(Error::Unsupported); };
    if !item.regions[0].starts_with(&0x123cu16.to_le_bytes()) {
        return Err(Error::Unsupported);
    }
    let full = log::decode_buffer_item(item)?;
    let BufferAction::Update { inode_buffer: false, buffer_type: 4, chunks } = full.action else {
        return Err(Error::Unsupported);
    };
    let [image] = chunks.as_slice() else { return Err(Error::Unsupported); };
    if image.offset != 0 || image.data.len() != log::RECOVERY_BUFFER_BYTES
        || full.bytes != log::RECOVERY_BUFFER_BYTES || be32(image.data, 0)? != RMAP_MAGIC
    {
        return Err(Error::Unsupported);
    }
    let canonical = log::prepare_buffer_update(&superblock, item, image.data, last.lsn)?;
    if be64(&canonical, RMAP_LSN.start)? != last.lsn {
        return Err(Error::Unsupported);
    }
    let offset = full.block.checked_mul(SECTOR_SIZE as u64).ok_or(Error::Corrupt)?;
    let old = device.read_at(offset, full.bytes).ok_or(Error::Io)?;
    if old.len() != full.bytes || !same_identity(&old, &canonical)? {
        return Err(Error::Corrupt);
    }
    let target = byte_range(offset, full.bytes)?;
    verify_history(&superblock, &transactions, &target, &old, &canonical)?;

    let seeded = Staged {
        source: device,
        superblock: &superblock,
        writes: canonical.as_chunks::<SECTOR_SIZE>().0.iter().enumerate()
            .map(|(index, sector)| (full.block + index as u64, sector.to_vec())).collect(),
    };
    let block = offset / u64::from(superblock.block_size);
    let agno = u32::try_from(block / u64::from(superblock.ag_blocks)).map_err(|_| Error::Corrupt)?;
    let root = u32::try_from(block % u64::from(superblock.ag_blocks)).map_err(|_| Error::Corrupt)?;
    rmap::verify_redo_leaf(&superblock, &seeded, agno, root, last.lsn)?;

    let checkpoint_offset = log_offset.checked_add((head * SECTOR_SIZE) as u64).ok_or(Error::Corrupt)?;
    let plan = stage_transactions(
        &superblock, &seeded, ReverseMapReplay::Refuse, &transactions, (checkpoint_offset, checkpoint),
    )?;
    let resulting = Staged { source: device, superblock: &superblock, writes: plan.writes };
    rmap::verify_redo_leaf(&superblock, &resulting, agno, root, last.lsn)?;
    if resulting.read_at(offset, full.bytes).ok_or(Error::Io)? != canonical {
        return Err(Error::Unsupported);
    }

    let mut body = Vec::new();
    let mut header = None;
    let (old_sectors, _) = old.as_chunks::<SECTOR_SIZE>();
    let (canonical_sectors, _) = canonical.as_chunks::<SECTOR_SIZE>();
    for (index, (old_sector, &bytes)) in old_sectors.iter().zip(canonical_sectors).enumerate() {
        if old_sector == &bytes {
            continue;
        }
        let offset = offset + index as u64 * SECTOR_SIZE as u64;
        if !device.supports_atomic_sector(offset) {
            return Err(Error::Unsupported);
        }
        let write = SectorWrite { offset, bytes };
        if index == 0 {
            header = Some(write);
        } else {
            body.push(write);
        }
    }
    Ok(PreparedRmapHome { device, body, header })
}

fn byte_range(offset: u64, length: usize) -> Result<Range<u64>, Error> {
    Ok(offset..offset.checked_add(length as u64).ok_or(Error::Corrupt)?)
}

fn overlaps(a: &Range<u64>, b: &Range<u64>) -> bool {
    a.start < b.end && b.start < a.end
}

fn same_identity(a: &[u8], b: &[u8]) -> Result<bool, Error> {
    Ok(be32(a, 0)? == RMAP_MAGIC && be32(b, 0)? == RMAP_MAGIC
        && be64(a, 16)? == be64(b, 16)? && a.get(32..52) == b.get(32..52))
}

pub(super) fn verify_history(
    superblock: &Superblock,
    transactions: &[Transaction],
    target: &Range<u64>,
    old: &[u8],
    canonical: &[u8],
) -> Result<(), Error> {
    let (_, earlier) = transactions.split_last().ok_or(Error::Unsupported)?;
    let dispositions = log::buffer_cancellations(transactions, superblock)?;
    if dispositions.last().map(|row| row.as_slice()) != Some(&[ReplayDisposition::Apply]) {
        return Err(Error::Unsupported);
    }
    let mut final_bytes = old.to_vec();
    let mut earliest = None;
    let last_lsn = be64(canonical, RMAP_LSN.start)?;
    for (transaction, row) in earlier.iter().zip(dispositions) {
        for (item, disposition) in transaction.items.iter().zip(row) {
            let header = &item.regions[0];
            let kind = u16::from_le_bytes(header[..2].try_into().map_err(|_| Error::Corrupt)?);
            match kind {
                0x123c => {
                    let buffer = log::decode_buffer_item(item)?;
                    let start = buffer.block.checked_mul(SECTOR_SIZE as u64).ok_or(Error::Corrupt)?;
                    let range = byte_range(start, buffer.bytes)?;
                    if !overlaps(target, &range) {
                        continue;
                    }
                    let BufferAction::Update { inode_buffer: false, buffer_type: 4, chunks } = buffer.action else {
                        return Err(Error::Unsupported);
                    };
                    if range != *target || disposition != ReplayDisposition::Apply
                        || transaction.lsn >= last_lsn
                        || chunks.iter().map(|chunk| chunk.data.len()).sum::<usize>() == buffer.bytes
                    {
                        return Err(Error::Unsupported);
                    }
                    let first = chunks.first().ok_or(Error::Corrupt)?;
                    if first.offset != 0 || !same_identity(first.data, canonical)? {
                        return Err(Error::Unsupported);
                    }
                    earliest = Some(earliest.map_or(transaction.lsn, |lsn: u64| lsn.min(transaction.lsn)));
                    for chunk in chunks {
                        final_bytes[chunk.offset..chunk.offset + chunk.data.len()].copy_from_slice(chunk.data);
                    }
                }
                0x123b => {
                    let size = usize::from(superblock.inode_size);
                    let inode = log::decode_inode_item(item, size)?;
                    let start = inode.block.checked_mul(SECTOR_SIZE as u64).ok_or(Error::Corrupt)?;
                    if overlaps(target, &byte_range(start, inode.buffer_bytes)?) {
                        return Err(Error::Unsupported);
                    }
                }
                0x123f => {
                    for (sector, bytes) in log::inode_creation_buffers(superblock, item)? {
                        let start = sector.checked_mul(SECTOR_SIZE as u64).ok_or(Error::Corrupt)?;
                        if overlaps(target, &byte_range(start, bytes)?) {
                            return Err(Error::Unsupported);
                        }
                    }
                }
                _ => return Err(Error::Unsupported),
            }
        }
    }
    let first_lsn = earliest.ok_or(Error::Unsupported)?;
    let old_lsn = be64(old, RMAP_LSN.start)?;
    if old != canonical && old_lsn != 0 && (!superblock.valid_lsn(old_lsn) || old_lsn >= first_lsn) {
        return Err(Error::Unsupported);
    }
    final_bytes[RMAP_LSN].copy_from_slice(&canonical[RMAP_LSN]);
    final_bytes[RMAP_CHECKSUM].copy_from_slice(&canonical[RMAP_CHECKSUM]);
    if final_bytes != canonical {
        return Err(Error::Unsupported);
    }
    Ok(())
}
