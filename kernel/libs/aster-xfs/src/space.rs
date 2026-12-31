// SPDX-License-Identifier: MPL-2.0

//! Allocation and freeing of blocks.
//!
//! Each allocation group records its own space. Two B-trees hold the group's free space, by block and by size. A third, if
//! the volume has it, holds the owners of each used block. They take new blocks
//! from the group's free list (AGFL) and return unused ones to it. A fourth,
//! also optional, counts the owners of blocks that files share. It uses
//! ordinary free blocks. Each changed block is returned as a complete image, so
//! that a transaction can log it whole.

use alloc::{collections::{BTreeMap, VecDeque, btree_map::Entry}, vec::Vec};
use core::{mem, ops::Range};

use crate::{BlockReader, Error, Extent, Superblock, be32, recovery::Mapping};

mod btree;
mod inodes;
mod shared;
mod unlinked;

use btree::{BlockSource, Tree};
use shared::SharedExtent;
pub(crate) use btree::{GroupGeometry, Key, Record};
pub(crate) use inodes::{CHUNK_INODES, TakenInode, check_free_inode, delete_inode, free_inode, take_inode};
pub(crate) use shared::UNFINISHED_COPY;
pub(crate) use unlinked::NO_INODE;

/// The superblock copy, AGF, AGI and AGFL at the start of each group.
const AG_HEADER_SECTORS: u32 = 4;
pub(crate) const BTREE_BUFFER: u8 = 4;
pub(crate) const AGF_BUFFER: u8 = 5;
pub(crate) const AGFL_BUFFER: u8 = 6;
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

/// The new metadata of a volume's space.
pub(crate) struct SpaceUpdate {
    pub(crate) buffers: Vec<LoggedBuffer>,
    /// How many more blocks are free than before.
    pub(crate) freed_blocks: i64,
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

/// The space of a volume, with the changes of one transaction.
pub(crate) struct Space<'a, D> {
    superblock: &'a Superblock,
    reader: &'a D,
    /// The groups that the transaction changes.
    groups: BTreeMap<u32, Group<'a, D>>,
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

/// The validated headers of an allocation group.
struct GroupHeaders<'a> {
    geometry: GroupGeometry<'a>,
    /// Where the group starts on the device.
    offset: u64,
    agf: Vec<u8>,
    agi: Vec<u8>,
    agfl: Vec<u8>,
}

impl<'a> GroupHeaders<'a> {
    fn read(superblock: &'a Superblock, reader: &impl BlockReader, agno: u32) -> Result<Self, Error> {
        let offset = superblock.fsb_offset(u64::from(agno) << superblock.ag_block_log)?;
        let sector = usize::from(superblock.sector_size);
        let header = |index: u64| reader.read_at(offset + index * sector as u64, sector).ok_or(Error::Io);
        let (agf, agi, agfl) = (header(1)?, header(2)?, header(3)?);
        superblock.validate_ag(agno, &agf, &agi, &agfl)?;
        let blocks = be32(&agf, 12)?;
        let expected = (superblock.data_blocks - u64::from(agno) * u64::from(superblock.ag_blocks)).min(u64::from(superblock.ag_blocks));
        if u64::from(blocks) != expected { return Err(Error::Corrupt); }
        let headers = (AG_HEADER_SECTORS * u32::from(superblock.sector_size)).div_ceil(superblock.block_size);
        Ok(Self { geometry: GroupGeometry { superblock, agno, blocks, headers }, offset, agf, agi, agfl })
    }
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
    /// The blocks that have several owners.
    shared: Option<Tree<'a, SharedExtent, D>>,
    /// Blocks that the tree of shared blocks started to use in this transaction.
    added_to_shared: Vec<u32>,
    /// Blocks that it stopped using, which are not free yet.
    removed_from_shared: Vec<u32>,
    list: BlockList,
    /// The log and the roots of the group's other trees.
    fixed: Vec<(u64, u64)>,
    /// Blocks that got an owner in this transaction, other than those of the free list.
    allocated: Vec<FreeExtent>,
    /// Blocks that lost their owner in this transaction. Their contents must
    /// stay intact until it commits, so they become free space at its end.
    freed: Vec<FreeExtent>,
}

impl<'a, D: BlockReader> Space<'a, D> {
    pub(crate) fn new(superblock: &'a Superblock, reader: &'a D) -> Self {
        Self { superblock, reader, groups: BTreeMap::new() }
    }

    pub(crate) fn superblock(&self) -> &'a Superblock { self.superblock }

    /// Allocates up to `request.blocks` contiguous blocks for the data of a file.
    ///
    /// Tries the group of the goal or else of the inode first, then the
    /// others. Returns `None` if no group has blocks to spare.
    ///
    /// # Errors
    /// Returns `Unsupported` if the free list of a group is too short for a
    /// B-tree to grow and no other group has room, and other errors for
    /// invalid metadata or failed reads.
    pub(crate) fn allocate(&mut self, request: &Request) -> Result<Option<Extent>, Error> {
        let near = request.goal.unwrap_or(request.inode >> self.superblock.inodes_per_block_log);
        self.in_some_group(near, |group| group.allocate_data(request))
    }

    /// Allocates a block for the B-tree of a file's extents, or returns `None` if the volume is full.
    ///
    /// # Errors
    /// Returns the same errors as [`Space::allocate`].
    pub(crate) fn allocate_tree_block(&mut self, inode: u64) -> Result<Option<u64>, Error> {
        self.in_some_group(inode >> self.superblock.inodes_per_block_log, |group| {
            // A tree that cannot grow would make its file useless, so it can have the reserved blocks.
            let Some(block) = group.allocate(None, 1, 0)? else { return Ok(None) };
            group.map(Mapping::extent_tree_block(inode, u64::from(block.start)))?;
            Ok(Some(group.first | u64::from(block.start)))
        })
    }

    /// Allocates blocks for 64 inodes and returns the first, or `None` if no group has them to spare.
    ///
    /// # Errors
    /// Returns the same errors as [`Space::allocate`].
    fn allocate_inode_chunk(&mut self, near: u64) -> Result<Option<u64>, Error> {
        self.in_some_group(near >> self.superblock.inodes_per_block_log, Group::allocate_inode_chunk)
    }

    /// Takes an extent of data away from a file. Its blocks become free unless other files share them.
    ///
    /// # Errors
    /// Returns `Unsupported` if the blocks do not have the same number of
    /// owners, if another owner has blocks that are not recorded as shared or
    /// if a B-tree cannot get a block to grow, `Corrupt` for blocks that cannot
    /// belong to a file, and other errors for invalid metadata or failed reads.
    pub(crate) fn free(&mut self, inode: u64, extent: &Extent) -> Result<(), Error> {
        let (group, start) = self.group_of(extent.physical)?;
        let mapping = Mapping::file_blocks(inode, u64::from(start), extent);
        let extent = FreeExtent { start, blocks: extent.blocks };
        let (is_shared, run) = group.run(start)?;
        if run.end < u64::from(extent.end().min(group.geometry.blocks)) { return Err(Error::Unsupported); }
        if is_shared { group.remove_owner(extent, mapping) } else { group.free(extent, mapping) }
    }

    /// Makes a file one more owner of written data that belongs to another file, at the same position in both.
    ///
    /// # Errors
    /// Returns `Unsupported` if the volume cannot share blocks, if the blocks
    /// do not have the same number of owners, if `owner` is not one of them or
    /// if a B-tree cannot get a block to grow, `Corrupt` for blocks that cannot
    /// belong to a file, and other errors for invalid metadata or failed reads.
    pub(crate) fn share(&mut self, owner: u64, inode: u64, extent: &Extent) -> Result<(), Error> {
        let (group, start) = self.group_of(extent.physical)?;
        let [old, new] = [owner, inode].map(|inode| Mapping::file_blocks(inode, u64::from(start), extent));
        group.add_owner(FreeExtent { start, blocks: extent.blocks }, old, new)
    }

    /// Returns the first blocks of an extent that have the same number of owners, and whether files share them.
    ///
    /// # Errors
    /// Returns errors for invalid metadata and failed reads.
    pub(crate) fn first_run(&mut self, extent: &Extent) -> Result<(Extent, bool), Error> {
        let (is_shared, run) = self.run(extent.physical)?;
        Ok((Extent { blocks: u64::from(extent.blocks).min(run.end - extent.physical) as u32, ..*extent }, is_shared))
    }

    /// Does the same as [`Space::first_run`] and keeps the metadata of the group, which only suits callers that change nothing.
    fn known_run(&mut self, extent: &Extent) -> Result<(Extent, bool), Error> {
        self.group_of(extent.physical)?;
        self.first_run(extent)
    }

    /// Returns the last blocks of an extent that have the same number of owners.
    ///
    /// # Errors
    /// Returns errors for invalid metadata and failed reads.
    pub(crate) fn last_run(&mut self, extent: &Extent) -> Result<Extent, Error> {
        let (_, run) = self.run(extent.physical + u64::from(extent.blocks) - 1)?;
        let skipped = run.start.saturating_sub(extent.physical);
        Ok(Extent {
            logical: extent.logical + skipped, physical: extent.physical + skipped, blocks: extent.blocks - skipped as u32, ..*extent
        })
    }

    /// Returns whether files share a block, and the blocks around it that have the same number of owners.
    fn run(&mut self, block: u64) -> Result<(bool, Range<u64>), Error> {
        let agno = u32::try_from(block >> self.superblock.ag_block_log).map_err(|_| Error::Corrupt)?;
        // A group that this only reads must not become part of the transaction.
        let mut unchanged;
        let group = match self.groups.get_mut(&agno) {
            Some(group) => group,
            None => { unchanged = Group::read(self.superblock, self.reader, agno)?; &mut unchanged }
        };
        let (is_shared, run) = group.run((block - group.first) as u32)?;
        Ok((is_shared, group.first + run.start..group.first + run.end))
    }

    /// Records a block of the B-tree of a file's extents as free.
    ///
    /// # Errors
    /// Returns the same errors as [`Space::free`].
    pub(crate) fn free_tree_block(&mut self, inode: u64, block: u64) -> Result<(), Error> {
        let (group, start) = self.group_of(block)?;
        group.free(FreeExtent { start, blocks: 1 }, Mapping::extent_tree_block(inode, u64::from(start)))
    }

    /// Frees all blocks of one unfinished copy.
    ///
    /// # Errors
    /// Returns `Corrupt` if no copy has exactly these blocks, `Unsupported` if
    /// they have another owner or if a B-tree cannot get a block to grow, and
    /// other errors for invalid metadata or failed reads.
    pub(crate) fn free_unfinished_copy(&mut self, copy: &Extent) -> Result<(), Error> {
        let (group, start) = self.group_of(copy.physical)?;
        group.free_unfinished_copy(FreeExtent { start, blocks: copy.blocks })
    }

    /// Records unwritten blocks of a file as written.
    ///
    /// # Errors
    /// Returns the same errors as [`Space::free`].
    pub(crate) fn mark_written(&mut self, inode: u64, written: &Extent) -> Result<(), Error> {
        // Only the reverse map records whether blocks are written.
        if !self.superblock.rmapbt { return Ok(()); }
        let (group, start) = self.group_of(written.physical)?;
        group.adjust_list()?;
        group.unmap(Mapping::file_blocks(inode, u64::from(start), &Extent { unwritten: true, ..*written }))?;
        group.map(Mapping::file_blocks(inode, u64::from(start), written))
    }

    /// Returns the new metadata of the changed groups.
    ///
    /// # Errors
    /// Returns `Corrupt` if blocks have two uses.
    pub(crate) fn into_update(self) -> Result<SpaceUpdate, Error> {
        let mut update = SpaceUpdate { buffers: Vec::new(), freed_blocks: 0 };
        for group in self.groups.into_values() { group.finish(&mut update)?; }
        Ok(update)
    }

    /// Allocates in the group of the block `near` or else in another one.
    fn in_some_group<T>(
        &mut self, near: u64, mut allocate: impl FnMut(&mut Group<'a, D>) -> Result<Option<T>, Error>,
    ) -> Result<Option<T>, Error> {
        let first = u32::try_from(near >> self.superblock.ag_block_log).map_err(|_| Error::Corrupt)?;
        let mut unsupported = false;
        for index in 0..self.superblock.ag_count {
            let agno = (first + index) % self.superblock.ag_count;
            let changed = self.groups.contains_key(&agno);
            match self.group(agno).and_then(&mut allocate) {
                Ok(Some(found)) => return Ok(Some(found)),
                Ok(None) => {}
                // The failed attempt can have changed a part of the group's metadata.
                Err(Error::Unsupported) if !changed => unsupported = true,
                Err(error) => return Err(error),
            }
            if !changed { self.groups.remove(&agno); }
        }
        if unsupported { Err(Error::Unsupported) } else { Ok(None) }
    }

    fn group(&mut self, agno: u32) -> Result<&mut Group<'a, D>, Error> {
        match self.groups.entry(agno) {
            Entry::Occupied(known) => Ok(known.into_mut()),
            Entry::Vacant(place) => Ok(place.insert(Group::read(self.superblock, self.reader, agno)?)),
        }
    }

    /// Returns the group of a filesystem block and the block's position in it.
    fn group_of(&mut self, block: u64) -> Result<(&mut Group<'a, D>, u32), Error> {
        let agno = u32::try_from(block >> self.superblock.ag_block_log).map_err(|_| Error::Corrupt)?;
        let group = self.group(agno)?;
        let start = u32::try_from(block - group.first).map_err(|_| Error::Corrupt)?;
        Ok((group, start))
    }

    /// Allocates file data in one group only.
    #[cfg(test)]
    pub(crate) fn allocate_in(&mut self, agno: u32, request: &Request) -> Result<Option<Extent>, Error> {
        self.group(agno)?.allocate_data(request)
    }
}

impl<'a, D: BlockReader> Group<'a, D> {
    fn read(superblock: &'a Superblock, reader: &'a D, agno: u32) -> Result<Self, Error> {
        let GroupHeaders { geometry, offset, agf, agi, agfl } = GroupHeaders::read(superblock, reader, agno)?;
        let first = u64::from(agno) << superblock.ag_block_log;
        let mut fixed = Vec::new();
        if superblock.log_start >> superblock.ag_block_log == u64::from(agno) {
            let log = superblock.log_start - first;
            fixed.push((log, log + u64::from(superblock.log_blocks)));
        }
        for root in INODE_ROOTS {
            let root = u64::from(be32(&agi, root)?);
            // A tree that the volume does not have has block 0 as its root.
            if root != 0 { fixed.push((root, root + 1)); }
        }
        let mut group = Self {
            geometry, first, agf_offset: offset + agf.len() as u64, free_blocks: be32(&agf, 52)?,
            by_block: Tree::new(geometry, reader, be32(&agf, 16)?, be32(&agf, 28)?)?,
            by_size: Tree::new(geometry, reader, be32(&agf, 20)?, be32(&agf, 32)?)?,
            mappings: if superblock.rmapbt { Some(Tree::new(geometry, reader, be32(&agf, 24)?, be32(&agf, 36)?)?) } else { None },
            shared: if superblock.reflink { Some(Tree::new(geometry, reader, be32(&agf, 88)?, be32(&agf, 92)?)?) } else { None },
            added_to_shared: Vec::new(), removed_from_shared: Vec::new(),
            list: BlockList::read(&agf, &agfl)?, agf, agfl, fixed, allocated: Vec::new(), freed: Vec::new(),
        };
        if group.longest()? != be32(&group.agf, 56)? { return Err(Error::Corrupt); }
        Ok(group)
    }

    /// Allocates up to `request.blocks` blocks, or returns `None` if the group has none to spare.
    fn allocate_data(&mut self, request: &Request) -> Result<Option<Extent>, Error> {
        let superblock = self.geometry.superblock;
        let goal = request.goal.filter(|goal| goal >> superblock.ag_block_log == u64::from(self.geometry.agno)).map(|goal| goal - self.first);
        let reserved = reserved_blocks(self.geometry.blocks, superblock.block_size);
        let Some(FreeExtent { start, blocks }) = self.allocate(goal, request.blocks, reserved)? else { return Ok(None) };
        let start = u64::from(start);
        let extent = Extent { logical: request.logical, physical: self.first | start, blocks, unwritten: request.unwritten };
        self.map(Mapping::file_blocks(request.inode, start, &extent))?;
        Ok(Some(extent))
    }

    /// Takes up to `blocks` free blocks, at `goal` if possible, but leaves `reserved` blocks.
    fn allocate(&mut self, goal: Option<u64>, blocks: u32, reserved: u32) -> Result<Option<FreeExtent>, Error> {
        self.adjust_list()?;
        let wanted = blocks.min(self.free_blocks.saturating_sub(reserved));
        if wanted == 0 { return Ok(None); }
        let beside = match goal {
            Some(goal) => self.by_block.at_most([goal, 0, 0])?.map(|ByBlock(extent)| extent).filter(|extent| u64::from(extent.start) == goal),
            None => None,
        };
        let chosen = match beside { Some(extent) => extent, None => self.best_fit(wanted)? };
        let blocks = wanted.min(chosen.blocks);
        let taken = FreeExtent { blocks, ..chosen };
        self.take_free(chosen, taken)?;
        self.allocated.push(taken);
        Ok(Some(taken))
    }

    /// Allocates blocks for a chunk of inodes and returns the first, or returns `None` if the group has none to spare.
    fn allocate_inode_chunk(&mut self) -> Result<Option<u64>, Error> {
        let superblock = self.geometry.superblock;
        let blocks = CHUNK_INODES >> superblock.inodes_per_block_log;
        // A block that holds several chunks would need several records.
        if blocks == 0 { return Err(Error::Unsupported); }
        self.adjust_list()?;
        if self.free_blocks < reserved_blocks(self.geometry.blocks, superblock.block_size).saturating_add(blocks) { return Ok(None); }
        let mut from = [u64::from(blocks), 0, 0];
        let (extent, start) = loop {
            let Some(BySize(extent)) = self.by_size.at_least(from)? else { return Ok(None) };
            let start = extent.start.next_multiple_of(superblock.inode_alignment.max(1));
            if start + blocks <= extent.end() { break (extent, start); }
            from = [u64::from(extent.blocks), u64::from(extent.start) + 1, 0];
        };
        let taken = FreeExtent { start, blocks };
        self.take_free(extent, taken)?;
        self.allocated.push(taken);
        self.map(Mapping::inode_blocks(start, blocks))?;
        Ok(Some(self.first | u64::from(start)))
    }

    /// Allocates a block for a B-tree of the group's inodes.
    fn allocate_inode_tree_block(&mut self) -> Result<u32, Error> {
        // The reserved blocks are for this tree too.
        let block = self.allocate(None, 1, 0)?.ok_or(Error::Unsupported)?.start;
        self.map(Mapping::inode_tree_block(block))?;
        Ok(block)
    }

    fn free(&mut self, extent: FreeExtent, mapping: Mapping) -> Result<(), Error> {
        self.adjust_list()?;
        self.free_neighbors(extent)?;
        self.freed.push(extent);
        self.unmap(mapping)?;
        let Some(tree) = &mut self.mappings else { return Ok(()) };
        let other = tree.overlapping(u64::from(extent.start), u64::from(extent.end()), |_| true)?;
        if other.is_some() { Err(Error::Unsupported) } else { Ok(()) }
    }

    /// Returns whether files share a block, and the blocks around it that have the same number of owners.
    fn run(&mut self, block: u32) -> Result<(bool, Range<u64>), Error> {
        let whole = 0..u64::from(self.geometry.blocks);
        let Some(tree) = &mut self.shared else { return Ok((false, whole)) };
        let before = tree.at_most([u64::from(block), 0, 0])?;
        if let Some(extent) = before.filter(|extent| extent.end() > block) {
            return Ok((true, u64::from(extent.start)..u64::from(extent.end())));
        }
        let next = tree.at_least([u64::from(block), 0, 0])?;
        Ok((false, before.map_or(whole.start, |extent| u64::from(extent.end()))..next.map_or(whole.end, |next| u64::from(next.start))))
    }

    /// Takes one owner away from blocks that have the same number of owners, and at least two.
    fn remove_owner(&mut self, extent: FreeExtent, mapping: Mapping) -> Result<(), Error> {
        let mut tree = self.shared.take().ok_or(Error::Corrupt)?;
        let result = tree.remove_owner(extent, self);
        self.shared = Some(tree);
        result?;
        self.adjust_list()?;
        self.unmap(mapping)
    }

    /// Frees the blocks of an unfinished copy, whose only owner is their record.
    fn free_unfinished_copy(&mut self, extent: FreeExtent) -> Result<(), Error> {
        let mut tree = self.shared.take().ok_or(Error::Corrupt)?;
        let result = tree.remove(SharedExtent::unfinished_copy(extent), self);
        self.shared = Some(tree);
        result?;
        self.free(extent, Mapping::unfinished_copy(extent.start, extent.blocks))
    }

    /// Adds an owner to blocks that have the same number of owners, one of which is `old`.
    fn add_owner(&mut self, extent: FreeExtent, old: Mapping, new: Mapping) -> Result<(), Error> {
        self.free_neighbors(extent)?;
        let (is_shared, _) = self.run(extent.start)?;
        if let Some(tree) = &mut self.mappings {
            let (start, end) = (u64::from(extent.start), u64::from(extent.end()));
            let has_owner = tree.overlapping(start, end, |record| record.includes(&old))?.is_some();
            let other = tree.overlapping(start, end, |record| !record.includes(&old))?;
            if !has_owner || other.is_some() != is_shared { return Err(Error::Unsupported); }
        }
        let mut tree = self.shared.take().ok_or(Error::Unsupported)?;
        let result = tree.add_owner(extent, self);
        self.shared = Some(tree);
        result?;
        self.adjust_list()?;
        self.map_more(new)
    }

    /// Gives the free list the length that Linux keeps it at, enough for one split at each level of each tree.
    fn adjust_list(&mut self) -> Result<(), Error> {
        while self.list.blocks.len() > self.wanted_list() {
            let block = self.list.pop()?;
            self.add_free(FreeExtent { start: block, blocks: 1 })?;
            self.unmap(Mapping::group_blocks(block, 1))?;
        }
        while self.list.blocks.len() < self.wanted_list() && self.free_blocks > 0 {
            let missing = (self.wanted_list() - self.list.blocks.len()) as u32;
            let chosen = self.best_fit(missing)?;
            let blocks = missing.min(chosen.blocks);
            self.take_free(chosen, FreeExtent { blocks, ..chosen })?;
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

    /// Takes a part of a free extent.
    fn take_free(&mut self, extent: FreeExtent, taken: FreeExtent) -> Result<(), Error> {
        self.free_blocks = self.free_blocks.checked_sub(taken.blocks).ok_or(Error::Corrupt)?;
        self.by_size.remove(BySize(extent), &mut self.list)?;
        let before = FreeExtent { blocks: taken.start - extent.start, ..extent };
        let after = FreeExtent { start: taken.end(), blocks: extent.end() - taken.end() };
        let mut rest = [before, after].into_iter().filter(|rest| rest.blocks != 0);
        let Some(first) = rest.next() else { return self.by_block.remove(ByBlock(extent), &mut self.list) };
        self.by_block.replace(ByBlock(extent), ByBlock(first), &mut self.list)?;
        self.by_size.insert(BySize(first), &mut self.list)?;
        let Some(second) = rest.next() else { return Ok(()) };
        self.by_block.insert(ByBlock(second), &mut self.list)?;
        self.by_size.insert(BySize(second), &mut self.list)
    }

    /// Returns the free extents right before and after one that is not free.
    fn free_neighbors(&mut self, extent: FreeExtent) -> Result<[Option<FreeExtent>; 2], Error> {
        let FreeExtent { start, blocks } = extent;
        let end = start.checked_add(blocks).filter(|end| *end <= self.geometry.blocks).ok_or(Error::Corrupt)?;
        if blocks == 0 || start < self.geometry.headers { return Err(Error::Corrupt); }
        let left = self.by_block.at_most([u64::from(start), 0, 0])?.map(|ByBlock(left)| left);
        let right = self.by_block.at_least([u64::from(start), 0, 0])?.map(|ByBlock(right)| right);
        if left.is_some_and(|left| left.end() > start) || right.is_some_and(|right| right.start < end) { return Err(Error::Corrupt); }
        Ok([left.filter(|left| left.end() == start), right.filter(|right| right.start == end)])
    }

    /// Adds blocks to the free space and joins them with free neighbors.
    fn add_free(&mut self, extent: FreeExtent) -> Result<(), Error> {
        let FreeExtent { start, blocks } = extent;
        let [left, right] = self.free_neighbors(extent)?;
        self.free_blocks = self.free_blocks.checked_add(blocks).filter(|free| *free <= self.geometry.blocks).ok_or(Error::Corrupt)?;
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
    fn map(&mut self, mapping: Mapping) -> Result<(), Error> {
        let Some(tree) = &mut self.mappings else { return Ok(()) };
        if tree.overlapping(mapping.start(), mapping.end(), |_| true)?.is_some() { return Err(Error::Corrupt); }
        self.map_more(mapping)
    }

    /// Records an owner of blocks that can have others.
    fn map_more(&mut self, mut mapping: Mapping) -> Result<(), Error> {
        let Some(tree) = &mut self.mappings else { return Ok(()) };
        let (start, end) = (mapping.start(), mapping.end());
        // Neighbors can overlap others, as files share blocks.
        let left = tree.overlapping(start.saturating_sub(1), start, |left| left.join(&mapping).is_some())?;
        let right = tree.overlapping(end, end + 1, |right| mapping.join(right).is_some())?;
        if let Some(joined) = right.and_then(|right| mapping.join(&right)) { mapping = joined; }
        if let Some(joined) = left.and_then(|left| left.join(&mapping)) { mapping = joined; }
        match (left, right) {
            (Some(left), right) => {
                if let Some(right) = right { tree.remove(right, &mut self.list)?; }
                tree.replace(left, mapping, &mut self.list)
            }
            (None, Some(right)) => tree.replace(right, mapping, &mut self.list),
            (None, None) => tree.insert(mapping, &mut self.list),
        }
    }

    /// Removes one owner from the record of blocks.
    fn unmap(&mut self, removed: Mapping) -> Result<(), Error> {
        let Some(tree) = &mut self.mappings else { return Ok(()) };
        let record = tree.overlapping(removed.start(), removed.start() + 1, |record| record.includes(&removed))?.ok_or(Error::Unsupported)?;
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
    fn check_uses(&mut self) -> Result<(), Error> {
        // The contents of these blocks change before the transaction commits.
        let used = self.list.used.iter().chain(&self.added_to_shared).map(|&start| FreeExtent { start, blocks: 1 });
        for new in used.chain(self.allocated.iter().copied()) {
            if self.freed.iter().any(|freed| new.start < freed.end() && freed.start < new.end()) { return Err(Error::Unsupported); }
        }
        // This reads all records of a tree with one leaf, which then hold all free blocks.
        self.by_block.at_least([0; 3])?;
        let free: Vec<_> = self.by_block.known_records().map(|ByBlock(extent)| *extent).collect();
        if self.by_block.levels() == 1 && free.iter().map(|extent| u64::from(extent.blocks)).sum::<u64>() != u64::from(self.free_blocks) {
            return Err(Error::Corrupt);
        }
        let trees = self.by_block.known_blocks().chain(self.by_size.known_blocks())
            .chain(self.mappings.iter().flat_map(Tree::known_blocks)).chain(self.shared.iter().flat_map(Tree::known_blocks));
        let mut uses: Vec<_> = trees.chain(self.list.blocks.iter().copied()).chain(self.list.returned.iter().copied())
            .map(|block| (u64::from(block), u64::from(block) + 1))
            .chain(free.iter().chain(&self.allocated).map(|extent| (u64::from(extent.start), u64::from(extent.end()))))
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

    /// Adds the new AGF, free list and tree blocks to an update.
    fn finish(mut self, update: &mut SpaceUpdate) -> Result<(), Error> {
        for block in mem::take(&mut self.removed_from_shared) {
            self.free(FreeExtent { start: block, blocks: 1 }, Mapping::reference_tree_block(block))?;
        }
        for index in 0..self.freed.len() {
            self.adjust_list()?;
            self.add_free(self.freed[index])?;
        }
        self.check_uses()?;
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
        if let Some(tree) = &self.shared {
            trees.push((88, 92, tree.root(), tree.levels()));
            add(&mut self.agf, 84, tree.growth())?;
        }
        // Linux counts the blocks of the first three trees other than the roots that each volume starts with.
        add(&mut self.agf, 60, growth)?;
        for (root_at, levels_at, root, levels) in trees {
            self.agf[root_at..root_at + 4].copy_from_slice(&root.to_be_bytes());
            self.agf[levels_at..levels_at + 4].copy_from_slice(&levels.to_be_bytes());
        }
        // Linux takes the free list and the counted tree blocks for free space.
        let list_growth = (self.list.blocks.len() + self.list.returned.len()) as i64 - i64::from(be32(&self.agf, 48)?);
        update.freed_blocks += i64::from(self.free_blocks) - i64::from(be32(&self.agf, 52)?) + list_growth + growth;
        self.agf[52..56].copy_from_slice(&self.free_blocks.to_be_bytes());
        self.agf[56..60].copy_from_slice(&longest.to_be_bytes());
        let mut agfl = self.agfl.clone();
        self.list.write(&mut self.agf, &mut agfl)?;
        let buffers = &mut update.buffers;
        buffers.push(LoggedBuffer { offset: self.agf_offset, kind: AGF_BUFFER, image: self.agf, replaces_unused: false });
        if agfl != self.agfl {
            let offset = self.agf_offset + 2 * agfl.len() as u64;
            buffers.push(LoggedBuffer { offset, kind: AGFL_BUFFER, image: agfl, replaces_unused: false });
        }
        buffers.extend(self.by_block.into_buffers()?);
        buffers.extend(self.by_size.into_buffers()?);
        if let Some(tree) = self.mappings { buffers.extend(tree.into_buffers()?); }
        if let Some(tree) = self.shared { buffers.extend(tree.into_buffers()?); }
        Ok(())
    }
}

/// Gives ordinary blocks to the tree of shared blocks.
impl<D: BlockReader> BlockSource for Group<'_, D> {
    fn take(&mut self) -> Result<u32, Error> {
        // This tree can have the reserved blocks, as its growth can be needed to free others.
        let block = self.allocate(None, 1, 0)?.ok_or(Error::Unsupported)?.start;
        self.allocated.pop();
        self.added_to_shared.push(block);
        self.map(Mapping::reference_tree_block(block))?;
        Ok(block)
    }

    fn give_back(&mut self, block: u32) {
        // Nothing uses the old contents of a block that this transaction took.
        self.added_to_shared.retain(|added| *added != block);
        self.removed_from_shared.push(block);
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

    fn pop(&mut self) -> Result<u32, Error> {
        let block = self.blocks.pop_front().ok_or(Error::Unsupported)?;
        self.first = (self.first + 1) % self.capacity;
        Ok(block)
    }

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

impl BlockSource for BlockList {
    fn take(&mut self) -> Result<u32, Error> {
        let block = self.pop()?;
        self.used.push(block);
        Ok(block)
    }

    fn give_back(&mut self, block: u32) { self.returned.push(block); }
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

/// Changes a 32-bit count in a group header.
fn add(header: &mut [u8], at: usize, change: i64) -> Result<(), Error> {
    let count = u32::try_from(i64::from(be32(header, at)?) + change).map_err(|_| Error::Corrupt)?;
    header[at..at + 4].copy_from_slice(&count.to_be_bytes());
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
