// SPDX-License-Identifier: MPL-2.0

use alloc::{collections::{BTreeMap, BTreeSet}, vec, vec::Vec};

use crate::{
    SectorDevice, BlockReader, Error, Extent, Superblock, be16, be32, be64, checksum,
    data::SYMLINK_BUFFER,
    directory::{BlockDirectory, DATA_BUFFER, FREE_BUFFER, INDEX_BUFFER, LEAF_BUFFER, NODE_BUFFER, SINGLE_BUFFER},
    log::{self, BufferAction, ReplayDisposition}, write_durably,
};

mod rmap;
mod rmap_home;

pub(crate) use rmap::Mapping;
#[doc(inline)]
pub use rmap_home::{PreparedRmapHome, prepare_rmap_home, recover_rmap_unmaps};

const SECTOR_SIZE: usize = 512;
const MAX_STAGED_BYTES: usize = 128 * 1024 * 1024;
const MAX_STAGED_SECTORS: usize = MAX_STAGED_BYTES / SECTOR_SIZE;

/// Validated home-sector updates that have not been written to the device.
#[derive(Debug, Default)]
pub struct PreparedReplay {
    writes: BTreeMap<u64, Vec<u8>>,
    objects: BTreeSet<(u64, usize)>,
    restartable: BTreeSet<(u64, usize)>,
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
    /// The device may still cache writes of an earlier attempt that failed.
    /// They read as done, so a flush makes them durable first. The home sectors and the log sectors that hide torn records become
    /// durable before the unmount record. A crash can leave any of these
    /// sectors unwritten: recovery then finds the same transactions and
    /// produces the same sectors. An object that spans sectors gets its first
    /// sector last. That sector holds the object's LSN, and Linux does not
    /// replay an object whose LSN is current. Only flushes if the log is
    /// already clean and has no torn records. The device must be unchanged
    /// since this plan was prepared.
    ///
    /// # Errors
    /// Returns the errors of [`Self::home_writes`] before any write. After a
    /// failed write or flush, prepare a new plan before retrying.
    pub fn publish(&self, device: &mut impl SectorDevice) -> Result<(), Error> {
        device.flush()?;
        let mut sectors = self.stale_log.clone();
        let mut first_sectors = Vec::new();
        for (offset, bytes) in self.home_writes(device)? {
            let starts_object = self.restartable.iter().any(|&(start, _)| start == offset);
            let group = if starts_object { &mut first_sectors } else { &mut sectors };
            group.push((offset, bytes.try_into().map_err(|_| Error::Corrupt)?));
        }
        for group in [&sectors, &first_sectors] {
            if !group.is_empty() { write_durably(device, group)?; }
        }
        if self.checkpoint.is_empty() { return Ok(()); }
        write_durably(device, &self.checkpoint)
    }

    /// Returns changed sectors when each object can be recovered after an interrupted write.
    ///
    /// Attribute, B-tree, directory and symbolic-link blocks whose first logged image is complete can be
    /// rebuilt after a torn home write. Other objects may change at most one sector.
    /// The reader must still refer to the unchanged device used to prepare this plan.
    ///
    /// # Errors
    /// Returns an error if the device cannot be read or an object spans changed sectors.
    pub fn home_writes(&self, reader: &impl BlockReader) -> Result<Vec<(u64, &[u8])>, Error> {
        let mut changed = BTreeSet::new();
        let mut writes = Vec::new();
        for (offset, bytes) in self.writes() {
            if reader.read_at(offset, SECTOR_SIZE).ok_or(Error::Io)? != bytes {
                changed.insert(offset / SECTOR_SIZE as u64);
                writes.push((offset, bytes));
            }
        }
        for &(offset, length) in &self.objects {
            let end = offset.checked_add(length as u64).ok_or(Error::Corrupt)?;
            let first = offset / SECTOR_SIZE as u64;
            let last = (end - 1) / SECTOR_SIZE as u64;
            if !self.restartable.contains(&(offset, length))
                && changed.range(first..=last).take(2).count() > 1 { return Err(Error::Unsupported); }
        }
        Ok(writes)
    }
}

/// A full reverse-map buffer record prepared for an XFS recovery log.
///
/// These bytes form a durability plan only. A publisher must first validate
/// reverse-map semantics and recovery's ability to supersede earlier partial
/// updates. The device must remain exclusively held from preparation through
/// publication. This plan does not authorize changing any home sectors.
#[derive(Debug)]
pub struct PreparedRmapAppend {
    offset: u64,
    header: [u8; SECTOR_SIZE],
    payload: Vec<[u8; SECTOR_SIZE]>,
}

impl PreparedRmapAppend {
    /// Returns the log payload sectors to write and flush before the header.
    pub fn payload_writes(&self) -> impl Iterator<Item = (u64, &[u8; SECTOR_SIZE])> + '_ {
        self.payload.iter().enumerate().map(|(index, sector)| {
            (self.offset + (index as u64 + 1) * SECTOR_SIZE as u64, sector)
        })
    }

    /// Returns the header sector to write after the payload is durable.
    ///
    /// A successful flush of this sector is required before any home write.
    pub fn publication_header(&self) -> (u64, &[u8; SECTOR_SIZE]) {
        (self.offset, &self.header)
    }
}

/// Prepares a full-buffer log record for a reverse-map block staged by recovery.
///
/// This supports 512-byte log sectors with an unstriped, first-cycle v2 log.
/// The home block must already be staged by production replay. In particular,
/// logs with reverse-map intent items and logs with a prior full image for this
/// block are refused. The result contains log writes only.
///
/// # Errors
/// Returns an error for I/O failure, invalid metadata, or unsupported replay,
/// log geometry, log space, or home block.
pub fn prepare_rmap_append(
    reader: &impl BlockReader, home_offset: u64,
) -> Result<PreparedRmapAppend, Error> {
    let superblock = rmap_recovery_superblock(reader)?;
    if !home_offset.is_multiple_of(u64::from(superblock.block_size)) {
        return Err(Error::Unsupported);
    }
    let log_offset = superblock.fsb_offset(superblock.log_start)?;
    let raw = read_log(&superblock, reader, log_offset)?;
    let plan = stage_log(&superblock, reader, ReverseMapReplay::Refuse, log_offset, &raw)?;
    if !plan.objects.contains(&(home_offset, log::RECOVERY_BUFFER_BYTES)) {
        return Err(Error::Unsupported);
    }
    let home_sector = home_offset / SECTOR_SIZE as u64;
    let mut image = Vec::with_capacity(log::RECOVERY_BUFFER_BYTES);
    for sector in home_sector..home_sector + (log::RECOVERY_BUFFER_BYTES / SECTOR_SIZE) as u64 {
        image.extend_from_slice(plan.writes.get(&sector).ok_or(Error::Corrupt)?);
    }
    if be32(&image, 0)? != 0x524d_4233 || be64(&image, 16)? != home_sector {
        return Err(Error::Unsupported);
    }
    let append = log::prepare_full_btree_append(&raw, &superblock.filesystem_uuid, home_sector, &image)?;
    let offset = log_offset.checked_add((append.head * SECTOR_SIZE) as u64).ok_or(Error::Corrupt)?;
    Ok(PreparedRmapAppend { offset, header: append.header, payload: append.payload })
}

fn rmap_recovery_superblock(reader: &impl BlockReader) -> Result<Superblock, Error> {
    let sector = reader.read_at(0, SECTOR_SIZE).ok_or(Error::Io)?;
    let superblock = Superblock::decode(&sector, crate::MountMode::ReadOnly)?;
    if usize::from(superblock.sector_size) != SECTOR_SIZE
        || !matches!((sector[193], be16(&sector, 194)?), (0, 0) | (9, 512))
        || !matches!(be32(&sector, 196)?, 0 | 1 | 512)
        || superblock.block_size as usize != log::RECOVERY_BUFFER_BYTES
        || !superblock.rmapbt
    {
        return Err(Error::Unsupported);
    }
    Ok(superblock)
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
/// The plan does not write or clear the log. It supports allocation-group and
/// B-tree buffers, inode initialization, inode updates without owner changes,
/// and the lists of deleted files.
/// Replayed B-map buffers must be reachable from the owner's data fork. Complete
/// attribute blocks require a single transaction and a validated owner tree.
/// Completed extent frees are supported. Reverse-map intents are refused
/// pending validation of the replayed mappings. Plans over 128 MiB are
/// unsupported. Callers must keep the device quiescent while
/// using the plan.
///
/// # Errors
/// Returns an error for invalid metadata, unsupported recovery items, or I/O failure.
pub fn prepare_replay(superblock: &Superblock, reader: &impl BlockReader) -> Result<PreparedReplay, Error> {
    stage_replay(superblock, reader, ReverseMapReplay::Refuse)
}

/// Checks completed written-data unmaps using each done transaction's staged
/// reverse-map state before and after replay. Requires at least one matching
/// intent and done pair and a single reverse-map root leaf per affected group.
/// The caller must keep the device unchanged while validation runs.
///
/// # Errors
/// Returns an error for unsupported intent or tree shapes, mismatched mappings,
/// invalid metadata, or I/O failure.
pub fn validate_rmap_unmaps(superblock: &Superblock, reader: &impl BlockReader) -> Result<(), Error> {
    stage_replay(superblock, reader, ReverseMapReplay::ValidateUnmaps).map(|_| ())
}

#[derive(PartialEq, Eq)]
enum ReverseMapReplay {
    Refuse,
    ValidateUnmaps,
    VerifiedRestartUnmaps(rmap_home::VerifiedUnmaps),
    #[cfg(test)]
    CompareWithLinux,
}

fn stage_replay(
    superblock: &Superblock,
    reader: &impl BlockReader,
    reverse_map_replay: ReverseMapReplay,
) -> Result<PreparedReplay, Error> {
    match superblock.check_clean_log(reader) {
        Ok(()) if reverse_map_replay == ReverseMapReplay::ValidateUnmaps => return Err(Error::Unsupported),
        Ok(()) => return Ok(PreparedReplay::default()),
        Err(Error::NeedsRecovery) => {},
        Err(error) => return Err(error),
    }
    let log_offset = superblock.fsb_offset(superblock.log_start)?;
    let raw = read_log(superblock, reader, log_offset)?;
    stage_log(superblock, reader, reverse_map_replay, log_offset, &raw)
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

fn stage_log(
    superblock: &Superblock,
    reader: &impl BlockReader,
    reverse_map_replay: ReverseMapReplay,
    log_offset: u64,
    raw: &[u8],
) -> Result<PreparedReplay, Error> {
    let uuid = &superblock.filesystem_uuid;
    let head = log::head_after(raw, log::discover(raw, uuid)?.head())?;
    let stale_log = log::device_sectors(log_offset, log::stale_sectors(raw, head)?);
    let Some(checkpoint) = log::prepare_clean_checkpoint(raw, uuid)? else {
        if reverse_map_replay == ReverseMapReplay::ValidateUnmaps {
            return Err(Error::Unsupported);
        }
        return Ok(PreparedReplay { stale_log, ..PreparedReplay::default() });
    };
    let replay = stage_transactions(superblock, reader, reverse_map_replay, &log::transactions(raw, uuid)?)?;
    Ok(PreparedReplay { stale_log, checkpoint: log::device_sectors(log_offset, checkpoint.sectors), ..replay })
}

fn stage_transactions(
    superblock: &Superblock,
    reader: &impl BlockReader,
    reverse_map_replay: ReverseMapReplay,
    transactions: &[log::Transaction],
) -> Result<PreparedReplay, Error> {
    log::ensure_completed_intents(transactions)?;
    let dispositions = log::buffer_cancellations(transactions, superblock)?;
    if reverse_map_replay == ReverseMapReplay::Refuse
        && transactions.iter().flat_map(|transaction| &transaction.items).any(|item| {
            matches!(item.regions[0].get(..2), Some([0x40 | 0x41, 0x12]))
        })
    {
        return Err(Error::Unsupported);
    }
    let mut staged = Staged::new(superblock, reader);
    let mut objects = BTreeSet::new();
    let mut updated_bmap_blocks = BTreeSet::new();
    let mut attr_blocks = BTreeMap::<u64, Vec<u64>>::new();
    let mut attr_objects = BTreeSet::new();
    let mut file_blocks = BTreeMap::<u64, BTreeSet<u64>>::new();
    // Directories and attributes have the same kind of node.
    let mut nodes = Vec::new();
    let mut restartable = BTreeSet::new();
    let mut updated_inodes = BTreeSet::new();
    let mut unmap_validation = (reverse_map_replay == ReverseMapReplay::ValidateUnmaps)
        .then(rmap::UnmapValidation::default);
    for (transaction, row) in transactions.iter().zip(dispositions) {
        let completed_unmaps = match &mut unmap_validation {
            Some(validation) => validation.before_transaction(superblock, &staged, transaction)?,
            None => Vec::new(),
        };
        for (item, disposition) in transaction.items.iter().zip(&row) {
            if *disposition != ReplayDisposition::Apply { continue; }
            let kind = u16::from_le_bytes(item.regions[0][..2].try_into().map_err(|_| Error::Corrupt)?);
            match kind {
                0x123c => {
                    let buffer = log::decode_buffer_item(item)?;
                    match buffer.action {
                        BufferAction::Update { inode_buffer: false, .. } => {}
                        // Inodes come first.
                        BufferAction::Update { inode_buffer: true, .. } => continue,
                        BufferAction::Cancel => return Err(Error::Unsupported),
                    }
                    let offset = buffer.block.checked_mul(SECTOR_SIZE as u64).ok_or(Error::Corrupt)?;
                    if objects.insert((offset, buffer.bytes)) && buffer.is_full_block() {
                        restartable.insert((offset, buffer.bytes));
                    }
                    let old = staged.read_at(offset, buffer.bytes).ok_or(Error::Io)?;
                    let bytes = log::prepare_buffer_update(superblock, item, &old, transaction.lsn)?;
                    if matches!(buffer.action, BufferAction::Update { buffer_type: 16, .. }) {
                        if transactions.len() != 1 || !attr_objects.insert((offset, buffer.bytes)) {
                            return Err(Error::Unsupported);
                        }
                        attr_blocks.entry(be64(&bytes, 48)?).or_default().push(offset);
                    }
                    if matches!(buffer.action, BufferAction::Update { buffer_type: NODE_BUFFER, .. }) {
                        nodes.push((be64(&bytes, 48)?, offset, buffer.bytes));
                    }
                    let owner_at = match buffer.action {
                        BufferAction::Update { buffer_type: SYMLINK_BUFFER, .. } => Some(32),
                        BufferAction::Update { buffer_type: SINGLE_BUFFER | DATA_BUFFER | FREE_BUFFER, .. } => Some(40),
                        BufferAction::Update { buffer_type: INDEX_BUFFER | LEAF_BUFFER, .. } => Some(48),
                        _ => None,
                    };
                    if let Some(owner_at) = owner_at { file_blocks.entry(be64(&bytes, owner_at)?).or_default().insert(offset); }
                    if be32(&bytes, 0)? == 0x424d4133 {
                        let block = offset / u64::from(superblock.block_size);
                        let agno = block / u64::from(superblock.ag_blocks);
                        let agbno = block % u64::from(superblock.ag_blocks);
                        let fsb = (agno << superblock.ag_block_log) | agbno;
                        updated_bmap_blocks.insert((be64(&bytes, 56)?, fsb));
                    }
                    staged.stage(offset, &bytes)?;
                }
                0x123f => {
                    for write in log::prepare_inode_creation(superblock, item)? {
                        objects.insert((write.offset, write.data.len()));
                        staged.stage(write.offset, &write.data)?;
                    }
                }
                0x1236 | 0x1237 => log::validate_extent_intent(item)?,
                0x1240 | 0x1241 => {
                    if reverse_map_replay != ReverseMapReplay::ValidateUnmaps {
                        log::decode_reverse_map_intent(superblock, item)?;
                    }
                }
                0x123b => {},
                _ => return Err(Error::Unsupported),
            }
        }
        for (item, disposition) in transaction.items.iter().zip(&row) {
            if *disposition != ReplayDisposition::Apply || item.regions[0][..2] != 0x123bu16.to_le_bytes() { continue; }
            let inode = log::decode_inode_item(item, usize::from(superblock.inode_size))?;
            updated_inodes.insert(inode.inode);
            let offset = inode.block.checked_mul(SECTOR_SIZE as u64)
                .and_then(|start| start.checked_add(inode.offset as u64)).ok_or(Error::Corrupt)?;
            objects.insert((offset, usize::from(superblock.inode_size)));
            let old = staged.read_at(offset, usize::from(superblock.inode_size)).ok_or(Error::Io)?;
            let bytes = log::prepare_inode_update(superblock, item, &old, transaction.lsn)?;
            staged.stage(offset, &bytes)?;
        }
        for (item, disposition) in transaction.items.iter().zip(&row) {
            if *disposition != ReplayDisposition::Apply || item.regions[0][..2] != 0x123cu16.to_le_bytes()
                || !matches!(log::decode_buffer_item(item)?.action, BufferAction::Update { inode_buffer: true, .. }) { continue; }
            for (offset, bytes) in log::prepare_next_unlinked(superblock, &staged, item)? {
                objects.insert((offset, bytes.len()));
                staged.stage(offset, &bytes)?;
            }
        }
        for proof in completed_unmaps {
            proof.verify(superblock, &staged, transaction.lsn)?;
        }
    }
    if let Some(validation) = unmap_validation {
        validation.finish()?;
    }
    validate_recovery_state(superblock, &staged)?;
    for (owner, fsb) in updated_bmap_blocks {
        let inode = superblock.read_inode(&staged, owner)?;
        if !superblock.btree_contains(&staged, &inode, fsb)? { return Err(Error::Unsupported); }
    }
    for (owner, offset, bytes) in nodes {
        let inode = superblock.read_inode(&staged, owner)?;
        // Of all files, only directories have such nodes in their data.
        if inode.mode & 0xf000 == 0x4000 && maps_block(superblock, &superblock.extents(&staged, &inode)?, offset)? {
            file_blocks.entry(owner).or_default().insert(offset);
        } else {
            if transactions.len() != 1 || !attr_objects.insert((offset, bytes)) { return Err(Error::Unsupported); }
            attr_blocks.entry(owner).or_default().push(offset);
        }
    }
    for (owner, offsets) in file_blocks {
        let inode = superblock.read_inode(&staged, owner)?;
        let extents = superblock.extents(&staged, &inode)?;
        if inode.mode & 0xf000 == 0xa000 { superblock.read_link(&staged, &inode)?; }
        else { BlockDirectory::read(superblock, &staged, &inode, &extents)?; }
        for offset in offsets {
            if !maps_block(superblock, &extents, offset)? { return Err(Error::Unsupported); }
        }
    }
    for (owner, offsets) in attr_blocks {
        if !updated_inodes.contains(&owner) { return Err(Error::Unsupported); }
        let inode = superblock.read_inode(&staged, owner)?;
        let shift = u32::from(superblock.inodes_per_block_log);
        let inode_offset = superblock.fsb_offset(owner >> shift)?
            .checked_add((owner & ((1u64 << shift) - 1)) * u64::from(superblock.inode_size)).ok_or(Error::Corrupt)?;
        let raw_inode = staged.read_at(inode_offset, usize::from(superblock.inode_size)).ok_or(Error::Io)?;
        if be64(&raw_inode, 112)? != transactions[0].lsn { return Err(Error::Unsupported); }
        superblock.validate_replayed_attr_blocks(&staged, &inode, &offsets)?;
    }
    for &(offset, length) in &attr_objects {
        let end = offset.checked_add(length as u64).ok_or(Error::Corrupt)?;
        if objects.iter().any(|&(other, size)| {
            (other, size) != (offset, length) && other < end
                && other.checked_add(size as u64).is_none_or(|other_end| offset < other_end)
        }) { return Err(Error::Unsupported); }
    }
    restartable.append(&mut attr_objects);
    stage_counters(superblock, &mut staged)?;
    objects.insert((0, usize::from(superblock.sector_size)));
    superblock.read_root(&staged)?;
    Ok(PreparedReplay { writes: staged.writes, objects, restartable, ..PreparedReplay::default() })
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
    if &Superblock::decode(&raw, crate::MountMode::ReadOnly)? != superblock { return Err(Error::Corrupt); }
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
    if inodes == superblock.inode_count && free_inodes == superblock.free_inodes && free_blocks == superblock.free_blocks {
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
/// Returns `Unsupported` for CoW staging records, and an error for unreadable
/// or invalid allocation-group and refcount metadata and lists of deleted files.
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

#[cfg(test)]
mod tests {
    extern crate std;

    mod home_supersession;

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
    fn btree_reference_check_rejects_a_block_not_owned_by_the_inode() {
        let (superblock, image) = clean_image();
        let root = superblock.read_root(&image).unwrap();
        assert_eq!(superblock.btree_contains(&image, &root, 51), Ok(false));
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
        let blocks = BTreeSet::from([(2048 * 512, 2048), (2052 * 512, 2048)]);
        let plan = PreparedReplay {
            writes, objects: blocks.clone(), restartable: blocks,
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
    fn home_plan_refuses_a_partially_replaced_metadata_object() {
        let (_, image) = clean_image();
        let first = 2048;
        let mut writes = BTreeMap::new();
        for sector in [first, first + 1] {
            let mut bytes = image.read_at(sector * 512, 512).unwrap();
            bytes[0] ^= 1;
            writes.insert(sector, bytes);
        }
        let mut objects = BTreeSet::new();
        objects.insert((first * 512, 1024));
        let plan = PreparedReplay { writes, objects, ..PreparedReplay::default() };
        assert_eq!(plan.home_writes(&image), Err(Error::Unsupported));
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
        assert!(stage_transactions(&superblock, &image, ReverseMapReplay::Refuse, &transactions).is_ok());
    }

    #[test]
    #[ignore = "requires Linux-produced attribute split and recovered XFS images"]
    fn recovers_linux_full_attribute_images_across_home_write_cuts() {
        let image = Image(Mutex::new(File::open(std::env::var("XFS_ATTR_FIXTURE").unwrap()).unwrap()));
        let mut linux = File::open(std::env::var("XFS_ATTR_RECOVERED").unwrap()).unwrap();
        let superblock = Superblock::decode(&image.read_at(0, 512).unwrap(), crate::MountMode::ReadOnly).unwrap();
        let log_offset = superblock.fsb_offset(superblock.log_start).unwrap();
        let log_size = u64::from(superblock.log_blocks) * u64::from(superblock.block_size);
        let raw = image.read_at(log_offset, log_size as usize).unwrap();
        let transactions = log::transactions(&raw, &superblock.filesystem_uuid).unwrap();
        let full = transactions[0].items.iter().find(|item| {
            matches!(log::decode_buffer_item(item), Ok(log::BufferItem {
                action: BufferAction::Update { buffer_type: 16, .. }, ..
            }))
        }).unwrap();
        let buffer = log::decode_buffer_item(full).unwrap();
        let old = image.read_at(buffer.block * 512, buffer.bytes).unwrap();
        for at in [8usize, 16, 32, 48] {
            let mut corrupt = log::LogItem { regions: full.regions.clone() };
            if at == 48 { corrupt.regions[1][48..56].fill(0); }
            else { corrupt.regions[1][at] ^= 1; }
            assert_eq!(log::prepare_buffer_update(&superblock, &corrupt, &old, transactions[0].lsn), Err(Error::Corrupt));
        }
        let mut partial = log::LogItem { regions: full.regions.clone() };
        partial.regions[0][23] &= 0x7f;
        partial.regions[1].truncate(buffer.bytes - 128);
        assert_eq!(log::prepare_buffer_update(&superblock, &partial, &old, transactions[0].lsn), Err(Error::Unsupported));
        let mut corrupt_log = raw.clone();
        corrupt_log[2 * 512 + 512 + 256] ^= 1;
        assert!(log::transactions(&corrupt_log, &superblock.filesystem_uuid).unwrap().is_empty());
        let plan = prepare_replay(&superblock, &image).unwrap();
        assert_eq!(plan.restartable.len(), 6);
        let writes = plan.home_writes(&image).unwrap();
        assert!(writes.len() > 12);
        let staged = Staged { source: &image, superblock: &superblock, writes: plan.writes.clone() };
        let root = superblock.read_root(&staged).unwrap();
        let entry = superblock.read_dir(&staged, &root).unwrap().into_iter()
            .find(|entry| entry.name == b"attr-marker").unwrap();
        let inode = superblock.read_inode(&staged, entry.inode).unwrap();
        let attrs = superblock.xattrs(&staged, &inode).unwrap();
        assert_eq!(superblock.validate_replayed_attr_blocks(&staged, &root, &[192 * 512]), Err(Error::Corrupt));
        assert_eq!(superblock.validate_replayed_attr_blocks(&staged, &inode, &[8 * 512]), Err(Error::Corrupt));
        assert_eq!(attrs.iter().filter(|attr| attr.flags & 8 == 0).count(), 48);
        assert!(attrs.iter().any(|attr| attr.name == b"entry047" && attr.value.len() == 192 && attr.value[0] == 47));
        for &(offset, bytes) in &writes {
            if offset == 0 { continue; }
            linux.seek(SeekFrom::Start(offset)).unwrap();
            let mut expected = vec![0; bytes.len()];
            linux.read_exact(&mut expected).unwrap();
            assert_eq!(bytes, expected, "Linux home sector at {offset}");
        }
        let mut interrupted = Staged::new(&superblock, &image);
        for &(offset, bytes) in &writes {
            interrupted.stage(offset, bytes).unwrap();
            let current = Superblock::decode(&interrupted.read_at(0, 512).unwrap(), crate::MountMode::ReadOnly).unwrap();
            let recovered = prepare_replay(&current, &interrupted).unwrap_or_else(|error| panic!("restart after {offset}: {error:?}"));
            recovered.home_writes(&interrupted).unwrap();
            let view = Staged { source: &interrupted, superblock: &superblock, writes: recovered.writes };
            for &(at, expected) in &writes {
                assert_eq!(view.read_at(at, expected.len()).unwrap(), expected, "restart after {offset}, sector {at}");
            }
        }
    }

    #[test]
    #[ignore = "requires Linux-produced extent-free intent and done log"]
    fn stages_linux_reverse_map_intents_without_enabling_publication() {
        let image = Image(Mutex::new(File::open(std::env::var("XFS_EFI_FIXTURE").unwrap()).unwrap()));
        let superblock = Superblock::decode(&image.read_at(0, 512).unwrap(), crate::MountMode::ReadOnly).unwrap();
        let offset = superblock.fsb_offset(superblock.log_start).unwrap();
        let size = u64::from(superblock.log_blocks) * u64::from(superblock.block_size);
        let raw = image.read_at(offset, size as usize).unwrap();
        let transactions = log::transactions(&raw, &superblock.filesystem_uuid).unwrap();
        let mut intents = BTreeMap::new();
        let mut done = 0;
        let mut rui = 0;
        let mut rud = 0;
        let mut first_intent = None;
        let mut first_reverse_map_intent = None;
        for (index, transaction) in transactions.iter().enumerate() {
            for item in &transaction.items {
                let first = &item.regions[0];
                let kind = u16::from_le_bytes(first[..2].try_into().unwrap());
                if matches!(kind, 0x1236 | 0x1237) {
                    log::validate_extent_intent(item).unwrap();
                    assert_eq!(u32::from_le_bytes(first[4..8].try_into().unwrap()), 1);
                    assert_eq!(first.len(), 32);
                    let id = u64::from_le_bytes(first[8..16].try_into().unwrap());
                    let block = u64::from_le_bytes(first[16..24].try_into().unwrap());
                    let blocks = u32::from_le_bytes(first[24..28].try_into().unwrap());
                    assert!(id != 0 && blocks != 0);
                    superblock.fsb_offset(block).unwrap();
                    if kind == 0x1236 {
                        first_intent.get_or_insert(index);
                        assert!(intents.insert(id, (block, blocks)).is_none());
                    } else {
                        assert_eq!(intents.remove(&id), Some((block, blocks)));
                        done += 1;
                    }
                } else if kind == 0x1240 {
                    log::decode_reverse_map_intent(&superblock, item).unwrap();
                    first_reverse_map_intent.get_or_insert(index);
                    rui += 1;
                } else if kind == 0x1241 {
                    log::decode_reverse_map_intent(&superblock, item).unwrap();
                    rud += 1;
                }
            }
        }
        assert_eq!((done, rui, rud), (3, 2, 2));
        assert!(intents.is_empty());
        assert_eq!(log::ensure_completed_intents(&transactions), Ok(()));
        for index in [first_intent.unwrap(), first_reverse_map_intent.unwrap()] {
            assert_eq!(
                log::ensure_completed_intents(&transactions[..=index]),
                Err(Error::Unsupported),
                "unfinished intent at transaction {index}",
            );
        }
        let recovered_path = std::env::var("XFS_EFI_LINUX_RECOVERED").unwrap();
        let linux = Image(Mutex::new(File::open(recovered_path).unwrap()));
        assert!(matches!(prepare_replay(&superblock, &image), Err(Error::Unsupported)));
        assert_eq!(validate_rmap_unmaps(&superblock, &image), Ok(()));
        let plan = stage_replay(&superblock, &image, ReverseMapReplay::CompareWithLinux).unwrap();
        assert_eq!(plan.home_writes(&image), Err(Error::Unsupported));
        for (offset, bytes) in plan.writes().filter(|(offset, _)| *offset != 0) {
            assert_eq!(bytes, linux.read_at(offset, bytes.len()).unwrap(), "Linux home sector at {offset}");
        }
        let original_agf = image.read_at(512, 512).unwrap();
        let rmap_offset = u64::from(be32(&original_agf, 24).unwrap()) * u64::from(superblock.block_size);
        assert!(matches!(prepare_rmap_append(&image, rmap_offset), Err(Error::Unsupported)));
        let rmap_end = rmap_offset + u64::from(superblock.block_size);
        let mut changed_sectors = Vec::new();
        for (offset, bytes) in plan.writes() {
            if (rmap_offset..rmap_end).contains(&offset)
                && bytes != image.read_at(offset, bytes.len()).unwrap()
            {
                changed_sectors.push(offset / SECTOR_SIZE as u64);
            }
        }
        assert_eq!(changed_sectors, [40, 41, 42], "reverse-map home sectors");

        let mut pending_checkpoint = Staged {
            source: &image,
            superblock: &superblock,
            writes: plan.writes,
        };
        assert!(pending_checkpoint.writes.remove(&0).is_some());
        let pending_plan = stage_replay(
            &superblock,
            &pending_checkpoint,
            ReverseMapReplay::CompareWithLinux,
        )
        .unwrap();
        let pending_writes = pending_plan.home_writes(&pending_checkpoint).unwrap();
        assert_eq!(pending_writes.len(), 1);
        assert_eq!(pending_writes[0].0, 0);
        assert!(matches!(
            prepare_replay(&superblock, &pending_checkpoint),
            Err(Error::Unsupported)
        ));
        assert_eq!(validate_rmap_unmaps(&superblock, &pending_checkpoint), Err(Error::Unsupported));
        let recovered = Superblock::decode(&linux.read_at(0, 512).unwrap(), crate::MountMode::ReadOnly).unwrap();
        let root = recovered.read_root(&linux).unwrap();
        let entries = recovered.read_dir(&linux, &root).unwrap();
        let target = entries.iter().find(|entry| entry.name == b"extent-marker").unwrap();
        let spacer = entries.iter().find(|entry| entry.name == b"extent-spacer").unwrap();
        assert_eq!(recovered.read_inode(&linux, target.inode).unwrap().size, 0);
        let spacer = recovered.read_inode(&linux, spacer.inode).unwrap();
        assert!(spacer.size >= 128 * 4096);
        assert_eq!(recovered.read_file(&linux, &spacer, 127 * 4096, 1).unwrap(), [1]);
    }

    #[test]
    #[ignore = "requires a Linux-produced extent-free intent and done log"]
    fn refuses_mismatched_reverse_map_unmaps_in_linux_transactions() {
        let path = std::env::var("XFS_EFI_FIXTURE").unwrap();
        let image = Image(Mutex::new(File::open(path).unwrap()));
        let superblock = Superblock::decode(&image.read_at(0, SECTOR_SIZE).unwrap(), crate::MountMode::ReadOnly).unwrap();
        let log_offset = superblock.fsb_offset(superblock.log_start).unwrap();
        let raw = read_log(&superblock, &image, log_offset).unwrap();
        let uuid = &superblock.filesystem_uuid;

        let changes = [
            (16, 137u64.to_le_bytes().to_vec(), "owner"),
            (24, 91u64.to_le_bytes().to_vec(), "physical start"),
            (32, 33u64.to_le_bytes().to_vec(), "logical offset"),
            (40, 31u32.to_le_bytes().to_vec(), "fewer blocks than removed"),
            (44, (3u32 | (1 << 29)).to_le_bytes().to_vec(), "unwritten flag"),
            (44, 4u32.to_le_bytes().to_vec(), "shared unmap"),
        ];
        for (at, changed, field) in changes {
            let mut transactions = log::transactions(&raw, uuid).unwrap();
            let rui = transactions.iter_mut().flat_map(|tx| tx.items.iter_mut())
                .find(|item| item.regions[0].starts_with(&0x1240u16.to_le_bytes())).unwrap();
            rui.regions[0][at..at + changed.len()].copy_from_slice(&changed);
            let result = stage_transactions(
                &superblock, &image, ReverseMapReplay::ValidateUnmaps, &transactions,
            );
            assert!(matches!(result, Err(Error::Unsupported)), "mismatched {field}");
        }

        let mut transactions = log::transactions(&raw, uuid).unwrap();
        let (transaction, position) = transactions.iter_mut().find_map(|tx| {
            let position = tx.items.iter()
                .position(|item| item.regions[0].starts_with(&0x1240u16.to_le_bytes()))?;
            Some((tx, position))
        }).unwrap();
        transaction.items.remove(position);
        assert_eq!(log::ensure_completed_intents(&transactions), Ok(()));
        assert!(matches!(
            stage_transactions(&superblock, &image, ReverseMapReplay::ValidateUnmaps, &transactions),
            Err(Error::Unsupported)
        ), "done item without its intent");
    }

    #[test]
    #[ignore = "requires Linux-produced fragmented dirty and recovered XFS images"]
    fn appends_reverse_map_record_after_the_payload_is_durable() {
        use std::io::Write;

        let open = |name| Image(Mutex::new(File::open(std::env::var(name).unwrap()).unwrap()));
        let image = open("XFS_EXTFREE_FIXTURE");
        let linux = open("XFS_EXTFREE_RECOVERED");
        let superblock = Superblock::decode(&image.read_at(0, SECTOR_SIZE).unwrap(), crate::MountMode::ReadOnly).unwrap();
        let log_offset = superblock.fsb_offset(superblock.log_start).unwrap();
        let original = read_log(&superblock, &image, log_offset).unwrap();
        let uuid = &superblock.filesystem_uuid;
        let original_state = log::LogState::NeedsReplay { head: 169, tail: 2 };
        assert_eq!(log::discover(&original, uuid), Ok(original_state));
        let original_transactions = log::transactions(&original, uuid).unwrap();

        let home = 40 * SECTOR_SIZE as u64;
        let linux_block = linux.read_at(home, log::RECOVERY_BUFFER_BYTES).unwrap();
        let append = prepare_rmap_append(&image, home).unwrap();
        let writes: Vec<_> = append.payload_writes().collect();
        assert_eq!(writes.len(), 9);
        let (header_offset, header) = append.publication_header();
        assert_eq!(header_offset, log_offset + 169 * SECTOR_SIZE as u64);
        assert_eq!(writes[0].0, header_offset + SECTOR_SIZE as u64);
        assert!(writes.windows(2).all(|pair| pair[1].0 - pair[0].0 == SECTOR_SIZE as u64));

        let output = std::env::var_os("XFS_APPEND_LOG_OUTPUT").map(std::path::PathBuf::from);
        let export = |name, bytes: &[u8]| {
            if let Some(directory) = &output {
                File::create_new(directory.join(name)).unwrap().write_all(bytes).unwrap();
            }
        };
        export("original.log", &original);
        let mut log_bytes = original.clone();
        for cut in 0..(1 << writes.len()) {
            for (index, &(offset, bytes)) in writes.iter().enumerate() {
                let at = (offset - log_offset) as usize;
                let sector = at..at + SECTOR_SIZE;
                if cut & (1 << index) == 0 {
                    log_bytes[sector.clone()].copy_from_slice(&original[sector]);
                } else {
                    log_bytes[sector].copy_from_slice(bytes);
                }
            }
            assert_eq!(log::discover(&log_bytes, uuid), Ok(original_state), "payload cut {cut:#x}");
            assert_eq!(log::transactions(&log_bytes, uuid).unwrap(), original_transactions, "payload cut {cut:#x}");
        }
        export("payload-durable.log", &log_bytes);

        let retry_view = Staged {
            source: &image,
            superblock: &superblock,
            writes: writes.iter().map(|(offset, bytes)| (*offset / SECTOR_SIZE as u64, bytes.to_vec())).collect(),
        };
        let retry = prepare_rmap_append(&retry_view, home).unwrap();
        assert_eq!(retry.publication_header(), append.publication_header());
        assert!(retry.payload_writes().eq(append.payload_writes()));

        let at = (header_offset - log_offset) as usize;
        log_bytes[at..at + SECTOR_SIZE].copy_from_slice(header);
        export("published.log", &log_bytes);
        assert_eq!(log::discover(&log_bytes, uuid), Ok(log::LogState::NeedsReplay { head: 179, tail: 2 }));
        let mut transactions = log::transactions(&log_bytes, uuid).unwrap();
        let appended = transactions.pop().unwrap();
        assert_eq!(transactions, original_transactions);
        assert_eq!((appended.lsn, appended.items.len()), ((1u64 << 32) | 169, 1));
        let buffer = log::decode_buffer_item(&appended.items[0]).unwrap();
        assert_eq!((buffer.block, buffer.bytes), (40, log::RECOVERY_BUFFER_BYTES));
        assert!(matches!(buffer.action, BufferAction::Update { inode_buffer: false, buffer_type: 4, chunks }
            if chunks == [log::BufferChunk { offset: 0, data: &linux_block }]));

        let mut published = retry_view;
        published.writes.insert(header_offset / SECTOR_SIZE as u64, header.to_vec());
        assert!(matches!(prepare_rmap_append(&published, home), Err(Error::Unsupported)));
        let replay = prepare_replay(&superblock, &published).unwrap();
        assert_eq!(replay.home_writes(&published), Err(Error::Unsupported));
    }

    #[test]
    #[ignore = "requires Linux-produced fragmented dirty and recovered XFS images"]
    fn prepares_linux_inode_btree_updates_matching_linux_recovery() {
        let image = Image(Mutex::new(File::open(std::env::var("XFS_EXTFREE_FIXTURE").unwrap()).unwrap()));
        let mut linux = File::open(std::env::var("XFS_EXTFREE_RECOVERED").unwrap()).unwrap();
        let superblock = Superblock::decode(&image.read_at(0, 512).unwrap(), crate::MountMode::ReadOnly).unwrap();
        let offset = superblock.fsb_offset(superblock.log_start).unwrap();
        let size = u64::from(superblock.log_blocks) * u64::from(superblock.block_size);
        let raw = image.read_at(offset, size as usize).unwrap();
        let transactions = log::transactions(&raw, &superblock.filesystem_uuid).unwrap();
        let dispositions = log::buffer_cancellations(&transactions, &superblock).unwrap();
        let mut staged = Staged::new(&superblock, &image);
        let mut offsets = BTreeSet::new();
        let mut btree_roots = 0;
        for (tx, row) in transactions.iter().zip(dispositions) {
            for (item, disposition) in tx.items.iter().zip(row) {
                if disposition != ReplayDisposition::Apply || item.regions[0][..2] != 0x123bu16.to_le_bytes() { continue; }
                let inode = log::decode_inode_item(item, usize::from(superblock.inode_size)).unwrap();
                if matches!(inode.data_fork, Some(log::LoggedFork::Btree(_))) { btree_roots += 1; }
                let offset = inode.block * 512 + inode.offset as u64;
                let old = staged.read_at(offset, usize::from(superblock.inode_size)).unwrap();
                let update = log::prepare_inode_update(&superblock, item, &old, tx.lsn).unwrap();
                staged.stage(offset, &update).unwrap();
                offsets.insert(offset);
            }
        }
        assert!(btree_roots > 0);
        let plan = prepare_replay(&superblock, &image).unwrap();
        assert_eq!(plan.home_writes(&image), Err(Error::Unsupported));
        let view = Staged { source: &image, superblock: &superblock, writes: plan.writes.clone() };
        let root = superblock.read_root(&view).unwrap();
        let entries = superblock.read_dir(&view, &root).unwrap();
        let spacer = entries.iter().find(|entry| entry.name == b"extent-spacer").unwrap();
        let inode = superblock.read_inode(&view, spacer.inode).unwrap();
        assert_eq!(superblock.btree_contains(&view, &inode, 51), Ok(true));
        assert_eq!(superblock.btree_contains(&view, &inode, 1), Ok(false));
        assert_eq!(superblock.read_file(&view, &inode, 0, 1).unwrap(), [1]);
        assert_eq!(superblock.read_file(&view, &inode, 15 * 4096, 1).unwrap(), [1]);
        for (offset, actual) in plan.writes() {
            linux.seek(SeekFrom::Start(offset)).unwrap();
            let mut expected = vec![0; actual.len()];
            linux.read_exact(&mut expected).unwrap();
            if offset == 0 {
                let candidate = Superblock::decode(actual, crate::MountMode::ReadOnly).unwrap();
                let reference = Superblock::decode(&expected, crate::MountMode::ReadOnly).unwrap();
                assert_eq!((candidate.inode_count(), candidate.free_inodes(), candidate.free_blocks()),
                           (reference.inode_count(), reference.free_inodes(), reference.free_blocks()));
                continue;
            }
            assert_eq!(actual, expected, "home sector at offset {offset}");
        }
        for offset in offsets {
            let actual = staged.read_at(offset, usize::from(superblock.inode_size)).unwrap();
            linux.seek(SeekFrom::Start(offset)).unwrap();
            let mut expected = vec![0; actual.len()];
            linux.read_exact(&mut expected).unwrap();
            assert_eq!(actual, expected, "inode at offset {offset}");
        }
    }

    #[test]
    #[ignore = "writes a disposable Linux-produced dirty XFS clone"]
    fn applies_prepared_home_writes_and_clean_checkpoint_to_clone() {
        use std::io::Write;
        let path = std::env::var("XFS_RECOVERY_OUTPUT").unwrap();
        let image = Image(Mutex::new(std::fs::OpenOptions::new().read(true).write(true).open(path).unwrap()));
        let superblock = Superblock::decode(&image.read_at(0, 512).unwrap(), crate::MountMode::ReadOnly).unwrap();
        let plan = prepare_replay(&superblock, &image).unwrap();
        assert!(plan.is_needed());
        for (offset, bytes) in plan.home_writes(&image).unwrap() {
            {
                let mut file = image.0.lock().unwrap();
                file.seek(SeekFrom::Start(offset)).unwrap();
                file.write_all(bytes).unwrap();
                file.sync_all().unwrap();
            }
            let partial = Superblock::decode(&image.read_at(0, 512).unwrap(), crate::MountMode::ReadOnly).unwrap();
            let retry = prepare_replay(&partial, &image).unwrap();
            let view = Staged { source: &image, superblock: &partial, writes: retry.writes };
            for (expected_offset, expected) in plan.writes() {
                assert_eq!(view.read_at(expected_offset, expected.len()).unwrap(), expected);
            }
        }
        let mut file = image.0.lock().unwrap();
        for (offset, bytes) in &plan.checkpoint {
            file.seek(SeekFrom::Start(*offset)).unwrap();
            file.write_all(bytes).unwrap();
        }
        file.sync_all().unwrap();
        drop(file);
        let recovered = Superblock::decode(&image.read_at(0, 512).unwrap(), crate::MountMode::ReadOnly).unwrap();
        let retry = prepare_replay(&recovered, &image).unwrap();
        assert!(retry.writes.is_empty());
        assert!(!retry.is_needed());
    }

    #[test]
    #[ignore = "requires independently generated dirty and Linux-recovered XFS images"]
    fn prepares_linux_log_home_updates_matching_linux_recovery() {
        let dirty = std::env::var("XFS_DIRTY_FIXTURE").unwrap();
        let recovered = std::env::var("XFS_LINUX_RECOVERED").unwrap();
        let image = Image(Mutex::new(File::open(dirty).unwrap()));
        let superblock = Superblock::decode(&image.read_at(0, 512).unwrap(), crate::MountMode::ReadOnly).unwrap();
        let plan = prepare_replay(&superblock, &image).unwrap();
        assert!(!plan.writes.is_empty());
        assert!(!plan.home_writes(&image).unwrap().is_empty());
        let mut linux = File::open(recovered).unwrap();
        for (offset, bytes) in plan.writes() {
            if offset == 0 {
                let rebuilt = Superblock::decode(bytes, crate::MountMode::ReadOnly).unwrap();
                assert_eq!((rebuilt.inode_count(), rebuilt.free_inodes(), rebuilt.free_blocks()), (64, 55, 65496));
                continue;
            }
            linux.seek(SeekFrom::Start(offset)).unwrap();
            let mut expected = vec![0; bytes.len()];
            linux.read_exact(&mut expected).unwrap();
            assert_eq!(bytes, expected, "offset {offset}");
        }
        let staged = Staged { source: &image, superblock: &superblock, writes: plan.writes.clone() };
        let root = superblock.read_root(&staged).unwrap();
        let entries = superblock.read_dir(&staged, &root).unwrap();
        let marker = entries.iter().find(|entry| entry.name == b"dirty-marker").unwrap();
        let inode = superblock.read_inode(&staged, marker.inode).unwrap();
        assert_eq!(superblock.read_file(&staged, &inode, 0, 10).unwrap(), b"dirty-xfs\n");
    }
}
