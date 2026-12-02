// SPDX-License-Identifier: MPL-2.0

use alloc::{collections::BTreeSet, vec, vec::Vec};

use crate::{BlockReader, Error, Superblock, be16, be32, be64, checksum};

/// Validates recovery's deferred-cleanup conditions against the staged filesystem.
///
/// The reader must include every committed home update. This function does not
/// validate unrelated metadata or make any changes.
///
/// # Errors
/// Returns `Unsupported` for unlinked inodes or CoW staging records, and an
/// error for unreadable or invalid allocation-group and refcount metadata.
pub fn validate_recovery_state(superblock: &Superblock, reader: &impl BlockReader) -> Result<(), Error> {
    let sector = u64::from(superblock.sector_size);
    let size = usize::from(superblock.sector_size);
    for agno in 0..superblock.ag_count {
        let first_block = u64::from(agno) * u64::from(superblock.ag_blocks);
        let ag_blocks = (superblock.data_blocks - first_block).min(u64::from(superblock.ag_blocks));
        let base = first_block.checked_mul(u64::from(superblock.block_size)).ok_or(Error::Corrupt)?;
        let agf = reader.read_at(base + sector, size).ok_or(Error::Io)?;
        let agi = reader.read_at(base + 2 * sector, size).ok_or(Error::Io)?;
        let agfl = reader.read_at(base + 3 * sector, size).ok_or(Error::Io)?;
        superblock.validate_ag(agno, &agf, &agi, &agfl)?;
        if u64::from(be32(&agf, 12)?) != ag_blocks || u64::from(be32(&agi, 12)?) != ag_blocks {
            return Err(Error::Corrupt);
        }
        for offset in (40..296).step_by(4) {
            if be32(&agi, offset)? != u32::MAX { return Err(Error::Unsupported); }
        }
        if superblock.reflink { validate_refcount_tree(superblock, reader, agno, ag_blocks, &agf)?; }
    }
    Ok(())
}

fn validate_refcount_tree(
    superblock: &Superblock, reader: &impl BlockReader, agno: u32, ag_blocks: u64, agf: &[u8],
) -> Result<(), Error> {
    let blocks = be32(agf, 84)?;
    let root = be32(agf, 88)?;
    let height = be32(agf, 92)?;
    if blocks == 0 || u64::from(blocks) > ag_blocks || root == 0 || u64::from(root) >= ag_blocks
        || height == 0 || height > 16 { return Err(Error::Corrupt); }
    let block_size = superblock.block_size as usize;
    let ag_start = u64::from(agno) * u64::from(superblock.ag_blocks);
    let log_start = superblock.fsb_offset(superblock.log_start)?;
    let log_end = log_start.checked_add(u64::from(superblock.log_blocks) * block_size as u64).ok_or(Error::Corrupt)?;
    let mut pending = vec![(root, height - 1)];
    let mut seen = BTreeSet::new();
    let mut previous_end = 0u64;
    while let Some((block, level)) = pending.pop() {
        if block == 0 || u64::from(block) >= ag_blocks || !seen.insert(block) || seen.len() > blocks as usize {
            return Err(Error::Corrupt);
        }
        let offset = (ag_start + u64::from(block)).checked_mul(block_size as u64).ok_or(Error::Corrupt)?;
        let end = offset.checked_add(block_size as u64).ok_or(Error::Corrupt)?;
        if offset < log_end && end > log_start { return Err(Error::Corrupt); }
        let data = reader.read_at(offset, block_size).ok_or(Error::Io)?;
        if data.len() != block_size || be32(&data, 0)? != 0x52334643 || u32::from(be16(&data, 4)?) != level
            || be64(&data, 16)? != offset / 512 || data.get(32..48) != Some(superblock.uuid.as_slice())
            || be32(&data, 48)? != agno { return Err(Error::Corrupt); }
        checksum(&data, 52)?;
        let lsn = be64(&data, 24)?;
        if lsn != 0 && !superblock.valid_lsn(lsn) {
            return Err(Error::Corrupt);
        }
        let count = usize::from(be16(&data, 6)?);
        if level == 0 {
            if count > (block_size - 56) / 12 { return Err(Error::Corrupt); }
            for index in 0..count {
                let start = be32(&data, 56 + index * 12)?;
                let length = be32(&data, 60 + index * 12)?;
                let references = be32(&data, 64 + index * 12)?;
                if start & 0x8000_0000 != 0 { return Err(Error::Unsupported); }
                let end = u64::from(start).checked_add(u64::from(length)).ok_or(Error::Corrupt)?;
                if length == 0 || references < 2 || u64::from(start) < previous_end || end > ag_blocks {
                    return Err(Error::Corrupt);
                }
                previous_end = end;
            }
        } else {
            let max = (block_size - 56) / 8;
            if count == 0 || count > max { return Err(Error::Corrupt); }
            let pointers = 56 + max * 4;
            let mut previous = None;
            let mut children = Vec::new();
            for index in 0..count {
                let key = be32(&data, 56 + index * 4)?;
                if previous.is_some_and(|prior| key <= prior) { return Err(Error::Corrupt); }
                previous = Some(key);
                children.push(be32(&data, pointers + index * 4)?);
            }
            for child in children.into_iter().rev() { pending.push((child, level - 1)); }
        }
    }
    if seen.len() != blocks as usize { return Err(Error::Corrupt); }
    Ok(())
}
