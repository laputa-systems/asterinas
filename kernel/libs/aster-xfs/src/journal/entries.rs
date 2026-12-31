// SPDX-License-Identifier: MPL-2.0

//! Changes of the entries of a directory.

use alloc::{collections::BTreeSet, vec::Vec};

use super::{
    AttributeChange, INODE_LOCAL, InodeUpdate, Journal, JournalError, LOCAL_FORMAT, extent_tree::{ExtentTree, Fork},
    write::{NewBlocks, OpenFile, first_hole, first_mapped},
};
use crate::{
    BlockReader, Error, Inode, Superblock, Timestamp, be32,
    directory::{BlockDirectory, DirEntry, ShortDirectory},
    space::{LoggedBuffer, Space},
};

/// The number of directories whose entries stay in memory.
const MAX_KNOWN_DIRECTORIES: usize = 4;

/// An entry to add to a directory.
#[derive(Clone, Copy)]
pub(super) struct NewEntry<'a> {
    pub(super) name: &'a [u8],
    pub(super) inode: u64,
    pub(super) file_type: u8,
}

/// A directory that a transaction changes.
///
/// Its entries change in memory until [`Directory::store`].
pub(super) struct Directory {
    pub(super) file: OpenFile,
    entries: Entries,
}

enum Entries {
    Short(ShortDirectory),
    Blocks(BlockDirectory),
}

impl Journal {
    /// Takes a directory out of those in memory, so that a failed change does not leave wrong entries there.
    pub(super) fn take_known(&mut self, inode: u64) -> Option<BlockDirectory> {
        let index = self.known_directories.iter().position(|known| known.inode() == inode)?;
        Some(self.known_directories.remove(index))
    }

    /// Keeps directories that a transaction stored, so that the next change does not read them again.
    pub(super) fn keep_known(&mut self, mut directories: Vec<BlockDirectory>) {
        for directory in &mut directories { directory.mark_stored(); }
        self.known_directories.splice(0..0, directories);
        self.known_directories.truncate(MAX_KNOWN_DIRECTORIES);
    }

    /// Returns the entries of a directory like [`Superblock::read_dir`], from memory if a recent change left them there.
    ///
    /// # Errors
    /// Returns the errors of [`Superblock::read_dir`].
    pub fn read_dir(&self, device: &impl BlockReader, inode: &Inode) -> Result<Vec<DirEntry>, Error> {
        match self.known_directories.iter().find(|known| known.inode() == inode.number) {
            Some(known) => Ok(known.entries().cloned().collect()),
            None => self.superblock.read_dir(device, inode),
        }
    }

    /// Opens a directory with the inode `old` on disk, and reads its entries unless `known` has them.
    ///
    /// # Errors
    /// Returns `Unsupported` for formats that the journal cannot change, and
    /// other errors for invalid metadata or failed reads.
    pub(super) fn open_directory(&self, device: &impl BlockReader, node: Inode, home: u64, old: Vec<u8>, known: Option<BlockDirectory>) -> Result<Directory, Error> {
        let superblock = &self.superblock;
        let (extents, tree, entries) = if node.format == LOCAL_FORMAT {
            (Vec::new(), ExtentTree::empty(superblock, &node), Entries::Short(ShortDirectory::read(&node)?))
        } else {
            let (extents, tree) = ExtentTree::read(superblock, device, &node)?;
            let entries = match known { Some(known) => known, None => BlockDirectory::read(superblock, device, &node, &extents)? };
            (extents, tree, Entries::Blocks(entries))
        };
        let file = OpenFile { home, node, raw: old.clone(), old, extents, tree, has_new_extents: false, fork: None };
        Ok(Directory { file, entries })
    }

    /// Returns the new inode of a stored directory whose entries changed at this time, and the entries if they are in blocks.
    pub(super) fn update_directory(&self, directory: Directory, time: Timestamp) -> Result<(InodeUpdate, Option<BlockDirectory>), Error> {
        let Directory { file, entries } = directory;
        let change = AttributeChange { mtime: Some(time), ctime: Some(time), ..Default::default() };
        let core = self.log_dinode(&file.raw, file.node.number, change)?;
        let update = InodeUpdate { number: file.node.number, home: file.home, old: file.old, core, forks: file.fork.into_iter().collect(), next_deleted: None };
        Ok((update, match entries { Entries::Blocks(blocks) => Some(blocks), Entries::Short(_) => None }))
    }
}

impl Directory {
    pub(super) fn contains(&self, name: &[u8]) -> bool {
        match &self.entries { Entries::Short(entries) => entries.contains(name), Entries::Blocks(entries) => entries.contains(name) }
    }

    /// Counts another link to the directory, which each directory in it has.
    pub(super) fn add_link(&mut self) -> Result<(), Error> { self.change_links(|links| links.checked_add(1)) }

    pub(super) fn remove_link(&mut self) -> Result<(), Error> { self.change_links(|links| links.checked_sub(1).filter(|links| *links >= 2)) }

    fn change_links(&mut self, change: impl FnOnce(u32) -> Option<u32>) -> Result<(), Error> {
        let links = change(be32(&self.file.raw, 16)?).filter(|links| *links <= i32::MAX as u32).ok_or(Error::Unsupported)?;
        self.file.raw[16..20].copy_from_slice(&links.to_be_bytes());
        Ok(())
    }

    /// Adds an entry. The entries move from the inode to blocks once they do not fit there.
    ///
    /// # Errors
    /// Returns `Corrupt` for an invalid name.
    pub(super) fn insert(&mut self, superblock: &Superblock, new: NewEntry<'_>) -> Result<(), Error> {
        let NewEntry { name, inode, file_type } = new;
        if let Entries::Short(short) = &self.entries {
            let mut longer = short.clone();
            match longer.insert(name, inode, file_type, u64::from(superblock.block_size) << superblock.dir_block_log) {
                Ok(()) if self.short_image(&longer).is_some() => { self.entries = Entries::Short(longer); return Ok(()); }
                Ok(()) | Err(Error::Unsupported) => {
                    self.entries = Entries::Blocks(BlockDirectory::from_short(superblock, self.file.node.number, short.clone())?);
                }
                Err(error) => return Err(error),
            }
        }
        let Entries::Blocks(blocks) = &mut self.entries else { return Err(Error::Corrupt) };
        blocks.insert(name, inode, file_type)
    }

    /// Makes the entry with this name and inode name another file, and returns whether there was one.
    pub(super) fn replace(&mut self, old: u64, new: NewEntry<'_>) -> bool {
        let NewEntry { name, inode, file_type } = new;
        match &mut self.entries {
            Entries::Short(entries) => entries.replace(name, old, inode, file_type),
            Entries::Blocks(entries) => entries.replace(name, old, inode, file_type),
        }
    }

    /// Removes the entry with this name and inode, and returns whether there was one.
    pub(super) fn remove(&mut self, name: &[u8], inode: u64) -> bool {
        match &mut self.entries { Entries::Short(entries) => entries.remove(name, inode), Entries::Blocks(entries) => entries.remove(name, inode) }
    }

    /// Stores the entries and returns the changed blocks.
    ///
    /// Blocks without entries become free, and the entries move into the inode
    /// once they fit there, as Linux takes only such a directory for an empty one.
    ///
    /// # Errors
    /// Returns `NoSpace` if the directory needs a block that no group can spare,
    /// and `Refused` for invalid metadata or failed reads.
    pub(super) fn store(&mut self, space: &mut Space<'_, impl BlockReader>) -> Result<Vec<LoggedBuffer>, JournalError> {
        let superblock = space.superblock();
        let short = match &self.entries { Entries::Short(short) => Some(short.clone()), Entries::Blocks(blocks) => blocks.to_short()? };
        let image = short.as_ref().and_then(|short| self.short_image(short));
        if image.is_none() && let Entries::Short(short) = &self.entries {
            self.entries = Entries::Blocks(BlockDirectory::from_short(superblock, self.file.node.number, short.clone())?);
        }
        let blocks = match &self.entries { Entries::Blocks(blocks) if image.is_none() => Some(blocks), _ => None };
        let kept: BTreeSet<u64> = blocks.into_iter().flat_map(|blocks| blocks.file_blocks()).collect();
        let file = &mut self.file;
        let mut new = BTreeSet::new();
        for &logical in &kept {
            let Some(hole) = first_hole(&file.extents, logical, logical + 1) else { continue };
            file.fill_hole(space, &hole, NewBlocks::Written)?.ok_or(JournalError::NoSpace)?;
            new.insert(logical);
        }
        let old: Vec<u64> = file.extents.iter().flat_map(|extent| extent.logical..extent.logical + u64::from(extent.blocks)).collect();
        for logical in old {
            if !kept.contains(&logical) { file.free_block(space, logical)?; }
        }
        if !file.store_extents(space)? { return Err(JournalError::NoSpace); }
        let Some(blocks) = blocks else {
            let (Some(short), Some(image)) = (short, image) else { return Err(Error::Corrupt.into()) };
            self.entries = Entries::Short(short);
            file.raw[5] = LOCAL_FORMAT;
            file.raw[56..64].copy_from_slice(&(image.len() as u64).to_be_bytes());
            file.fork = Some(Fork { format: LOCAL_FORMAT, field: INODE_LOCAL, image });
            return Ok(Vec::new());
        };
        file.raw[56..64].copy_from_slice(&blocks.size().to_be_bytes());
        let mut buffers = blocks.buffers(superblock, |logical| {
            let (_, block) = first_mapped(&file.extents, &(logical..logical + 1)).ok_or(Error::Corrupt)?;
            Ok((superblock.fsb_offset(block.physical)?, new.contains(&logical)))
        })?;
        buffers.extend(file.tree.buffers(superblock)?);
        Ok(buffers)
    }

    /// Returns the entries as the inode holds them, if it has room for them.
    fn short_image(&self, entries: &ShortDirectory) -> Option<Vec<u8>> {
        entries.encode().ok().filter(|image| image.len() <= self.file.node.data_fork.len())
    }
}
