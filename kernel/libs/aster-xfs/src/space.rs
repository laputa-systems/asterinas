// SPDX-License-Identifier: MPL-2.0

//! Allocation and freeing of blocks within one allocation group.
//!
//! Both free-space B-trees, and the reverse-map B-tree if there is one, must
//! consist of a single leaf. Each changed block is returned as a complete
//! image, so that a transaction can log it whole.

use alloc::vec::Vec;

use crate::{BlockReader, Error, Extent, Superblock, be16, be32, be64, checksum, recovery::{self, Mapping}};

/// The superblock copy, AGF, AGI and AGFL at the start of each group.
const AG_HEADER_SECTORS: u32 = 4;
const LEAF_HEADER: usize = 56;
const FREE_RECORD: usize = 8;
const BY_BLOCK_MAGIC: u32 = 0x4142_3342;
const BY_SIZE_MAGIC: u32 = 0x4142_3343;
pub(crate) const BTREE_BUFFER: u8 = 4;
pub(crate) const AGF_BUFFER: u8 = 5;
/// Where the AGF and the AGI name the roots of their group's B-trees.
const AGF_ROOTS: [usize; 4] = [16, 20, 24, 88];
const AGI_ROOTS: [usize; 2] = [20, 328];

/// A new image of a metadata block, without its final LSN and checksum.
pub(crate) struct LoggedBuffer {
    pub(crate) offset: u64,
    pub(crate) kind: u8,
    pub(crate) image: Vec<u8>,
}

/// File blocks to allocate.
pub(crate) struct Request {
    pub(crate) inode: u64,
    pub(crate) logical: u64,
    pub(crate) blocks: u32,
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

struct FreeLeaf {
    offset: u64,
    image: Vec<u8>,
    extents: Vec<FreeExtent>,
}

/// The free space of one allocation group, with the images of the blocks that record it.
struct Group {
    /// The group's first filesystem block.
    first: u64,
    blocks: u32,
    agf_offset: u64,
    agf: Vec<u8>,
    by_block: FreeLeaf,
    by_size: FreeLeaf,
    /// Blocks that can never be free: the log and the roots of the group's trees.
    fixed: Vec<(u64, u64)>,
}

/// Allocates up to `request.blocks` blocks in one group.
///
/// Returns `None` if the group has no blocks to spare.
///
/// # Errors
/// Returns `Unsupported` for trees with more than one block or a full
/// reverse-map leaf, and other errors for invalid metadata or failed reads.
pub(crate) fn allocate(
    superblock: &Superblock, reader: &impl BlockReader, agno: u32, request: &Request,
) -> Result<Option<Allocation>, Error> {
    let mut group = Group::read(superblock, reader, agno)?;
    let wanted = request.blocks.min(group.free_blocks().saturating_sub(reserved_blocks(group.blocks, superblock.block_size)));
    if wanted == 0 { return Ok(None); }
    let goal = request.goal.filter(|goal| goal >> superblock.ag_block_log == u64::from(agno)).map(|goal| goal - group.first);
    let free = &mut group.by_block.extents;
    let chosen = free.iter().find(|extent| Some(u64::from(extent.start)) == goal)
        .or_else(|| group.by_size.extents.iter().find(|extent| extent.blocks >= wanted))
        .or(group.by_size.extents.last()).copied().ok_or(Error::Corrupt)?;
    let blocks = wanted.min(chosen.blocks);
    let index = free.iter().position(|extent| *extent == chosen).ok_or(Error::Corrupt)?;
    if blocks == chosen.blocks {
        free.remove(index);
    } else {
        free[index] = FreeExtent { start: chosen.start + blocks, blocks: chosen.blocks - blocks };
    }
    let start = u64::from(chosen.start);
    let extent = Extent { logical: request.logical, physical: group.first | start, blocks, unwritten: false };
    let mut buffers = group.into_buffers()?;
    if superblock.rmapbt {
        let mapping = Mapping::file_blocks(request.inode, start, &extent);
        let (offset, image) = recovery::map_file_blocks(superblock, reader, agno, mapping)?;
        buffers.push(LoggedBuffer { offset, kind: BTREE_BUFFER, image });
    }
    Ok(Some(Allocation { physical: extent.physical, blocks, buffers }))
}

/// Returns the metadata that records an extent of a file's data as free.
///
/// # Errors
/// Returns `Unsupported` for trees with more than one block, or whose leaf is
/// full or records another owner, `Corrupt` for blocks that cannot belong to a
/// file, and other errors for invalid metadata or failed reads.
pub(crate) fn free(
    superblock: &Superblock, reader: &impl BlockReader, inode: u64, extent: &Extent,
) -> Result<Vec<LoggedBuffer>, Error> {
    let agno = u32::try_from(extent.physical >> superblock.ag_block_log).map_err(|_| Error::Corrupt)?;
    let mut group = Group::read(superblock, reader, agno)?;
    let start = u32::try_from(extent.physical - group.first).map_err(|_| Error::Corrupt)?;
    let free = &mut group.by_block.extents;
    let mut index = free.partition_point(|other| other.start < start);
    free.insert(index, FreeExtent { start, blocks: extent.blocks });
    group.check(superblock)?;

    let free = &mut group.by_block.extents;
    if free.get(index + 1).is_some_and(|right| right.start == start + extent.blocks) {
        free[index].blocks += free.remove(index + 1).blocks;
    }
    if index > 0 && free[index - 1].start + free[index - 1].blocks == start {
        index -= 1;
        free[index].blocks += free.remove(index + 1).blocks;
    }
    let mut buffers = group.into_buffers()?;
    if superblock.rmapbt {
        let mapping = Mapping::file_blocks(inode, u64::from(start), extent);
        let (offset, image) = recovery::unmap_file_blocks(superblock, reader, agno, mapping)?;
        buffers.push(LoggedBuffer { offset, kind: BTREE_BUFFER, image });
    }
    Ok(buffers)
}

impl Group {
    fn read(superblock: &Superblock, reader: &impl BlockReader, agno: u32) -> Result<Self, Error> {
        let first = u64::from(agno) << superblock.ag_block_log;
        let ag_offset = superblock.fsb_offset(first)?;
        let sector = usize::from(superblock.sector_size);
        let header = |index: u64| reader.read_at(ag_offset + index * sector as u64, sector).ok_or(Error::Io);
        let agf = header(1)?;
        let agi = header(2)?;
        superblock.validate_ag(agno, &agf, &agi, &header(3)?)?;
        if be32(&agf, 28)? != 1 || be32(&agf, 32)? != 1 { return Err(Error::Unsupported); }
        let by_block = FreeLeaf::read(superblock, reader, agno, be32(&agf, 16)?, BY_BLOCK_MAGIC)?;
        let by_size = FreeLeaf::read(superblock, reader, agno, be32(&agf, 20)?, BY_SIZE_MAGIC)?;
        let blocks = be32(&agf, 12)?;
        let expected = (superblock.data_blocks - u64::from(agno) * u64::from(superblock.ag_blocks)).min(u64::from(superblock.ag_blocks));
        if u64::from(blocks) != expected { return Err(Error::Corrupt); }
        let mut fixed = Vec::new();
        if superblock.log_start >> superblock.ag_block_log == u64::from(agno) {
            let log = superblock.log_start - first;
            fixed.push((log, log + u64::from(superblock.log_blocks)));
        }
        // The root of a tree that the volume does not have is block 0, which is never free.
        for (header, roots) in [(&agf, &AGF_ROOTS[..]), (&agi, &AGI_ROOTS)] {
            for &root in roots {
                let root = u64::from(be32(header, root)?);
                fixed.push((root, root + 1));
            }
        }
        let group = Self { first, blocks, agf_offset: ag_offset + sector as u64, agf, by_block, by_size, fixed };
        group.check(superblock)?;
        if sorted_by_size(&group.by_block.extents) != group.by_size.extents || group.free_blocks() != be32(&group.agf, 52)?
            || group.longest() != be32(&group.agf, 56)? {
            return Err(Error::Corrupt);
        }
        Ok(group)
    }

    /// Checks that the free extents are in order and that they can be free.
    ///
    /// File data must not land in the log or replace a tree, even if the image says that they are free.
    fn check(&self, superblock: &Superblock) -> Result<(), Error> {
        let mut end = (AG_HEADER_SECTORS * u32::from(superblock.sector_size)).div_ceil(superblock.block_size);
        for extent in &self.by_block.extents {
            if extent.blocks == 0 || extent.start < end { return Err(Error::Corrupt); }
            end = extent.start.checked_add(extent.blocks).filter(|end| *end <= self.blocks).ok_or(Error::Corrupt)?;
            if self.fixed.iter().any(|&(start, stop)| u64::from(extent.start) < stop && u64::from(end) > start) {
                return Err(Error::Corrupt);
            }
        }
        Ok(())
    }

    fn free_blocks(&self) -> u32 { self.by_block.extents.iter().map(|extent| extent.blocks).sum() }

    fn longest(&self) -> u32 { self.by_block.extents.iter().map(|extent| extent.blocks).max().unwrap_or(0) }

    /// Returns the new AGF and tree blocks for the extents that are now in `by_block`.
    fn into_buffers(mut self) -> Result<Vec<LoggedBuffer>, Error> {
        let (free, longest) = (self.free_blocks(), self.longest());
        self.agf[52..56].copy_from_slice(&free.to_be_bytes());
        self.agf[56..60].copy_from_slice(&longest.to_be_bytes());
        self.by_size.extents = sorted_by_size(&self.by_block.extents);
        Ok(Vec::from([
            LoggedBuffer { offset: self.agf_offset, kind: AGF_BUFFER, image: self.agf },
            self.by_block.into_buffer()?,
            self.by_size.into_buffer()?,
        ]))
    }
}

/// Returns how many blocks of a group to keep free.
///
/// Linux reserves enough for its reverse-map, reference-count and free-inode
/// B-trees to describe every block. That is below one block in 32 if blocks
/// have 4 KiB. Smaller blocks hold fewer records and need a larger share.
fn reserved_blocks(ag_blocks: u32, block_size: u32) -> u32 {
    ag_blocks.div_ceil(32).saturating_mul((4096 / block_size).max(1))
}

fn sorted_by_size(extents: &[FreeExtent]) -> Vec<FreeExtent> {
    let mut sorted = extents.to_vec();
    sorted.sort_unstable_by_key(|extent| (extent.blocks, extent.start));
    sorted
}

impl FreeLeaf {
    fn read(
        superblock: &Superblock, reader: &impl BlockReader, agno: u32, root: u32, magic: u32,
    ) -> Result<Self, Error> {
        let offset = superblock.fsb_offset(u64::from(agno) << superblock.ag_block_log | u64::from(root))?;
        let image = reader.read_at(offset, superblock.block_size as usize).ok_or(Error::Io)?;
        checksum(&image, 52)?;
        let count = usize::from(be16(&image, 6)?);
        if be32(&image, 0)? != magic || be16(&image, 4)? != 0 || be32(&image, 8)? != u32::MAX
            || be32(&image, 12)? != u32::MAX || be64(&image, 16)? != offset / 512
            || image.get(32..48) != Some(superblock.uuid.as_slice()) || be32(&image, 48)? != agno {
            return Err(Error::Corrupt);
        }
        let records = image.get(LEAF_HEADER..LEAF_HEADER + count * FREE_RECORD).ok_or(Error::Corrupt)?;
        let extents = records.as_chunks::<FREE_RECORD>().0.iter()
            .map(|record| Ok(FreeExtent { start: be32(record, 0)?, blocks: be32(record, 4)? }))
            .collect::<Result<_, Error>>()?;
        Ok(Self { offset, image, extents })
    }

    /// Writes the records back. A full leaf would have to be split.
    fn into_buffer(mut self) -> Result<LoggedBuffer, Error> {
        if LEAF_HEADER + self.extents.len() * FREE_RECORD > self.image.len() { return Err(Error::Unsupported); }
        self.image[6..8].copy_from_slice(&(self.extents.len() as u16).to_be_bytes());
        for (record, extent) in self.image[LEAF_HEADER..].as_chunks_mut::<FREE_RECORD>().0.iter_mut().zip(&self.extents) {
            record[..4].copy_from_slice(&extent.start.to_be_bytes());
            record[4..].copy_from_slice(&extent.blocks.to_be_bytes());
        }
        Ok(LoggedBuffer { offset: self.offset, kind: BTREE_BUFFER, image: self.image })
    }
}
