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
                        file.raw[56..64].copy_from_slice(&(image.len() as u64).to_be_bytes());
                        file.fork = Some(Fork { format: LOCAL_FORMAT, field: INODE_LOCAL, image });
                        return Ok(Vec::new());
                    }
                    Ok(_) | Err(Error::Unsupported) => BlockDirectory::from_short(superblock, file.node.number, old)?,
                    Err(error) => return Err(error.into()),
                }
            }
        };
        let had_index = directory.has_index();
        directory.insert(name, inode, file_type)?;
        file.raw[56..64].copy_from_slice(&directory.size().to_be_bytes());
        for logical in directory.file_blocks() {
            let Some(hole) = first_hole(&file.extents, logical, logical + 1) else { continue };
            file.fill_hole(space, &hole, NewBlocks::Written)?.ok_or(JournalError::NoSpace)?;
        }
        if !file.store_extents(space)? { return Err(JournalError::NoSpace); }
        let mut buffers = directory.buffers(superblock, had_index, |logical| {
            let (_, block) = first_mapped(&file.extents, &(logical..logical + 1)).ok_or(Error::Corrupt)?;
            superblock.fsb_offset(block.physical)
        })?;
        buffers.extend(file.tree.buffers(superblock)?);
        Ok(buffers)
    }
}
