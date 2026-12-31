// SPDX-License-Identifier: MPL-2.0

//! The B-trees that record the inodes of a group.
//!
//! One tree holds each chunk of 64 inodes, and another those with free inodes.

use alloc::{vec, vec::Vec};

use super::{
    BlockSource, FreeExtent, GroupGeometry, GroupHeaders, INODE_ROOTS, Key, LoggedBuffer, Record, Space, Tree, add,
};
use crate::{BlockReader, Error, Superblock, be16, be32, be64, crc32c, recovery::Mapping};

const AGI_BUFFER: u8 = 7;
const COUNT: usize = 16;
const FREE_COUNT: usize = 28;
const NEWEST_CHUNK: usize = 32;
/// Where the AGI counts the blocks of the inode B-trees.
const TREE_BLOCKS: [usize; 2] = [336, 340];
/// The inodes that one bit of a chunk's hole mask stands for.
const INODES_PER_HOLE: u32 = 4;
pub(crate) const CHUNK_INODES: u32 = 64;

/// A free inode that a transaction takes, with the changed inode metadata of its group.
pub(crate) struct TakenInode {
    pub(crate) number: u64,
    pub(crate) buffers: Vec<LoggedBuffer>,
    /// Where a new chunk with the inode goes, and its contents. They must be durable before the transaction.
    pub(crate) chunk: Option<(u64, Vec<u8>)>,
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

/// The inodes of a group, with changes that are not on disk.
pub(super) struct GroupInodes<'a, D> {
    pub(super) agno: u32,
    agi_offset: u64,
    pub(super) agi: Vec<u8>,
    all: Tree<'a, AnyChunk, D>,
    free: Tree<'a, FreeChunk, D>,
}

/// Gives ordinary blocks to the inode B-trees of a group.
struct InodeTreeBlocks<'s, 'a, D> {
    space: &'s mut Space<'a, D>,
    agno: u32,
    unused: Vec<u32>,
}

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

impl<D: BlockReader> BlockSource for InodeTreeBlocks<'_, '_, D> {
    fn take(&mut self) -> Result<u32, Error> { self.space.group(self.agno)?.allocate_inode_tree_block() }
    fn give_back(&mut self, block: u32) { self.unused.push(block); }
}

impl<D: BlockReader> InodeTreeBlocks<'_, '_, D> {
    fn free_unused(self) -> Result<(), Error> {
        for block in self.unused {
            self.space.group(self.agno)?.free(FreeExtent { start: block, blocks: 1 }, Mapping::inode_tree_block(block))?;
        }
        Ok(())
    }
}

impl<'a, D: BlockReader> GroupInodes<'a, D> {
    fn read(space: &Space<'a, D>, agno: u32) -> Result<Self, Error> {
        let reader = space.reader;
        let GroupHeaders { geometry, offset, agi, .. } = GroupHeaders::read(space.superblock, reader, agno)?;
        let [all, free] = INODE_ROOTS;
        Ok(Self {
            agno, agi_offset: offset + 2 * agi.len() as u64,
            all: Tree::new(geometry, reader, be32(&agi, all)?, be32(&agi, all + 4)?)?,
            free: Tree::new(geometry, reader, be32(&agi, free)?, be32(&agi, free + 4)?)?,
            agi,
        })
    }

    /// Takes a free inode and returns its number in the group, or returns `None` if there is none.
    fn take(&mut self, near: u64, space: &mut Space<'a, D>) -> Result<Option<u32>, Error> {
        if be32(&self.agi, FREE_COUNT)? == 0 { return Ok(None); }
        let found = match self.free.at_most([near, 0, 0])? { Some(found) => Some(found), None => self.free.at_least([near, 0, 0])? };
        let ChunkRecord(old) = found.ok_or(Error::Corrupt)?;
        if old.free_count == 0 { return Err(Error::Corrupt); }
        let index = old.available().trailing_zeros();
        let new = Chunk { free_count: old.free_count - 1, free: old.free & !(1 << index), ..old };
        let mut blocks = InodeTreeBlocks { space, agno: self.agno, unused: Vec::new() };
        // This also checks that both trees agree about the chunk.
        self.all.replace(ChunkRecord(old), ChunkRecord(new), &mut blocks)?;
        if new.free_count == 0 { self.free.remove(ChunkRecord(old), &mut blocks)?; }
        else { self.free.replace(ChunkRecord(old), ChunkRecord(new), &mut blocks)?; }
        blocks.free_unused()?;
        add(&mut self.agi, FREE_COUNT, -1)?;
        Ok(Some(old.first + index))
    }

    /// Records a new chunk whose first inode is in use.
    fn add_chunk(&mut self, first: u32, space: &mut Space<'a, D>) -> Result<(), Error> {
        let count = CHUNK_INODES as u8;
        let chunk = Chunk { first, holes: 0, count, free_count: count - 1, free: !1 };
        let mut blocks = InodeTreeBlocks { space, agno: self.agno, unused: Vec::new() };
        self.all.insert(ChunkRecord(chunk), &mut blocks)?;
        self.free.insert(ChunkRecord(chunk), &mut blocks)?;
        blocks.free_unused()?;
        add(&mut self.agi, COUNT, i64::from(count))?;
        add(&mut self.agi, FREE_COUNT, i64::from(count) - 1)?;
        self.agi[NEWEST_CHUNK..NEWEST_CHUNK + 4].copy_from_slice(&first.to_be_bytes());
        Ok(())
    }

    /// Records an inode of the group as free.
    fn release(&mut self, inode: u32, space: &mut Space<'a, D>) -> Result<(), Error> {
        let ChunkRecord(old) = self.all.at_most([u64::from(inode), 0, 0])?.ok_or(Error::Corrupt)?;
        let bit = 1u64.checked_shl(inode - old.first).ok_or(Error::Corrupt)?;
        // Inodes that do not exist also have their bit set.
        if old.free & bit != 0 { return Err(Error::Corrupt); }
        let new = Chunk { free_count: old.free_count + 1, free: old.free | bit, ..old };
        let mut blocks = InodeTreeBlocks { space, agno: self.agno, unused: Vec::new() };
        self.all.replace(ChunkRecord(old), ChunkRecord(new), &mut blocks)?;
        if old.free_count == 0 { self.free.insert(ChunkRecord(new), &mut blocks)?; }
        else { self.free.replace(ChunkRecord(old), ChunkRecord(new), &mut blocks)?; }
        blocks.free_unused()?;
        add(&mut self.agi, FREE_COUNT, 1)
    }

    /// Returns the changed metadata.
    fn into_buffers(mut self, superblock: &Superblock) -> Result<Vec<LoggedBuffer>, Error> {
        let trees = [(self.all.root(), self.all.levels(), self.all.growth()), (self.free.root(), self.free.levels(), self.free.growth())];
        for (index, (root, levels, growth)) in trees.into_iter().enumerate() {
            let at = INODE_ROOTS[index];
            self.agi[at..at + 4].copy_from_slice(&root.to_be_bytes());
            self.agi[at + 4..at + 8].copy_from_slice(&levels.to_be_bytes());
            if superblock.counts_inode_tree_blocks { add(&mut self.agi, TREE_BLOCKS[index], growth)?; }
        }
        let mut buffers = Vec::from([LoggedBuffer { offset: self.agi_offset, kind: AGI_BUFFER, image: self.agi, replaces_unused: false }]);
        buffers.extend(self.all.into_buffers()?);
        buffers.extend(self.free.into_buffers()?);
        Ok(buffers)
    }
}

/// Takes a free inode, near another one if possible, or returns `None` if the volume has none.
///
/// The volume must have a tree of free inodes and records of 16 bytes with a
/// hole mask. If it has no free inode and there is a `new_generation`, this
/// adds a chunk whose inodes have that generation.
///
/// # Errors
/// Returns `Unsupported` if a B-tree cannot get a block to grow, and other
/// errors for invalid metadata or failed reads.
pub(crate) fn take_inode<D: BlockReader>(
    space: &mut Space<'_, D>, near: u64, new_generation: Option<u32>,
) -> Result<Option<TakenInode>, Error> {
    let superblock = space.superblock;
    let shift = u32::from(superblock.ag_block_log) + u32::from(superblock.inodes_per_block_log);
    let first = u32::try_from(near >> shift).map_err(|_| Error::Corrupt)?;
    for index in 0..superblock.ag_count {
        let agno = (first + index) % superblock.ag_count;
        let near = if index == 0 { near & ((1u64 << shift) - 1) } else { 0 };
        let mut group = GroupInodes::read(space, agno)?;
        let Some(inode) = group.take(near, space)? else { continue };
        return taken(superblock, group, inode, None).map(Some);
    }
    let Some(generation) = new_generation else { return Ok(None) };
    let Some(block) = space.allocate_inode_chunk(near)? else { return Ok(None) };
    let number = block << superblock.inodes_per_block_log;
    let mut group = GroupInodes::read(space, (number >> shift) as u32)?;
    let inode = u32::try_from(number & ((1u64 << shift) - 1)).map_err(|_| Error::Corrupt)?;
    group.add_chunk(inode, space)?;
    let chunk = (superblock.fsb_offset(block)?, unused_inodes(superblock, number, generation));
    taken(superblock, group, inode, Some(chunk)).map(Some)
}

fn taken<D: BlockReader>(
    superblock: &Superblock, group: GroupInodes<'_, D>, inode: u32, chunk: Option<(u64, Vec<u8>)>,
) -> Result<TakenInode, Error> {
    let number = superblock.inode_number(group.agno, inode);
    Ok(TakenInode { number, buffers: group.into_buffers(superblock)?, chunk })
}

/// Puts an inode without links on the list of its group.
///
/// Returns the changed metadata and the inode that follows it there.
///
/// # Errors
/// Returns errors for invalid metadata and failed reads.
pub(crate) fn delete_inode<D: BlockReader>(space: &Space<'_, D>, number: u64) -> Result<(Vec<LoggedBuffer>, u32), Error> {
    let (agno, inode) = space.superblock.group_inode(number)?;
    let mut group = GroupInodes::read(space, agno)?;
    let next = group.add_deleted(inode)?;
    Ok((group.into_buffers(space.superblock)?, next))
}

/// Records a deleted inode as free and takes it off the list of its group, where `next` follows it.
///
/// Returns the changed metadata and the inode before it in the list. Chunks
/// without used inodes stay, as if Linux had mounted the volume with `ikeep`.
///
/// # Errors
/// Returns `Unsupported` if a B-tree cannot get a block to grow, and other
/// errors for invalid metadata or failed reads.
pub(crate) fn free_inode<D: BlockReader>(space: &mut Space<'_, D>, number: u64, next: u32) -> Result<(Vec<LoggedBuffer>, Option<u64>), Error> {
    let superblock = space.superblock;
    let (agno, inode) = superblock.group_inode(number)?;
    let mut group = GroupInodes::read(space, agno)?;
    let previous = group.remove_deleted(superblock, space.reader, inode, next)?;
    group.release(inode, space)?;
    Ok((group.into_buffers(superblock)?, previous.map(|previous| superblock.inode_number(agno, previous))))
}

/// Checks, without writing, that [`free_inode`] can record an inode as free.
///
/// # Errors
/// Returns the errors of [`free_inode`].
pub(crate) fn check_free_inode<D: BlockReader>(space: &mut Space<'_, D>, number: u64) -> Result<(), Error> {
    let (agno, inode) = space.superblock.group_inode(number)?;
    GroupInodes::read(space, agno)?.release(inode, space)
}

/// Returns the contents of a chunk that no file uses yet.
fn unused_inodes(superblock: &Superblock, first: u64, generation: u32) -> Vec<u8> {
    let size = usize::from(superblock.inode_size);
    let mut chunk = vec![0; CHUNK_INODES as usize * size];
    for (number, inode) in (first..).zip(chunk.chunks_mut(size)) {
        inode[..2].copy_from_slice(b"IN");
        inode[4] = 3;
        inode[92..96].copy_from_slice(&generation.to_be_bytes());
        // No other inode follows in a list of deleted ones.
        inode[96..100].fill(0xff);
        inode[152..160].copy_from_slice(&number.to_be_bytes());
        inode[160..176].copy_from_slice(&superblock.uuid);
        let checksum = crc32c(0, inode);
        inode[100..104].copy_from_slice(&checksum.to_le_bytes());
    }
    chunk
}
