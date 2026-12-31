// SPDX-License-Identifier: MPL-2.0

//! The B-tree that counts the owners of blocks that files share.

use alloc::vec::Vec;

use super::{BlockSource, FreeExtent, GroupGeometry, Key, Record, Space, Tree};
use crate::{BlockReader, Error, Extent, Superblock, be32};

/// Marks blocks that Linux allocated for a copy that is not yet part of a file.
const UNFINISHED_COPY: u32 = 1 << 31;

/// Blocks of a group that have the same number of owners, and at least two.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SharedExtent {
    pub(super) start: u32,
    blocks: u32,
    owners: u32,
}

impl SharedExtent {
    pub(super) fn end(&self) -> u32 { self.start + self.blocks }
}

impl Record for SharedExtent {
    const MAGIC: u32 = 0x5233_4643;
    const BYTES: usize = 12;
    const KEY_BYTES: usize = 4;

    fn decode(bytes: &[u8], group: GroupGeometry<'_>) -> Result<Self, Error> {
        let extent = Self { start: be32(bytes, 0)?, blocks: be32(bytes, 4)?, owners: be32(bytes, 8)? };
        if extent.start & UNFINISHED_COPY != 0 { return Err(Error::Unsupported); }
        let ends_inside = extent.start.checked_add(extent.blocks).is_some_and(|end| end <= group.blocks);
        if extent.blocks == 0 || extent.owners < 2 || extent.start < group.headers || !ends_inside { return Err(Error::Corrupt); }
        Ok(extent)
    }

    fn encode(&self, bytes: &mut [u8]) {
        for (at, value) in [(0, self.start), (4, self.blocks), (8, self.owners)] {
            bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
        }
    }

    fn key(&self) -> Key { [u64::from(self.start), 0, 0] }
    fn decode_key(bytes: &[u8]) -> Result<Key, Error> { Ok([u64::from(be32(bytes, 0)?), 0, 0]) }
    fn encode_key([start, ..]: Key, bytes: &mut [u8]) { bytes[..4].copy_from_slice(&(start as u32).to_be_bytes()); }
}

impl Superblock {
    /// Splits extents into parts that files share and parts with one owner, and returns the first `limit` parts.
    ///
    /// # Errors
    /// Returns `Unsupported` if Linux left blocks of an unfinished copy, and
    /// other errors for invalid metadata and failed reads.
    pub fn shared_parts(
        &self, reader: &impl BlockReader, extents: impl IntoIterator<Item = Extent>, limit: usize,
    ) -> Result<Vec<(Extent, bool)>, Error> {
        let mut space = Space::new(self, reader);
        let mut parts: Vec<(Extent, bool)> = Vec::new();
        for extent in extents {
            let mut rest = extent;
            while rest.blocks != 0 {
                let (run, is_shared) = if self.reflink { space.known_run(&rest)? } else { (rest, false) };
                let is_full = parts.len() == limit;
                match parts.last_mut() {
                    // The number of owners can change within a part, but not whether there are several.
                    Some((part, true)) if is_shared && rest.logical != extent.logical => part.blocks += run.blocks,
                    _ if is_full => return Ok(parts),
                    _ => parts.push((run, is_shared)),
                }
                let blocks = u64::from(run.blocks);
                rest = Extent { logical: rest.logical + blocks, physical: rest.physical + blocks, blocks: rest.blocks - run.blocks, ..rest };
            }
        }
        Ok(parts)
    }
}

impl<D: BlockReader> Tree<'_, SharedExtent, D> {
    /// Takes one owner away from blocks of one record.
    ///
    /// # Errors
    /// Returns `Corrupt` if no record has all the blocks, and `Unsupported`
    /// if Linux gave up counting their owners.
    pub(super) fn remove_owner(&mut self, extent: FreeExtent, spare: &mut impl BlockSource) -> Result<(), Error> {
        let old = self.at_most([u64::from(extent.start), 0, 0])?.ok_or(Error::Corrupt)?;
        self.change_owners(extent, Some(old), old.owners.wrapping_sub(1), spare)
    }

    /// Gives one more owner to blocks of one record, or to blocks that no record has.
    ///
    /// # Errors
    /// Returns `Corrupt` if a record has some of the blocks only, and
    /// `Unsupported` if their owners cannot be counted.
    pub(super) fn add_owner(&mut self, extent: FreeExtent, spare: &mut impl BlockSource) -> Result<(), Error> {
        let old = self.at_most([u64::from(extent.end()) - 1, 0, 0])?.filter(|old| old.end() > extent.start);
        self.change_owners(extent, old, old.map_or(2, |old| old.owners.wrapping_add(1)), spare)
    }

    /// Records a number of owners for blocks that are all in `old`, or have one owner if there is no old record.
    fn change_owners(
        &mut self, extent: FreeExtent, old: Option<SharedExtent>, owners: u32, spare: &mut impl BlockSource,
    ) -> Result<(), Error> {
        if old.is_some_and(|old| old.start > extent.start || old.end() < extent.end()) { return Err(Error::Corrupt); }
        // Linux stops counting at the largest number.
        if owners == u32::MAX || old.is_some_and(|old| old.owners == u32::MAX) { return Err(Error::Unsupported); }
        let before = old.filter(|old| old.start < extent.start).map(|old| SharedExtent { blocks: extent.start - old.start, ..old });
        let after = old.filter(|old| extent.end() < old.end())
            .map(|old| SharedExtent { start: extent.end(), blocks: old.end() - extent.end(), ..old });
        let mut changed = SharedExtent { start: extent.start, blocks: extent.blocks, owners };
        // Neighbors with the same number of owners must be one record.
        if before.is_none() && let Some(left) = self.at_most([u64::from(extent.start) - 1, 0, 0])?
            && left.end() == changed.start && left.owners == changed.owners {
            self.remove(left, spare)?;
            changed = SharedExtent { start: left.start, blocks: left.blocks + changed.blocks, ..changed };
        }
        if after.is_none() && let Some(right) = self.at_least([u64::from(extent.end()), 0, 0])?
            && right.start == changed.end() && right.owners == changed.owners {
            self.remove(right, spare)?;
            changed.blocks += right.blocks;
        }
        let changed = (changed.owners > 1).then_some(changed);
        let mut records = [before, changed, after].into_iter().flatten();
        match (old, records.next()) {
            (Some(old), Some(first)) => self.replace(old, first, spare)?,
            (Some(old), None) => self.remove(old, spare)?,
            (None, Some(first)) => self.insert(first, spare)?,
            (None, None) => {}
        }
        for record in records { self.insert(record, spare)?; }
        Ok(())
    }
}
