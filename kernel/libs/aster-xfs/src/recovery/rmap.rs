// SPDX-License-Identifier: MPL-2.0

use alloc::{collections::BTreeMap, vec::Vec};

use crate::{
    BlockReader, Error, Extent, Superblock, be16, be32, be64, checksum,
    log::{self, ReverseMapIntent, ReverseMapUnmap, Transaction},
    space::{GroupGeometry, Key, Record},
};

const LEAF_HEADER: usize = 56;
const RECORD_BYTES: usize = 24;
const ATTR_FORK: u64 = 1 << 63;
const BMAP_BLOCK: u64 = 1 << 62;
const UNWRITTEN: u64 = 1 << 61;
const LOGICAL_BLOCK_MASK: u64 = (1 << 54) - 1;
const FLAGS: u64 = ATTR_FORK | BMAP_BLOCK | UNWRITTEN;
/// The owner of the free list and of the free-space and reverse-map trees.
const GROUP_OWNER: u64 = u64::MAX - 4;
/// The owner of the inode B-trees.
const INODE_TREE_OWNER: u64 = u64::MAX - 5;
const INODE_OWNER: u64 = u64::MAX - 6;
/// The owner of the reference-count tree.
const REFERENCE_TREE_OWNER: u64 = u64::MAX - 7;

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
    pub(crate) fn start(&self) -> u64 { self.start }

    pub(crate) fn end(&self) -> u64 { self.end }

    /// Describes blocks of the group's free list or of its free-space and reverse-map trees.
    pub(crate) fn group_blocks(start: u32, blocks: u32) -> Self {
        Self { start: u64::from(start), end: u64::from(start) + u64::from(blocks), owner: GROUP_OWNER, file_block: 0, flags: 0 }
    }

    /// Describes a block of the group's reference-count tree.
    pub(crate) fn reference_tree_block(block: u32) -> Self { Self { owner: REFERENCE_TREE_OWNER, ..Self::group_blocks(block, 1) } }

    /// Describes blocks that hold inodes.
    pub(crate) fn inode_blocks(start: u32, blocks: u32) -> Self { Self { owner: INODE_OWNER, ..Self::group_blocks(start, blocks) } }

    /// Describes a block of a B-tree of the group's inodes.
    pub(crate) fn inode_tree_block(block: u32) -> Self { Self { owner: INODE_TREE_OWNER, ..Self::group_blocks(block, 1) } }

    /// Whether this record says that the group's free list or its free-space and reverse-map trees own a block.
    pub(crate) fn is_group_block(&self, block: u64) -> bool {
        self.owner == GROUP_OWNER && (self.start..self.end).contains(&block)
    }

    /// Returns one record for both if `next` continues this one.
    pub(crate) fn join(&self, next: &Self) -> Option<Self> {
        (self.end == next.start && self.owner == next.owner && self.flags == next.flags
            && self.file_block_at(next.start) == next.file_block).then_some(Self { end: next.end, ..*self })
    }

    /// Whether this record maps all of `part` in the same way.
    pub(crate) fn includes(&self, part: &Self) -> bool {
        self.owner == part.owner && self.flags == part.flags && self.start <= part.start && self.end >= part.end
            && self.file_block_at(part.start) == part.file_block
    }

    /// Returns what is left of this record before and after `removed`.
    ///
    /// # Errors
    /// Returns `Unsupported` unless this record includes `removed`.
    pub(crate) fn without(&self, removed: &Self) -> Result<[Option<Self>; 2], Error> {
        if !self.includes(removed) { return Err(Error::Unsupported); }
        Ok([
            (self.start < removed.start).then_some(Self { end: removed.start, ..*self }),
            (removed.end < self.end).then(|| Self { start: removed.end, file_block: self.file_block_at(removed.end), ..*self }),
        ])
    }

    /// Returns the file block that belongs to a block of the record. Only file data has one.
    fn file_block_at(&self, block: u64) -> u64 {
        if is_special_owner(self.owner) || self.flags & BMAP_BLOCK != 0 { 0 } else { self.file_block + (block - self.start) }
    }

    /// Describes a block of the B-tree of an inode's data fork. `start` is relative to the group.
    pub(crate) fn extent_tree_block(inode: u64, start: u64) -> Self {
        Self { start, end: start + 1, owner: inode, file_block: 0, flags: BMAP_BLOCK }
    }

    /// Describes blocks of an inode's data fork. `start` is relative to the group.
    pub(crate) fn file_blocks(inode: u64, start: u64, extent: &Extent) -> Self {
        Self {
            start, end: start + u64::from(extent.blocks), owner: inode, file_block: extent.logical,
            flags: if extent.unwritten { UNWRITTEN } else { 0 },
        }
    }
}

impl Record for Mapping {
    const MAGIC: u32 = 0x524d_4233;
    const BYTES: usize = RECORD_BYTES;
    const KEY_BYTES: usize = 20;
    const HAS_HIGH_KEYS: bool = true;

    fn decode(record: &[u8], group: GroupGeometry<'_>) -> Result<Self, Error> {
        let start = u64::from(be32(record, 0)?);
        let blocks = u64::from(be32(record, 4)?);
        let owner = be64(record, 8)?;
        let offset = be64(record, 16)?;
        let file_block = offset & LOGICAL_BLOCK_MASK;
        let flags = offset & FLAGS;
        let special_owner = is_special_owner(owner);
        if blocks == 0 || start + blocks > u64::from(group.blocks)
            || offset & !(FLAGS | LOGICAL_BLOCK_MASK) != 0
            || special_owner && (!(u64::MAX - 8..=u64::MAX - 2).contains(&owner) || offset != 0)
            || flags & BMAP_BLOCK != 0 && file_block != 0
            || flags & UNWRITTEN != 0 && flags & (ATTR_FORK | BMAP_BLOCK) != 0
            || !special_owner && start < u64::from(group.headers) {
            return Err(Error::Corrupt);
        }
        if !special_owner { group.superblock.fsb_offset(owner >> group.superblock.inodes_per_block_log)?; }
        Ok(Self { start, end: start + blocks, owner, file_block, flags })
    }

    fn encode(&self, bytes: &mut [u8]) {
        bytes[..4].copy_from_slice(&(self.start as u32).to_be_bytes());
        bytes[4..8].copy_from_slice(&((self.end - self.start) as u32).to_be_bytes());
        bytes[8..16].copy_from_slice(&self.owner.to_be_bytes());
        bytes[16..24].copy_from_slice(&(self.flags | self.file_block).to_be_bytes());
    }

    fn key(&self) -> Key { [self.start, self.owner, self.flags & !UNWRITTEN | self.file_block] }

    fn high_key(&self) -> Key {
        let last = self.end - 1;
        [last, self.owner, self.flags & !UNWRITTEN | self.file_block_at(last)]
    }

    fn decode_key(bytes: &[u8]) -> Result<Key, Error> { Ok([u64::from(be32(bytes, 0)?), be64(bytes, 4)?, be64(bytes, 12)? & !UNWRITTEN]) }

    fn encode_key([start, owner, offset]: Key, bytes: &mut [u8]) {
        bytes[..4].copy_from_slice(&(start as u32).to_be_bytes());
        bytes[4..12].copy_from_slice(&owner.to_be_bytes());
        bytes[12..20].copy_from_slice(&offset.to_be_bytes());
    }
}

/// Whether blocks belong to the filesystem's own structures instead of an inode.
fn is_special_owner(owner: u64) -> bool { owner >> 63 != 0 }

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
    let mut matches = records.iter().enumerate().filter(|(_, record)| overlaps(record, removed.start, removed.end));
    let (index, record) = matches.next().ok_or(Error::Unsupported)?;
    if matches.next().is_some() { return Err(Error::Unsupported); }
    let record = *record;
    records.splice(index..=index, record.without(&removed)?.into_iter().flatten());
    Ok(record)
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
    let group = GroupGeometry { superblock, agno, blocks: ag_blocks as u32, headers: static_blocks as u32 };
    let entries = &data[LEAF_HEADER..live_leaf_len(data)?];
    let records = entries.chunks(RECORD_BYTES).map(|record| Mapping::decode(record, group)).collect::<Result<Vec<_>, _>>()?;
    if !records.is_sorted_by(|left, right| left.key() < right.key()) { return Err(Error::Corrupt); }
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
