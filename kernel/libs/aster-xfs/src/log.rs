// SPDX-License-Identifier: MPL-2.0

use alloc::{collections::{BTreeMap, BTreeSet}, vec, vec::Vec};

use crate::{Error, be32, be64};

const MAGIC: u32 = 0xfeed_babe;
const BASIC_BLOCK: usize = 512;
const CYCLE_DATA_BLOCKS: usize = 64;
const MAX_RECORD_BYTES: usize = 256 * 1024;
const MAX_RECORD_BLOCKS: usize = MAX_RECORD_BYTES / BASIC_BLOCK + MAX_RECORD_BYTES / 32768;

/// The position and recovery state of an XFS log.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LogState {
    Clean { head: usize },
    NeedsReplay { head: usize, tail: usize },
}

/// Finds the log head and tail, rolling back a partial final record.
///
/// # Errors
/// Returns an error when the log cannot be interpreted safely.
pub fn discover(log: &[u8], uuid: &[u8; 16]) -> Result<LogState, Error> {
    if log.len() < BASIC_BLOCK * 2 || log.len() % BASIC_BLOCK != 0 { return Err(Error::Corrupt); }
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
        first_cycle_in(log, start, blocks, last_cycle.wrapping_sub(1))?.unwrap_or(blocks)
    } else {
        let estimate = cycle_start(log, blocks - 1, last_cycle)?;
        let scan = blocks.min(4096);
        if estimate >= scan {
            first_cycle_in(log, estimate - scan, estimate, last_cycle)?.unwrap_or(estimate)
        } else {
            let start = blocks - (scan - estimate);
            first_cycle_in(log, start, blocks, last_cycle.wrapping_sub(1))?
                .or(first_cycle_in(log, 0, estimate, last_cycle)?)
                .unwrap_or(estimate)
        }
    };
    let mut previous = previous_header(log, head % blocks, MAX_RECORD_BLOCKS)?;
    let header = &log[previous * BASIC_BLOCK..(previous + 1) * BASIC_BLOCK];
    let size = be32(header, 12)? as usize;
    let capacity = be32(header, 320)? as usize;
    if size == 0 || size > MAX_RECORD_BYTES || capacity == 0 || capacity > MAX_RECORD_BYTES {
        return Err(Error::Corrupt);
    }
    let headers = if be32(header, 8)? & 2 != 0 { capacity.div_ceil(32768) } else { 1 };
    let end = (previous + headers + size.div_ceil(BASIC_BLOCK)) % blocks;
    if end != head % blocks {
        head = previous;
        previous = previous_header(log, head, MAX_RECORD_BLOCKS)?;
    } else {
        head %= blocks;
    }
    let last = decode_record(log, previous, uuid)?;
    if last.operation_count == 1 && last.data.get(9).is_some_and(|flags| flags & 0x20 != 0) {
        Ok(LogState::Clean { head })
    } else {
        Ok(LogState::NeedsReplay { head, tail: last.tail_lsn as u32 as usize })
    }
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
    if log.len() < BASIC_BLOCK * 2 || log.len() % BASIC_BLOCK != 0 || block >= log.len() / BASIC_BLOCK {
        return Err(Error::Corrupt);
    }
    let header = circular_bytes(log, block * BASIC_BLOCK, BASIC_BLOCK)?;
    if be32(&header, 0)? != MAGIC || be32(&header, 4)? == 0
        || be32(&header, 8)? & !3 != 0 || be32(&header, 8)? == 0
        || header.get(304..320) != Some(uuid.as_slice()) {
        return Err(Error::Corrupt);
    }
    if be32(&header, 300)? != 1 { return Err(Error::Unsupported); }
    let cycle = be32(&header, 4)?;
    let lsn = be64(&header, 16)?;
    let tail_lsn = be64(&header, 24)?;
    if lsn >> 32 != u64::from(cycle) || lsn as u32 as usize != block
        || tail_lsn >> 32 == 0 || tail_lsn as u32 as usize >= log.len() / BASIC_BLOCK {
        return Err(Error::Corrupt);
    }
    let size = be32(&header, 12)? as usize;
    let record_capacity = be32(&header, 320)? as usize;
    if size == 0 || size > MAX_RECORD_BYTES || size % BASIC_BLOCK != 0
        || record_capacity < size || record_capacity > MAX_RECORD_BYTES {
        return Err(Error::Corrupt);
    }
    let header_blocks = if be32(&header, 8)? & 2 != 0 {
        record_capacity.div_ceil(CYCLE_DATA_BLOCKS * BASIC_BLOCK)
    } else {
        1
    };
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
        if cycle_header != 0 && be32(&headers, cycle_header * BASIC_BLOCK)? != cycle {
            return Err(Error::Corrupt);
        }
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

/// Reads committed transactions from a validated log in commit order.
///
/// # Errors
/// Returns an error for invalid log records or transaction regions.
pub fn transactions(log: &[u8], uuid: &[u8; 16]) -> Result<Vec<Transaction>, Error> {
    let state = discover(log, uuid)?;
    let LogState::NeedsReplay { head, tail } = state else { return Ok(Vec::new()); };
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
    assemble_transactions(&records)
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

fn circular_bytes(log: &[u8], offset: usize, size: usize) -> Result<Vec<u8>, Error> {
    if offset >= log.len() || size > log.len() { return Err(Error::Corrupt); }
    let first = size.min(log.len() - offset);
    let mut bytes = vec![0; size];
    bytes[..first].copy_from_slice(&log[offset..offset + first]);
    bytes[first..].copy_from_slice(&log[..size - first]);
    Ok(bytes)
}

fn record_checksum(headers: &[u8], data: &[u8], header_size: usize) -> u32 {
    let mut crc = aster_ext4::crc32c(0, &headers[..32]);
    crc = aster_ext4::crc32c(crc, &[0; 4]);
    crc = aster_ext4::crc32c(crc, &headers[36..header_size]);
    for header in 1..data.len().div_ceil(CYCLE_DATA_BLOCKS * BASIC_BLOCK) {
        let offset = header * BASIC_BLOCK;
        crc = aster_ext4::crc32c(crc, &headers[offset..offset + 260]);
    }
    aster_ext4::crc32c(crc, data)
}

#[cfg(test)]
mod tests {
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
    fn refuses_wrong_intent_family_and_duplicate_identifiers() {
        let intent = Transaction { lsn: 1, items: vec![intent_item(0x1240, 42), intent_item(0x1243, 42)] };
        assert_eq!(ensure_completed_intents(&[intent]), Err(Error::Unsupported));
        let duplicate = Transaction { lsn: 1, items: vec![intent_item(0x1240, 42), intent_item(0x1240, 42)] };
        assert_eq!(ensure_completed_intents(&[duplicate]), Err(Error::Corrupt));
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
    fn rejects_conflicting_inode_fork_formats() {
        let mut format = vec![0; 56];
        format[..2].copy_from_slice(&0x123bu16.to_le_bytes());
        format[2..4].copy_from_slice(&3u16.to_le_bytes());
        format[4..8].copy_from_slice(&7u32.to_le_bytes());
        format[48..52].copy_from_slice(&8u32.to_le_bytes());
        let item = LogItem { regions: vec![format, vec![0; 176], vec![0; 8]] };
        assert_eq!(decode_inode_item(&item, 512).unwrap_err(), Error::Corrupt);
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
