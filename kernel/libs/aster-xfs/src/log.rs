// SPDX-License-Identifier: MPL-2.0

use alloc::{vec, vec::Vec};

use crate::{Error, be32, be64};

const MAGIC: u32 = 0xfeed_babe;
const BASIC_BLOCK: usize = 512;
const CYCLE_DATA_BLOCKS: usize = 64;
const MAX_RECORD_BYTES: usize = 256 * 1024;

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
    let mut previous = previous_header(log, head % blocks, 512)?;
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
        previous = previous_header(log, head, 512)?;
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
