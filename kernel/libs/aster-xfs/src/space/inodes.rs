// SPDX-License-Identifier: MPL-2.0

//! The B-trees that record the inodes of a group.
//!
//! One tree holds each chunk of 64 inodes, and another those with free inodes.

use alloc::vec::Vec;

use super::{BlockSource, GroupGeometry, GroupHeaders, INODE_ROOTS, Key, LoggedBuffer, Record, Tree};
use crate::{BlockReader, Error, Superblock, be16, be32, be64};

const AGI_BUFFER: u8 = 7;
const FREE_COUNT: usize = 28;
/// The inodes that one bit of a chunk's hole mask stands for.
const INODES_PER_HOLE: u32 = 4;
const CHUNK_INODES: u32 = 64;

/// A free inode that a transaction takes, with the changed metadata of its group.
pub(crate) struct TakenInode {
    pub(crate) number: u64,
    pub(crate) buffers: Vec<LoggedBuffer>,
}

/// 64 inodes with consecutive numbers. The disk can lack a part of them.
#[derive(Clone, Copy, Eq, PartialEq)]
struct Chunk {
    first: u32,
    /// The inodes that do not exist.
    holes: u16,
    count: u8,
    free_count: u8,
    /// The inodes that are free or do not exist.
    free: u64,
}

/// A record of the tree with this magic number.
#[derive(Clone, Copy, Eq, PartialEq)]
struct ChunkRecord<const MAGIC: u32>(Chunk);

type AnyChunk = ChunkRecord<0x4941_4233>;
type FreeChunk = ChunkRecord<0x4649_4233>;

/// Refuses changes of the number of blocks in a tree.
#[derive(Default)]
struct FixedBlocks { has_unused: bool }

impl Chunk {
    /// Returns the free inodes that exist.
    fn available(&self) -> u64 {
        let holes = (0..u16::BITS).filter(|bit| self.holes >> bit & 1 != 0).fold(0, |mask, bit| mask | 0xf << (bit * INODES_PER_HOLE));
        self.free & !holes
    }
}

impl<const MAGIC: u32> Record for ChunkRecord<MAGIC> {
    const MAGIC: u32 = MAGIC;
    const BYTES: usize = 16;
    const KEY_BYTES: usize = 4;

    fn decode(bytes: &[u8], _group: GroupGeometry<'_>) -> Result<Self, Error> {
        let [_, _, _, _, _, _, count, free_count, ..] = *bytes else { return Err(Error::Corrupt) };
        let chunk = Chunk { first: be32(bytes, 0)?, holes: be16(bytes, 4)?, count, free_count, free: be64(bytes, 8)? };
        if u32::from(count) + chunk.holes.count_ones() * INODES_PER_HOLE != CHUNK_INODES
            || chunk.available().count_ones() != u32::from(free_count) || chunk.first.checked_add(CHUNK_INODES).is_none() {
            return Err(Error::Corrupt);
        }
        Ok(Self(chunk))
    }

    fn encode(&self, bytes: &mut [u8]) {
        let Chunk { first, holes, count, free_count, free } = self.0;
        bytes[..4].copy_from_slice(&first.to_be_bytes());
        bytes[4..6].copy_from_slice(&holes.to_be_bytes());
        bytes[6..8].copy_from_slice(&[count, free_count]);
        bytes[8..16].copy_from_slice(&free.to_be_bytes());
    }

    fn key(&self) -> Key { [u64::from(self.0.first), 0, 0] }
    fn decode_key(bytes: &[u8]) -> Result<Key, Error> { Ok([u64::from(be32(bytes, 0)?), 0, 0]) }
    fn encode_key([first, ..]: Key, bytes: &mut [u8]) { bytes[..4].copy_from_slice(&(first as u32).to_be_bytes()); }
}

impl BlockSource for FixedBlocks {
    fn take(&mut self) -> Result<u32, Error> { Err(Error::Unsupported) }
    fn give_back(&mut self, _block: u32) { self.has_unused = true; }
}

/// Takes a free inode, near another one if possible, or returns `None` if the volume has none.
///
/// The volume must have a tree of free inodes and records of 16 bytes with a hole mask.
///
/// # Errors
/// Returns `Unsupported` if a tree would need fewer blocks, and other errors
/// for invalid metadata or failed reads.
pub(crate) fn take_free_inode(superblock: &Superblock, reader: &impl BlockReader, near: u64) -> Result<Option<TakenInode>, Error> {
    let shift = u32::from(superblock.ag_block_log) + u32::from(superblock.inodes_per_block_log);
    let first = u32::try_from(near >> shift).map_err(|_| Error::Corrupt)?;
    for index in 0..superblock.ag_count {
        let agno = (first + index) % superblock.ag_count;
        let near = if index == 0 { near & ((1u64 << shift) - 1) } else { 0 };
        let Some((inode, buffers)) = take_in_group(superblock, reader, agno, near)? else { continue };
        return Ok(Some(TakenInode { number: u64::from(agno) << shift | u64::from(inode), buffers }));
    }
    Ok(None)
}

/// Returns the number of the inode in its group and the group's changed metadata.
fn take_in_group(
    superblock: &Superblock, reader: &impl BlockReader, agno: u32, near: u64,
) -> Result<Option<(u32, Vec<LoggedBuffer>)>, Error> {
    let GroupHeaders { geometry, offset, mut agi, .. } = GroupHeaders::read(superblock, reader, agno)?;
    let free_count = be32(&agi, FREE_COUNT)?;
    if free_count == 0 { return Ok(None); }
    let [all_root, free_root] = INODE_ROOTS;
    let mut all: Tree<'_, AnyChunk, _> = Tree::new(geometry, reader, be32(&agi, all_root)?, be32(&agi, all_root + 4)?)?;
    let mut free: Tree<'_, FreeChunk, _> = Tree::new(geometry, reader, be32(&agi, free_root)?, be32(&agi, free_root + 4)?)?;
    let found = match free.at_most([near, 0, 0])? { Some(found) => Some(found), None => free.at_least([near, 0, 0])? };
    let ChunkRecord(old) = found.ok_or(Error::Corrupt)?;
    if old.free_count == 0 { return Err(Error::Corrupt); }
    let index = old.available().trailing_zeros();
    let new = Chunk { free_count: old.free_count - 1, free: old.free & !(1 << index), ..old };
    let mut blocks = FixedBlocks::default();
    // This also checks that both trees agree about the chunk.
    all.replace(ChunkRecord(old), ChunkRecord(new), &mut blocks)?;
    if new.free_count == 0 { free.remove(ChunkRecord(old), &mut blocks)?; }
    else { free.replace(ChunkRecord(old), ChunkRecord(new), &mut blocks)?; }
    if blocks.has_unused { return Err(Error::Unsupported); }
    agi[FREE_COUNT..FREE_COUNT + 4].copy_from_slice(&(free_count - 1).to_be_bytes());
    let offset = offset + 2 * agi.len() as u64;
    let mut buffers = Vec::from([LoggedBuffer { offset, kind: AGI_BUFFER, image: agi, replaces_unused: false }]);
    buffers.extend(all.into_buffers()?);
    buffers.extend(free.into_buffers()?);
    Ok(Some((old.first + index, buffers)))
}
