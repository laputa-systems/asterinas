// SPDX-License-Identifier: MPL-2.0

//! Changes of the entries of a directory.

use alloc::vec::Vec;

use super::{
    INODE_LOCAL, Journal, JournalError, LOCAL_FORMAT, extent_tree::{ExtentTree, Fork},
    write::{NewBlocks, OpenFile, first_hole, first_mapped},
};
use crate::{
    BlockReader, Error, Inode,
    directory::{BlockDirectory, ShortDirectory},
    space::{LoggedBuffer, Space},
};

/// An entry to add to a directory.
#[derive(Clone, Copy)]
pub(super) struct NewEntry<'a> {
    pub(super) name: &'a [u8],
    pub(super) inode: u64,
    pub(super) file_type: u8,
}

/// The entries of a directory that a transaction changes.
pub(super) enum Entries {
    Short(ShortDirectory),
    Blocks(BlockDirectory),
}

impl Entries {
    pub(super) fn contains(&self, name: &[u8]) -> bool {
        match self { Self::Short(entries) => entries.contains(name), Self::Blocks(entries) => entries.contains(name) }
    }
}

impl Journal {
    /// Opens a directory with the inode `old` on disk, and reads its entries.
    ///
    /// # Errors
    /// Returns `Unsupported` for formats that the journal cannot change, and
    /// other errors for invalid metadata or failed reads.
    pub(super) fn open_directory(&self, device: &impl BlockReader, node: Inode, home: u64, old: Vec<u8>) -> Result<(OpenFile, Entries), Error> {
        let superblock = &self.superblock;
        let (extents, tree, entries) = if node.format == LOCAL_FORMAT {
            (Vec::new(), ExtentTree::empty(superblock, &node), Entries::Short(ShortDirectory::read(&node)?))
        } else {
            let (extents, tree) = ExtentTree::read(superblock, device, &node)?;
            let entries = BlockDirectory::read(superblock, device, &node, &extents)?;
            (extents, tree, Entries::Blocks(entries))
        };
        Ok((OpenFile { home, node, raw: old.clone(), old, extents, tree, has_new_extents: false, fork: None }, entries))
    }

    /// Adds an entry to a directory and returns its changed blocks.
    ///
    /// The entries move from the inode to blocks once they do not fit there.
    ///
    /// # Errors
    /// Returns `NoSpace` if the directory needs a block that no group can spare,
    /// and `Refused` if it would need an index of several blocks.
    pub(super) fn add_entry(
        &self, space: &mut Space<'_, impl BlockReader>, file: &mut OpenFile, entries: Entries, new: NewEntry<'_>,
    ) -> Result<Vec<LoggedBuffer>, JournalError> {
        let superblock = &self.superblock;
        let NewEntry { name, inode, file_type } = new;
        let mut directory = match entries {
            Entries::Blocks(directory) => directory,
            Entries::Short(mut short) => {
                let old = short.clone();
                let image = short.insert(name, inode, file_type, u64::from(superblock.block_size) << superblock.dir_block_log).and_then(|()| short.encode());
                match image {
                    Ok(image) if image.len() <= file.node.data_fork.len() => {
                        store_short(file, image);
                        return Ok(Vec::new());
                    }
                    Ok(_) | Err(Error::Unsupported) => BlockDirectory::from_short(superblock, file.node.number, old)?,
                    Err(error) => return Err(error.into()),
                }
            }
        };
        let had_index = directory.has_index();
        directory.insert(name, inode, file_type)?;
        for logical in directory.file_blocks() {
            let Some(hole) = first_hole(&file.extents, logical, logical + 1) else { continue };
            file.fill_hole(space, &hole, NewBlocks::Written)?.ok_or(JournalError::NoSpace)?;
        }
        self.store_blocks(space, file, &directory, had_index)
    }

    /// Removes an entry from a directory and returns its changed blocks.
    ///
    /// Blocks without entries become free, and the entries move into the inode
    /// once they fit there, as Linux takes only such a directory for an empty one.
    ///
    /// # Errors
    /// Returns `Missing` if the directory has no such entry for the inode, and
    /// `Refused` for invalid metadata or failed reads.
    pub(super) fn remove_entry(
        &self, space: &mut Space<'_, impl BlockReader>, file: &mut OpenFile, entries: Entries, name: &[u8], inode: u64,
    ) -> Result<Vec<LoggedBuffer>, JournalError> {
        let mut directory = match entries {
            Entries::Short(mut short) => {
                if !short.remove(name, inode) { return Err(JournalError::Missing); }
                store_short(file, short.encode()?);
                return Ok(Vec::new());
            }
            Entries::Blocks(directory) => directory,
        };
        let had_index = directory.has_index();
        if !directory.remove(name, inode) { return Err(JournalError::Missing); }
        let short = directory.to_short()?.and_then(|short| short.encode().ok()).filter(|image| image.len() <= file.node.data_fork.len());
        let kept: Vec<u64> = if short.is_some() { Vec::new() } else { directory.file_blocks().collect() };
        let old: Vec<u64> = file.extents.iter().flat_map(|extent| extent.logical..extent.logical + u64::from(extent.blocks)).collect();
        for logical in old {
            if !kept.contains(&logical) { file.free_block(space, logical)?; }
        }
        let Some(image) = short else { return self.store_blocks(space, file, &directory, had_index) };
        if !file.store_extents(space)? { return Err(JournalError::NoSpace); }
        store_short(file, image);
        Ok(Vec::new())
    }

    /// Stores the size and the extents of a directory with its own blocks, and returns the changed ones.
    fn store_blocks(
        &self, space: &mut Space<'_, impl BlockReader>, file: &mut OpenFile, directory: &BlockDirectory, had_index: bool,
    ) -> Result<Vec<LoggedBuffer>, JournalError> {
        let superblock = &self.superblock;
        file.raw[56..64].copy_from_slice(&directory.size().to_be_bytes());
        if !file.store_extents(space)? { return Err(JournalError::NoSpace); }
        let mut buffers = directory.buffers(superblock, had_index, |logical| {
            let (_, block) = first_mapped(&file.extents, &(logical..logical + 1)).ok_or(Error::Corrupt)?;
            superblock.fsb_offset(block.physical)
        })?;
        buffers.extend(file.tree.buffers(superblock)?);
        Ok(buffers)
    }
}

/// Stores the entries of a directory in its inode.
fn store_short(file: &mut OpenFile, image: Vec<u8>) {
    file.raw[5] = LOCAL_FORMAT;
    file.raw[56..64].copy_from_slice(&(image.len() as u64).to_be_bytes());
    file.fork = Some(Fork { format: LOCAL_FORMAT, field: INODE_LOCAL, image });
}
