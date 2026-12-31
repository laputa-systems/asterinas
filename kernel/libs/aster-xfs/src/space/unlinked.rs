// SPDX-License-Identifier: MPL-2.0

//! The lists of deleted files.
//!
//! A file without links keeps its inode and blocks while a program has it
//! open. Until then it is on one of 64 lists of its group, so that a mount
//! after a crash can free it.

use alloc::vec::Vec;

use super::{GroupHeaders, inodes::GroupInodes};
use crate::{BlockReader, Error, Superblock, be32, log::NEXT_UNLINKED};

/// Where the AGI names the first inode of each list.
const LISTS: usize = 40;
const LIST_COUNT: u32 = 64;
const INODE_COUNT: usize = 16;
/// Ends a list.
pub(crate) const NO_INODE: u32 = u32::MAX;

fn list_at(list: u32) -> usize { LISTS + list as usize * 4 }

impl Superblock {
    /// Returns the deleted files that are not free yet.
    ///
    /// # Errors
    /// Returns `Corrupt` for invalid lists, and errors for failed reads.
    pub fn deleted_inodes(&self, reader: &impl BlockReader) -> Result<Vec<u64>, Error> {
        let mut found = Vec::new();
        for agno in 0..self.ag_count {
            let agi = GroupHeaders::read(self, reader, agno)?.agi;
            for list in 0..LIST_COUNT {
                let first = be32(&agi, list_at(list))?;
                if first != NO_INODE && first % LIST_COUNT != list { return Err(Error::Corrupt); }
                found.extend(self.follow_deleted(reader, agno, &agi, first, NO_INODE)?.into_iter().map(|inode| self.inode_number(agno, inode)));
            }
        }
        Ok(found)
    }

    /// Returns the inodes of a list from `first` to the one before `end`, by their numbers in the group.
    fn follow_deleted(&self, reader: &impl BlockReader, agno: u32, agi: &[u8], first: u32, end: u32) -> Result<Vec<u32>, Error> {
        let mut found = Vec::new();
        let mut next = first;
        while next != end {
            if next == NO_INODE || next % LIST_COUNT != first % LIST_COUNT || found.len() as u32 >= be32(agi, INODE_COUNT)? { return Err(Error::Corrupt); }
            let number = self.inode_number(agno, next);
            if self.read_inode(reader, number)?.links != 0 { return Err(Error::Corrupt); }
            found.push(next);
            let raw = reader.read_at(self.inode_offset(number)?, usize::from(self.inode_size)).ok_or(Error::Io)?;
            next = be32(&raw, NEXT_UNLINKED)?;
        }
        Ok(found)
    }

    pub(super) fn inode_number(&self, agno: u32, inode: u32) -> u64 {
        u64::from(agno) << self.ag_block_log << self.inodes_per_block_log | u64::from(inode)
    }

    /// Returns the group of an inode and its number there.
    pub(super) fn group_inode(&self, number: u64) -> Result<(u32, u32), Error> {
        let shift = u32::from(self.ag_block_log) + u32::from(self.inodes_per_block_log);
        let agno = u32::try_from(number >> shift).map_err(|_| Error::Corrupt)?;
        Ok((agno, u32::try_from(number & ((1 << shift) - 1)).map_err(|_| Error::Corrupt)?))
    }
}

impl<D: BlockReader> GroupInodes<'_, D> {
    /// Puts an inode at the start of its list and returns the one that follows it.
    pub(super) fn add_deleted(&mut self, inode: u32) -> Result<u32, Error> {
        let at = list_at(inode % LIST_COUNT);
        let next = be32(&self.agi, at)?;
        self.agi[at..at + 4].copy_from_slice(&inode.to_be_bytes());
        Ok(next)
    }

    /// Takes an inode off its list and returns the one before it, which must then name the one after it.
    pub(super) fn remove_deleted(&mut self, superblock: &Superblock, reader: &D, inode: u32, next: u32) -> Result<Option<u32>, Error> {
        let at = list_at(inode % LIST_COUNT);
        let before = superblock.follow_deleted(reader, self.agno, &self.agi, be32(&self.agi, at)?, inode)?;
        if before.is_empty() { self.agi[at..at + 4].copy_from_slice(&next.to_be_bytes()); }
        Ok(before.last().copied())
    }
}
