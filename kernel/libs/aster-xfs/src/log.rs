// SPDX-License-Identifier: MPL-2.0

use alloc::{collections::{BTreeMap, BTreeSet}, vec, vec::Vec};

use crate::{Error, be32, be64, data::{SYMLINK_BUFFER, SYMLINK_MAGIC}, directory::{DATA_BUFFER, FREE_BUFFER, INDEX_BUFFER, LEAF_BUFFER, NODE_BUFFER, SINGLE_BUFFER}};

pub(crate) const MAGIC: u32 = 0xfeed_babe;
const BASIC_BLOCK: usize = 512;
const INODE_BUFFER: u8 = 8;
/// Where an inode names its successor in a list of deleted files.
pub(crate) const NEXT_UNLINKED: usize = 96;
const CYCLE_DATA_BLOCKS: usize = 64;
const OPERATION_HEADER: usize = 12;
const MAX_RECORD_BYTES: usize = 256 * 1024;
const MAX_RECORD_BLOCKS: usize = MAX_RECORD_BYTES / BASIC_BLOCK + MAX_RECORD_BYTES / 32768;
/// The number of log buffers in Linux, and so of records that it writes at the same time.
const MAX_RECORDS_IN_FLIGHT: usize = 8;

/// The position and recovery state of an XFS log.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LogState {
    Clean { head: usize },
    NeedsReplay { head: usize, tail: usize },
}

impl LogState {
    pub(crate) fn head(self) -> usize {
        match self { Self::Clean { head } | Self::NeedsReplay { head, .. } => head }
    }
}

/// Finds the log head and tail, leaving out records at the end that a crash tore.
///
/// # Errors
/// Returns an error when the log cannot be interpreted safely.
pub fn discover(log: &[u8], uuid: &[u8; 16]) -> Result<LogState, Error> {
    if log.len() < BASIC_BLOCK * 2 || !log.len().is_multiple_of(BASIC_BLOCK) { return Err(Error::Corrupt); }
    let blocks = log.len() / BASIC_BLOCK;
    let first_cycle = block_cycle(log, 0)?;
    if first_cycle == 0 { return Err(Error::Corrupt); }
    let last_cycle = block_cycle(log, blocks - 1)?;
    let mut head = if last_cycle == 0 {
        let estimate = cycle_start(log, blocks - 1, 0)?;
        let start = estimate.saturating_sub(4096);
        first_cycle_in(log, start, estimate, 0)?.unwrap_or(estimate)
    } else if first_cycle == last_cycle {
        let start = blocks.saturating_sub(4096);
        first_cycle_in(log, start, blocks, previous_cycle(last_cycle))?.unwrap_or(blocks)
    } else {
        let estimate = cycle_start(log, blocks - 1, last_cycle)?;
        let scan = blocks.min(4096);
        if estimate >= scan {
            first_cycle_in(log, estimate - scan, estimate, last_cycle)?.unwrap_or(estimate)
        } else {
            let start = blocks - (scan - estimate);
            first_cycle_in(log, start, blocks, previous_cycle(last_cycle))?
                .or(first_cycle_in(log, 0, estimate, last_cycle)?)
                .unwrap_or(estimate)
        }
    };
    head %= blocks;
    let mut previous = previous_header(log, head, MAX_RECORD_BLOCKS)?;
    if record_end(log, previous)? != head {
        head = previous;
        previous = previous_header(log, head, MAX_RECORD_BLOCKS)?;
    }
    if let Some(torn) = first_torn_record(log, previous, uuid)? {
        head = torn;
        previous = previous_header(log, head, MAX_RECORD_BLOCKS)?;
    }
    if record_end(log, previous)? != head { return Err(Error::Corrupt); }
    if is_unmount_record(log, previous, uuid)? {
        Ok(LogState::Clean { head })
    } else {
        Ok(LogState::NeedsReplay { head, tail: tail_block(log, previous)? })
    }
}

/// Returns the block after the record at `block`, from its header alone.
fn record_end(log: &[u8], block: usize) -> Result<usize, Error> {
    let header = &log[block * BASIC_BLOCK..(block + 1) * BASIC_BLOCK];
    let size = be32(header, 12)? as usize;
    let capacity = be32(header, 320)? as usize;
    if size == 0 || size > MAX_RECORD_BYTES || capacity == 0 || capacity > MAX_RECORD_BYTES {
        return Err(Error::Corrupt);
    }
    let headers = if be32(header, 8)? & 2 != 0 { capacity.div_ceil(32768) } else { 1 };
    Ok((block + headers + size.div_ceil(BASIC_BLOCK)) % (log.len() / BASIC_BLOCK))
}

fn tail_block(log: &[u8], block: usize) -> Result<usize, Error> { Ok(be32(log, block * BASIC_BLOCK + 28)? as usize) }

/// Finds the earliest damaged record among those that can have been in flight with the one at `last`.
///
/// A crash can leave any of their sectors unwritten. Nothing that depends on
/// such a record has reached the device, because its flush never completed.
fn first_torn_record(log: &[u8], last: usize, uuid: &[u8; 16]) -> Result<Option<usize>, Error> {
    let tail = tail_block(log, last)?;
    let mut block = last;
    let mut torn = None;
    for _ in 0..MAX_RECORDS_IN_FLIGHT {
        match is_unmount_record(log, block, uuid) {
            Ok(false) => {}
            Ok(true) => break,
            Err(Error::Corrupt) => torn = Some(block),
            Err(error) => return Err(error),
        }
        if block == tail { break; }
        block = previous_header(log, block, MAX_RECORD_BLOCKS)?;
    }
    Ok(torn)
}

fn is_unmount_record(log: &[u8], block: usize, uuid: &[u8; 16]) -> Result<bool, Error> {
    if block == 0 && is_mkfs_record(&log[..BASIC_BLOCK * 2], uuid) { return Ok(true); }
    let record = decode_record(log, block, uuid)?;
    Ok(record.operation_count == 1 && record.data.get(9).is_some_and(|flags| flags & 0x20 != 0))
}

/// Reports whether `record` is the unmount record that mkfs writes at the start of a log.
///
/// `mkfs.xfs` leaves its checksum zero, so [`decode_record`] refuses it.
pub(crate) fn is_mkfs_record(record: &[u8], uuid: &[u8; 16]) -> bool {
    let words = [(0, MAGIC), (4, 1), (8, 2), (12, 512), (16, 1), (20, 0), (24, 1), (28, 0), (32, 0), (36, u32::MAX), (40, 1), (300, 1)];
    record.len() == BASIC_BLOCK * 2
        && words.iter().all(|&(offset, value)| be32(record, offset) == Ok(value))
        && record[304..320] == *uuid
        && record[520..522] == [0xaa, 0x20]
        && record[524..528] == [0x6e, 0x55, 0, 0]
}

fn block_cycle(log: &[u8], block: usize) -> Result<u32, Error> {
    let offset = block.checked_mul(BASIC_BLOCK).ok_or(Error::Corrupt)?;
    let first = be32(log, offset)?;
    if first == MAGIC { be32(log, offset + 4) } else { Ok(first) }
}

fn cycle_start(log: &[u8], mut end: usize, cycle: u32) -> Result<usize, Error> {
    let mut start = 0;
    while end - start > 1 {
        let middle = start + (end - start) / 2;
        if block_cycle(log, middle)? == cycle { end = middle; } else { start = middle; }
    }
    Ok(end)
}

fn first_cycle_in(log: &[u8], start: usize, end: usize, cycle: u32) -> Result<Option<usize>, Error> {
    for block in start..end {
        if block_cycle(log, block)? == cycle { return Ok(Some(block)); }
    }
    Ok(None)
}

fn previous_header(log: &[u8], head: usize, limit: usize) -> Result<usize, Error> {
    let blocks = log.len() / BASIC_BLOCK;
    for distance in 1..=blocks.min(limit) {
        let block = (head + blocks - distance) % blocks;
        if be32(log, block * BASIC_BLOCK)? == MAGIC { return Ok(block); }
    }
    Err(Error::Corrupt)
}

/// A verified XFS log record with cycle stamps removed from its data.
#[derive(Debug)]
pub struct Record {
    pub lsn: u64,
    pub tail_lsn: u64,
    pub previous_block: u32,
    pub operation_count: u32,
    pub data: Vec<u8>,
}

/// Decodes a record from a circular log expressed in 512-byte basic blocks.
///
/// # Errors
/// Returns an error for malformed headers, mismatched identities, or bad checksums.
pub fn decode_record(log: &[u8], block: usize, uuid: &[u8; 16]) -> Result<Record, Error> {
    if log.len() < BASIC_BLOCK * 2 || !log.len().is_multiple_of(BASIC_BLOCK) || block >= log.len() / BASIC_BLOCK {
        return Err(Error::Corrupt);
    }
    let header = circular_bytes(log, block * BASIC_BLOCK, BASIC_BLOCK)?;
    if be32(&header, 0)? != MAGIC || matches!(be32(&header, 4)?, 0 | MAGIC)
        || be32(&header, 8)? & !3 != 0 || be32(&header, 8)? == 0
        || header.get(304..320) != Some(uuid.as_slice()) {
        return Err(Error::Corrupt);
    }
    if be32(&header, 300)? != 1 { return Err(Error::Unsupported); }
    let cycle = be32(&header, 4)?;
    let lsn = be64(&header, 16)?;
    let tail_lsn = be64(&header, 24)?;
    if lsn >> 32 != u64::from(cycle) || lsn as u32 as usize != block
        || tail_lsn >> 32 == 0 || tail_lsn >> 32 == u64::from(MAGIC)
        || tail_lsn as u32 as usize >= log.len() / BASIC_BLOCK {
        return Err(Error::Corrupt);
    }
    let size = be32(&header, 12)? as usize;
    let record_capacity = be32(&header, 320)? as usize;
    if size == 0 || size > MAX_RECORD_BYTES || !size.is_multiple_of(BASIC_BLOCK)
        || record_capacity < size || record_capacity > MAX_RECORD_BYTES {
        return Err(Error::Corrupt);
    }
    let header_blocks = if be32(&header, 8)? & 2 != 0 {
        record_capacity.div_ceil(CYCLE_DATA_BLOCKS * BASIC_BLOCK)
    } else {
        1
    };
    if size > header_blocks * CYCLE_DATA_BLOCKS * BASIC_BLOCK { return Err(Error::Corrupt); }
    let header_len = header_blocks.checked_mul(BASIC_BLOCK).ok_or(Error::Corrupt)?;
    let total = header_len.checked_add(size).ok_or(Error::Corrupt)?;
    if total > log.len() { return Err(Error::Corrupt); }
    let headers = circular_bytes(log, block * BASIC_BLOCK, header_len)?;
    let mut data = circular_bytes(log, (block * BASIC_BLOCK + header_len) % log.len(), size)?;
    let stored = u32::from_le_bytes(header[32..36].try_into().map_err(|_| Error::Corrupt)?);
    if stored != record_checksum(&headers, &data, 328)
        && stored != record_checksum(&headers, &data, 324) {
        return Err(Error::Corrupt);
    }
    for index in 0..size / BASIC_BLOCK {
        let data_offset = index * BASIC_BLOCK;
        let cycle_header = index / CYCLE_DATA_BLOCKS;
        let cycle_index = index % CYCLE_DATA_BLOCKS;
        let saved = if cycle_header == 0 { 44 + cycle_index * 4 }
            else { cycle_header * BASIC_BLOCK + 4 + cycle_index * 4 };
        data[data_offset..data_offset + 4].copy_from_slice(headers.get(saved..saved + 4).ok_or(Error::Corrupt)?);
    }
    Ok(Record { lsn, tail_lsn, previous_block: be32(&header, 36)?,
        operation_count: be32(&header, 40)?, data })
}

/// One transaction operation in a decoded log record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Operation<'a> {
    pub transaction: u32,
    pub client: u8,
    pub flags: u8,
    pub data: &'a [u8],
}

impl Record {
    /// Decodes the operation headers and their associated regions.
    ///
    /// # Errors
    /// Returns an error if an operation crosses the record boundary or has an unknown client.
    pub fn operations(&self) -> Result<Vec<Operation<'_>>, Error> {
        let mut operations = Vec::new();
        let mut offset = 0usize;
        for _ in 0..self.operation_count {
            let header = self.data.get(offset..offset.checked_add(12).ok_or(Error::Corrupt)?)
                .ok_or(Error::Corrupt)?;
            let length = be32(header, 4)? as usize;
            if !matches!(header[8], 0x69 | 0xaa) { return Err(Error::Corrupt); }
            offset += 12;
            let end = offset.checked_add(length).ok_or(Error::Corrupt)?;
            let data = self.data.get(offset..end).ok_or(Error::Corrupt)?;
            operations.push(Operation { transaction: be32(header, 0)?, client: header[8], flags: header[9], data });
            offset = end;
        }
        Ok(operations)
    }
}

/// A committed log item and its ordered regions.
#[derive(Debug, Eq, PartialEq)]
pub struct LogItem {
    pub regions: Vec<Vec<u8>>,
}

/// A logged buffer identified in 512-byte disk blocks.
#[derive(Debug, Eq, PartialEq)]
pub struct BufferItem<'a> {
    pub block: u64,
    pub bytes: usize,
    pub action: BufferAction<'a>,
}

/// A buffer cancellation or the regions to apply to an existing buffer.
#[derive(Debug, Eq, PartialEq)]
pub enum BufferAction<'a> {
    Cancel,
    Update { inode_buffer: bool, buffer_type: u8, chunks: Vec<BufferChunk<'a>> },
}

/// One logged byte range within a buffer.
#[derive(Debug, Eq, PartialEq)]
pub struct BufferChunk<'a> {
    pub offset: usize,
    pub data: &'a [u8],
}

/// Validates and decodes a buffer log item without modifying the filesystem.
///
/// # Errors
/// Returns an error when the bitmap, regions, or buffer address are invalid.
pub fn decode_buffer_item(item: &LogItem) -> Result<BufferItem<'_>, Error> {
    let format = item.regions.first().ok_or(Error::Corrupt)?;
    let read16 = |offset| -> Result<u16, Error> {
        Ok(u16::from_le_bytes(format.get(offset..offset + 2).ok_or(Error::Corrupt)?.try_into().map_err(|_| Error::Corrupt)?))
    };
    let read32 = |offset| -> Result<u32, Error> {
        Ok(u32::from_le_bytes(format.get(offset..offset + 4).ok_or(Error::Corrupt)?.try_into().map_err(|_| Error::Corrupt)?))
    };
    if read16(0)? != 0x123c || usize::from(read16(2)?) != item.regions.len() { return Err(Error::Corrupt); }
    let flags = read16(4)?;
    if flags & 0x07fc != 0 { return Err(Error::Unsupported); }
    let bytes = usize::from(read16(6)?) * BASIC_BLOCK;
    if bytes == 0 || bytes > 65536 { return Err(Error::Corrupt); }
    let block = u64::from_le_bytes(format.get(8..16).ok_or(Error::Corrupt)?.try_into().map_err(|_| Error::Corrupt)?);
    if block > i64::MAX as u64 || block.checked_mul(BASIC_BLOCK as u64)
        .and_then(|offset| offset.checked_add(bytes as u64)).is_none() { return Err(Error::Corrupt); }
    let words = read32(16)? as usize;
    if words > (bytes / 128).div_ceil(32) || format.len() < 20 + words * 4 { return Err(Error::Corrupt); }
    if flags & 2 != 0 {
        if flags & 1 != 0 || item.regions.len() != 1 { return Err(Error::Corrupt); }
        return Ok(BufferItem { block, bytes, action: BufferAction::Cancel });
    }
    let mut chunks = Vec::new();
    let mut regions = item.regions[1..].iter();
    let mut bit = 0usize;
    let max_bits = bytes / 128;
    while bit < words * 32 {
        let set = |bit: usize| -> Result<bool, Error> { Ok(read32(20 + bit / 32 * 4)? & (1 << (bit % 32)) != 0) };
        if !set(bit)? { bit += 1; continue; }
        if bit >= max_bits { return Err(Error::Corrupt); }
        let data = regions.next().ok_or(Error::Corrupt)?;
        if data.is_empty() || data.len() % 128 != 0 { return Err(Error::Corrupt); }
        let count = data.len() / 128;
        if bit.checked_add(count).is_none_or(|end| end > max_bits || end > words * 32) { return Err(Error::Corrupt); }
        for index in bit..bit + count { if !set(index)? { return Err(Error::Corrupt); } }
        chunks.push(BufferChunk { offset: bit * 128, data });
        bit += count;
    }
    if chunks.is_empty() || regions.next().is_some() { return Err(Error::Corrupt); }
    Ok(BufferItem { block, bytes, action: BufferAction::Update {
        inode_buffer: flags & 1 != 0, buffer_type: (flags >> 11) as u8, chunks,
    } })
}

/// Encodes a buffer log item that holds the complete image.
pub(crate) fn full_buffer_item(offset: u64, kind: u8, image: &[u8]) -> Result<LogItem, Error> {
    let blocks = u16::try_from(image.len() / BASIC_BLOCK).map_err(|_| Error::Unsupported)?;
    let chunks = image.len() / 128;
    let mut format = vec![0; 20];
    format[0..2].copy_from_slice(&0x123cu16.to_le_bytes());
    format[2..4].copy_from_slice(&2u16.to_le_bytes());
    format[4..6].copy_from_slice(&(u16::from(kind) << 11).to_le_bytes());
    format[6..8].copy_from_slice(&blocks.to_le_bytes());
    format[8..16].copy_from_slice(&(offset / BASIC_BLOCK as u64).to_le_bytes());
    format[16..20].copy_from_slice(&(chunks.div_ceil(32) as u32).to_le_bytes());
    for first in (0..chunks).step_by(32) {
        let bits = u32::MAX >> (32 - (chunks - first).min(32));
        format.extend_from_slice(&bits.to_le_bytes());
    }
    Ok(LogItem { regions: vec![format, image.to_vec()] })
}

/// Encodes a log item that changes which inode follows another one in a list of deleted files.
///
/// `format` is that of the inode's own log item, and `old` is the inode on disk.
pub(crate) fn next_unlinked_item(format: &[u8; 56], old: &[u8], next: u32) -> Result<LogItem, Error> {
    let [blocks, offset] = [48, 52].map(|at| u32::from_le_bytes([format[at], format[at + 1], format[at + 2], format[at + 3]]) as usize);
    let mut chunk = old.get(..128).ok_or(Error::Corrupt)?.to_vec();
    chunk[NEXT_UNLINKED..NEXT_UNLINKED + 4].copy_from_slice(&next.to_be_bytes());
    let mut map = vec![0u32; (blocks * BASIC_BLOCK / 128).div_ceil(32)];
    *map.get_mut(offset / 128 / 32).ok_or(Error::Corrupt)? |= 1 << (offset / 128 % 32);
    let mut buffer = vec![0; 20];
    buffer[0..2].copy_from_slice(&0x123cu16.to_le_bytes());
    buffer[2..4].copy_from_slice(&2u16.to_le_bytes());
    buffer[4..6].copy_from_slice(&(u16::from(INODE_BUFFER) << 11 | 1).to_le_bytes());
    buffer[6..8].copy_from_slice(&u16::try_from(blocks).map_err(|_| Error::Unsupported)?.to_le_bytes());
    buffer[8..16].copy_from_slice(&format[40..48]);
    buffer[16..20].copy_from_slice(&(map.len() as u32).to_le_bytes());
    buffer.extend(map.into_iter().flat_map(u32::to_le_bytes));
    Ok(LogItem { regions: vec![buffer, chunk] })
}

/// Returns the inodes of a logged inode buffer whose successor in a list of deleted files changes.
///
/// Each comes with its offset on the device and its new contents. Such an
/// item has no LSN of its own, so replay always applies it, after the inode
/// items of its transaction.
///
/// # Errors
/// Returns an error for malformed metadata, other kinds of buffers or failed reads.
pub(crate) fn prepare_next_unlinked(
    superblock: &crate::Superblock, reader: &impl crate::BlockReader, item: &LogItem,
) -> Result<Vec<(u64, Vec<u8>)>, Error> {
    let BufferItem { block, bytes, action } = decode_buffer_item(item)?;
    let BufferAction::Update { inode_buffer: true, buffer_type: INODE_BUFFER, chunks } = action else { return Err(Error::Unsupported) };
    let size = usize::from(superblock.inode_size);
    let start = block.checked_mul(BASIC_BLOCK as u64).ok_or(Error::Corrupt)?;
    let mut inodes = Vec::new();
    for first in (0..bytes).step_by(size) {
        let field = first + NEXT_UNLINKED;
        let Some(chunk) = chunks.iter().find(|chunk| (chunk.offset..chunk.offset + chunk.data.len()).contains(&field)) else { continue };
        let next = be32(chunk.data, field - chunk.offset)?;
        let offset = start + first as u64;
        let mut inode = reader.read_at(offset, size).ok_or(Error::Io)?;
        if next == 0 || crate::be16(&inode, 0)? != 0x494e || inode.get(160..176) != Some(superblock.uuid.as_slice())
            || superblock.inode_offset(be64(&inode, 152)?)? != offset {
            return Err(Error::Corrupt);
        }
        crate::checksum(&inode, 100)?;
        set_next_unlinked(&mut inode, next);
        inodes.push((offset, inode));
    }
    Ok(inodes)
}

pub(crate) fn set_next_unlinked(inode: &mut [u8], next: u32) {
    inode[NEXT_UNLINKED..NEXT_UNLINKED + 4].copy_from_slice(&next.to_be_bytes());
    inode[100..104].fill(0);
    let crc = crate::crc32c(0, inode);
    inode[100..104].copy_from_slice(&crc.to_le_bytes());
}

impl BufferItem<'_> {
    /// Whether the item holds the complete image of a block of a B-tree, a directory or a symbolic link.
    pub(crate) fn is_full_block(&self) -> bool {
        let BufferAction::Update { inode_buffer: false, buffer_type: 4 | SYMLINK_BUFFER..=NODE_BUFFER, chunks } = &self.action else { return false };
        chunks.len() == 1 && chunks[0].data.len() == self.bytes
    }
}

/// Returns the LSN of a block if it holds an intact block of a B-tree, a directory, a symbolic link or attributes.
fn block_lsn(superblock: &crate::Superblock, block: u64, bytes: &[u8]) -> Option<u64> {
    let (crc_at, lsn_at, uuid_at, block_at) = match be32(bytes, 0).ok()? {
        0x424d4133 => (64, 32, 40, 24),
        magic if is_short_btree(magic) => (52, 24, 32, 16),
        SYMLINK_MAGIC => (12, 48, 16, 40),
        0x58444233 | 0x58444433 | 0x58444633 => (4, 16, 24, 8),
        _ if matches!(crate::be16(bytes, 8), Ok(0x3df1 | 0x3dff | 0x3ebe | 0x3bee)) => (12, 24, 32, 16),
        _ => return None,
    };
    let intact = be64(bytes, block_at) == Ok(block) && crate::checksum(bytes, crc_at).is_ok()
        && bytes.get(uuid_at..uuid_at + 16) == Some(superblock.uuid.as_slice());
    be64(bytes, lsn_at).ok().filter(|_| intact)
}

/// Whether a block with this magic number belongs to a B-tree of an allocation group.
fn is_short_btree(magic: u32) -> bool {
    matches!(magic, 0x41423342 | 0x41423343 | 0x49414233 | 0x46494233 | 0x524d4233 | 0x52334643)
}

/// Returns a block of a directory or symbolic link, or a node of attributes, that the log holds completely, or the block on the device if that is newer.
fn replay_file_block(
    superblock: &crate::Superblock, kind: u8, block: u64, logged: &[u8], old: &[u8], lsn: u64,
) -> Result<Vec<u8>, Error> {
    if logged.len() != superblock.block_size as usize || !(block * BASIC_BLOCK as u64).is_multiple_of(logged.len() as u64) {
        return Err(Error::Unsupported);
    }
    let (is_kind, crc_at, lsn_at, uuid_at, block_at) = match kind {
        SYMLINK_BUFFER => (be32(logged, 0)? == SYMLINK_MAGIC, 12, 48, 16, 40),
        SINGLE_BUFFER => (be32(logged, 0)? == 0x58444233, 4, 16, 24, 8),
        DATA_BUFFER => (be32(logged, 0)? == 0x58444433, 4, 16, 24, 8),
        FREE_BUFFER => (be32(logged, 0)? == 0x58444633, 4, 16, 24, 8),
        INDEX_BUFFER => (crate::be16(logged, 8)? == 0x3df1, 12, 24, 32, 16),
        LEAF_BUFFER => (crate::be16(logged, 8)? == 0x3dff, 12, 24, 32, 16),
        _ => (crate::be16(logged, 8)? == 0x3ebe, 12, 24, 32, 16),
    };
    if !is_kind || be64(logged, block_at)? != block || logged[uuid_at..uuid_at + 16] != superblock.uuid { return Err(Error::Corrupt); }
    if let Some(old_lsn) = block_lsn(superblock, block, old).filter(|old_lsn| !matches!(*old_lsn, 0 | u64::MAX)) {
        if !superblock.valid_lsn(old_lsn) { return Err(Error::Corrupt); }
        if old_lsn > lsn { return Ok(old.to_vec()); }
    }
    let mut image = logged.to_vec();
    image[lsn_at..lsn_at + 8].copy_from_slice(&lsn.to_be_bytes());
    image[crc_at..crc_at + 4].fill(0);
    let crc = crate::crc32c(0, &image);
    image[crc_at..crc_at + 4].copy_from_slice(&crc.to_le_bytes());
    Ok(image)
}

/// Prepares a checksummed allocation-group, B-tree, attribute, directory or symbolic-link buffer update.
///
/// Existing partial buffers require valid identity and checksum. A complete
/// attribute leaf can replace a torn home buffer, and a complete image of a
/// short B-tree, a directory, a symbolic link or a node of attributes can replace anything except a
/// newer block; the caller must authenticate the log, and validate the owner of
/// attribute, directory and symbolic-link images after staging. A zero-filled new B-map
/// buffer also requires owner-tree reachability and structure validation.
/// Equal-LSN updates are reapplied in log order.
///
/// # Errors
/// Returns an error for malformed metadata or an unsupported buffer type.
pub fn prepare_buffer_update(
    superblock: &crate::Superblock, item: &LogItem, old: &[u8], lsn: u64,
) -> Result<Vec<u8>, Error> {
    let buffer = decode_buffer_item(item)?;
    let replaced = buffer.is_full_block();
    let BufferAction::Update { inode_buffer: false, buffer_type, chunks } = buffer.action else {
        return Err(Error::Unsupported);
    };
    if old.len() != buffer.bytes { return Err(Error::Corrupt); }
    if !superblock.valid_lsn(lsn) { return Err(Error::Corrupt); }
    let start = buffer.block.checked_mul(BASIC_BLOCK as u64).ok_or(Error::Corrupt)?;
    let end = start.checked_add(buffer.bytes as u64).ok_or(Error::Corrupt)?;
    let disk_bytes = superblock.data_blocks.checked_mul(u64::from(superblock.block_size)).ok_or(Error::Corrupt)?;
    let log_start = superblock.fsb_offset(superblock.log_start)?;
    let log_end = log_start.checked_add(u64::from(superblock.log_blocks) * u64::from(superblock.block_size)).ok_or(Error::Corrupt)?;
    if end > disk_bytes || start < log_end && end > log_start { return Err(Error::Corrupt); }
    let ag_bytes = u64::from(superblock.ag_blocks) * u64::from(superblock.block_size);
    let agno = start / ag_bytes;
    if agno >= u64::from(superblock.ag_count) || (end - 1) / ag_bytes != agno { return Err(Error::Corrupt); }
    let mut output = old.to_vec();
    if buffer_type == 16 {
        if buffer.bytes != 4096 || buffer.bytes != superblock.block_size as usize
            || start % u64::from(superblock.block_size) != 0 || chunks.len() != 1 || chunks[0].offset != 0 || chunks[0].data.len() != buffer.bytes {
            return Err(Error::Unsupported);
        }
        output.copy_from_slice(chunks[0].data);
        let magic = 0x3bee;
        let owner = be64(&output, 48)?;
        if crate::be16(&output, 8)? != magic || be64(&output, 16)? != buffer.block
            || output.get(32..48) != Some(superblock.uuid.as_slice()) || owner == 0 {
            return Err(Error::Corrupt);
        }
        superblock.fsb_offset(owner >> u32::from(superblock.inodes_per_block_log))?;
        // A complete image is protected by the log record CRC, including every byte
        // that a torn home write could have left behind.
        if crate::checksum(old, 12).is_ok() {
            if crate::be16(old, 8)? != magic || be64(old, 16)? != buffer.block
                || old.get(32..48) != Some(superblock.uuid.as_slice()) || be64(old, 48)? != owner {
                return Err(Error::Corrupt);
            }
            let old_lsn = be64(old, 24)?;
            if old_lsn != 0 && old_lsn != u64::MAX {
                if !superblock.valid_lsn(old_lsn) { return Err(Error::Corrupt); }
                if old_lsn > lsn { return Ok(old.to_vec()); }
            }
        }
        output[24..32].copy_from_slice(&lsn.to_be_bytes());
        output[12..16].fill(0);
        let crc = crate::crc32c(0, &output);
        output[12..16].copy_from_slice(&crc.to_le_bytes());
        return Ok(output);
    }
    if matches!(buffer_type, SYMLINK_BUFFER..=NODE_BUFFER) {
        if !replaced { return Err(Error::Unsupported); }
        return replay_file_block(superblock, buffer_type, buffer.block, chunks[0].data, old, lsn);
    }
    for chunk in chunks { output[chunk.offset..chunk.offset + chunk.data.len()].copy_from_slice(chunk.data); }
    let newly_initialized = old.iter().all(|byte| *byte == 0);
    let magic = if newly_initialized || replaced { be32(&output, 0)? } else { be32(old, 0)? };
    let long_btree = buffer_type == 4 && magic == 0x424d4133;
    let (crc_offset, lsn_offset, uuid_offset, owner_offset) = match (buffer_type, magic) {
        (4, 0x424d4133) => {
            if buffer.bytes != superblock.block_size as usize || start % u64::from(superblock.block_size) != 0 {
                return Err(Error::Corrupt);
            }
            (64, 32, 40, 56)
        }
        (4, magic) if is_short_btree(magic) => {
            if buffer.bytes != superblock.block_size as usize || start % u64::from(superblock.block_size) != 0
                || be64(if replaced { &output } else { old }, 16)? != buffer.block { return Err(Error::Corrupt); }
            (52, 24, 32, 48)
        }
        (5, 0x58414746) | (6, 0x5841464c) | (7, 0x58414749) => {
            let (sector, crc, sequence, uuid, owner) = match buffer_type {
                5 => (1, 216, 208, 64, 8),
                6 => (3, 32, 24, 8, 4),
                _ => (2, 312, 320, 296, 8),
            };
            if buffer.bytes != usize::from(superblock.sector_size)
                || start != agno * ag_bytes + sector * u64::from(superblock.sector_size) {
                return Err(Error::Corrupt);
            }
            (crc, sequence, uuid, owner)
        }
        _ => return Err(Error::Unsupported),
    };
    if newly_initialized && !long_btree && !replaced { return Err(Error::Unsupported); }
    let owner = if long_btree { be64(&output, owner_offset)? } else { agno };
    if long_btree {
        if owner == 0 { return Err(Error::Corrupt); }
        superblock.fsb_offset(owner >> u32::from(superblock.inodes_per_block_log))?;
    }
    let identity = |data: &[u8]| -> Result<(), Error> {
        if be32(data, 0)? != magic || data.get(uuid_offset..uuid_offset + 16) != Some(superblock.uuid.as_slice()) {
            return Err(Error::Corrupt);
        }
        if long_btree {
            if be64(data, 24)? != buffer.block || be64(data, owner_offset)? != owner { return Err(Error::Corrupt); }
        } else if u64::from(be32(data, owner_offset)?) != agno
            || buffer_type == 4 && be64(data, 16)? != buffer.block { return Err(Error::Corrupt); }
        Ok(())
    };
    // A tree can take a block that held anything before, or a block of another tree.
    let old_lsn = if replaced {
        block_lsn(superblock, buffer.block, old)
    } else if newly_initialized {
        None
    } else {
        identity(old)?;
        crate::checksum(old, crc_offset)?;
        Some(be64(old, lsn_offset)?)
    };
    if let Some(old_lsn) = old_lsn {
        if old_lsn != 0 && old_lsn != u64::MAX {
            if !superblock.valid_lsn(old_lsn) { return Err(Error::Corrupt); }
            if old_lsn > lsn { return Ok(old.to_vec()); }
        }
    }
    identity(&output)?;
    if long_btree {
        let level = crate::be16(&output, 4)?;
        let count = usize::from(crate::be16(&output, 6)?);
        if level > 8 || count == 0 || count > (buffer.bytes - 72) / 16 { return Err(Error::Corrupt); }
        for position in [8, 16] {
            let sibling = be64(&output, position)?;
            if sibling == u64::MAX { continue; }
            let sibling_offset = superblock.fsb_offset(sibling)?;
            if sibling_offset == start || sibling_offset % ag_bytes < 4 * u64::from(superblock.sector_size)
                || sibling_offset < log_end && sibling_offset + u64::from(superblock.block_size) > log_start {
                return Err(Error::Corrupt);
            }
        }
    }
    output[lsn_offset..lsn_offset + 8].copy_from_slice(&lsn.to_be_bytes());
    output[crc_offset..crc_offset + 4].fill(0);
    let crc = crate::crc32c(0, &output);
    output[crc_offset..crc_offset + 4].copy_from_slice(&crc.to_le_bytes());
    Ok(output)
}

/// One logged inode and the fork regions accompanying its core.
#[derive(Debug, Eq, PartialEq)]
pub struct InodeItem<'a> {
    pub inode: u64,
    pub block: u64,
    pub buffer_bytes: usize,
    pub offset: usize,
    pub fields: u32,
    pub device: u32,
    pub core: &'a [u8],
    pub data_fork: Option<LoggedFork<'a>>,
    pub attribute_fork: Option<LoggedFork<'a>>,
}

/// A logged inode fork in its recorded format.
#[derive(Debug, Eq, PartialEq)]
pub enum LoggedFork<'a> {
    Local(&'a [u8]),
    Extents(&'a [u8]),
    Btree(&'a [u8]),
}

/// Validates and decodes a v3 inode log item.
///
/// # Errors
/// Returns an error for malformed inode locations, core data, or fork regions.
pub fn decode_inode_item(item: &LogItem, inode_size: usize) -> Result<InodeItem<'_>, Error> {
    let format = item.regions.first().ok_or(Error::Corrupt)?;
    if format.len() != 56 || !(256..=2048).contains(&inode_size) || !inode_size.is_power_of_two() {
        return Err(Error::Corrupt);
    }
    let read16 = |offset| u16::from_le_bytes([format[offset], format[offset + 1]]);
    let read32 = |offset| u32::from_le_bytes([format[offset], format[offset + 1], format[offset + 2], format[offset + 3]]);
    let read64 = |offset| u64::from(read32(offset)) | (u64::from(read32(offset + 4)) << 32);
    if read16(0) != 0x123b || usize::from(read16(2)) != item.regions.len() { return Err(Error::Corrupt); }
    let fields = read32(4);
    let data_flags = fields & 0x00e;
    let attr_flags = fields & 0x1c0;
    if fields & !0x7ff != 0 || fields & 1 == 0 || data_flags.count_ones() > 1 || attr_flags.count_ones() > 1
        || fields & 0x200 != 0 && data_flags != 8 || fields & 0x400 != 0 && attr_flags != 0x100 {
        return Err(Error::Corrupt);
    }
    if item.regions.len() != 2 + usize::from(data_flags != 0) + usize::from(attr_flags != 0) { return Err(Error::Corrupt); }
    let inode = read64(16);
    let block = read64(40);
    let buffer_bytes = usize::try_from(read32(48)).map_err(|_| Error::Corrupt)?
        .checked_mul(BASIC_BLOCK).ok_or(Error::Corrupt)?;
    let offset = usize::try_from(read32(52)).map_err(|_| Error::Corrupt)?;
    if inode == 0 || block > i64::MAX as u64 || buffer_bytes == 0 || buffer_bytes > 65536
        || offset % inode_size != 0 || offset.checked_add(inode_size).is_none_or(|end| end > buffer_bytes)
        || block.checked_mul(BASIC_BLOCK as u64).and_then(|start| start.checked_add(buffer_bytes as u64)).is_none() {
        return Err(Error::Corrupt);
    }
    let core = item.regions.get(1).ok_or(Error::Corrupt)?;
    if core.len() != 176 || core[..2] != [0x4e, 0x49] || core[4] != 3 { return Err(Error::Corrupt); }
    let mut regions = item.regions[2..].iter();
    let mut fork = |flags: u32, size: usize, local: u32, extents: u32, btree: u32| -> Result<Option<LoggedFork<'_>>, Error> {
        if flags == 0 { if size != 0 { return Err(Error::Corrupt); } return Ok(None); }
        let bytes = regions.next().ok_or(Error::Corrupt)?;
        if size == 0 || bytes.len() != size.next_multiple_of(4) { return Err(Error::Corrupt); }
        let bytes = &bytes[..size];
        Ok(Some(if flags == local { LoggedFork::Local(bytes) } else if flags == extents {
            LoggedFork::Extents(bytes)
        } else if flags == btree { LoggedFork::Btree(bytes) } else { return Err(Error::Corrupt); }))
    };
    let data_fork = fork(data_flags, usize::from(read16(10)), 2, 4, 8)?;
    let attribute_fork = fork(attr_flags, usize::from(read16(8)), 0x40, 0x80, 0x100)?;
    Ok(InodeItem { inode, block, buffer_bytes, offset, fields, device: read32(24), core,
        data_fork, attribute_fork })
}

/// Prepares a v3 inode update without writing to the filesystem.
///
/// # Errors
/// Returns an error for malformed metadata or owner updates.
pub fn prepare_inode_update(
    superblock: &crate::Superblock, item: &LogItem, old: &[u8], lsn: u64,
) -> Result<Vec<u8>, Error> {
    let inode_size = usize::from(superblock.inode_size);
    let inode = decode_inode_item(item, inode_size)?;
    if old.len() != inode_size || !superblock.valid_lsn(lsn) || crate::be16(old, 0)? != 0x494e || old[4] != 3
        || be64(old, 152)? != inode.inode || old.get(160..176) != Some(superblock.uuid.as_slice()) {
        return Err(Error::Corrupt);
    }
    crate::checksum(old, 100)?;
    let shift = u32::from(superblock.inodes_per_block_log);
    let expected = superblock.fsb_offset(inode.inode >> shift)?
        .checked_add((inode.inode & ((1u64 << shift) - 1)) * inode_size as u64).ok_or(Error::Corrupt)?;
    let target = inode.block.checked_mul(BASIC_BLOCK as u64)
        .and_then(|block| block.checked_add(inode.offset as u64)).ok_or(Error::Corrupt)?;
    if target != expected { return Err(Error::Corrupt); }
    let core = inode.core;
    if u64::from_le_bytes(core[152..160].try_into().map_err(|_| Error::Corrupt)?) != inode.inode
        || core.get(160..176) != Some(superblock.uuid.as_slice()) { return Err(Error::Corrupt); }
    if inode.fields & 0x600 != 0 { return Err(Error::Unsupported); }
    let old_lsn = be64(old, 112)?;
    if old_lsn != 0 && old_lsn != u64::MAX {
        if !superblock.valid_lsn(old_lsn) { return Err(Error::Corrupt); }
        if old_lsn > lsn { return Ok(old.to_vec()); }
    }
    let mut output = old.to_vec();
    for offset in [0usize, 2, 6, 20, 22, 80, 88, 90] {
        output[offset..offset + 2].copy_from_slice(&[core[offset + 1], core[offset]]);
    }
    for offset in [8usize, 12, 16, 72, 76, 84, 92, 128] {
        output[offset..offset + 4].copy_from_slice(&[core[offset + 3], core[offset + 2], core[offset + 1], core[offset]]);
    }
    for offset in [56usize, 64, 104, 120, 152] {
        for index in 0..8 { output[offset + index] = core[offset + 7 - index]; }
    }
    output[4..6].copy_from_slice(&core[4..6]);
    output[82..84].copy_from_slice(&core[82..84]);
    output[112..120].copy_from_slice(&lsn.to_be_bytes());
    output[132..144].fill(0);
    output[160..176].copy_from_slice(&core[160..176]);
    let flags2 = u64::from_le_bytes(core[120..128].try_into().map_err(|_| Error::Corrupt)?);
    if flags2 & 16 != 0 {
        for index in 0..8 { output[24 + index] = core[31 - index]; }
    } else {
        output[24..32].fill(0);
    }
    for offset in [32usize, 40, 48, 144] {
        if flags2 & 8 != 0 {
            for index in 0..8 { output[offset + index] = core[offset + 7 - index]; }
        } else {
            for half in [0, 4] { for index in 0..4 { output[offset + half + index] = core[offset + half + 3 - index]; } }
        }
    }
    let fork_end = if output[82] == 0 { inode_size } else {
        176usize.checked_add(usize::from(output[82]) * 8).ok_or(Error::Corrupt)?
    };
    if fork_end > inode_size { return Err(Error::Corrupt); }
    let mut index = 2;
    if inode.fields & 0x10 != 0 {
        if 180 > fork_end { return Err(Error::Corrupt); }
        output[176..180].copy_from_slice(&inode.device.to_be_bytes());
    }
    if let Some(fork) = inode.data_fork {
        match fork {
            LoggedFork::Btree(root) => {
                if output[5] != 3 { return Err(Error::Corrupt); }
                replay_inode_btree(superblock, inode.inode, root, &mut output[176..fork_end])?;
            }
            _ => {
                let region = &item.regions[index];
                let end = 176usize.checked_add(region.len()).ok_or(Error::Corrupt)?;
                if end > fork_end { return Err(Error::Corrupt); }
                output[176..end].copy_from_slice(region);
            }
        }
        index += 1;
    }
    if let Some(fork) = inode.attribute_fork {
        if output[82] == 0 { return Err(Error::Corrupt); }
        match fork {
            LoggedFork::Btree(root) => {
                if output[83] != 3 { return Err(Error::Corrupt); }
                replay_inode_btree(superblock, inode.inode, root, &mut output[fork_end..])?;
            }
            _ => {
                let region = &item.regions[index];
                let end = fork_end.checked_add(region.len()).ok_or(Error::Corrupt)?;
                if end > inode_size { return Err(Error::Corrupt); }
                output[fork_end..end].copy_from_slice(region);
            }
        }
    }
    output[100..104].fill(0);
    let crc = crate::crc32c(0, &output);
    output[100..104].copy_from_slice(&crc.to_le_bytes());
    struct InodeReader<'a> { offset: u64, bytes: &'a [u8] }
    impl crate::BlockReader for InodeReader<'_> {
        fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
            (offset == self.offset && len == self.bytes.len()).then(|| self.bytes.to_vec())
        }
    }
    if crate::be16(&output, 2)? == 0 {
        // The inode is free from now on, so it must not own anything.
        let is_empty = output[82] == 0 && output[5] == 2 && output[83] == 2 && [16, 64, 68, 76].iter().all(|at| be32(&output, *at) == Ok(0))
            && be64(&output, 24)? == 0;
        return if is_empty { Ok(output) } else { Err(Error::Unsupported) };
    }
    superblock.read_inode(&InodeReader { offset: expected, bytes: &output }, inode.inode)?;
    Ok(output)
}

fn replay_inode_btree(superblock: &crate::Superblock, inode: u64, root: &[u8], fork: &mut [u8]) -> Result<(), Error> {
    const HEADER: usize = 72;
    if root.len() < HEADER || (root.len() - HEADER) % 16 != 0 || fork.len() < 4
        || be32(root, 0)? != 0x424d4133 || be64(root, 8)? != u64::MAX
        || be64(root, 16)? != u64::MAX || be64(root, 24)? != u64::MAX
        || root.get(40..56) != Some(superblock.uuid.as_slice()) || be64(root, 56)? != inode {
        return Err(Error::Corrupt);
    }
    let level = crate::be16(root, 4)?;
    let count = usize::from(crate::be16(root, 6)?);
    let source_max = (root.len() - HEADER) / 16;
    let target_max = (fork.len() - 4) / 16;
    if level == 0 || level > 9 || count == 0 || count > source_max || count > target_max { return Err(Error::Corrupt); }
    let pointers = HEADER + source_max * 8;
    let target_pointers = 4 + target_max * 8;
    let mut prior = None;
    for index in 0..count {
        let key = be64(root, HEADER + index * 8)?;
        if prior.is_some_and(|previous| key <= previous) { return Err(Error::Corrupt); }
        prior = Some(key);
        superblock.fsb_offset(be64(root, pointers + index * 8)?)?;
    }
    fork[..4].copy_from_slice(&root[4..8]);
    fork[4..4 + count * 8].copy_from_slice(&root[HEADER..HEADER + count * 8]);
    fork[target_pointers..target_pointers + count * 8].copy_from_slice(&root[pointers..pointers + count * 8]);
    Ok(())
}

/// A complete transaction in commit order.
#[derive(Debug, Eq, PartialEq)]
pub struct Transaction {
    pub lsn: u64,
    pub items: Vec<LogItem>,
}

struct PendingTransaction {
    lsn: u64,
    regions: Vec<Vec<u8>>,
    continued: bool,
}

/// The action for one log item after accounting for buffer cancellations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplayDisposition {
    Apply,
    Cancelled,
    Cancellation,
}

/// Resolves buffer cancellations in transaction order.
///
/// Cancellation items take effect after the other items in their transaction.
/// The returned rows correspond to the input transactions and item positions.
///
/// # Errors
/// Returns an error for malformed items or unsupported log item types.
pub fn buffer_cancellations(
    transactions: &[Transaction], superblock: &crate::Superblock,
) -> Result<Vec<Vec<ReplayDisposition>>, Error> {
    enum Item {
        Other,
        Buffer((u64, usize)),
        Create(Vec<(u64, usize)>),
        Cancel((u64, usize)),
    }
    let mut counts = BTreeMap::<(u64, usize), usize>::new();
    let mut items = Vec::new();
    for transaction in transactions {
        let mut row = Vec::new();
        for item in &transaction.items {
            let first = item.regions.first().ok_or(Error::Corrupt)?;
            let kind = u16::from_le_bytes(first.get(..2).ok_or(Error::Corrupt)?.try_into().map_err(|_| Error::Corrupt)?);
            let entry = match kind {
                0x123c => {
                    let buffer = decode_buffer_item(item)?;
                    let key = (buffer.block, buffer.bytes);
                    if matches!(buffer.action, BufferAction::Cancel) {
                        let count = counts.entry(key).or_insert(0);
                        *count = count.checked_add(1).ok_or(Error::Corrupt)?;
                        Item::Cancel(key)
                    } else { Item::Buffer(key) }
                }
                0x123b => {
                    let inode = decode_inode_item(item, usize::from(superblock.inode_size))?;
                    Item::Buffer((inode.block, inode.buffer_bytes))
                }
                0x123f => Item::Create(inode_creation_buffers(superblock, item)?),
                0x1236 | 0x1237 | 0x1240..=0x1249 => Item::Other,
                _ => return Err(Error::Unsupported),
            };
            row.push(entry);
        }
        items.push(row);
    }
    let mut dispositions = Vec::new();
    for row in items {
        let mut results = Vec::new();
        for item in &row {
            results.push(match item {
                Item::Other => ReplayDisposition::Apply,
                Item::Buffer(key) if counts.contains_key(key) => ReplayDisposition::Cancelled,
                Item::Buffer(_) => ReplayDisposition::Apply,
                Item::Create(keys) if keys.iter().any(|key| counts.contains_key(key)) => ReplayDisposition::Cancelled,
                Item::Create(_) => ReplayDisposition::Apply,
                Item::Cancel(_) => ReplayDisposition::Cancellation,
            });
        }
        for item in row {
            if let Item::Cancel(key) = item {
                let count = counts.get_mut(&key).ok_or(Error::Corrupt)?;
                *count = count.checked_sub(1).ok_or(Error::Corrupt)?;
                if *count == 0 { counts.remove(&key); }
            }
        }
        dispositions.push(results);
    }
    Ok(dispositions)
}

pub(super) fn inode_creation_buffers(superblock: &crate::Superblock, item: &LogItem) -> Result<Vec<(u64, usize)>, Error> {
    let format = item.regions.first().ok_or(Error::Corrupt)?;
    if item.regions.len() != 1 || format.len() != 28 || format[2..4] != 1u16.to_le_bytes() {
        return Err(Error::Corrupt);
    }
    let agno = be32(format, 4)?;
    let agbno = be32(format, 8)?;
    let count = be32(format, 12)?;
    let size = be32(format, 16)?;
    let length = be32(format, 20)?;
    let per_block = superblock.block_size / u32::from(superblock.inode_size);
    let full = 64u32.max(per_block) / per_block;
    let sparse = if superblock.sparse_inode_alignment == 0 { full } else { superblock.sparse_inode_alignment };
    let scaled = 8192u32.checked_mul(u32::from(superblock.inode_size) / 256).ok_or(Error::Corrupt)?;
    let raw_cluster = if superblock.inode_alignment >= scaled / superblock.block_size { scaled } else { 8192 };
    let cluster = (raw_cluster / superblock.block_size).max(1);
    if agno >= superblock.ag_count || agbno == 0 || size != u32::from(superblock.inode_size)
        || !sparse.is_power_of_two() || sparse > full
        || superblock.inode_alignment != 0 && !superblock.inode_alignment.is_power_of_two()
        || length == 0 || (length != full && length != sparse) || length % cluster != 0
        || agbno.checked_add(length).is_none_or(|end| end > superblock.ag_blocks)
        || count != length.checked_mul(per_block).ok_or(Error::Corrupt)? {
        return Err(Error::Corrupt);
    }
    let cluster_bytes = usize::try_from(cluster.checked_mul(superblock.block_size).ok_or(Error::Corrupt)?)
        .map_err(|_| Error::Corrupt)?;
    let log_start = superblock.fsb_offset(superblock.log_start)?;
    let log_end = log_start.checked_add(u64::from(superblock.log_blocks) * u64::from(superblock.block_size)).ok_or(Error::Corrupt)?;
    let mut buffers = Vec::new();
    for offset in (0..length).step_by(cluster as usize) {
        let fsb = (u64::from(agno) << superblock.ag_block_log) | u64::from(agbno + offset);
        let start = superblock.fsb_offset(fsb)?;
        let end = start.checked_add(cluster_bytes as u64).ok_or(Error::Corrupt)?;
        if end > superblock.data_blocks.checked_mul(u64::from(superblock.block_size)).ok_or(Error::Corrupt)?
            || start < log_end && end > log_start { return Err(Error::Corrupt); }
        buffers.push((start / BASIC_BLOCK as u64, cluster_bytes));
    }
    Ok(buffers)
}

/// A validated in-memory write prepared for recovery.
#[derive(Debug, Eq, PartialEq)]
pub struct PreparedWrite {
    pub offset: u64,
    pub data: Vec<u8>,
}

/// Prepares v3 inode-cluster initialization without writing the device.
///
/// Callers must resolve cancellations before using these writes.
///
/// # Errors
/// Returns an error for malformed or out-of-range inode creation records.
pub fn prepare_inode_creation(superblock: &crate::Superblock, item: &LogItem) -> Result<Vec<PreparedWrite>, Error> {
    let buffers = inode_creation_buffers(superblock, item)?;
    let format = &item.regions[0];
    let agno = be32(format, 4)?;
    let agbno = be32(format, 8)?;
    let generation = be32(format, 24)?;
    let mut ino = ((u64::from(agno) << superblock.ag_block_log) | u64::from(agbno))
        .checked_shl(u32::from(superblock.inodes_per_block_log)).ok_or(Error::Corrupt)?;
    let inode_size = usize::from(superblock.inode_size);
    let mut writes = Vec::new();
    for (block, bytes) in buffers {
        let mut data = vec![0; bytes];
        for inode in data.chunks_exact_mut(inode_size) {
            inode[..2].copy_from_slice(&0x494eu16.to_be_bytes());
            inode[4] = 3;
            inode[92..96].copy_from_slice(&generation.to_be_bytes());
            inode[96..100].copy_from_slice(&u32::MAX.to_be_bytes());
            inode[152..160].copy_from_slice(&ino.to_be_bytes());
            inode[160..176].copy_from_slice(&superblock.uuid);
            let crc = crate::crc32c(0, inode);
            inode[100..104].copy_from_slice(&crc.to_le_bytes());
            ino = ino.checked_add(1).ok_or(Error::Corrupt)?;
        }
        writes.push(PreparedWrite { offset: block * BASIC_BLOCK as u64, data });
    }
    Ok(writes)
}

/// Refuses transactions with unfinished deferred intents.
///
/// This checks intent pairing; callers must also validate each item's contents.
///
/// # Errors
/// Returns an error for unsupported item types, malformed headers, or unmatched intents.
pub fn ensure_completed_intents(transactions: &[Transaction]) -> Result<(), Error> {
    let mut pending = BTreeSet::new();
    for transaction in transactions {
        for item in &transaction.items {
            let first = item.regions.first().ok_or(Error::Corrupt)?;
            let kind = u16::from_le_bytes(first.get(..2).ok_or(Error::Corrupt)?.try_into().map_err(|_| Error::Corrupt)?);
            let regions = u16::from_le_bytes(first.get(2..4).ok_or(Error::Corrupt)?.try_into().map_err(|_| Error::Corrupt)?);
            if usize::from(regions) != item.regions.len() { return Err(Error::Corrupt); }
            let (family, is_intent) = match kind {
                0x1236 => (0x1236, true),
                0x1237 => (0x1236, false),
                0x1240..=0x1249 => (kind & !1, kind & 1 == 0),
                0x123b | 0x123c | 0x123f => continue,
                _ => return Err(Error::Unsupported),
            };
            let id = u64::from_le_bytes(first.get(8..16).ok_or(Error::Corrupt)?.try_into().map_err(|_| Error::Corrupt)?);
            if is_intent {
                if !pending.insert((family, id)) { return Err(Error::Corrupt); }
            } else {
                pending.remove(&(family, id));
            }
        }
    }
    if !pending.is_empty() { return Err(Error::Unsupported); }
    Ok(())
}

pub(crate) fn validate_extent_intent(item: &LogItem) -> Result<(), Error> {
    let format = item.regions.first().ok_or(Error::Corrupt)?;
    if item.regions.len() != 1 || format.len() < 16 { return Err(Error::Corrupt); }
    let kind = u16::from_le_bytes(format[..2].try_into().map_err(|_| Error::Corrupt)?);
    let regions = u16::from_le_bytes(format[2..4].try_into().map_err(|_| Error::Corrupt)?);
    let count = u32::from_le_bytes(format[4..8].try_into().map_err(|_| Error::Corrupt)?) as usize;
    if !matches!(kind, 0x1236 | 0x1237) || regions != 1 || count == 0 { return Err(Error::Corrupt); }
    let size32 = count.checked_mul(12).and_then(|size| size.checked_add(16)).ok_or(Error::Corrupt)?;
    let size64 = count.checked_mul(16).and_then(|size| size.checked_add(16)).ok_or(Error::Corrupt)?;
    if format.len() != size32 && format.len() != size64 { return Err(Error::Corrupt); }
    Ok(())
}

pub(super) enum ReverseMapIntent {
    Unmap { id: u64, extents: Vec<ReverseMapUnmap> },
    Done { id: u64 },
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) struct ReverseMapUnmap {
    pub(super) owner: u64,
    pub(super) start: u64,
    pub(super) blocks: u64,
    pub(super) file_block: u64,
}

pub(super) fn decode_reverse_map_intent(
    superblock: &crate::Superblock, item: &LogItem,
) -> Result<ReverseMapIntent, Error> {
    const HEADER_BYTES: usize = 16;
    const EXTENT_BYTES: usize = 32;
    const UNMAP_DATA_EXTENT: u32 = 3;
    const MAX_FILE_BLOCK: u64 = ((1 << 54) - 1) + ((1 << 21) - 1);

    if !superblock.rmapbt {
        return Err(Error::Corrupt);
    }
    let [format] = item.regions.as_slice() else { return Err(Error::Corrupt); };
    let header = format.get(..HEADER_BYTES).ok_or(Error::Corrupt)?;
    let kind = u16::from_le_bytes([header[0], header[1]]);
    if header[2..4] != 1u16.to_le_bytes() {
        return Err(Error::Corrupt);
    }
    let id = u64::from_le_bytes(header[8..16].try_into().map_err(|_| Error::Corrupt)?);
    if kind == 0x1241 {
        return if format.len() == HEADER_BYTES { Ok(ReverseMapIntent::Done { id }) } else { Err(Error::Corrupt) };
    }
    let count = u32::from_le_bytes(header[4..8].try_into().map_err(|_| Error::Corrupt)?);
    let count = usize::try_from(count).map_err(|_| Error::Corrupt)?;
    let (extents, remainder) = format[HEADER_BYTES..].as_chunks::<EXTENT_BYTES>();
    if kind != 0x1240 || count == 0 || count != extents.len() || !remainder.is_empty() {
        return Err(Error::Corrupt);
    }
    let metadata_bytes = 4 * u64::from(superblock.sector_size);
    let block_size = u64::from(superblock.block_size);
    let ag_bytes = block_size * u64::from(superblock.ag_blocks);
    let static_blocks_end = metadata_bytes.div_ceil(block_size) * block_size;
    let mut unmaps = Vec::with_capacity(count);
    for extent in extents {
        let read_u64 = |offset| -> Result<u64, Error> {
            Ok(u64::from_le_bytes(extent[offset..offset + 8].try_into().map_err(|_| Error::Corrupt)?))
        };
        let read_u32 = |offset| -> Result<u32, Error> {
            Ok(u32::from_le_bytes(extent[offset..offset + 4].try_into().map_err(|_| Error::Corrupt)?))
        };
        if read_u32(28)? != UNMAP_DATA_EXTENT {
            return Err(Error::Unsupported);
        }
        let owner = read_u64(0)?;
        let start = read_u64(8)?;
        let file_block = read_u64(16)?;
        let length = u64::from(read_u32(24)?);
        let last_delta = length.checked_sub(1).ok_or(Error::Corrupt)?;
        let last = start.checked_add(last_delta).ok_or(Error::Corrupt)?;
        let owner_offset = superblock.fsb_offset(owner >> superblock.inodes_per_block_log)?;
        let extent_offset = superblock.fsb_offset(start)?;
        superblock.fsb_offset(last)?;
        if owner_offset % ag_bytes < static_blocks_end || extent_offset % ag_bytes < static_blocks_end
            || start >> superblock.ag_block_log != last >> superblock.ag_block_log
            || file_block.checked_add(last_delta).is_none_or(|end| end > MAX_FILE_BLOCK)
        {
            return Err(Error::Corrupt);
        }
        unmaps.push(ReverseMapUnmap { owner, start, blocks: length, file_block });
    }
    Ok(ReverseMapIntent::Unmap { id, extents: unmaps })
}

/// Reads committed transactions from a validated log in commit order.
///
/// # Errors
/// Returns an error for invalid log records or transaction regions.
pub fn transactions(log: &[u8], uuid: &[u8; 16]) -> Result<Vec<Transaction>, Error> {
    let LogState::NeedsReplay { head, tail } = discover(log, uuid)? else { return Ok(Vec::new()); };
    assemble_transactions(&replay_records(log, uuid, head, tail)?)
}

fn replay_records(log: &[u8], uuid: &[u8; 16], head: usize, tail: usize) -> Result<Vec<Record>, Error> {
    let blocks = log.len() / BASIC_BLOCK;
    let last = decode_record(log, previous_header(log, head, MAX_RECORD_BLOCKS)?, uuid)?;
    let mut lsn = last.tail_lsn;
    let mut block = tail;
    let mut seen = 0usize;
    let mut records = Vec::new();
    let mut previous = None;
    loop {
        let record = decode_record(log, block, uuid)?;
        if record.lsn != lsn || previous.is_some_and(|prev| record.previous_block as usize != prev) {
            return Err(Error::Corrupt);
        }
        let offset = block * BASIC_BLOCK;
        let capacity = be32(log, offset + 320)? as usize;
        let header_blocks = if be32(log, offset + 8)? & 2 != 0 { capacity.div_ceil(32768) } else { 1 };
        let length = header_blocks.checked_add(record.data.len().div_ceil(BASIC_BLOCK)).ok_or(Error::Corrupt)?;
        seen = seen.checked_add(length).ok_or(Error::Corrupt)?;
        if seen > blocks { return Err(Error::Corrupt); }
        let next = (block + length) % blocks;
        let cycle = (lsn >> 32) as u32;
        let mut next_cycle = if block + length >= blocks { cycle.wrapping_add(1) } else { cycle };
        if next_cycle == MAGIC { next_cycle = next_cycle.wrapping_add(1); }
        lsn = (u64::from(next_cycle) << 32) | next as u64;
        previous = Some(block);
        records.push(record);
        if next == head { break; }
        block = next;
    }
    Ok(records)
}

fn assemble_transactions(records: &[Record]) -> Result<Vec<Transaction>, Error> {
    let bytes = records.iter().try_fold(0usize, |sum, record| sum.checked_add(record.data.len()))
        .ok_or(Error::Corrupt)?;
    if bytes as u64 > crate::MAX_LOG_BYTES { return Err(Error::Corrupt); }
    let mut pending = BTreeMap::<u32, PendingTransaction>::new();
    let mut committed = Vec::new();
    for record in records {
        for op in record.operations()? {
            if op.flags == 1 {
                if !op.data.is_empty() || pending.contains_key(&op.transaction) { return Err(Error::Corrupt); }
                pending.insert(op.transaction, PendingTransaction { lsn: record.lsn, regions: Vec::new(), continued: false });
                continue;
            }
            let Some(transaction) = pending.get_mut(&op.transaction) else { continue; };
            if op.flags == 2 {
                if !op.data.is_empty() || transaction.continued { return Err(Error::Corrupt); }
                let transaction = pending.remove(&op.transaction).ok_or(Error::Corrupt)?;
                committed.push(transaction.finish()?);
                continue;
            }
            let is_continuation = op.flags & 8 != 0;
            if op.flags & !0x1c != 0 || op.flags & 0x10 != 0 && !is_continuation
                || is_continuation != transaction.continued { return Err(Error::Corrupt); }
            if is_continuation {
                transaction.regions.last_mut().ok_or(Error::Corrupt)?.extend_from_slice(op.data);
            } else if !op.data.is_empty() {
                transaction.regions.push(op.data.to_vec());
            }
            transaction.continued = op.flags & 4 != 0 && (!op.data.is_empty() || is_continuation);
        }
    }
    Ok(committed)
}

impl PendingTransaction {
    fn finish(self) -> Result<Transaction, Error> {
        let mut regions = self.regions.into_iter();
        let header = regions.next().ok_or(Error::Corrupt)?;
        if header.len() != 16 || header[..4] != [0x4e, 0x41, 0x52, 0x54]
            || u32::from_le_bytes(header[4..8].try_into().map_err(|_| Error::Corrupt)?) != 40 {
            return Err(Error::Corrupt);
        }
        let mut items = Vec::new();
        while let Some(first) = regions.next() {
            let count = u16::from_le_bytes(first.get(2..4).ok_or(Error::Corrupt)?.try_into().map_err(|_| Error::Corrupt)?) as usize;
            if count == 0 { return Err(Error::Corrupt); }
            let mut item = LogItem { regions: vec![first] };
            for _ in 1..count { item.regions.push(regions.next().ok_or(Error::Corrupt)?); }
            items.push(item);
        }
        Ok(Transaction { lsn: self.lsn, items })
    }
}

pub(super) const RECOVERY_BUFFER_BYTES: usize = 4096;
const RECOVERY_PAYLOAD_SECTORS: usize = 9;

pub(super) struct RecoveryAppend {
    pub(super) head: usize,
    pub(super) header: [u8; BASIC_BLOCK],
    pub(super) payload: Vec<[u8; BASIC_BLOCK]>,
}

pub(super) fn prepare_full_btree_append(
    log: &[u8], uuid: &[u8; 16], home_sector: u64, image: &[u8],
) -> Result<RecoveryAppend, Error> {
    if image.len() != RECOVERY_BUFFER_BYTES {
        return Err(Error::Unsupported);
    }
    let LogState::NeedsReplay { head, tail } = discover(log, uuid)? else {
        return Err(Error::Unsupported);
    };
    let blocks = log.len() / BASIC_BLOCK;
    let end = head.checked_add(1 + RECOVERY_PAYLOAD_SECTORS).ok_or(Error::Corrupt)?;
    if head <= tail || block_cycle(log, 0)? != 1 || block_cycle(log, head)? != 0
        || end.checked_add(2).is_none_or(|checkpoint_end| checkpoint_end >= blocks)
    {
        return Err(Error::Unsupported);
    }
    for block in 0..head {
        if block_cycle(log, block)? != 1 {
            return Err(Error::Unsupported);
        }
    }
    let records = replay_records(log, uuid, head, tail)?;
    let previous = records.last().ok_or(Error::Corrupt)?;
    let previous_header = (previous.lsn as u32 as usize) * BASIC_BLOCK;
    if records.iter().any(|record| record.lsn >> 32 != 1) || previous.tail_lsn >> 32 != 1
        || be32(log, previous_header + 8)? != 2
        || be32(log, previous_header + 320)? != 32768
    {
        return Err(Error::Unsupported);
    }
    for transaction in assemble_transactions(&records)? {
        for item in transaction.items {
            if item.regions[0].starts_with(&0x123cu16.to_le_bytes()) {
                let buffer = decode_buffer_item(&item)?;
                if buffer.block == home_sector && buffer.bytes == RECOVERY_BUFFER_BYTES
                    && matches!(buffer.action, BufferAction::Update { chunks, .. }
                        if chunks.iter().map(|chunk| chunk.data.len()).sum::<usize>() == buffer.bytes)
                {
                    return Err(Error::Unsupported);
                }
            }
        }
    }
    let mut active_ids = BTreeSet::new();
    for record in &records {
        for operation in record.operations()? {
            active_ids.insert(operation.transaction);
        }
    }
    let transaction = (1..=u32::MAX).find(|id| !active_ids.contains(id)).ok_or(Error::Unsupported)?;
    let mut trans_header = [0; 16];
    trans_header[0..4].copy_from_slice(&0x5452_414eu32.to_le_bytes());
    trans_header[4..8].copy_from_slice(&40u32.to_le_bytes());
    trans_header[8..12].copy_from_slice(&transaction.to_le_bytes());
    trans_header[12..16].copy_from_slice(&1u32.to_le_bytes());
    let mut buffer_format = [0; 24];
    buffer_format[..2].copy_from_slice(&0x123cu16.to_le_bytes());
    buffer_format[2..4].copy_from_slice(&2u16.to_le_bytes());
    buffer_format[4..6].copy_from_slice(&(4u16 << 11).to_le_bytes());
    buffer_format[6..8].copy_from_slice(&8u16.to_le_bytes());
    buffer_format[8..16].copy_from_slice(&home_sector.to_le_bytes());
    buffer_format[16..20].copy_from_slice(&1u32.to_le_bytes());
    buffer_format[20..24].copy_from_slice(&u32::MAX.to_le_bytes());

    let operations = [
        (1, &[][..]),
        (0, trans_header.as_slice()),
        (0, buffer_format.as_slice()),
        (0, image),
        (2, &[][..]),
    ];
    let mut data = Vec::with_capacity(RECOVERY_PAYLOAD_SECTORS * BASIC_BLOCK);
    for (flags, region) in operations {
        data.extend_from_slice(&transaction.to_be_bytes());
        let length = u32::try_from(region.len()).map_err(|_| Error::Corrupt)?;
        data.extend_from_slice(&length.to_be_bytes());
        data.extend_from_slice(&[0x69, flags, 0, 0]);
        data.extend_from_slice(region);
    }
    data.resize(RECOVERY_PAYLOAD_SECTORS * BASIC_BLOCK, 0);

    let head_block = u32::try_from(head).map_err(|_| Error::Unsupported)?;
    let mut header = [0; BASIC_BLOCK];
    header[..4].copy_from_slice(&MAGIC.to_be_bytes());
    header[4..8].copy_from_slice(&1u32.to_be_bytes());
    header[8..12].copy_from_slice(&2u32.to_be_bytes());
    let payload_bytes = u32::try_from(data.len()).map_err(|_| Error::Corrupt)?;
    header[12..16].copy_from_slice(&payload_bytes.to_be_bytes());
    header[16..24].copy_from_slice(&((1u64 << 32) | u64::from(head_block)).to_be_bytes());
    header[24..32].copy_from_slice(&previous.tail_lsn.to_be_bytes());
    header[36..40].copy_from_slice(&(previous.lsn as u32).to_be_bytes());
    header[40..44].copy_from_slice(&5u32.to_be_bytes());
    header[300..304].copy_from_slice(&1u32.to_be_bytes());
    header[304..320].copy_from_slice(uuid);
    header[320..324].copy_from_slice(&32768u32.to_be_bytes());
    let mut payload = data.as_chunks::<BASIC_BLOCK>().0.to_vec();
    for (index, sector) in payload.iter_mut().enumerate() {
        let saved = 44 + index * 4;
        header[saved..saved + 4].copy_from_slice(&sector[..4]);
        sector[..4].copy_from_slice(&1u32.to_be_bytes());
        let prior = head + index + 1;
        if block_cycle(log, prior)? != 0 && log[prior * BASIC_BLOCK..(prior + 1) * BASIC_BLOCK] != *sector {
            return Err(Error::Unsupported);
        }
    }
    for block in end..blocks {
        if block_cycle(log, block)? != 0 {
            return Err(Error::Unsupported);
        }
    }
    let checksum = record_checksum(&header, payload.as_flattened(), 328);
    header[32..36].copy_from_slice(&checksum.to_le_bytes());
    Ok(RecoveryAppend { head, header, payload })
}

pub(crate) fn prepare_clean_checkpoint(log: &[u8], uuid: &[u8; 16]) -> Result<Option<EncodedRecord>, Error> {
    let LogState::NeedsReplay { head, .. } = discover(log, uuid)? else { return Ok(None); };
    let head = head_after(log, head)?;
    encode_unmount_record(log.len() / BASIC_BLOCK, head, head.lsn(), uuid).map(Some)
}

/// Converts log block numbers to device offsets.
pub(crate) fn device_sectors(log_offset: u64, blocks: Vec<(usize, [u8; BASIC_BLOCK])>) -> Vec<(u64, [u8; BASIC_BLOCK])> {
    blocks.into_iter().map(|(block, bytes)| (log_offset + (block * BASIC_BLOCK) as u64, bytes)).collect()
}

/// The location and cycle of the next record in a log.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LogHead {
    pub(crate) block: usize,
    pub(crate) cycle: u32,
    pub(crate) previous: usize,
}

impl LogHead {
    pub(crate) fn lsn(self) -> u64 { (u64::from(self.cycle) << 32) | self.block as u64 }
}

/// One operation header and its region in an encoded record.
pub(crate) struct LogOperation<'a> {
    pub(crate) transaction: u32,
    pub(crate) client: u8,
    pub(crate) flags: u8,
    pub(crate) region: &'a [u8],
}

/// The basic blocks of an encoded record and the head that follows it.
#[derive(Debug)]
pub(crate) struct EncodedRecord {
    pub(crate) sectors: Vec<(usize, [u8; BASIC_BLOCK])>,
    pub(crate) next: LogHead,
}

fn next_cycle(cycle: u32) -> u32 {
    let next = cycle.wrapping_add(1);
    if next == MAGIC { next.wrapping_add(1) } else { next }
}

fn previous_cycle(cycle: u32) -> u32 {
    let previous = cycle.wrapping_sub(1);
    if previous == MAGIC { previous.wrapping_sub(1) } else { previous }
}

/// Returns the position of the next record in a log whose head [`discover`] found.
pub(crate) fn head_after(log: &[u8], head: usize) -> Result<LogHead, Error> {
    let previous = previous_header(log, head, MAX_RECORD_BLOCKS)?;
    let mut cycle = block_cycle(log, previous)?;
    if head <= previous { cycle = next_cycle(cycle); }
    if cycle == 0 { return Err(Error::Unsupported); }
    Ok(LogHead { block: head, cycle, previous })
}

/// Prepares sectors that take the place of torn records after `head`.
///
/// Log discovery relies on every block after the head holding the previous
/// cycle. Without that, it would find the head after the leftover blocks and
/// drop the records written over the start of them. The sectors can become
/// durable in any order, because discovery finds the same head throughout.
pub(crate) fn stale_sectors(log: &[u8], head: LogHead) -> Result<Vec<(usize, [u8; BASIC_BLOCK])>, Error> {
    let blocks = log.len() / BASIC_BLOCK;
    let mut sectors = Vec::new();
    for position in head.block..head.block + blocks.min(MAX_RECORDS_IN_FLIGHT * MAX_RECORD_BLOCKS) {
        let (cycle, previous) = if position < blocks {
            (head.cycle, previous_cycle(head.cycle))
        } else {
            (next_cycle(head.cycle), head.cycle)
        };
        let block = position % blocks;
        if block_cycle(log, block)? == cycle {
            let mut sector = [0; BASIC_BLOCK];
            sector[..4].copy_from_slice(&previous.to_be_bytes());
            sectors.push((block, sector));
        }
    }
    Ok(sectors)
}

/// Encodes a v2 record with a single header at `head`, splitting it at the log end.
///
/// Basic blocks past the physical end carry the next cycle, as recovery
/// expects of a record that wraps.
pub(crate) fn encode_record(
    blocks: usize, head: LogHead, tail_lsn: u64, uuid: &[u8; 16], operations: &[LogOperation<'_>],
) -> Result<EncodedRecord, Error> {
    let mut data = Vec::new();
    for operation in operations {
        let length = u32::try_from(operation.region.len()).map_err(|_| Error::Unsupported)?;
        if length % 4 != 0 { return Err(Error::Corrupt); }
        data.extend_from_slice(&operation.transaction.to_be_bytes());
        data.extend_from_slice(&length.to_be_bytes());
        data.extend_from_slice(&[operation.client, operation.flags, 0, 0]);
        data.extend_from_slice(operation.region);
    }
    let size = data.len().max(1).next_multiple_of(BASIC_BLOCK);
    let data_blocks = size / BASIC_BLOCK;
    let wrapped = next_cycle(head.cycle);
    let previous = u32::try_from(head.previous).map_err(|_| Error::Corrupt)?;
    let operation_count = u32::try_from(operations.len()).map_err(|_| Error::Unsupported)?;
    if data_blocks > CYCLE_DATA_BLOCKS || data_blocks + 1 > blocks || head.block >= blocks || head.previous >= blocks
        || matches!(head.cycle, 0 | MAGIC) || wrapped == 0 || matches!((tail_lsn >> 32) as u32, 0 | MAGIC)
        || tail_lsn as u32 as usize >= blocks {
        return Err(Error::Unsupported);
    }
    data.resize(size, 0);
    let lsn = head.lsn();
    let mut header = [0; BASIC_BLOCK];
    header[0..4].copy_from_slice(&MAGIC.to_be_bytes());
    header[4..8].copy_from_slice(&head.cycle.to_be_bytes());
    header[8..12].copy_from_slice(&2u32.to_be_bytes());
    header[12..16].copy_from_slice(&(size as u32).to_be_bytes());
    header[16..24].copy_from_slice(&lsn.to_be_bytes());
    header[24..32].copy_from_slice(&tail_lsn.to_be_bytes());
    header[36..40].copy_from_slice(&previous.to_be_bytes());
    header[40..44].copy_from_slice(&operation_count.to_be_bytes());
    header[300..304].copy_from_slice(&1u32.to_be_bytes());
    header[304..320].copy_from_slice(uuid);
    header[320..324].copy_from_slice(&((CYCLE_DATA_BLOCKS * BASIC_BLOCK) as u32).to_be_bytes());
    for (index, block) in data.as_chunks_mut::<BASIC_BLOCK>().0.iter_mut().enumerate() {
        header[44 + index * 4..48 + index * 4].copy_from_slice(&block[..4]);
        let cycle = if head.block + 1 + index >= blocks { wrapped } else { head.cycle };
        block[..4].copy_from_slice(&cycle.to_be_bytes());
    }
    let checksum = record_checksum(&header, &data, 328);
    header[32..36].copy_from_slice(&checksum.to_le_bytes());
    let mut sectors = vec![(head.block, header)];
    for (index, block) in data.as_chunks::<BASIC_BLOCK>().0.iter().enumerate() {
        sectors.push(((head.block + 1 + index) % blocks, *block));
    }
    let end = head.block + 1 + data_blocks;
    let next = LogHead { block: end % blocks, cycle: if end >= blocks { wrapped } else { head.cycle }, previous: head.block };
    Ok(EncodedRecord { sectors, next })
}

/// Encodes one transaction as consecutive records that each hold whole operations.
///
/// The records must become durable in order. Until the last one is, recovery
/// finds a transaction without a commit and drops it.
pub(crate) fn encode_transaction(
    blocks: usize, head: LogHead, uuid: &[u8; 16], operations: &[LogOperation<'_>],
) -> Result<Vec<EncodedRecord>, Error> {
    let mut records: Vec<EncodedRecord> = Vec::new();
    let mut rest = operations;
    let mut used = 0;
    while !rest.is_empty() {
        let mut bytes = 0;
        let fitting = rest.iter().take_while(|operation| {
            bytes += OPERATION_HEADER + operation.region.len();
            bytes <= CYCLE_DATA_BLOCKS * BASIC_BLOCK
        }).count();
        let (now, later) = rest.split_at(fitting);
        if now.is_empty() { return Err(Error::Unsupported); }
        let record = encode_record(blocks, records.last().map_or(head, |record| record.next), head.lsn(), uuid, now)?;
        used += record.sectors.len();
        // Records must not overwrite the start of their own transaction.
        if used > blocks { return Err(Error::Unsupported); }
        records.push(record);
        rest = later;
    }
    Ok(records)
}

/// Encodes the record that marks the log clean at `head`.
pub(crate) fn encode_unmount_record(
    blocks: usize, head: LogHead, tail_lsn: u64, uuid: &[u8; 16],
) -> Result<EncodedRecord, Error> {
    let unmount = LogOperation { transaction: 0, client: 0xaa, flags: 0x20, region: &[0x6e, 0x55, 0, 0, 0, 0, 0, 0] };
    encode_record(blocks, head, tail_lsn, uuid, &[unmount])
}

fn circular_bytes(log: &[u8], offset: usize, size: usize) -> Result<Vec<u8>, Error> {
    if offset >= log.len() || size > log.len() { return Err(Error::Corrupt); }
    let first = size.min(log.len() - offset);
    let mut bytes = vec![0; size];
    bytes[..first].copy_from_slice(&log[offset..offset + first]);
    bytes[first..].copy_from_slice(&log[..size - first]);
    Ok(bytes)
}

fn record_checksum(headers: &[u8], data: &[u8], header_size: usize) -> u32 {
    let mut crc = crate::crc32c(0, &headers[..32]);
    crc = crate::crc32c(crc, &[0; 4]);
    crc = crate::crc32c(crc, &headers[36..header_size]);
    for header in 1..data.len().div_ceil(CYCLE_DATA_BLOCKS * BASIC_BLOCK) {
        let offset = header * BASIC_BLOCK;
        crc = crate::crc32c(crc, &headers[offset..offset + 260]);
    }
    crate::crc32c(crc, data)
}

#[cfg(test)]
mod tests {
    extern crate std;

    use crate::recovery::validate_recovery_state;
    use super::*;
    use alloc::vec;

    fn record(payload_len: usize, header_blocks: usize) -> Vec<u8> {
        let mut log = vec![0; (header_blocks + payload_len / 512 + 2) * 512];
        log[0..4].copy_from_slice(&MAGIC.to_be_bytes());
        log[4..8].copy_from_slice(&1u32.to_be_bytes());
        log[8..12].copy_from_slice(&2u32.to_be_bytes());
        log[12..16].copy_from_slice(&(payload_len as u32).to_be_bytes());
        log[16..24].copy_from_slice(&(1u64 << 32).to_be_bytes());
        log[24..32].copy_from_slice(&(1u64 << 32).to_be_bytes());
        log[40..44].copy_from_slice(&1u32.to_be_bytes());
        log[300..304].copy_from_slice(&1u32.to_be_bytes());
        log[304..320].copy_from_slice(&[1; 16]);
        log[320..324].copy_from_slice(&((header_blocks * 32768) as u32).to_be_bytes());
        for block in 0..payload_len / 512 {
            let header = if block < 64 { 44 + block * 4 } else { (block / 64) * 512 + 4 + (block % 64) * 4 };
            log[header..header + 4].copy_from_slice(&(block as u32 + 7).to_be_bytes());
            let start = (header_blocks + block) * 512;
            log[start..start + 4].copy_from_slice(&1u32.to_be_bytes());
        }
        for header in 1..header_blocks {
            log[header * 512..header * 512 + 4].copy_from_slice(&1u32.to_be_bytes());
        }
        let sum = record_checksum(&log[..header_blocks * 512], &log[header_blocks * 512..(header_blocks * 512 + payload_len)], 328);
        log[32..36].copy_from_slice(&sum.to_le_bytes());
        log
    }

    /// Returns a log whose blocks before `head` carry `cycle` and the others the cycle before it.
    fn used_log(blocks: usize, head: usize, cycle: u32) -> Vec<u8> {
        let mut log = vec![0; blocks * 512];
        for (block, bytes) in log.as_chunks_mut::<512>().0.iter_mut().enumerate() {
            let stamp = if block < head { cycle } else { previous_cycle(cycle) };
            bytes[..4].copy_from_slice(&stamp.to_be_bytes());
        }
        log
    }

    /// Writes a record at `head` as Linux does: it stamps the blocks past the log end with the next
    /// cycle, extended headers too, and then takes the checksum.
    fn place(log: &mut [u8], mut source: Vec<u8>, head: LogHead, tail_lsn: u64) -> LogHead {
        let blocks = log.len() / 512;
        let header_blocks = be32(&source, 320).unwrap() as usize / 32768;
        let length = header_blocks + be32(&source, 12).unwrap() as usize / 512;
        source.truncate(length * 512);
        source[4..8].copy_from_slice(&head.cycle.to_be_bytes());
        source[16..24].copy_from_slice(&head.lsn().to_be_bytes());
        source[24..32].copy_from_slice(&tail_lsn.to_be_bytes());
        source[36..40].copy_from_slice(&(head.previous as u32).to_be_bytes());
        for index in 1..length {
            let cycle = if head.block + index < blocks { head.cycle } else { next_cycle(head.cycle) };
            source[index * 512..index * 512 + 4].copy_from_slice(&cycle.to_be_bytes());
        }
        source[32..36].fill(0);
        let sum = record_checksum(&source[..header_blocks * 512], &source[header_blocks * 512..], 328);
        source[32..36].copy_from_slice(&sum.to_le_bytes());
        for (index, bytes) in source.as_chunks::<512>().0.iter().enumerate() {
            let block = (head.block + index) % blocks;
            log[block * 512..(block + 1) * 512].copy_from_slice(bytes);
        }
        let end = head.block + length;
        let cycle = if end < blocks { head.cycle } else { next_cycle(head.cycle) };
        LogHead { block: end % blocks, cycle, previous: head.block }
    }

    struct GuardFixture {
        file: std::sync::Mutex<std::fs::File>,
        patches: BTreeMap<u64, Vec<u8>>,
    }

    impl crate::BlockReader for GuardFixture {
        fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
            use std::io::{Read, Seek, SeekFrom};
            if let Some(bytes) = self.patches.get(&offset) {
                return (bytes.len() == len).then(|| bytes.clone());
            }
            let mut file = self.file.lock().ok()?;
            file.seek(SeekFrom::Start(offset)).ok()?;
            let mut bytes = vec![0; len];
            file.read_exact(&mut bytes).ok()?;
            Some(bytes)
        }
    }

    fn guard_fixture() -> GuardFixture {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/xfs/clean.xfs");
        GuardFixture { file: std::sync::Mutex::new(std::fs::File::open(path).unwrap()), patches: BTreeMap::new() }
    }

    #[test]
    fn rejects_reserved_log_cycle_in_allocation_group() {
        let sb = clean_superblock();
        let reader = guard_fixture();
        let size = usize::from(sb.sector_size);
        let mut agf = crate::BlockReader::read_at(&reader, u64::from(sb.sector_size), size).unwrap();
        let agi = crate::BlockReader::read_at(&reader, u64::from(sb.sector_size) * 2, size).unwrap();
        let agfl = crate::BlockReader::read_at(&reader, u64::from(sb.sector_size) * 3, size).unwrap();
        agf[208..216].copy_from_slice(&(u64::from(MAGIC) << 32).to_be_bytes());
        agf[216..220].fill(0);
        let crc = crate::crc32c(0, &agf);
        agf[216..220].copy_from_slice(&crc.to_le_bytes());
        assert_eq!(sb.validate_ag(0, &agf, &agi, &agfl), Err(Error::Corrupt));
    }

    #[test]
    fn rejects_an_inode_in_the_wrong_list_of_deleted_files() {
        let sb = clean_superblock();
        let mut reader = guard_fixture();
        assert_eq!(validate_recovery_state(&sb, &reader), Ok(()));
        let offset = u64::from(sb.sector_size) * 2;
        let mut agi = crate::BlockReader::read_at(&reader, offset, usize::from(sb.sector_size)).unwrap();
        agi[40..44].copy_from_slice(&42u32.to_be_bytes());
        agi[312..316].fill(0);
        let crc = crate::crc32c(0, &agi);
        agi[312..316].copy_from_slice(&crc.to_le_bytes());
        reader.patches.insert(offset, agi);
        assert_eq!(validate_recovery_state(&sb, &reader), Err(Error::Corrupt));
    }

    #[test]
    fn rejects_refcount_tree_cycles() {
        let sb = clean_superblock();
        let mut reader = guard_fixture();
        let agf_offset = u64::from(sb.sector_size);
        let mut agf = crate::BlockReader::read_at(&reader, agf_offset, usize::from(sb.sector_size)).unwrap();
        let root = be32(&agf, 88).unwrap();
        agf[84..88].copy_from_slice(&2u32.to_be_bytes());
        agf[92..96].copy_from_slice(&2u32.to_be_bytes());
        agf[216..220].fill(0);
        let crc = crate::crc32c(0, &agf);
        agf[216..220].copy_from_slice(&crc.to_le_bytes());
        reader.patches.insert(agf_offset, agf);
        let offset = u64::from(root) * u64::from(sb.block_size);
        let mut tree = crate::BlockReader::read_at(&reader, offset, sb.block_size as usize).unwrap();
        tree[4..6].copy_from_slice(&1u16.to_be_bytes());
        tree[6..8].copy_from_slice(&1u16.to_be_bytes());
        tree[56..60].copy_from_slice(&0u32.to_be_bytes());
        let pointers = 56 + ((sb.block_size as usize - 56) / 8) * 4;
        tree[pointers..pointers + 4].copy_from_slice(&root.to_be_bytes());
        tree[52..56].fill(0);
        let crc = crate::crc32c(0, &tree);
        tree[52..56].copy_from_slice(&crc.to_le_bytes());
        reader.patches.insert(offset, tree);
        assert_eq!(validate_recovery_state(&sb, &reader), Err(Error::Corrupt));
    }

    #[test]
    fn rejects_refcount_tree_with_invalid_lsn() {
        let sb = clean_superblock();
        let mut reader = guard_fixture();
        let agf = crate::BlockReader::read_at(&reader, u64::from(sb.sector_size), usize::from(sb.sector_size)).unwrap();
        let root = be32(&agf, 88).unwrap();
        let offset = u64::from(root) * u64::from(sb.block_size);
        let mut tree = crate::BlockReader::read_at(&reader, offset, sb.block_size as usize).unwrap();
        tree[24..32].copy_from_slice(&1u64.to_be_bytes());
        tree[52..56].fill(0);
        let crc = crate::crc32c(0, &tree);
        tree[52..56].copy_from_slice(&crc.to_le_bytes());
        reader.patches.insert(offset, tree);
        assert_eq!(validate_recovery_state(&sb, &reader), Err(Error::Corrupt));
    }

    #[test]
    fn rejects_cow_staging_records_after_replay() {
        let sb = clean_superblock();
        let mut reader = guard_fixture();
        let agf = crate::BlockReader::read_at(&reader, u64::from(sb.sector_size), usize::from(sb.sector_size)).unwrap();
        let root = be32(&agf, 88).unwrap();
        let offset = u64::from(root) * u64::from(sb.block_size);
        let mut tree = crate::BlockReader::read_at(&reader, offset, sb.block_size as usize).unwrap();
        assert_eq!(crate::be16(&tree, 4).unwrap(), 0);
        tree[6..8].copy_from_slice(&1u16.to_be_bytes());
        tree[56..60].copy_from_slice(&0x80000001u32.to_be_bytes());
        tree[60..64].copy_from_slice(&1u32.to_be_bytes());
        tree[64..68].copy_from_slice(&1u32.to_be_bytes());
        tree[52..56].fill(0);
        let crc = crate::crc32c(0, &tree);
        tree[52..56].copy_from_slice(&crc.to_le_bytes());
        reader.patches.insert(offset, tree);
        assert_eq!(validate_recovery_state(&sb, &reader), Err(Error::Unsupported));
    }

    fn operations_record(operations: &[(u32, u8, &[u8])]) -> Record {
        let mut data = Vec::new();
        for (tid, flags, bytes) in operations {
            data.extend_from_slice(&tid.to_be_bytes());
            data.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            data.extend_from_slice(&[0x69, *flags, 0, 0]);
            data.extend_from_slice(bytes);
        }
        Record { lsn: 1 << 32, tail_lsn: 1 << 32, previous_block: 0,
            operation_count: operations.len() as u32, data }
    }

    fn intent_item(kind: u16, id: u64) -> LogItem {
        let mut region = vec![0; 16];
        region[..2].copy_from_slice(&kind.to_le_bytes());
        region[2..4].copy_from_slice(&1u16.to_le_bytes());
        region[8..16].copy_from_slice(&id.to_le_bytes());
        LogItem { regions: vec![region] }
    }

    #[test]
    fn refuses_unmatched_intents_before_recovery() {
        let intent = Transaction { lsn: 1, items: vec![intent_item(0x1240, 42)] };
        assert_eq!(ensure_completed_intents(&[intent]), Err(Error::Unsupported));
        let intent = Transaction { lsn: 1, items: vec![intent_item(0x1240, 42)] };
        let done = Transaction { lsn: 2, items: vec![intent_item(0x1241, 42)] };
        assert_eq!(ensure_completed_intents(&[intent, done]), Ok(()));
    }

    #[test]
    fn validates_completed_extent_item_layouts() {
        for kind in [0x1236, 0x1237] {
            for extent_size in [12, 16] {
                let mut item = intent_item(kind, 42);
                item.regions[0][4..8].copy_from_slice(&1u32.to_le_bytes());
                item.regions[0].resize(16 + extent_size, 0);
                assert_eq!(validate_extent_intent(&item), Ok(()));
                item.regions[0].pop();
                assert_eq!(validate_extent_intent(&item), Err(Error::Corrupt));
            }
        }
        assert_eq!(validate_extent_intent(&intent_item(0x1236, 42)), Err(Error::Corrupt));
    }

    #[test]
    fn refuses_wrong_intent_family_and_duplicate_identifiers() {
        let intent = Transaction { lsn: 1, items: vec![intent_item(0x1240, 42), intent_item(0x1243, 42)] };
        assert_eq!(ensure_completed_intents(&[intent]), Err(Error::Unsupported));
        let duplicate = Transaction { lsn: 1, items: vec![intent_item(0x1240, 42), intent_item(0x1240, 42)] };
        assert_eq!(ensure_completed_intents(&[duplicate]), Err(Error::Corrupt));
    }

    #[test]
    fn prepares_inode_core_and_preserves_unlinked_pointer() {
        extern crate std;
        use std::io::{Read, Seek, SeekFrom};
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/xfs/clean.xfs");
        let mut image = std::fs::File::open(path).unwrap();
        let mut first = vec![0; 512]; image.read_exact(&mut first).unwrap();
        let sb = crate::Superblock::decode(&first, crate::MountMode::ReadOnly).unwrap();
        let inode = sb.root_inode;
        let shift = u32::from(sb.inodes_per_block_log);
        let offset = sb.fsb_offset(inode >> shift).unwrap() + (inode & ((1u64 << shift) - 1)) * u64::from(sb.inode_size);
        image.seek(SeekFrom::Start(offset)).unwrap();
        let mut old = vec![0; usize::from(sb.inode_size)]; image.read_exact(&mut old).unwrap();
        let mut format = vec![0; 56];
        format[..2].copy_from_slice(&0x123bu16.to_le_bytes());
        format[2..4].copy_from_slice(&2u16.to_le_bytes());
        format[4..8].copy_from_slice(&1u32.to_le_bytes());
        format[16..24].copy_from_slice(&inode.to_le_bytes());
        format[40..48].copy_from_slice(&(offset / 512).to_le_bytes());
        format[48..52].copy_from_slice(&1u32.to_le_bytes());
        let mut core = vec![0; 176];
        core[..2].copy_from_slice(&0x494eu16.to_le_bytes());
        core[2..4].copy_from_slice(&0o100644u16.to_le_bytes());
        core[4] = 3; core[5] = 2;
        core[8..12].copy_from_slice(&1234u32.to_le_bytes());
        core[16..20].copy_from_slice(&1u32.to_le_bytes());
        core[32..40].copy_from_slice(&0x123456789u64.to_le_bytes());
        core[120..128].copy_from_slice(&8u64.to_le_bytes());
        core[152..160].copy_from_slice(&inode.to_le_bytes());
        core[160..176].copy_from_slice(&sb.uuid);
        let item = LogItem { regions: vec![format, core] };
        let result = prepare_inode_update(&sb, &item, &old, (1u64 << 32) | 7).unwrap();
        assert_eq!(&result[2..4], &0o100644u16.to_be_bytes());
        assert_eq!(&result[8..12], &1234u32.to_be_bytes());
        assert_eq!(&result[32..40], &0x123456789u64.to_be_bytes());
        assert_eq!(&result[96..100], &old[96..100]);
        assert_eq!(&result[112..120], &((1u64 << 32) | 7).to_be_bytes());
        crate::checksum(&result, 100).unwrap();
        assert_eq!(prepare_inode_update(&sb, &item, &result, (1u64 << 32) | 6).unwrap(), result);
        let invalid_lsn = (1u64 << 32) | u64::from(sb.log_blocks * (sb.block_size / 512));
        assert_eq!(prepare_inode_update(&sb, &item, &old, invalid_lsn), Err(Error::Corrupt));
        let mut core = item.regions[1].clone();
        core[16..20].fill(0);
        let deleted = LogItem { regions: vec![item.regions[0].clone(), core.clone()] };
        assert_eq!(be32(&prepare_inode_update(&sb, &deleted, &old, (1u64 << 32) | 8).unwrap(), 16), Ok(0));
        core[2..4].fill(0);
        let free = LogItem { regions: vec![item.regions[0].clone(), core] };
        // The inode still has its size and attributes.
        assert_eq!(prepare_inode_update(&sb, &free, &old, (1u64 << 32) | 8), Err(Error::Unsupported));
        let mut corrupt = result;
        corrupt[8] ^= 1;
        assert_eq!(prepare_inode_update(&sb, &item, &corrupt, (1u64 << 32) | 8), Err(Error::Corrupt));
    }

    #[test]
    fn refuses_an_inode_replay_without_valid_item_and_destination() {
        extern crate std;
        use std::io::Read;
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/xfs/clean.xfs");
        let mut image = std::fs::File::open(path).unwrap();
        let mut bytes = vec![0; 512];
        image.read_exact(&mut bytes).unwrap();
        let sb = crate::Superblock::decode(&bytes, crate::MountMode::ReadOnly).unwrap();
        let item = LogItem { regions: vec![] };
        assert_eq!(prepare_inode_update(&sb, &item, &bytes, 1 << 32), Err(Error::Corrupt));
    }

    #[test]
    fn decodes_inode_item_and_its_padded_data_fork() {
        let mut format = vec![0; 56];
        format[..2].copy_from_slice(&0x123bu16.to_le_bytes());
        format[2..4].copy_from_slice(&3u16.to_le_bytes());
        format[4..8].copy_from_slice(&3u32.to_le_bytes());
        format[10..12].copy_from_slice(&5u16.to_le_bytes());
        format[16..24].copy_from_slice(&128u64.to_le_bytes());
        format[40..48].copy_from_slice(&42u64.to_le_bytes());
        format[48..52].copy_from_slice(&8u32.to_le_bytes());
        format[52..56].copy_from_slice(&512u32.to_le_bytes());
        let mut core = vec![0; 176];
        core[..2].copy_from_slice(&0x494eu16.to_le_bytes());
        core[4] = 3;
        let item = LogItem { regions: vec![format, core, vec![1, 2, 3, 4, 5, 0, 0, 0]] };
        let inode = decode_inode_item(&item, 512).unwrap();
        assert_eq!((inode.inode, inode.block, inode.buffer_bytes, inode.offset), (128, 42, 4096, 512));
        assert_eq!(inode.data_fork, Some(LoggedFork::Local(&[1, 2, 3, 4, 5])));
        assert_eq!(inode.attribute_fork, None);
    }

    #[test]
    fn converts_and_validates_logged_inode_btree_roots() {
        let sb = clean_superblock();
        let mut root = vec![0; 88];
        root[..4].copy_from_slice(&0x424d4133u32.to_be_bytes());
        root[4..6].copy_from_slice(&1u16.to_be_bytes());
        root[6..8].copy_from_slice(&1u16.to_be_bytes());
        root[8..32].fill(0xff);
        root[40..56].copy_from_slice(&sb.uuid);
        root[56..64].copy_from_slice(&128u64.to_be_bytes());
        root[72..80].copy_from_slice(&7u64.to_be_bytes());
        root[80..88].copy_from_slice(&1u64.to_be_bytes());
        let mut fork = vec![0; 180];
        assert_eq!(replay_inode_btree(&sb, 128, &root, &mut fork), Ok(()));
        assert_eq!(be64(&fork, 4).unwrap(), 7);
        assert_eq!(be64(&fork, 4 + ((fork.len() - 4) / 16) * 8).unwrap(), 1);
        assert_eq!(replay_inode_btree(&sb, 129, &root, &mut fork), Err(Error::Corrupt));
        root[6..8].copy_from_slice(&2u16.to_be_bytes());
        assert_eq!(replay_inode_btree(&sb, 128, &root, &mut fork), Err(Error::Corrupt));
    }

    #[test]
    fn rejects_conflicting_inode_fork_formats() {
        let mut format = vec![0; 56];
        format[..2].copy_from_slice(&0x123bu16.to_le_bytes());
        format[2..4].copy_from_slice(&3u16.to_le_bytes());
        format[4..8].copy_from_slice(&7u32.to_le_bytes());
        format[48..52].copy_from_slice(&8u32.to_le_bytes());
        let item = LogItem { regions: vec![format, vec![0; 176], vec![0; 8]] };
        assert_eq!(decode_inode_item(&item, 512).unwrap_err(), Error::Corrupt);
    }

    fn buffer_item(block: u64, cancel: bool) -> LogItem {
        let mut format = vec![0; 24];
        format[..2].copy_from_slice(&0x123cu16.to_le_bytes());
        format[2..4].copy_from_slice(&(if cancel { 1u16 } else { 2u16 }).to_le_bytes());
        format[4..6].copy_from_slice(&(if cancel { 2u16 } else { 7u16 << 11 }).to_le_bytes());
        format[6..8].copy_from_slice(&1u16.to_le_bytes());
        format[8..16].copy_from_slice(&block.to_le_bytes());
        format[16..20].copy_from_slice(&1u32.to_le_bytes());
        format[20..24].copy_from_slice(&1u32.to_le_bytes());
        let mut regions = vec![format];
        if !cancel { regions.push(vec![0; 128]); }
        LogItem { regions }
    }

    #[test]
    fn cancels_earlier_buffers_and_allows_updates_after_last_cancel() {
        let transactions = vec![
            Transaction { lsn: 1, items: vec![buffer_item(2, false)] },
            Transaction { lsn: 2, items: vec![buffer_item(2, true), buffer_item(2, false)] },
            Transaction { lsn: 3, items: vec![buffer_item(2, false)] },
        ];
        assert_eq!(buffer_cancellations(&transactions, &clean_superblock()).unwrap(), vec![
            vec![ReplayDisposition::Cancelled],
            vec![ReplayDisposition::Cancellation, ReplayDisposition::Cancelled],
            vec![ReplayDisposition::Apply],
        ]);
    }

    fn clean_superblock() -> crate::Superblock {
        extern crate std;
        use std::io::Read;
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/xfs/clean.xfs");
        let mut image = std::fs::File::open(path).unwrap();
        let mut first = vec![0; 512]; image.read_exact(&mut first).unwrap();
        crate::Superblock::decode(&first, crate::MountMode::ReadOnly).unwrap()
    }

    #[test]
    fn prepares_new_bmap_buffer_only_with_valid_logged_identity() {
        let sb = clean_superblock();
        let mut format = vec![0; 24];
        format[..2].copy_from_slice(&0x123cu16.to_le_bytes());
        format[2..4].copy_from_slice(&2u16.to_le_bytes());
        format[4..6].copy_from_slice(&(4u16 << 11).to_le_bytes());
        format[6..8].copy_from_slice(&8u16.to_le_bytes());
        format[8..16].copy_from_slice(&408u64.to_le_bytes());
        format[16..20].copy_from_slice(&1u32.to_le_bytes());
        format[20..24].copy_from_slice(&1u32.to_le_bytes());
        let mut data = vec![0; 128];
        data[..4].copy_from_slice(&0x424d4133u32.to_be_bytes());
        data[6..8].copy_from_slice(&1u16.to_be_bytes());
        data[8..24].fill(0xff);
        data[24..32].copy_from_slice(&408u64.to_be_bytes());
        data[40..56].copy_from_slice(&sb.uuid);
        data[56..64].copy_from_slice(&137u64.to_be_bytes());
        let item = LogItem { regions: vec![format, data] };
        let old = vec![0; 4096];
        let update = prepare_buffer_update(&sb, &item, &old, (1u64 << 32) | 8).unwrap();
        assert_eq!(crate::checksum(&update, 64), Ok(()));
        let mut corrupt = update.clone();
        corrupt[128] ^= 1;
        assert_eq!(prepare_buffer_update(&sb, &item, &corrupt, (1u64 << 32) | 8), Err(Error::Corrupt));
        let mut wrong = item;
        wrong.regions[1][24..32].copy_from_slice(&409u64.to_be_bytes());
        assert_eq!(prepare_buffer_update(&sb, &wrong, &old, (1u64 << 32) | 8), Err(Error::Corrupt));
    }

    #[test]
    fn cancels_inode_creation_when_any_cluster_was_cancelled() {
        let sb = clean_superblock();
        let mut format = vec![0; 28];
        format[..2].copy_from_slice(&0x123fu16.to_le_bytes());
        format[2..4].copy_from_slice(&1u16.to_le_bytes());
        format[8..12].copy_from_slice(&1024u32.to_be_bytes());
        format[12..16].copy_from_slice(&64u32.to_be_bytes());
        format[16..20].copy_from_slice(&512u32.to_be_bytes());
        format[20..24].copy_from_slice(&8u32.to_be_bytes());
        let creation = LogItem { regions: vec![format] };
        let mut cancel = buffer_item(1024 * 8, true);
        cancel.regions[0][6..8].copy_from_slice(&32u16.to_le_bytes());
        let transactions = vec![Transaction { lsn: 1, items: vec![creation, cancel] }];
        assert_eq!(buffer_cancellations(&transactions, &sb).unwrap(), vec![
            vec![ReplayDisposition::Cancelled, ReplayDisposition::Cancellation],
        ]);
    }

    #[test]
    fn prepares_initialized_inode_clusters() {
        let sb = clean_superblock();
        let mut format = vec![0; 28];
        format[..2].copy_from_slice(&0x123fu16.to_le_bytes());
        format[2..4].copy_from_slice(&1u16.to_le_bytes());
        format[8..12].copy_from_slice(&1024u32.to_be_bytes());
        format[12..16].copy_from_slice(&64u32.to_be_bytes());
        format[16..20].copy_from_slice(&512u32.to_be_bytes());
        format[20..24].copy_from_slice(&8u32.to_be_bytes());
        format[24..28].copy_from_slice(&77u32.to_be_bytes());
        let item = LogItem { regions: vec![format] };
        let writes = prepare_inode_creation(&sb, &item).unwrap();
        assert_eq!(writes.len(), 2);
        assert_eq!(writes[0].offset, 1024 * 4096);
        assert_eq!(writes[0].data.len(), 4 * 4096);
        for (index, bytes) in writes.iter().flat_map(|write| write.data.as_chunks::<512>().0).enumerate() {
            assert_eq!(crate::be16(bytes, 0).unwrap(), 0x494e);
            assert_eq!(bytes[4], 3);
            assert_eq!(be32(bytes, 92).unwrap(), 77);
            assert_eq!(be32(bytes, 96).unwrap(), u32::MAX);
            assert_eq!(be64(bytes, 152).unwrap(), 1024 * 8 + index as u64);
            assert_eq!(&bytes[160..176], sb.uuid.as_slice());
            crate::checksum(bytes, 100).unwrap();
        }
    }

    #[test]
    fn rejects_inode_creation_overlapping_the_log() {
        let sb = clean_superblock();
        let mut format = vec![0; 28];
        format[..2].copy_from_slice(&0x123fu16.to_le_bytes());
        format[2..4].copy_from_slice(&1u16.to_le_bytes());
        format[4..8].copy_from_slice(&((sb.log_start >> sb.ag_block_log) as u32).to_be_bytes());
        format[8..12].copy_from_slice(&((sb.log_start & ((1u64 << sb.ag_block_log) - 1)) as u32).to_be_bytes());
        format[12..16].copy_from_slice(&64u32.to_be_bytes());
        format[16..20].copy_from_slice(&512u32.to_be_bytes());
        format[20..24].copy_from_slice(&8u32.to_be_bytes());
        let item = LogItem { regions: vec![format] };
        let transactions = vec![Transaction { lsn: 1, items: vec![item] }];
        assert_eq!(buffer_cancellations(&transactions, &sb), Err(Error::Corrupt));
    }

    #[test]
    fn cancels_inode_items_in_the_same_buffer() {
        let mut format = vec![0; 56];
        format[..2].copy_from_slice(&0x123bu16.to_le_bytes());
        format[2..4].copy_from_slice(&2u16.to_le_bytes());
        format[4..8].copy_from_slice(&1u32.to_le_bytes());
        format[16..24].copy_from_slice(&128u64.to_le_bytes());
        format[40..48].copy_from_slice(&2u64.to_le_bytes());
        format[48..52].copy_from_slice(&1u32.to_le_bytes());
        let mut core = vec![0; 176];
        core[..2].copy_from_slice(&0x494eu16.to_le_bytes());
        core[4] = 3;
        let inode = LogItem { regions: vec![format, core] };
        let transactions = vec![Transaction { lsn: 1, items: vec![buffer_item(2, true), inode] }];
        assert_eq!(buffer_cancellations(&transactions, &clean_superblock()).unwrap(), vec![
            vec![ReplayDisposition::Cancellation, ReplayDisposition::Cancelled],
        ]);
    }

    #[test]
    fn retains_cancellation_until_all_matching_records_are_consumed() {
        let transactions = vec![
            Transaction { lsn: 1, items: vec![buffer_item(2, true)] },
            Transaction { lsn: 2, items: vec![buffer_item(2, false), buffer_item(2, true)] },
            Transaction { lsn: 3, items: vec![buffer_item(2, false), buffer_item(3, false)] },
        ];
        assert_eq!(buffer_cancellations(&transactions, &clean_superblock()).unwrap(), vec![
            vec![ReplayDisposition::Cancellation],
            vec![ReplayDisposition::Cancelled, ReplayDisposition::Cancellation],
            vec![ReplayDisposition::Apply, ReplayDisposition::Apply],
        ]);
    }

    #[test]
    fn prepares_a_checksummed_allocation_group_buffer() {
        extern crate std;
        use std::io::{Read, Seek, SeekFrom};
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/xfs/clean.xfs");
        let mut image = std::fs::File::open(path).unwrap();
        let mut first = vec![0; 512]; image.read_exact(&mut first).unwrap();
        let sb = crate::Superblock::decode(&first, crate::MountMode::ReadOnly).unwrap();
        image.seek(SeekFrom::Start(u64::from(sb.sector_size) * 2)).unwrap();
        let mut old = vec![0; usize::from(sb.sector_size)]; image.read_exact(&mut old).unwrap();
        let mut format = vec![0; 24];
        format[..2].copy_from_slice(&0x123cu16.to_le_bytes());
        format[2..4].copy_from_slice(&2u16.to_le_bytes());
        format[4..6].copy_from_slice(&(7u16 << 11).to_le_bytes());
        format[6..8].copy_from_slice(&(sb.sector_size / 512).to_le_bytes());
        format[8..16].copy_from_slice(&(u64::from(sb.sector_size) * 2 / 512).to_le_bytes());
        format[16..20].copy_from_slice(&1u32.to_le_bytes());
        format[20..24].copy_from_slice(&1u32.to_le_bytes());
        let mut data = old[..128].to_vec();
        let count = be32(&data, 16).unwrap() + 1;
        data[16..20].copy_from_slice(&count.to_be_bytes());
        let item = LogItem { regions: vec![format, data] };
        let output = prepare_buffer_update(&sb, &item, &old, (1u64 << 32) | 9).unwrap();
        assert_eq!(be32(&output, 16).unwrap(), count);
        assert_eq!(be64(&output, 320).unwrap(), (1u64 << 32) | 9);
        crate::checksum(&output, 312).unwrap();
        assert_eq!(prepare_buffer_update(&sb, &item, &output, (1u64 << 32) | 8).unwrap(), output);
        let mut second = item.regions[1].clone();
        second[16..20].copy_from_slice(&(count + 1).to_be_bytes());
        let next = LogItem { regions: vec![item.regions[0].clone(), second] };
        let output = prepare_buffer_update(&sb, &next, &output, (1u64 << 32) | 9).unwrap();
        assert_eq!(be32(&output, 16).unwrap(), count + 1);
    }

    #[test]
    fn decodes_buffer_dirty_chunks_and_cancellation() {
        let mut format = vec![0; 24];
        format[..2].copy_from_slice(&0x123cu16.to_le_bytes());
        format[2..4].copy_from_slice(&3u16.to_le_bytes());
        format[6..8].copy_from_slice(&8u16.to_le_bytes());
        format[8..16].copy_from_slice(&42u64.to_le_bytes());
        format[16..20].copy_from_slice(&1u32.to_le_bytes());
        format[20..24].copy_from_slice(&5u32.to_le_bytes());
        let item = LogItem { regions: vec![format.clone(), vec![1; 128], vec![2; 128]] };
        let buffer = decode_buffer_item(&item).unwrap();
        assert_eq!(buffer.block, 42);
        assert_eq!(buffer.bytes, 4096);
        let BufferAction::Update { chunks, .. } = buffer.action else { panic!("expected update"); };
        assert_eq!(chunks.iter().map(|chunk| chunk.offset).collect::<Vec<_>>(), vec![0, 256]);
        format[2..4].copy_from_slice(&1u16.to_le_bytes());
        format[4..6].copy_from_slice(&2u16.to_le_bytes());
        let cancel_item = LogItem { regions: vec![format] };
        let cancelled = decode_buffer_item(&cancel_item).unwrap();
        assert_eq!(cancelled.action, BufferAction::Cancel);
    }

    #[test]
    fn rejects_buffer_chunks_outside_the_logged_buffer() {
        let mut format = vec![0; 24];
        format[..2].copy_from_slice(&0x123cu16.to_le_bytes());
        format[2..4].copy_from_slice(&2u16.to_le_bytes());
        format[6..8].copy_from_slice(&1u16.to_le_bytes());
        format[16..20].copy_from_slice(&1u32.to_le_bytes());
        format[20..24].copy_from_slice(&16u32.to_le_bytes());
        let item = LogItem { regions: vec![format, vec![1; 128]] };
        assert_eq!(decode_buffer_item(&item).unwrap_err(), Error::Corrupt);
    }

    #[test]
    fn reads_committed_transaction_from_a_log() {
        let header = [0x4e, 0x41, 0x52, 0x54, 40, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0];
        let operations = operations_record(&[(7, 1, &[]), (7, 0, &header),
            (7, 0, &[0x3c, 0x12, 1, 0]), (7, 2, &[])]);
        let mut log = record(512, 1);
        log[40..44].copy_from_slice(&4u32.to_be_bytes());
        log[44..48].copy_from_slice(&operations.data[..4]);
        log[516..512 + operations.data.len()].copy_from_slice(&operations.data[4..]);
        let crc = record_checksum(&log[..512], &log[512..1024], 328);
        log[32..36].copy_from_slice(&crc.to_le_bytes());
        let result = transactions(&log, &[1; 16]).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].items[0].regions, vec![vec![0x3c, 0x12, 1, 0]]);
    }

    #[test]
    fn assembles_committed_transaction_across_records() {
        let header = [0x4e, 0x41, 0x52, 0x54, 40, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0];
        let first = operations_record(&[(7, 1, &[]), (7, 4, &header[..8])]);
        let second = operations_record(&[(7, 0x0c, &[]), (7, 0x18, &header[8..]), (7, 0, &[0x3c, 0x12, 2, 0]),
            (7, 4, &[1, 2]), (7, 0x18, &[3, 4]), (7, 2, &[])]);
        let result = assemble_transactions(&[first, second]).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].items[0].regions, vec![vec![0x3c, 0x12, 2, 0], vec![1, 2, 3, 4]]);
    }

    #[test]
    fn ignores_uncommitted_transaction_and_rejects_incomplete_commits() {
        let header = [0x4e, 0x41, 0x52, 0x54, 40, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0];
        let pending = operations_record(&[(7, 1, &[]), (7, 0, &header), (7, 0, &[0x3c, 0x12, 2, 0])]);
        assert!(assemble_transactions(&[pending]).unwrap().is_empty());
        let incomplete = operations_record(&[(7, 1, &[]), (7, 0, &header), (7, 0, &[0x3c, 0x12, 2, 0]), (7, 2, &[])]);
        assert_eq!(assemble_transactions(&[incomplete]).unwrap_err(), Error::Corrupt);
    }

    #[test]
    fn rejects_operation_payload_crossing_record_boundary() {
        let record = Record { lsn: 1 << 32, tail_lsn: 1 << 32, previous_block: 0,
            operation_count: 1, data: vec![0, 0, 0, 1, 0, 0, 2, 0, 0x69, 0, 0, 0] };
        assert_eq!(record.operations(), Err(Error::Corrupt));
    }

    #[test]
    fn decodes_operation_headers_and_payload() {
        let record = Record { lsn: 1 << 32, tail_lsn: 1 << 32, previous_block: 0,
            operation_count: 1, data: vec![0, 0, 0, 7, 0, 0, 0, 4, 0x69, 2, 0, 0, 1, 2, 3, 4] };
        assert_eq!(record.operations().unwrap(), vec![Operation { transaction: 7, client: 0x69, flags: 2, data: &[1, 2, 3, 4] }]);
    }

    #[test]
    fn discovers_clean_unmount_in_a_used_log() {
        let mut log = record(512, 1);
        log[44..48].copy_from_slice(&0x01020304u32.to_be_bytes());
        log[512 + 9] = 0x20;
        log[32..36].fill(0);
        let crc = record_checksum(&log[..512], &log[512..1024], 328);
        log[32..36].copy_from_slice(&crc.to_le_bytes());
        assert_eq!(discover(&log, &[1; 16]).unwrap(), LogState::Clean { head: 2 });
    }

    #[test]
    fn discards_partially_written_last_record() {
        let mut log = vec![0; 8 * 512];
        let first = record(512, 1);
        log[..1024].copy_from_slice(&first[..1024]);
        let mut second = record(512, 1);
        second[16..24].copy_from_slice(&((1u64 << 32) | 2).to_be_bytes());
        log[1024..1536].copy_from_slice(&second[..512]);
        assert_eq!(discover(&log, &[1; 16]).unwrap(), LogState::NeedsReplay { head: 2, tail: 0 });
    }

    #[test]
    fn finds_the_head_after_a_record_that_wraps_inside_its_headers() {
        let blocks = 4096;
        let mut log = used_log(blocks, 4090, 1);
        let first = LogHead { block: 4090, cycle: 1, previous: 4088 };
        let next = place(&mut log, record(512, 1), first, first.lsn());
        let next = place(&mut log, record(504 * 512, 8), next, first.lsn());
        assert_eq!(next, LogHead { block: 508, cycle: 2, previous: 4092 });
        place(&mut log, record(512, 1), next, first.lsn());
        assert_eq!(discover(&log, &[1; 16]), Ok(LogState::NeedsReplay { head: 510, tail: 4090 }));
        assert_eq!(replay_records(&log, &[1; 16], 510, 4090).unwrap().len(), 3);
    }

    #[test]
    fn keeps_the_head_while_stale_sectors_are_written_after_a_skipped_cycle() {
        let blocks = 4096;
        let cycle = MAGIC + 1;
        let mut log = used_log(blocks, 4082, cycle);
        let first = LogHead { block: 4082, cycle, previous: 4080 };
        let next = place(&mut log, record(512, 1), first, first.lsn());
        let torn = place(&mut log, record(512, 1), next, first.lsn());
        place(&mut log, record(9 * 512, 1), torn, first.lsn());
        log[4088 * 512 + 100] ^= 1;
        let state = LogState::NeedsReplay { head: 4086, tail: 4082 };
        assert_eq!(discover(&log, &[1; 16]), Ok(state));
        let stale = stale_sectors(&log, head_after(&log, state.head()).unwrap()).unwrap();
        assert_eq!(stale.len(), 10);
        for (block, bytes) in stale {
            log[block * 512..(block + 1) * 512].copy_from_slice(&bytes);
            assert_eq!(discover(&log, &[1; 16]), Ok(state), "after block {block}");
        }
    }

    #[test]
    fn refuses_a_record_with_more_data_than_its_headers_describe() {
        let mut log = record(65 * 512, 2);
        log[8..12].copy_from_slice(&1u32.to_be_bytes());
        assert_eq!(decode_record(&log, 0, &[1; 16]).unwrap_err(), Error::Corrupt);
    }

    #[test]
    fn discovers_a_maximum_size_record() {
        let log = record(MAX_RECORD_BYTES, 8);
        assert_eq!(discover(&log, &[1; 16]).unwrap(), LogState::NeedsReplay { head: 520, tail: 0 });
    }

    #[test]
    fn restores_cycle_stamped_data_in_extended_records() {
        let log = record(65 * 512, 2);
        let decoded = decode_record(&log, 0, &[1; 16]).unwrap();
        assert_eq!(decoded.data.len(), 65 * 512);
        assert_eq!(&decoded.data[..4], &7u32.to_be_bytes());
        assert_eq!(&decoded.data[64 * 512..64 * 512 + 4], &71u32.to_be_bytes());
    }

    #[test]
    fn rejects_log_records_with_incompatible_item_byte_order() {
        let mut log = record(512, 1);
        log[300..304].copy_from_slice(&2u32.to_be_bytes());
        let crc = record_checksum(&log[..512], &log[512..1024], 328);
        log[32..36].copy_from_slice(&crc.to_le_bytes());
        assert_eq!(decode_record(&log, 0, &[1; 16]).unwrap_err(), Error::Unsupported);
    }

    #[test]
    fn rejects_reserved_log_cycle_in_a_record() {
        let mut log = record(512, 1);
        log[4..8].copy_from_slice(&MAGIC.to_be_bytes());
        log[16..24].copy_from_slice(&(u64::from(MAGIC) << 32).to_be_bytes());
        log[24..32].copy_from_slice(&(u64::from(MAGIC) << 32).to_be_bytes());
        log[512..516].copy_from_slice(&MAGIC.to_be_bytes());
        let crc = record_checksum(&log[..512], &log[512..1024], 328);
        log[32..36].copy_from_slice(&crc.to_le_bytes());
        assert_eq!(decode_record(&log, 0, &[1; 16]).unwrap_err(), Error::Corrupt);
    }

    #[test]
    fn rejects_zero_checksum_on_a_replay_record() {
        let mut log = record(512, 1);
        log[32..36].fill(0);
        assert_eq!(decode_record(&log, 0, &[1; 16]).unwrap_err(), Error::Corrupt);
    }

    #[test]
    fn rejects_corrupted_record_data() {
        let mut log = record(512, 1);
        log[1024 - 1] ^= 1;
        assert_eq!(decode_record(&log, 0, &[1; 16]).unwrap_err(), Error::Corrupt);
    }

    #[test]
    fn restores_wrapped_record() {
        let source = record(512, 1);
        let mut log = vec![0; 4 * 512];
        log[3 * 512..].copy_from_slice(&source[..512]);
        log[..512].copy_from_slice(&source[512..1024]);
        log[3 * 512 + 16..3 * 512 + 24].copy_from_slice(&((1u64 << 32) | 3).to_be_bytes());
        let mut header = log[3 * 512..].to_vec();
        header[32..36].fill(0);
        let crc = record_checksum(&header, &log[..512], 328);
        log[3 * 512 + 32..3 * 512 + 36].copy_from_slice(&crc.to_le_bytes());
        let decoded = decode_record(&log, 3, &[1; 16]).unwrap();
        assert_eq!(&decoded.data[..4], &7u32.to_be_bytes());
    }
}
