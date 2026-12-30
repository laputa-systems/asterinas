// SPDX-License-Identifier: MPL-2.0

use alloc::{collections::BTreeMap, vec::Vec};

use crate::{
    BlockReader, Error, Extent, Superblock, be16, be32, be64, checksum,
    log::{self, ReverseMapIntent, ReverseMapUnmap, Transaction},
};

const LEAF_HEADER: usize = 56;
const RECORD_BYTES: usize = 24;
const ATTR_FORK: u64 = 1 << 63;
const BMAP_BLOCK: u64 = 1 << 62;
const UNWRITTEN: u64 = 1 << 61;
const LOGICAL_BLOCK_MASK: u64 = (1 << 54) - 1;
const FLAGS: u64 = ATTR_FORK | BMAP_BLOCK | UNWRITTEN;

#[derive(Default)]
pub(super) struct UnmapValidation {
    pending: BTreeMap<u64, Vec<ReverseMapUnmap>>,
    completed: bool,
}

impl UnmapValidation {
    pub(super) fn before_transaction(
        &mut self, superblock: &Superblock, reader: &impl BlockReader, transaction: &Transaction,
    ) -> Result<Vec<CompletedUnmaps>, Error> {
        self.before_transaction_with(superblock, transaction, |agno| read_root_leaf(superblock, reader, agno))
    }

    pub(super) fn before_transaction_with(
        &mut self, superblock: &Superblock, transaction: &Transaction,
        mut read_leaf: impl FnMut(u32) -> Result<RootLeaf, Error>,
    ) -> Result<Vec<CompletedUnmaps>, Error> {
        let mut groups = BTreeMap::<u32, Vec<ReverseMapUnmap>>::new();
        for item in &transaction.items {
            if !item.regions[0].starts_with(&0x1240u16.to_le_bytes())
                && !item.regions[0].starts_with(&0x1241u16.to_le_bytes())
            {
                continue;
            }
            match log::decode_reverse_map_intent(superblock, item)? {
                ReverseMapIntent::Unmap { id, extents } => {
                    if self.pending.insert(id, extents).is_some() {
                        return Err(Error::Corrupt);
                    }
                }
                ReverseMapIntent::Done { id } => {
                    let extents = self.pending.remove(&id).ok_or(Error::Unsupported)?;
                    self.completed = true;
                    for extent in extents {
                        let agno = u32::try_from(extent.start >> superblock.ag_block_log).map_err(|_| Error::Corrupt)?;
                        groups.entry(agno).or_default().push(extent);
                    }
                }
            }
        }
        let mut proofs = Vec::with_capacity(groups.len());
        for (agno, extents) in groups {
            if extents.len() > maximum_leaf_records(superblock.block_size as usize) {
                return Err(Error::Unsupported);
            }
            let leaf = read_leaf(agno)?;
            let mut expected = leaf.records;
            let mut touched = Vec::with_capacity(extents.len());
            let mut freed = Vec::with_capacity(extents.len());
            for extent in extents {
                let start = extent.start & ((1u64 << superblock.ag_block_log) - 1);
                let end = start.checked_add(extent.blocks).ok_or(Error::Corrupt)?;
                let removed = Mapping { start, end, owner: extent.owner, file_block: extent.file_block, flags: 0 };
                let original = apply_unmap(&mut expected, removed)?;
                touched.push(original);
                freed.push((start, end));
            }
            expected.retain(|record| in_touched_range(record, &touched));
            proofs.push(CompletedUnmaps { agno, root: leaf.root, touched, expected, freed });
        }
        Ok(proofs)
    }

    pub(super) fn finish(self) -> Result<(), Error> {
        if !self.completed || !self.pending.is_empty() {
            return Err(Error::Unsupported);
        }
        Ok(())
    }
}

pub(super) struct CompletedUnmaps {
    agno: u32,
    root: u32,
    touched: Vec<Mapping>,
    expected: Vec<Mapping>,
    freed: Vec<(u64, u64)>,
}

impl CompletedUnmaps {
    pub(super) fn verify(
        self, superblock: &Superblock, reader: &impl BlockReader, lsn: u64,
    ) -> Result<(), Error> {
        let leaf = read_root_leaf(superblock, reader, self.agno)?;
        self.verify_leaf(leaf, lsn)
    }

    pub(super) fn verify_leaf(self, leaf: RootLeaf, lsn: u64) -> Result<(), Error> {
        if leaf.root != self.root || leaf.lsn != lsn {
            return Err(Error::Unsupported);
        }
        for record in &leaf.records {
            if self.freed.iter().any(|&(start, end)| overlaps(record, start, end)) {
                return Err(Error::Unsupported);
            }
        }
        let actual = leaf.records.into_iter()
            .filter(|record| in_touched_range(record, &self.touched));
        if !actual.eq(self.expected) {
            return Err(Error::Unsupported);
        }
        Ok(())
    }
}

/// A record of the reverse-map B-tree: who owns the blocks of a group from `start` to `end`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Mapping {
    start: u64,
    end: u64,
    owner: u64,
    file_block: u64,
    flags: u64,
}

impl Mapping {
    /// Describes blocks of an inode's data fork. `start` is relative to the group.
    pub(crate) fn file_blocks(inode: u64, start: u64, extent: &Extent) -> Self {
        Self {
            start, end: start + u64::from(extent.blocks), owner: inode, file_block: extent.logical,
            flags: if extent.unwritten { UNWRITTEN } else { 0 },
        }
    }
}

fn overlaps(record: &Mapping, start: u64, end: u64) -> bool {
    record.start < end && start < record.end
}

fn in_touched_range(record: &Mapping, touched: &[Mapping]) -> bool {
    record.flags == 0 && touched.iter().any(|prior| {
        record.owner == prior.owner && overlaps(record, prior.start, prior.end)
    })
}

/// Removes `removed` from the one record that contains it, and returns that record as it was.
fn apply_unmap(records: &mut Vec<Mapping>, removed: Mapping) -> Result<Mapping, Error> {
    let Mapping { start, end, owner, file_block, flags } = removed;
    let mut matches = records.iter().enumerate().filter(|(_, record)| overlaps(record, start, end));
    let (index, record) = matches.next().ok_or(Error::Unsupported)?;
    if matches.next().is_some() || record.owner != owner || record.flags != flags
        || record.start > start || record.end < end
        || record.file_block + (start - record.start) != file_block
    {
        return Err(Error::Unsupported);
    }
    let record = records.remove(index);
    let mut right_index = index;
    if record.start < start {
        records.insert(index, Mapping { end: start, ..record });
        right_index += 1;
    }
    if end < record.end {
        records.insert(right_index, Mapping {
            start: end,
            file_block: record.file_block + (end - record.start),
            ..record
        });
    }
    Ok(record)
}

/// Records blocks as mapped by an inode's data fork.
///
/// Returns the device offset and new image of the group's only reverse-map leaf.
///
/// # Errors
/// Returns `Unsupported` if the tree has several blocks or the leaf is full,
/// `Corrupt` if a block is already mapped, and other errors for invalid
/// metadata or failed reads.
pub(crate) fn map_file_blocks(
    superblock: &Superblock, reader: &impl BlockReader, agno: u32, mut mapping: Mapping,
) -> Result<(u64, Vec<u8>), Error> {
    let (offset, mut image, mut records) = read_single_leaf(superblock, reader, agno)?;
    if records.iter().any(|record| overlaps(record, mapping.start, mapping.end)) { return Err(Error::Corrupt); }
    let continues = |left: &Mapping, right: &Mapping| {
        left.end == right.start && left.owner == right.owner && left.flags == right.flags
            && left.file_block + (left.end - left.start) == right.file_block
    };
    let mut index = records.partition_point(|record| record.start < mapping.start);
    if index > 0 && continues(&records[index - 1], &mapping) {
        index -= 1;
        let left = records.remove(index);
        mapping = Mapping { end: mapping.end, ..left };
    }
    if records.get(index).is_some_and(|right| continues(&mapping, right)) {
        mapping.end = records.remove(index).end;
    }
    records.insert(index, mapping);
    write_records(&mut image, &records)?;
    Ok((offset, image))
}

/// Records blocks of an inode's data fork as no longer mapped.
///
/// Returns the device offset and new image of the group's only reverse-map leaf.
///
/// # Errors
/// Returns `Unsupported` if the tree has several blocks, if the leaf is full,
/// or if no record maps exactly these blocks, and other errors for invalid
/// metadata or failed reads.
pub(crate) fn unmap_file_blocks(
    superblock: &Superblock, reader: &impl BlockReader, agno: u32, mapping: Mapping,
) -> Result<(u64, Vec<u8>), Error> {
    let (offset, mut image, mut records) = read_single_leaf(superblock, reader, agno)?;
    apply_unmap(&mut records, mapping)?;
    write_records(&mut image, &records)?;
    Ok((offset, image))
}

/// Returns the offset, image and records of a tree that is a single leaf.
fn read_single_leaf(
    superblock: &Superblock, reader: &impl BlockReader, agno: u32,
) -> Result<(u64, Vec<u8>, Vec<Mapping>), Error> {
    let root = read_root(superblock, reader, agno)?;
    let image = reader.read_at(root.offset, superblock.block_size as usize).ok_or(Error::Io)?;
    checksum(&image, 52)?;
    let records = decode_leaf(superblock, &image, root)?.records;
    Ok((root.offset, image, records))
}

fn write_records(image: &mut [u8], records: &[Mapping]) -> Result<(), Error> {
    if records.len() > maximum_leaf_records(image.len()) { return Err(Error::Unsupported); }
    image[6..8].copy_from_slice(&(records.len() as u16).to_be_bytes());
    for (bytes, record) in image[LEAF_HEADER..].as_chunks_mut::<RECORD_BYTES>().0.iter_mut().zip(records) {
        bytes[..4].copy_from_slice(&(record.start as u32).to_be_bytes());
        bytes[4..8].copy_from_slice(&((record.end - record.start) as u32).to_be_bytes());
        bytes[8..16].copy_from_slice(&record.owner.to_be_bytes());
        bytes[16..].copy_from_slice(&(record.flags | record.file_block).to_be_bytes());
    }
    Ok(())
}

pub(super) struct RootLeaf {
    root: u32,
    lsn: u64,
    records: Vec<Mapping>,
}

fn maximum_leaf_records(block_size: usize) -> usize {
    (block_size - LEAF_HEADER) / RECORD_BYTES
}

fn read_root_leaf(
    superblock: &Superblock, reader: &impl BlockReader, agno: u32,
) -> Result<RootLeaf, Error> {
    let root = read_root(superblock, reader, agno)?;
    let data = reader.read_at(root.offset, superblock.block_size as usize).ok_or(Error::Io)?;
    checksum(&data, 52)?;
    decode_leaf(superblock, &data, root)
}

#[derive(Clone, Copy)]
pub(super) struct ReachableLeaf {
    pub(super) agno: u32,
    pub(super) root: u32,
    pub(super) agf_offset: u64,
    pub(super) offset: u64,
    ag_blocks: u64,
    static_blocks: u64,
}

impl ReachableLeaf {
    pub(super) fn verify_logged_agf(self, superblock: &Superblock, header: &[u8]) -> Result<(), Error> {
        if be32(header, 0)? != 0x5841_4746
            || be32(header, 4)? != 1
            || be32(header, 8)? != self.agno
            || u64::from(be32(header, 12)?) != self.ag_blocks
            || header.get(64..80) != Some(superblock.uuid.as_slice())
        {
            return Err(Error::Corrupt);
        }
        if be32(header, 24)? != self.root || be32(header, 36)? != 1 {
            return Err(Error::Unsupported);
        }
        Ok(())
    }
}

pub(super) fn read_root(
    superblock: &Superblock, reader: &impl BlockReader, agno: u32,
) -> Result<ReachableLeaf, Error> {
    let ag_fsb = u64::from(agno) << superblock.ag_block_log;
    let ag_offset = superblock.fsb_offset(ag_fsb)?;
    let sector_size = usize::from(superblock.sector_size);
    let read_header = |sector| reader.read_at(ag_offset + sector * sector_size as u64, sector_size).ok_or(Error::Io);
    let agf = read_header(1)?;
    superblock.validate_ag(agno, &agf, &read_header(2)?, &read_header(3)?)?;
    if be32(&agf, 36)? != 1 {
        return Err(Error::Unsupported);
    }
    let root = be32(&agf, 24)?;
    let ag_blocks = (superblock.data_blocks - u64::from(agno) * u64::from(superblock.ag_blocks))
        .min(u64::from(superblock.ag_blocks));
    let block_size = u64::from(superblock.block_size);
    let static_blocks = (4 * sector_size as u64).div_ceil(block_size);
    if u64::from(be32(&agf, 12)?) != ag_blocks || u64::from(root) < static_blocks || u64::from(root) >= ag_blocks {
        return Err(Error::Corrupt);
    }
    let offset = superblock.fsb_offset(ag_fsb | u64::from(root))?;
    let log_offset = superblock.fsb_offset(superblock.log_start)?;
    let log_end = log_offset + u64::from(superblock.log_blocks) * block_size;
    if (log_offset..log_end).contains(&offset) {
        return Err(Error::Corrupt);
    }
    Ok(ReachableLeaf { agno, root, agf_offset: ag_offset + sector_size as u64, offset, ag_blocks, static_blocks })
}

pub(super) fn live_leaf_len(data: &[u8]) -> Result<usize, Error> {
    let count = usize::from(be16(data, 6)?);
    if data.len() < LEAF_HEADER || count == 0 || count > maximum_leaf_records(data.len()) {
        return Err(Error::Corrupt);
    }
    Ok(LEAF_HEADER + count * RECORD_BYTES)
}

pub(super) fn decode_leaf(
    superblock: &Superblock, data: &[u8], geometry: ReachableLeaf,
) -> Result<RootLeaf, Error> {
    let ReachableLeaf { agno, root, offset, ag_blocks, static_blocks, .. } = geometry;
    if data.len() != superblock.block_size as usize
        || be32(data, 0)? != 0x524d_4233
        || be16(data, 4)? != 0
        || be32(data, 8)? != u32::MAX
        || be32(data, 12)? != u32::MAX
        || be64(data, 16)? != offset / super::SECTOR_SIZE as u64
        || data.get(32..48) != Some(superblock.uuid.as_slice())
        || be32(data, 48)? != agno
    {
        return Err(Error::Corrupt);
    }
    let lsn = be64(data, 24)?;
    if lsn != 0 && !superblock.valid_lsn(lsn) {
        return Err(Error::Corrupt);
    }
    let entries = &data[LEAF_HEADER..live_leaf_len(data)?];
    let mut records = Vec::with_capacity(entries.len() / RECORD_BYTES);
    let mut previous = None;
    for record in entries.as_chunks::<RECORD_BYTES>().0 {
        let start = u64::from(be32(record, 0)?);
        let blocks = u64::from(be32(record, 4)?);
        let owner = be64(record, 8)?;
        let offset = be64(record, 16)?;
        let key = (start, owner, offset & !UNWRITTEN);
        let special_owner = owner >> 63 != 0;
        let file_block = offset & LOGICAL_BLOCK_MASK;
        let flags = offset & FLAGS;
        if blocks == 0 || start + blocks > ag_blocks || previous.is_some_and(|prior| prior >= key)
            || offset & !(FLAGS | LOGICAL_BLOCK_MASK) != 0
            || special_owner && (!(u64::MAX - 8..=u64::MAX - 2).contains(&owner) || offset != 0)
            || flags & BMAP_BLOCK != 0 && file_block != 0
            || flags & UNWRITTEN != 0 && flags & (ATTR_FORK | BMAP_BLOCK) != 0
        {
            return Err(Error::Corrupt);
        }
        if !special_owner {
            superblock.fsb_offset(owner >> superblock.inodes_per_block_log)?;
            if start < static_blocks {
                return Err(Error::Corrupt);
            }
        }
        previous = Some(key);
        records.push(Mapping { start, end: start + blocks, owner, file_block, flags });
    }
    Ok(RootLeaf { root, lsn, records })
}

pub(super) fn verify_redo_leaf(
    superblock: &Superblock, reader: &impl BlockReader, agno: u32, root: u32, lsn: u64,
) -> Result<(), Error> {
    let leaf = read_root_leaf(superblock, reader, agno)?;
    if leaf.root != root || leaf.lsn != lsn {
        return Err(Error::Unsupported);
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::{CompletedUnmaps, Error, Mapping, RootLeaf, apply_unmap};

    const OWNER: u64 = 136;
    const ORIGINAL: Mapping = Mapping {
        start: 100,
        end: 200,
        owner: OWNER,
        file_block: 32,
        flags: 0,
    };

    fn subtract(start: u64, end: u64, file_block: u64) -> CompletedUnmaps {
        let mut expected = vec![ORIGINAL];
        let touched = apply_unmap(&mut expected, Mapping { start, end, file_block, ..ORIGINAL }).unwrap();
        CompletedUnmaps {
            agno: 0,
            root: 5,
            touched: vec![touched],
            expected,
            freed: vec![(start, end)],
        }
    }

    #[test]
    fn unmap_preserves_prefix_suffix_and_middle_fragments_with_exact_offsets() {
        let prefix = subtract(100, 120, 32);
        assert_eq!(prefix.expected, [Mapping { start: 120, end: 200, file_block: 52, ..ORIGINAL }]);

        let suffix = subtract(180, 200, 112);
        assert_eq!(suffix.expected, [Mapping { start: 100, end: 180, file_block: 32, ..ORIGINAL }]);

        let middle = subtract(130, 170, 62);
        assert_eq!(middle.expected, [
            Mapping { start: 100, end: 130, file_block: 32, ..ORIGINAL },
            Mapping { start: 170, end: 200, file_block: 102, ..ORIGINAL },
        ]);
    }

    #[test]
    fn unmap_verification_rejects_a_wrong_surviving_fragment_offset() {
        let lsn = (1 << 32) | 8;
        let mut records = vec![
            Mapping { start: 100, end: 130, file_block: 32, ..ORIGINAL },
            Mapping { start: 170, end: 200, file_block: 102, ..ORIGINAL },
        ];
        let correct = RootLeaf { root: 5, lsn, records: records.clone() };
        assert_eq!(subtract(130, 170, 62).verify_leaf(correct, lsn), Ok(()));

        records[1].file_block += 1;
        let wrong = RootLeaf { root: 5, lsn, records };
        assert_eq!(subtract(130, 170, 62).verify_leaf(wrong, lsn), Err(Error::Unsupported));
    }
}
