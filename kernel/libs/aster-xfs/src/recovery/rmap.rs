// SPDX-License-Identifier: MPL-2.0

use crate::{Error, Extent, be32, be64, space::{GroupGeometry, Key, Record}};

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
/// The owner of blocks for copies that are not yet part of a file.
const UNFINISHED_COPY_OWNER: u64 = u64::MAX - 8;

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

    /// Describes blocks of an unfinished copy.
    pub(crate) fn unfinished_copy(start: u32, blocks: u32) -> Self { Self { owner: UNFINISHED_COPY_OWNER, ..Self::group_blocks(start, blocks) } }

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
