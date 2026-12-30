// SPDX-License-Identifier: MPL-2.0

//! Allocation and freeing of blocks within one allocation group.
//!
//! Two B-trees hold the group's free space, by block and by size. A third, if
//! the volume has it, holds the owner of each used block. They take new blocks
//! from the group's free list (AGFL) and return unused ones to it. Each
//! changed block is returned as a complete image, so that a transaction can
//! log it whole.

use alloc::{collections::VecDeque, vec::Vec};

use crate::{BlockReader, Error, Extent, Superblock, be32, recovery::Mapping};

mod btree;

use btree::Tree;
pub(crate) use btree::{GroupGeometry, Key, Record};

/// The superblock copy, AGF, AGI and AGFL at the start of each group.
const AG_HEADER_SECTORS: u32 = 4;
pub(crate) const BTREE_BUFFER: u8 = 4;
pub(crate) const AGF_BUFFER: u8 = 5;
pub(crate) const AGFL_BUFFER: u8 = 6;
/// Where the AGF names the root of the reference-count B-tree.
const REFCOUNT_ROOT: usize = 88;
/// Where the AGI names the roots of the inode B-trees.
const INODE_ROOTS: [usize; 2] = [20, 328];
const AGFL_ENTRIES: usize = 36;

/// A new image of a metadata block, without its final LSN and checksum.
pub(crate) struct LoggedBuffer {
    pub(crate) offset: u64,
    pub(crate) kind: u8,
    pub(crate) image: Vec<u8>,
    /// Whether the block was unused, so that its old contents mean nothing.
    pub(crate) replaces_unused: bool,
}

/// File blocks to allocate.
pub(crate) struct Request {
    pub(crate) inode: u64,
    pub(crate) logical: u64,
    pub(crate) blocks: u32,
    /// Whether the blocks hold no data yet.
    pub(crate) unwritten: bool,
    /// The filesystem block that would continue the preceding extent.
    pub(crate) goal: Option<u64>,
}

/// Contiguous blocks and the metadata that records them as allocated.
pub(crate) struct Allocation {
    pub(crate) physical: u64,
    pub(crate) blocks: u32,
    pub(crate) buffers: Vec<LoggedBuffer>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FreeExtent {
    start: u32,
    blocks: u32,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct ByBlock(FreeExtent);

#[derive(Clone, Copy, Eq, PartialEq)]
struct BySize(FreeExtent);

/// The blocks that a group keeps for its B-trees.
struct BlockList {
    blocks: VecDeque<u32>,
    /// Blocks that the trees stopped using in this transaction. Their contents
    /// must stay intact until it commits, so they cannot be used again before.
    returned: Vec<u32>,
    /// Blocks that the trees started to use in this transaction.
    used: Vec<u32>,
    /// The position of the first block in the AGFL.
    first: usize,
    capacity: usize,
}

/// The space of one allocation group, with changes that are not on disk.
struct Group<'a, D> {
    geometry: GroupGeometry<'a>,
    /// The group's first filesystem block.
    first: u64,
    agf_offset: u64,
    agf: Vec<u8>,
    agfl: Vec<u8>,
    free_blocks: u32,
    by_block: Tree<'a, ByBlock, D>,
    by_size: Tree<'a, BySize, D>,
    mappings: Option<Tree<'a, Mapping, D>>,
    list: BlockList,
    /// The log and the roots of the group's other trees.
    fixed: Vec<(u64, u64)>,
}

/// Allocates up to `request.blocks` blocks in one group.
///
/// Returns `None` if the group has no blocks to spare.
///
/// # Errors
/// Returns `Unsupported` if the group's free list is too short for a B-tree
/// to grow, and other errors for invalid metadata or failed reads.
pub(crate) fn allocate(
    superblock: &Superblock, reader: &impl BlockReader, agno: u32, request: &Request,
) -> Result<Option<Allocation>, Error> {
    let mut group = Group::read(superblock, reader, agno)?;
    group.adjust_list()?;
    let reserved = reserved_blocks(group.geometry.blocks, superblock.block_size);
    let wanted = request.blocks.min(group.free_blocks.saturating_sub(reserved));
    if wanted == 0 { return Ok(None); }
    let goal = request.goal.filter(|goal| goal >> superblock.ag_block_log == u64::from(agno)).map(|goal| goal - group.first);
    let beside = match goal {
        Some(goal) => group.by_block.at_most([goal, 0, 0])?.map(|ByBlock(extent)| extent).filter(|extent| u64::from(extent.start) == goal),
        None => None,
    };
    let chosen = match beside { Some(extent) => extent, None => group.best_fit(wanted)? };
    let blocks = wanted.min(chosen.blocks);
    group.take_free(chosen, blocks)?;
    let start = u64::from(chosen.start);
    let extent = Extent { logical: request.logical, physical: group.first | start, blocks, unwritten: request.unwritten };
    group.map(Mapping::file_blocks(request.inode, start, &extent))?;
    Ok(Some(Allocation { physical: extent.physical, blocks, buffers: group.into_buffers(Some(FreeExtent { blocks, ..chosen }))? }))
}

/// Returns the metadata that records an extent of a file's data as free.
///
/// # Errors
/// Returns `Unsupported` if another owner has the blocks or if the group's
/// free list is too short for a B-tree to grow, `Corrupt` for blocks that
/// cannot belong to a file, and other errors for invalid metadata or failed
/// reads.
pub(crate) fn free(
    superblock: &Superblock, reader: &impl BlockReader, inode: u64, extent: &Extent,
) -> Result<Vec<LoggedBuffer>, Error> {
    let (mut group, start) = Group::with_blocks(superblock, reader, extent)?;
    group.adjust_list()?;
    group.add_free(FreeExtent { start, blocks: extent.blocks })?;
    group.unmap(Mapping::file_blocks(inode, u64::from(start), extent))?;
    group.into_buffers(None)
}

/// Returns the metadata that records unwritten blocks of a file as written.
///
/// # Errors
/// Returns the same errors as [`free`].
pub(crate) fn mark_written(
    superblock: &Superblock, reader: &impl BlockReader, inode: u64, written: &Extent,
) -> Result<Vec<LoggedBuffer>, Error> {
    // Only the reverse map records whether blocks are written.
    if !superblock.rmapbt { return Ok(Vec::new()); }
    let (mut group, start) = Group::with_blocks(superblock, reader, written)?;
    group.adjust_list()?;
    group.unmap(Mapping::file_blocks(inode, u64::from(start), &Extent { unwritten: true, ..*written }))?;
    group.map(Mapping::file_blocks(inode, u64::from(start), written))?;
    group.into_buffers(None)
}

impl<'a, D: BlockReader> Group<'a, D> {
    /// Reads the group that holds an extent and returns the extent's first block in it.
    fn with_blocks(superblock: &'a Superblock, reader: &'a D, extent: &Extent) -> Result<(Self, u32), Error> {
        let agno = u32::try_from(extent.physical >> superblock.ag_block_log).map_err(|_| Error::Corrupt)?;
        let group = Self::read(superblock, reader, agno)?;
        let start = u32::try_from(extent.physical - group.first).map_err(|_| Error::Corrupt)?;
        Ok((group, start))
    }

    fn read(superblock: &'a Superblock, reader: &'a D, agno: u32) -> Result<Self, Error> {
        let first = u64::from(agno) << superblock.ag_block_log;
        let ag_offset = superblock.fsb_offset(first)?;
        let sector = usize::from(superblock.sector_size);
        let header = |index: u64| reader.read_at(ag_offset + index * sector as u64, sector).ok_or(Error::Io);
        let (agf, agi, agfl) = (header(1)?, header(2)?, header(3)?);
        superblock.validate_ag(agno, &agf, &agi, &agfl)?;
        let blocks = be32(&agf, 12)?;
        let expected = (superblock.data_blocks - u64::from(agno) * u64::from(superblock.ag_blocks)).min(u64::from(superblock.ag_blocks));
        if u64::from(blocks) != expected { return Err(Error::Corrupt); }
        let headers = (AG_HEADER_SECTORS * u32::from(superblock.sector_size)).div_ceil(superblock.block_size);
        let geometry = GroupGeometry { superblock, agno, blocks, headers };
        let mut fixed = Vec::new();
        if superblock.log_start >> superblock.ag_block_log == u64::from(agno) {
            let log = superblock.log_start - first;
            fixed.push((log, log + u64::from(superblock.log_blocks)));
        }
        for (header, root) in [(&agf, REFCOUNT_ROOT), (&agi, INODE_ROOTS[0]), (&agi, INODE_ROOTS[1])] {
            let root = u64::from(be32(header, root)?);
            // A tree that the volume does not have has block 0 as its root.
            if root != 0 { fixed.push((root, root + 1)); }
        }
        Ok(Self {
            geometry, first, agf_offset: ag_offset + sector as u64, free_blocks: be32(&agf, 52)?,
            by_block: Tree::new(geometry, reader, be32(&agf, 16)?, be32(&agf, 28)?)?,
            by_size: Tree::new(geometry, reader, be32(&agf, 20)?, be32(&agf, 32)?)?,
            mappings: if superblock.rmapbt { Some(Tree::new(geometry, reader, be32(&agf, 24)?, be32(&agf, 36)?)?) } else { None },
            list: BlockList::read(&agf, &agfl)?, agf, agfl, fixed,
        })
    }

    /// Gives the free list the length that Linux keeps it at, enough for one split at each level of each tree.
    fn adjust_list(&mut self) -> Result<(), Error> {
        if self.longest()? != be32(&self.agf, 56)? { return Err(Error::Corrupt); }
        while self.list.blocks.len() > self.wanted_list() {
            let block = self.list.pop()?;
            self.add_free(FreeExtent { start: block, blocks: 1 })?;
            self.unmap(Mapping::group_blocks(block, 1))?;
        }
        while self.list.blocks.len() < self.wanted_list() && self.free_blocks > 0 {
            let missing = (self.wanted_list() - self.list.blocks.len()) as u32;
            let chosen = self.best_fit(missing)?;
            let blocks = missing.min(chosen.blocks);
            self.take_free(chosen, blocks)?;
            self.map(Mapping::group_blocks(chosen.start, blocks))?;
            self.list.blocks.extend(chosen.start..chosen.start + blocks);
        }
        Ok(())
    }

    fn wanted_list(&self) -> usize {
        let levels = self.by_block.levels() + self.by_size.levels() + self.mappings.as_ref().map_or(0, Tree::levels);
        2 * levels as usize
    }

    fn longest(&mut self) -> Result<u32, Error> {
        Ok(self.by_size.at_most([u64::MAX; 3])?.map_or(0, |BySize(extent)| extent.blocks))
    }

    /// Returns the smallest free extent with enough blocks, or else the largest.
    fn best_fit(&mut self, blocks: u32) -> Result<FreeExtent, Error> {
        let fit = self.by_size.at_least([u64::from(blocks), 0, 0])?;
        let found = match fit { Some(found) => Some(found), None => self.by_size.at_most([u64::MAX; 3])? };
        found.map(|BySize(extent)| extent).ok_or(Error::Corrupt)
    }

    /// Takes blocks from the start of a free extent.
    fn take_free(&mut self, extent: FreeExtent, blocks: u32) -> Result<(), Error> {
        self.free_blocks = self.free_blocks.checked_sub(blocks).ok_or(Error::Corrupt)?;
        self.by_size.remove(BySize(extent), &mut self.list)?;
        if blocks == extent.blocks { return self.by_block.remove(ByBlock(extent), &mut self.list); }
        let rest = FreeExtent { start: extent.start + blocks, blocks: extent.blocks - blocks };
        self.by_block.replace(ByBlock(extent), ByBlock(rest), &mut self.list)?;
        self.by_size.insert(BySize(rest), &mut self.list)
    }

    /// Adds blocks to the free space and joins them with free neighbors.
    fn add_free(&mut self, extent: FreeExtent) -> Result<(), Error> {
        let FreeExtent { start, blocks } = extent;
        let end = start.checked_add(blocks).filter(|end| *end <= self.geometry.blocks).ok_or(Error::Corrupt)?;
        if blocks == 0 || start < self.geometry.headers { return Err(Error::Corrupt); }
        let left = self.by_block.at_most([u64::from(start), 0, 0])?.map(|ByBlock(left)| left);
        let right = self.by_block.at_least([u64::from(start), 0, 0])?.map(|ByBlock(right)| right);
        if left.is_some_and(|left| left.end() > start) || right.is_some_and(|right| right.start < end) { return Err(Error::Corrupt); }
        self.free_blocks = self.free_blocks.checked_add(blocks).filter(|free| *free <= self.geometry.blocks).ok_or(Error::Corrupt)?;
        let left = left.filter(|left| left.end() == start);
        let right = right.filter(|right| right.start == end);
        for neighbor in [left, right].into_iter().flatten() { self.by_size.remove(BySize(neighbor), &mut self.list)?; }
        let joined = FreeExtent {
            start: left.map_or(start, |left| left.start),
            blocks: blocks + left.map_or(0, |left| left.blocks) + right.map_or(0, |right| right.blocks),
        };
        if let (Some(_), Some(right)) = (left, right) { self.by_block.remove(ByBlock(right), &mut self.list)?; }
        match left.or(right) {
            Some(neighbor) => self.by_block.replace(ByBlock(neighbor), ByBlock(joined), &mut self.list)?,
            None => self.by_block.insert(ByBlock(joined), &mut self.list)?,
        }
        self.by_size.insert(BySize(joined), &mut self.list)
    }

    /// Records the owner of blocks that were free.
    fn map(&mut self, mut mapping: Mapping) -> Result<(), Error> {
        let Some(tree) = &mut self.mappings else { return Ok(()) };
        let left = tree.at_most([mapping.start(), u64::MAX, u64::MAX])?;
        let right = tree.at_least([mapping.start(), 0, 0])?;
        if left.is_some_and(|left| left.end() > mapping.start()) || right.is_some_and(|right| right.start() < mapping.end()) {
            return Err(Error::Corrupt);
        }
        let right = right.and_then(|right| Some((right, mapping.join(&right)?)));
        if let Some((_, joined)) = right { mapping = joined; }
        let left = left.and_then(|left| Some((left, left.join(&mapping)?)));
        match (left, right) {
            (Some((left, joined)), right) => {
                if let Some((right, _)) = right { tree.remove(right, &mut self.list)?; }
                tree.replace(left, joined, &mut self.list)
            }
            (None, Some((right, joined))) => tree.replace(right, joined, &mut self.list),
            (None, None) => tree.insert(mapping, &mut self.list),
        }
    }

    /// Removes the record of blocks' owner.
    fn unmap(&mut self, removed: Mapping) -> Result<(), Error> {
        let Some(tree) = &mut self.mappings else { return Ok(()) };
        let record = tree.at_most([removed.start(), u64::MAX, u64::MAX])?.ok_or(Error::Unsupported)?;
        let next = tree.at_least([removed.start() + 1, 0, 0])?;
        if next.is_some_and(|next| next.start() < removed.end()) { return Err(Error::Unsupported); }
        match record.without(&removed)? {
            [None, None] => tree.remove(record, &mut self.list),
            [Some(rest), None] | [None, Some(rest)] => tree.replace(record, rest, &mut self.list),
            [Some(before), Some(after)] => {
                tree.replace(record, before, &mut self.list)?;
                tree.insert(after, &mut self.list)
            }
        }
    }

    /// Checks that no known block has two uses.
    ///
    /// File data and tree blocks must not replace the log or live metadata, even if the image says
    /// that those blocks are free.
    fn check_uses(&mut self, allocated: Option<FreeExtent>) -> Result<(), Error> {
        // This reads all records of a tree with one leaf, which then hold all free blocks.
        self.by_block.at_least([0; 3])?;
        let free: Vec<_> = self.by_block.known_records().map(|ByBlock(extent)| *extent).collect();
        if self.by_block.levels() == 1 && free.iter().map(|extent| u64::from(extent.blocks)).sum::<u64>() != u64::from(self.free_blocks) {
            return Err(Error::Corrupt);
        }
        let trees = self.by_block.known_blocks().chain(self.by_size.known_blocks())
            .chain(self.mappings.iter().flat_map(Tree::known_blocks));
        let mut uses: Vec<_> = trees.chain(self.list.blocks.iter().copied()).chain(self.list.returned.iter().copied())
            .map(|block| (u64::from(block), u64::from(block) + 1))
            .chain(free.iter().chain(&allocated).map(|extent| (u64::from(extent.start), u64::from(extent.end()))))
            .chain(self.fixed.iter().copied()).collect();
        uses.sort_unstable();
        if uses.array_windows().any(|[left, right]| left.1 > right.0) { return Err(Error::Corrupt); }
        let Some(tree) = &mut self.mappings else { return Ok(()) };
        for &block in &self.list.used {
            let owner = tree.at_most([u64::from(block), u64::MAX, u64::MAX])?;
            if !owner.is_some_and(|owner| owner.is_group_block(u64::from(block))) { return Err(Error::Corrupt); }
        }
        Ok(())
    }

    /// Returns the new AGF, free list and tree blocks.
    fn into_buffers(mut self, allocated: Option<FreeExtent>) -> Result<Vec<LoggedBuffer>, Error> {
        self.check_uses(allocated)?;
        let longest = self.longest()?;
        let mut trees = Vec::from([
            (16, 28, self.by_block.root(), self.by_block.levels()), (20, 32, self.by_size.root(), self.by_size.levels()),
        ]);
        let mut growth = self.by_block.growth() + self.by_size.growth();
        if let Some(tree) = &self.mappings {
            trees.push((24, 36, tree.root(), tree.levels()));
            growth += tree.growth();
            add(&mut self.agf, 80, tree.growth())?;
        }
        // Linux counts the blocks of these trees other than the roots that each volume starts with.
        add(&mut self.agf, 60, growth)?;
        for (root_at, levels_at, root, levels) in trees {
            self.agf[root_at..root_at + 4].copy_from_slice(&root.to_be_bytes());
            self.agf[levels_at..levels_at + 4].copy_from_slice(&levels.to_be_bytes());
        }
        self.agf[52..56].copy_from_slice(&self.free_blocks.to_be_bytes());
        self.agf[56..60].copy_from_slice(&longest.to_be_bytes());
        let mut agfl = self.agfl.clone();
        self.list.write(&mut self.agf, &mut agfl)?;
        let mut buffers = Vec::from([LoggedBuffer { offset: self.agf_offset, kind: AGF_BUFFER, image: self.agf, replaces_unused: false }]);
        if agfl != self.agfl {
            let offset = self.agf_offset + 2 * agfl.len() as u64;
            buffers.push(LoggedBuffer { offset, kind: AGFL_BUFFER, image: agfl, replaces_unused: false });
        }
        buffers.extend(self.by_block.into_buffers()?);
        buffers.extend(self.by_size.into_buffers()?);
        if let Some(tree) = self.mappings { buffers.extend(tree.into_buffers()?); }
        Ok(buffers)
    }
}

impl BlockList {
    fn read(agf: &[u8], agfl: &[u8]) -> Result<Self, Error> {
        let capacity = (agfl.len() - AGFL_ENTRIES) / 4;
        let [first, last, count] = [be32(agf, 40)? as usize, be32(agf, 44)? as usize, be32(agf, 48)? as usize];
        if first >= capacity || last >= capacity || count > capacity || (first + count) % capacity != (last + 1) % capacity {
            return Err(Error::Corrupt);
        }
        let blocks = (0..count).map(|index| be32(agfl, AGFL_ENTRIES + (first + index) % capacity * 4)).collect::<Result<_, _>>()?;
        Ok(Self { blocks, returned: Vec::new(), used: Vec::new(), first, capacity })
    }

    /// Takes a block for a tree.
    fn take(&mut self) -> Result<u32, Error> {
        let block = self.pop()?;
        self.used.push(block);
        Ok(block)
    }

    fn pop(&mut self) -> Result<u32, Error> {
        let block = self.blocks.pop_front().ok_or(Error::Unsupported)?;
        self.first = (self.first + 1) % self.capacity;
        Ok(block)
    }

    fn give_back(&mut self, block: u32) { self.returned.push(block); }

    /// Stores the list. Unused entries keep their old value.
    fn write(&self, agf: &mut [u8], agfl: &mut [u8]) -> Result<(), Error> {
        let count = self.blocks.len() + self.returned.len();
        if count > self.capacity { return Err(Error::Unsupported); }
        for (index, block) in self.blocks.iter().chain(&self.returned).enumerate() {
            agfl[AGFL_ENTRIES + (self.first + index) % self.capacity * 4..][..4].copy_from_slice(&block.to_be_bytes());
        }
        let last = (self.first + self.capacity + count - 1) % self.capacity;
        for (at, value) in [(40, self.first), (44, last), (48, count)] {
            agf[at..at + 4].copy_from_slice(&(value as u32).to_be_bytes());
        }
        Ok(())
    }
}

impl FreeExtent {
    fn end(&self) -> u32 { self.start + self.blocks }

    fn decode(bytes: &[u8], group: GroupGeometry<'_>) -> Result<Self, Error> {
        let extent = Self { start: be32(bytes, 0)?, blocks: be32(bytes, 4)? };
        let ends_inside = extent.start.checked_add(extent.blocks).is_some_and(|end| end <= group.blocks);
        if extent.blocks == 0 || extent.start < group.headers || !ends_inside { return Err(Error::Corrupt); }
        Ok(extent)
    }

    fn encode(&self, bytes: &mut [u8]) {
        bytes[..4].copy_from_slice(&self.start.to_be_bytes());
        bytes[4..8].copy_from_slice(&self.blocks.to_be_bytes());
    }
}

impl Record for ByBlock {
    const MAGIC: u32 = 0x4142_3342;
    const BYTES: usize = 8;
    const KEY_BYTES: usize = 8;

    fn decode(bytes: &[u8], group: GroupGeometry<'_>) -> Result<Self, Error> { FreeExtent::decode(bytes, group).map(Self) }
    fn encode(&self, bytes: &mut [u8]) { self.0.encode(bytes); }
    fn key(&self) -> Key { [u64::from(self.0.start), 0, 0] }
    fn decode_key(bytes: &[u8]) -> Result<Key, Error> { Ok([u64::from(be32(bytes, 0)?), 0, 0]) }
    // Linux writes the length too, but does not compare it.
    fn encode_key([start, ..]: Key, bytes: &mut [u8]) { bytes[..4].copy_from_slice(&(start as u32).to_be_bytes()); }
}

impl Record for BySize {
    const MAGIC: u32 = 0x4142_3343;
    const BYTES: usize = 8;
    const KEY_BYTES: usize = 8;

    fn decode(bytes: &[u8], group: GroupGeometry<'_>) -> Result<Self, Error> { FreeExtent::decode(bytes, group).map(Self) }
    fn encode(&self, bytes: &mut [u8]) { self.0.encode(bytes); }
    fn key(&self) -> Key { [u64::from(self.0.blocks), u64::from(self.0.start), 0] }
    fn decode_key(bytes: &[u8]) -> Result<Key, Error> { Ok([u64::from(be32(bytes, 4)?), u64::from(be32(bytes, 0)?), 0]) }
    fn encode_key([blocks, start, _]: Key, bytes: &mut [u8]) {
        bytes[..4].copy_from_slice(&(start as u32).to_be_bytes());
        bytes[4..8].copy_from_slice(&(blocks as u32).to_be_bytes());
    }
}

/// Changes a 32-bit count in an AGF.
fn add(agf: &mut [u8], at: usize, change: i64) -> Result<(), Error> {
    let count = u32::try_from(i64::from(be32(agf, at)?) + change).map_err(|_| Error::Corrupt)?;
    agf[at..at + 4].copy_from_slice(&count.to_be_bytes());
    Ok(())
}

/// Returns how many blocks of a group to keep free.
///
/// Linux reserves enough for its reverse-map, reference-count and free-inode
/// B-trees to describe every block. That is below one block in 32 if blocks
/// have 4 KiB. Smaller blocks hold fewer records and need a larger share.
fn reserved_blocks(ag_blocks: u32, block_size: u32) -> u32 {
    ag_blocks.div_ceil(32).saturating_mul((4096 / block_size).max(1))
}
