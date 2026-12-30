// SPDX-License-Identifier: MPL-2.0

//! The B-tree that counts the owners of blocks that files share.

use super::{BlockSource, FreeExtent, GroupGeometry, Key, Record, Tree};
use crate::{BlockReader, Error, be32};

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

impl<D: BlockReader> Tree<'_, SharedExtent, D> {
    /// Takes one owner away from blocks of one record.
    ///
    /// # Errors
    /// Returns `Corrupt` if no record has all the blocks, and `Unsupported`
    /// if Linux gave up counting their owners.
    pub(super) fn remove_owner(&mut self, extent: FreeExtent, spare: &mut impl BlockSource) -> Result<(), Error> {
        let old = self.at_most([u64::from(extent.start), 0, 0])?.filter(|old| old.end() >= extent.end()).ok_or(Error::Corrupt)?;
        if old.owners == u32::MAX { return Err(Error::Unsupported); }
        let before = (old.start < extent.start).then(|| SharedExtent { blocks: extent.start - old.start, ..old });
        let after = (extent.end() < old.end()).then(|| SharedExtent { start: extent.end(), blocks: old.end() - extent.end(), ..old });
        let mut changed = SharedExtent { start: extent.start, blocks: extent.blocks, owners: old.owners - 1 };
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
        match records.next() {
            Some(first) => self.replace(old, first, spare)?,
            None => self.remove(old, spare)?,
        }
        for record in records { self.insert(record, spare)?; }
        Ok(())
    }
}
