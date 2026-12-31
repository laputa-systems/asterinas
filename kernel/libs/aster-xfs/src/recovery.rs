// SPDX-License-Identifier: MPL-2.0

use alloc::{collections::{BTreeMap, BTreeSet}, vec, vec::Vec};

use crate::{
    SectorDevice, BlockReader, Error, Extent, Superblock, be16, be32, be64, checksum,
    directory::BlockDirectory,
    log::{self, BlockLayout, BufferAction, ReplayDisposition}, space::UNFINISHED_COPY, write_durably,
};

mod rmap;

pub(crate) use rmap::Mapping;

const SECTOR_SIZE: usize = 512;
const MAX_STAGED_BYTES: usize = 128 * 1024 * 1024;
const MAX_STAGED_SECTORS: usize = MAX_STAGED_BYTES / SECTOR_SIZE;

/// Validated home-sector updates that have not been written to the device.
#[derive(Debug, Default)]
pub struct PreparedReplay {
    writes: BTreeMap<u64, Vec<u8>>,
    /// Where the updated blocks, inodes and headers start.
    objects: BTreeSet<u64>,
    stale_log: Vec<(u64, [u8; SECTOR_SIZE])>,
    checkpoint: Vec<(u64, [u8; SECTOR_SIZE])>,
}

impl PreparedReplay {
    /// Iterates over 512-byte home updates in increasing byte-offset order.
    pub fn writes(&self) -> impl Iterator<Item = (u64, &[u8])> + '_ {
        self.writes.iter().map(|(&sector, bytes)| (sector * SECTOR_SIZE as u64, bytes.as_slice()))
    }

    /// Reports whether the log holds transactions that a mount must replay.
    pub fn is_needed(&self) -> bool { !self.checkpoint.is_empty() }

    /// Writes the replay and leaves a clean log without torn records.
    ///
    /// Only flushes if the log is already clean and has no torn records.
    ///
    /// # Errors
    /// Returns the errors of [`Self::write_homes`] and [`Self::close_log`].
    pub fn publish(&self, device: &mut impl SectorDevice) -> Result<(), Error> {
        self.write_homes(device)?;
        self.close_log(device)
    }

    /// Writes the replay, but leaves its transactions in the log.
    ///
    /// The device may still cache writes of an earlier attempt that failed.
    /// They read as done, so a flush makes them durable first. A crash can
    /// leave any of these sectors unwritten: recovery then finds the same
    /// transactions and produces the same sectors. An object that spans
    /// sectors gets its first sector last. That sector holds the object's
    /// LSN, and Linux does not replay an object whose LSN is current. The
    /// device must be unchanged since this plan was prepared.
    ///
    /// # Errors
    /// Returns the errors of [`Self::home_writes`] before any write. After a
    /// failed write or flush, prepare a new plan before retrying.
    pub fn write_homes(&self, device: &mut impl SectorDevice) -> Result<(), Error> {
        device.flush()?;
        let mut sectors = self.stale_log.clone();
        let mut first_sectors = Vec::new();
        for (offset, bytes) in self.home_writes(device)? {
            let group = if self.objects.contains(&offset) { &mut first_sectors } else { &mut sectors };
            group.push((offset, bytes.try_into().map_err(|_| Error::Corrupt)?));
        }
        for group in [&sectors, &first_sectors] {
            if !group.is_empty() { write_durably(device, group)?; }
        }
        Ok(())
    }

    /// Marks the log clean after [`Self::write_homes`].
    ///
    /// Linux never frees deleted files and the blocks of unfinished copies on
    /// a volume with a clean log. If there are any, use [`crate::Journal::resume`].
    ///
    /// # Errors
    /// Returns `Io` after a failed write or flush.
    pub fn close_log(&self, device: &mut impl SectorDevice) -> Result<(), Error> {
        if self.checkpoint.is_empty() { return Ok(()); }
        write_durably(device, &self.checkpoint)
    }

    /// Returns the updates that differ from the device, which must still be the one that this plan was prepared from.
    ///
    /// # Errors
    /// Returns an error if the device cannot be read.
    pub fn home_writes(&self, reader: &impl BlockReader) -> Result<Vec<(u64, &[u8])>, Error> {
        let mut writes = Vec::new();
        for (offset, bytes) in self.writes() {
            if reader.read_at(offset, SECTOR_SIZE).ok_or(Error::Io)? != bytes { writes.push((offset, bytes)); }
        }
        Ok(writes)
    }
}

/// A device with sectors that are not written yet.
pub(crate) struct Staged<'a, R> {
    source: &'a R,
    superblock: &'a Superblock,
    writes: BTreeMap<u64, Vec<u8>>,
}

impl<R: BlockReader> BlockReader for Staged<'_, R> {
    fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        let end = offset.checked_add(len as u64)?;
        let mut data = self.source.read_at(offset, len)?;
        if data.len() != len { return None; }
        if len == 0 { return Some(data); }
        for sector in offset / SECTOR_SIZE as u64..=(end - 1) / SECTOR_SIZE as u64 {
            let Some(bytes) = self.writes.get(&sector) else { continue; };
            let start = sector * SECTOR_SIZE as u64;
            let first = offset.max(start);
            let last = end.min(start + SECTOR_SIZE as u64);
            data[(first - offset) as usize..(last - offset) as usize]
                .copy_from_slice(&bytes[(first - start) as usize..(last - start) as usize]);
        }
        Some(data)
    }
}

impl<'a, R: BlockReader> Staged<'a, R> {
    pub(crate) fn new(superblock: &'a Superblock, source: &'a R) -> Self { Self { source, superblock, writes: BTreeMap::new() } }

    pub(crate) fn stage(&mut self, offset: u64, data: &[u8]) -> Result<(), Error> {
        if data.is_empty() { return Err(Error::Corrupt); }
        let end = offset.checked_add(data.len() as u64).ok_or(Error::Corrupt)?;
        let disk_end = self.superblock.data_blocks.checked_mul(u64::from(self.superblock.block_size)).ok_or(Error::Corrupt)?;
        let log_start = self.superblock.fsb_offset(self.superblock.log_start)?;
        let log_end = log_start.checked_add(u64::from(self.superblock.log_blocks) * u64::from(self.superblock.block_size)).ok_or(Error::Corrupt)?;
        if end > disk_end || offset < log_end && end > log_start { return Err(Error::Corrupt); }
        for sector in offset / SECTOR_SIZE as u64..=(end - 1) / SECTOR_SIZE as u64 {
            let start = sector * SECTOR_SIZE as u64;
            let first = offset.max(start);
            let last = end.min(start + SECTOR_SIZE as u64);
            let mut bytes = if first == start && last == start + SECTOR_SIZE as u64 {
                vec![0; SECTOR_SIZE]
            } else {
                self.read_at(start, SECTOR_SIZE).ok_or(Error::Io)?
            };
            bytes[(first - start) as usize..(last - start) as usize]
                .copy_from_slice(&data[(first - offset) as usize..(last - offset) as usize]);
            self.writes.insert(sector, bytes);
            if self.writes.len() > MAX_STAGED_SECTORS { return Err(Error::Unsupported); }
        }
        Ok(())
    }
}

/// Prepares recovery home writes from an exclusively held, unchanged device.
///
/// The plan does not write or clear the log. Like Linux, replay applies the
/// logged changes of each object that are not older than the object. An
/// object with a wrong checksum was only partly written, and gets all of
/// them. The log holds every change since the last complete write of an
/// object, so the result is the same.
///
/// Work that the log finishes needs nothing more. Unfinished work, quota
/// records and plans over 128 MiB are unsupported. At the end, every updated
/// block of a file must belong to it, and its metadata must be readable.
///
/// # Errors
/// Returns an error for invalid metadata, unsupported recovery items, or I/O failure.
pub fn prepare_replay(superblock: &Superblock, reader: &impl BlockReader) -> Result<PreparedReplay, Error> {
    match superblock.check_clean_log(reader) {
        Ok(()) => return Ok(PreparedReplay::default()),
        Err(Error::NeedsRecovery) => {},
        Err(error) => return Err(error),
    }
    let log_offset = superblock.fsb_offset(superblock.log_start)?;
    let raw = read_log(superblock, reader, log_offset)?;
    let uuid = &superblock.filesystem_uuid;
    let head = log::head_after(&raw, log::discover(&raw, uuid)?.head())?;
    let stale_log = log::device_sectors(log_offset, log::stale_sectors(&raw, head)?);
    let Some(checkpoint) = log::prepare_clean_checkpoint(&raw, uuid)? else {
        return Ok(PreparedReplay { stale_log, ..PreparedReplay::default() });
    };
    let replay = stage_transactions(superblock, reader, &log::transactions(&raw, uuid)?)?;
    Ok(PreparedReplay { stale_log, checkpoint: log::device_sectors(log_offset, checkpoint.sectors), ..replay })
}

pub(crate) fn read_log(
    superblock: &Superblock, reader: &impl BlockReader, log_offset: u64,
) -> Result<Vec<u8>, Error> {
    let log_size = u64::from(superblock.log_blocks) * u64::from(superblock.block_size);
    if log_size > crate::MAX_LOG_BYTES { return Err(Error::Unsupported); }
    let size = usize::try_from(log_size).map_err(|_| Error::Corrupt)?;
    let raw = reader.read_at(log_offset, size).ok_or(Error::Io)?;
    if raw.len() != size {
        return Err(Error::Io);
    }
    Ok(raw)
}

fn stage_transactions(
    superblock: &Superblock, reader: &impl BlockReader, transactions: &[log::Transaction],
) -> Result<PreparedReplay, Error> {
    log::ensure_completed_intents(transactions)?;
    let dispositions = log::buffer_cancellations(transactions, superblock)?;
    let mut staged = Staged::new(superblock, reader);
    let mut objects = BTreeSet::from([0]);
    let mut blocks = BTreeMap::new();
    let mut inodes = BTreeSet::new();
    for (transaction, row) in transactions.iter().zip(dispositions) {
        let mut inode_items = Vec::new();
        let mut inode_buffers = Vec::new();
        for (item, disposition) in transaction.items.iter().zip(row) {
            if disposition != ReplayDisposition::Apply { continue; }
            match u16::from_le_bytes(item.regions[0][..2].try_into().map_err(|_| Error::Corrupt)?) {
                0x123b => inode_items.push(item),
                0x123c => {
                    let buffer = log::decode_buffer_item(item)?;
                    let buffer_type = match buffer.action {
                        BufferAction::Update { inode_buffer: false, buffer_type, .. } => buffer_type,
                        BufferAction::Update { inode_buffer: true, .. } => { inode_buffers.push(item); continue }
                        BufferAction::Cancel => return Err(Error::Corrupt),
                    };
                    let offset = buffer.block.checked_mul(SECTOR_SIZE as u64).ok_or(Error::Corrupt)?;
                    let old = staged.read_at(offset, buffer.bytes).ok_or(Error::Io)?;
                    let bytes = log::prepare_buffer_update(superblock, item, &old, transaction.lsn)?;
                    staged.stage(offset, &bytes)?;
                    objects.insert(offset);
                    blocks.insert(offset, buffer_type);
                }
                0x123f => {
                    for write in log::prepare_inode_creation(superblock, item)? { staged.stage(write.offset, &write.data)?; }
                }
                // The log also holds the changes that this work made.
                0x1236 | 0x1237 | 0x1240..=0x1249 => {}
                _ => return Err(Error::Unsupported),
            }
        }
        for item in inode_items {
            let inode = log::decode_inode_item(item, usize::from(superblock.inode_size))?;
            let offset = superblock.inode_offset(inode.inode)?;
            let old = staged.read_at(offset, usize::from(superblock.inode_size)).ok_or(Error::Io)?;
            staged.stage(offset, &log::replay_inode_update(superblock, item, &old, transaction.lsn)?)?;
            objects.insert(offset);
            inodes.insert(offset);
        }
        for item in inode_buffers {
            for (offset, bytes) in log::prepare_next_unlinked(superblock, &staged, item)? {
                staged.stage(offset, &bytes)?;
                objects.insert(offset);
            }
        }
    }
    stage_counters(superblock, &mut staged)?;
    validate_recovery_state(superblock, &staged)?;
    for offset in inodes {
        let inode = staged.read_at(offset, usize::from(superblock.inode_size)).ok_or(Error::Io)?;
        log::validate_inode(superblock, &inode)?;
    }
    validate_file_blocks(superblock, &staged, blocks)?;
    superblock.read_root(&staged)?;
    Ok(PreparedReplay { writes: staged.writes, objects, ..PreparedReplay::default() })
}

/// Checks the types of these blocks, and that each one of a file is part of its metadata, which must be readable.
fn validate_file_blocks(superblock: &Superblock, reader: &impl BlockReader, blocks: BTreeMap<u64, u8>) -> Result<(), Error> {
    let block_size = superblock.block_size as usize;
    let mut files = BTreeMap::<u64, Vec<(u64, bool)>>::new();
    for (offset, buffer_type) in blocks.into_iter().filter(|(offset, _)| offset.is_multiple_of(block_size as u64)) {
        let block = reader.read_at(offset, block_size).ok_or(Error::Io)?;
        let Some(layout) = BlockLayout::of(&block) else { continue };
        if layout.buffer_type != buffer_type { return Err(Error::Corrupt); }
        if let Some(inode) = layout.inode(&block)? { files.entry(inode).or_default().push((offset, layout.is_extent_tree())); }
    }
    for (number, blocks) in files {
        let inode = superblock.read_inode(reader, number)?;
        let mut trees = BTreeSet::new();
        let mut extents = Vec::new();
        // A device file has no extents.
        if inode.format != 0 { extents = superblock.visit_extents(reader, &inode, &mut |block, _| { trees.insert(block); })?; }
        match inode.mode & 0xf000 {
            0x4000 if !inode.is_local() => { BlockDirectory::read(superblock, reader, &inode, &extents)?; }
            0xa000 => { superblock.read_link(reader, &inode)?; }
            _ => {}
        }
        if let Some(fork) = inode.attribute_fork() {
            extents.extend(superblock.visit_extents(reader, &fork, &mut |block, _| { trees.insert(block); })?);
            superblock.xattrs(reader, &inode)?;
        }
        let trees = trees.into_iter().map(|block| superblock.fsb_offset(block)).collect::<Result<BTreeSet<_>, _>>()?;
        for (offset, is_extent_tree) in blocks {
            let belongs = if is_extent_tree { trees.contains(&offset) } else { maps_block(superblock, &extents, offset)? };
            if !belongs { return Err(Error::Corrupt); }
        }
    }
    Ok(())
}

/// Whether one of these extents has the block at this place on the device.
fn maps_block(superblock: &Superblock, extents: &[Extent], offset: u64) -> Result<bool, Error> {
    for extent in extents {
        let start = superblock.fsb_offset(extent.physical)?;
        if (start..start + u64::from(extent.blocks) * u64::from(superblock.block_size)).contains(&offset) { return Ok(true); }
    }
    Ok(false)
}

fn stage_counters<R: BlockReader>(superblock: &Superblock, staged: &mut Staged<'_, R>) -> Result<(), Error> {
    let sector_size = usize::from(superblock.sector_size);
    let mut raw = staged.read_at(0, sector_size).ok_or(Error::Io)?;
    let current = Superblock::decode(&raw, crate::MountMode::ReadOnly)?;
    let Superblock { inode_count, free_inodes, free_blocks, .. } = current;
    // The log can hold a superblock with other counters, but not one that moves other metadata.
    if current != (Superblock { inode_count, free_inodes, free_blocks, ..superblock.clone() }) { return Err(Error::Unsupported); }
    let mut inodes = 0u64;
    let mut free_inodes = 0u64;
    let mut free_blocks = 0u64;
    let per_block = u64::from(superblock.block_size / u32::from(superblock.inode_size));
    for agno in 0..superblock.ag_count {
        let first = u64::from(agno) * u64::from(superblock.ag_blocks);
        let blocks = (superblock.data_blocks - first).min(u64::from(superblock.ag_blocks));
        let base = first.checked_mul(u64::from(superblock.block_size)).ok_or(Error::Corrupt)?;
        let sector = u64::from(superblock.sector_size);
        let agf = staged.read_at(base + sector, sector_size).ok_or(Error::Io)?;
        let agi = staged.read_at(base + 2 * sector, sector_size).ok_or(Error::Io)?;
        let agfl = staged.read_at(base + 3 * sector, sector_size).ok_or(Error::Io)?;
        superblock.validate_ag(agno, &agf, &agi, &agfl)?;
        let count = u64::from(be32(&agi, 16)?);
        let free = u64::from(be32(&agi, 28)?);
        let available = u64::from(be32(&agf, 48)?) + u64::from(be32(&agf, 52)?) + u64::from(be32(&agf, 60)?);
        if free > count || count > blocks.checked_mul(per_block).ok_or(Error::Corrupt)? || available > blocks {
            return Err(Error::Corrupt);
        }
        inodes = inodes.checked_add(count).ok_or(Error::Corrupt)?;
        free_inodes = free_inodes.checked_add(free).ok_or(Error::Corrupt)?;
        free_blocks = free_blocks.checked_add(available).ok_or(Error::Corrupt)?;
    }
    if (inodes, free_inodes, free_blocks) == (inode_count, current.free_inodes, current.free_blocks) {
        return Ok(());
    }
    raw[128..136].copy_from_slice(&inodes.to_be_bytes());
    raw[136..144].copy_from_slice(&free_inodes.to_be_bytes());
    raw[144..152].copy_from_slice(&free_blocks.to_be_bytes());
    raw[224..228].fill(0);
    let crc = crate::crc32c(0, &raw);
    raw[224..228].copy_from_slice(&crc.to_le_bytes());
    Superblock::decode(&raw, crate::MountMode::ReadOnly)?;
    staged.stage(0, &raw)
}

/// Validates recovery's deferred-cleanup conditions against the staged filesystem.
///
/// The reader must include every committed home update. This function does not
/// validate unrelated metadata or make any changes.
///
/// # Errors
/// Returns an error for unreadable or invalid allocation-group and refcount
/// metadata and lists of deleted files.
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
        if superblock.reflink { validate_refcount_tree(superblock, reader, agno, ag_blocks, &agf)?; }
    }
    superblock.deleted_inodes(reader).map(drop)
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
                // Blocks of unfinished copies have this mark and one reference.
                let mark = start & UNFINISHED_COPY;
                let end = u64::from(start) + u64::from(length);
                if length == 0 || (mark == 0) != (references > 1) || references == 0 || u64::from(start) < previous_end
                    || end - u64::from(mark) > ag_blocks {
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

#[cfg(test)]
mod tests {
    extern crate std;

    use std::{fs::File, io::{Read, Seek, SeekFrom}, sync::Mutex};

    use super::*;

    struct Image(Mutex<File>);

    impl BlockReader for Image {
        fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
            let mut file = self.0.lock().ok()?;
            file.seek(SeekFrom::Start(offset)).ok()?;
            let mut bytes = vec![0; len];
            file.read_exact(&mut bytes).ok()?;
            Some(bytes)
        }
    }

    fn clean_image() -> (Superblock, Image) {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/qualification/inputs/xfs/clean.xfs");
        let image = Image(Mutex::new(File::open(path).unwrap()));
        let superblock = Superblock::decode(&image.read_at(0, 512).unwrap(), crate::MountMode::ReadOnly).unwrap();
        (superblock, image)
    }

    #[test]
    fn clean_log_prepares_no_home_writes() {
        let (superblock, image) = clean_image();
        assert_eq!(prepare_replay(&superblock, &image).unwrap().writes().count(), 0);
    }

    #[test]
    fn stages_overlapping_partial_writes_without_touching_other_bytes() {
        let (superblock, image) = clean_image();
        let offset = 1024 * 1024;
        let original = image.read_at(offset, 512).unwrap();
        let mut staged = Staged::new(&superblock, &image);
        staged.stage(offset + 10, &[1, 2, 3, 4]).unwrap();
        staged.stage(offset + 12, &[5, 6]).unwrap();
        let result = staged.read_at(offset, 512).unwrap();
        assert_eq!(&result[..10], &original[..10]);
        assert_eq!(&result[10..14], &[1, 2, 5, 6]);
        assert_eq!(&result[14..], &original[14..]);
        assert_eq!(image.read_at(offset, 512).unwrap(), original);
    }

    #[test]
    fn rebuilds_superblock_counters_from_staged_allocation_groups() {
        let (superblock, image) = clean_image();
        let mut staged = Staged::new(&superblock, &image);
        let offset = u64::from(superblock.sector_size) * 2;
        let mut agi = staged.read_at(offset, usize::from(superblock.sector_size)).unwrap();
        let free = be32(&agi, 28).unwrap();
        agi[28..32].copy_from_slice(&(free - 1).to_be_bytes());
        agi[312..316].fill(0);
        let crc = crate::crc32c(0, &agi);
        agi[312..316].copy_from_slice(&crc.to_le_bytes());
        staged.stage(offset, &agi).unwrap();
        stage_counters(&superblock, &mut staged).unwrap();
        let raw = staged.read_at(0, usize::from(superblock.sector_size)).unwrap();
        let result = Superblock::decode(&raw, crate::MountMode::ReadOnly).unwrap();
        assert_eq!(result.free_inodes(), superblock.free_inodes() - 1);
        assert_eq!(result.free_blocks(), superblock.free_blocks());
        assert_eq!(result.inode_count(), superblock.inode_count());
    }

    struct Recorder<'a> {
        image: &'a Image,
        writes: Vec<u64>,
        flushed: Vec<Vec<u64>>,
    }

    impl BlockReader for Recorder<'_> {
        fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> { self.image.read_at(offset, len) }
    }

    impl SectorDevice for Recorder<'_> {
        fn write_sector(&mut self, offset: u64, _bytes: &[u8; SECTOR_SIZE]) -> Result<(), Error> {
            self.writes.push(offset);
            Ok(())
        }

        fn flush(&mut self) -> Result<(), Error> {
            self.flushed.push(core::mem::take(&mut self.writes));
            Ok(())
        }
    }

    #[test]
    fn replay_makes_the_first_sector_of_each_block_durable_last() {
        let (_, image) = clean_image();
        let mut writes = BTreeMap::new();
        for sector in 2048..2056 {
            let mut bytes = image.read_at(sector * 512, 512).unwrap();
            bytes[0] ^= 1;
            writes.insert(sector, bytes);
        }
        let plan = PreparedReplay {
            writes, objects: BTreeSet::from([2048 * 512, 2052 * 512]),
            checkpoint: vec![(4096 * 512, [0; 512])], ..PreparedReplay::default()
        };
        let mut device = Recorder { image: &image, writes: Vec::new(), flushed: Vec::new() };
        plan.publish(&mut device).unwrap();
        let expected = [vec![], vec![2049, 2050, 2051, 2053, 2054, 2055], vec![2048, 2052], vec![4096]]
            .map(|sectors| sectors.into_iter().map(|sector: u64| sector * 512).collect::<Vec<_>>());
        assert_eq!(device.flushed, expected);
        assert!(device.writes.is_empty());
    }

    #[test]
    fn refuses_to_stage_writes_into_the_log() {
        let (superblock, image) = clean_image();
        let offset = superblock.fsb_offset(superblock.log_start).unwrap();
        let mut staged = Staged::new(&superblock, &image);
        assert_eq!(staged.stage(offset, &[1; 512]), Err(Error::Corrupt));
        assert!(staged.writes.is_empty());
    }

    #[test]
    fn replays_the_attribute_nodes_of_a_fifo() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/qualification/inputs/xfs/attr-cut.xfs");
        let image = Image(Mutex::new(File::open(path).unwrap()));
        let superblock = Superblock::decode(&image.read_at(0, 512).unwrap(), crate::MountMode::ReadOnly).unwrap();
        let log = read_log(&superblock, &image, superblock.fsb_offset(superblock.log_start).unwrap()).unwrap();
        let mut transactions = log::transactions(&log, &superblock.filesystem_uuid).unwrap();
        let owner = transactions[0].items.iter().find_map(|item| match log::decode_buffer_item(item).ok()?.action {
            BufferAction::Update { buffer_type: 15, .. } => be64(&item.regions[1], 48).ok(),
            _ => None,
        }).unwrap();
        let inode = transactions[0].items.iter_mut()
            .find(|item| item.regions[0][..2] == 0x123b_u16.to_le_bytes() && item.regions[0][16..24] == owner.to_le_bytes()).unwrap();
        let fields = u32::from_le_bytes(inode.regions[0][4..8].try_into().unwrap());
        assert_eq!(fields & 0xe, 0, "the item has no data fork to remove");
        inode.regions[0][4..8].copy_from_slice(&(fields | 0x10).to_le_bytes());
        let core = &mut inode.regions[1];
        core[2..4].copy_from_slice(&0x11a4_u16.to_le_bytes());
        core[5] = 0;
        for unused in [24..32, 56..64] { core[unused].fill(0); }
        assert!(stage_transactions(&superblock, &image, &transactions).is_ok());
    }
}
