// SPDX-License-Identifier: MPL-2.0

extern crate alloc;

use alloc::{collections::BTreeMap, vec::Vec};

use crate::{
    SUPER_BLOCK_OFFSET, dir_edit,
    jbd2::internal::MetadataBlock,
    orphan::{ORPHAN_HEAD_OFFSET, ORPHAN_NEXT_OFFSET, collect},
    reader::{Geometry, block_bitmap_offset_from, extent_tree_from, extent_tree_with_nodes_from, geometry_from,
        inode_bitmap_offset_from, inode_number_to_group, inode_offset_from, read_file_from,
        read_inode_from},
    recovery::{RecoveryDevice, publish_internal_transaction},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Invalid,
    Io,
    Publication,
    NameExists,
    NotFound,
}

impl core::fmt::Display for Error {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(formatter, "ext4 namespace transaction failed: {self:?}")
    }
}

impl core::error::Error for Error {}

struct Transaction<'a> {
    device: &'a dyn RecoveryDevice,
    geometry: Geometry,
    blocks: BTreeMap<u64, Vec<u8>>,
}

impl<'a> Transaction<'a> {
    fn new(device: &'a dyn RecoveryDevice) -> Result<Self, Error> {
        let geometry = geometry_from(device).map_err(|_| Error::Invalid)?;
        Ok(Self { device, geometry, blocks: BTreeMap::new() })
    }

    fn block(&mut self, offset: u64) -> Result<&mut [u8], Error> {
        let size = self.geometry.block_size;
        let number = offset / size as u64;
        if !self.blocks.contains_key(&number) {
            let data = self.device.read_at(number * size as u64, size).filter(|v| v.len() == size).ok_or(Error::Io)?;
            self.blocks.insert(number, data);
        }
        Ok(self.blocks.get_mut(&number).ok_or(Error::Io)?.as_mut_slice())
    }

    fn edit(&mut self, offset: u64, length: usize) -> Result<&mut [u8], Error> {
        let start = (offset % self.geometry.block_size as u64) as usize;
        self.block(offset)?.get_mut(start..start.checked_add(length).ok_or(Error::Invalid)?).ok_or(Error::Invalid)
    }

    fn publish(&self) -> Result<(), Error> {
        let metadata: Vec<_> = self.blocks.iter().map(|(number, data)| MetadataBlock {
            fs_block: *number, data,
        }).collect();
        publish_internal_transaction(self.device, &[], &metadata).map_err(|_| Error::Publication)?;
        Ok(())
    }

    fn add_u16(&mut self, offset: u64, delta: i32) -> Result<(), Error> {
        let field = self.edit(offset, 2)?;
        let old = u16::from_le_bytes(field.try_into().map_err(|_| Error::Invalid)?);
        let new = u16::try_from(i32::from(old) + delta).map_err(|_| Error::Invalid)?;
        field.copy_from_slice(&new.to_le_bytes());
        Ok(())
    }

    fn add_u32(&mut self, offset: u64, delta: i64) -> Result<(), Error> {
        let field = self.edit(offset, 4)?;
        let old = u32::from_le_bytes(field.try_into().map_err(|_| Error::Invalid)?);
        let new = u32::try_from(i64::from(old) + delta).map_err(|_| Error::Invalid)?;
        field.copy_from_slice(&new.to_le_bytes());
        Ok(())
    }

    fn rewrite_directory(&mut self, inode: &crate::reader::Inode, old: &[u8], updated: &[u8]) -> Result<(), Error> {
        let geom = self.geometry;
        if updated.len() != old.len() || updated.len() % geom.block_size != 0 { return Err(Error::Invalid); }
        let extents = extent_tree_from(self.device, &geom, inode).map_err(|_| Error::Invalid)?;
        for (logical, block) in updated.chunks_exact(geom.block_size).enumerate() {
            if block == &old[logical * geom.block_size..(logical + 1) * geom.block_size] { continue; }
            let extent = extents.iter().find(|e| !e.unwritten && e.logical_block <= logical as u64
                && logical as u64 - e.logical_block < u64::from(e.len)).ok_or(Error::Invalid)?;
            let physical = extent.physical_block + logical as u64 - extent.logical_block;
            self.block(physical * geom.block_size as u64)?.copy_from_slice(block);
        }
        Ok(())
    }

    fn drop_link(&mut self, ino: u32) -> Result<(), Error> {
        let inode_offset = inode_offset_from(self.device, &self.geometry, ino).map_err(|_| Error::Invalid)?;
        let field = self.edit(inode_offset + 0x1a, 2)?;
        let links = u16::from_le_bytes(field.try_into().map_err(|_| Error::Invalid)?)
            .checked_sub(1).ok_or(Error::Invalid)?;
        field.copy_from_slice(&links.to_le_bytes());
        if links == 0 {
            let head = self.edit(SUPER_BLOCK_OFFSET as u64 + ORPHAN_HEAD_OFFSET as u64, 4)?.to_vec();
            self.edit(inode_offset + ORPHAN_NEXT_OFFSET as u64, 4)?.copy_from_slice(&head);
            self.edit(SUPER_BLOCK_OFFSET as u64 + ORPHAN_HEAD_OFFSET as u64, 4)?.copy_from_slice(&ino.to_le_bytes());
        }
        Ok(())
    }

    fn free_block(&mut self, block: u64) -> Result<(), Error> {
        let index = block.checked_sub(self.geometry.first_data_block).ok_or(Error::Invalid)?;
        if block >= self.geometry.blocks_count { return Err(Error::Invalid); }
        let group = usize::try_from(index / self.geometry.blocks_per_group as u64).map_err(|_| Error::Invalid)?;
        let bit = usize::try_from(index % self.geometry.blocks_per_group as u64).map_err(|_| Error::Invalid)?;
        let bitmap = block_bitmap_offset_from(self.device, &self.geometry, group).map_err(|_| Error::Invalid)?;
        let byte = self.edit(bitmap + (bit / 8) as u64, 1)?;
        let mask = 1 << (bit % 8);
        if byte[0] & mask == 0 { return Err(Error::Invalid); }
        byte[0] &= !mask;
        let descriptor = self.geometry.group_desc_table + group * self.geometry.group_desc_size;
        self.add_u16(descriptor as u64 + 12, 1)?;
        self.add_u32(SUPER_BLOCK_OFFSET as u64 + 12, 1)
    }
}

/// Publishes a directory entry removal and the resulting orphan link together.
pub fn unlink(device: &dyn RecoveryDevice, parent: u32, name: &[u8], child: u32) -> Result<(), Error> {
    let mut tx = Transaction::new(device)?;
    let geom = tx.geometry;
    let parent_inode = read_inode_from(device, &geom, parent).map_err(|_| Error::Invalid)?;
    let data = read_file_from(device, &geom, &parent_inode).map_err(|_| Error::Io)?;
    let updated = dir_edit::remove(&data, name, geom.block_size).map_err(|error| match error {
        dir_edit::DirError::NotFound => Error::NotFound,
        _ => Error::Invalid,
    })?;
    tx.rewrite_directory(&parent_inode, &data, &updated)?;
    tx.drop_link(child)?;
    tx.publish()
}

/// Publishes a hard link and its inode link count together.
pub fn link(device: &dyn RecoveryDevice, parent: u32, name: &[u8], child: u32, file_type: u8) -> Result<(), Error> {
    let mut tx = Transaction::new(device)?;
    let geom = tx.geometry;
    let parent_inode = read_inode_from(device, &geom, parent).map_err(|_| Error::Invalid)?;
    let data = read_file_from(device, &geom, &parent_inode).map_err(|_| Error::Io)?;
    let updated = dir_edit::add(&data, child, name, file_type, geom.block_size).map_err(|error| match error {
        dir_edit::DirError::Exists => Error::NameExists,
        _ => Error::Invalid,
    })?;
    tx.rewrite_directory(&parent_inode, &data, &updated)?;
    let child_offset = inode_offset_from(device, &geom, child).map_err(|_| Error::Invalid)?;
    tx.add_u16(child_offset + 0x1a, 1)?;
    tx.publish()
}

/// Removes an empty directory and links it into the orphan list.
pub fn remove_directory(device: &dyn RecoveryDevice, parent: u32, name: &[u8], child: u32) -> Result<(), Error> {
    let mut tx = Transaction::new(device)?;
    let geom = tx.geometry;
    let child_inode = read_inode_from(device, &geom, child).map_err(|_| Error::Invalid)?;
    if child_inode.mode & 0xf000 != 0x4000 || !matches!(child_inode.links, 1 | 2) { return Err(Error::Invalid); }
    let child_data = read_file_from(device, &geom, &child_inode).map_err(|_| Error::Io)?;
    if !dir_edit::is_empty(&child_data).map_err(|_| Error::Invalid)? { return Err(Error::Invalid); }
    let parent_inode = read_inode_from(device, &geom, parent).map_err(|_| Error::Invalid)?;
    let data = read_file_from(device, &geom, &parent_inode).map_err(|_| Error::Io)?;
    let updated = dir_edit::remove(&data, name, geom.block_size).map_err(|error| match error {
        dir_edit::DirError::NotFound => Error::NotFound,
        _ => Error::Invalid,
    })?;
    tx.rewrite_directory(&parent_inode, &data, &updated)?;
    let parent_offset = inode_offset_from(device, &geom, parent).map_err(|_| Error::Invalid)?;
    tx.add_u16(parent_offset + 0x1a, -1)?;
    if child_inode.links == 2 { tx.drop_link(child)?; }
    tx.drop_link(child)?;
    tx.publish()
}

/// Atomically moves an entry to an absent destination.
pub fn rename_move(
    device: &dyn RecoveryDevice, old_parent: u32, old_name: &[u8],
    new_parent: u32, new_name: &[u8], child: u32,
) -> Result<(), Error> {
    let mut tx = Transaction::new(device)?;
    let geom = tx.geometry;
    let old_inode = read_inode_from(device, &geom, old_parent).map_err(|_| Error::Invalid)?;
    let old_data = read_file_from(device, &geom, &old_inode).map_err(|_| Error::Io)?;
    let entry = dir_edit::parse(&old_data).map_err(|_| Error::Invalid)?.into_iter()
        .find(|entry| entry.name == old_name && entry.ino == child).ok_or(Error::NotFound)?;
    let removed = dir_edit::remove(&old_data, old_name, geom.block_size).map_err(|_| Error::Invalid)?;
    if old_parent == new_parent {
        let updated = dir_edit::add(&removed, child, new_name, entry.file_type, geom.block_size)
            .map_err(|error| if error == dir_edit::DirError::Exists { Error::NameExists } else { Error::Invalid })?;
        tx.rewrite_directory(&old_inode, &old_data, &updated)?;
    } else {
        let new_inode = read_inode_from(device, &geom, new_parent).map_err(|_| Error::Invalid)?;
        let new_data = read_file_from(device, &geom, &new_inode).map_err(|_| Error::Io)?;
        let updated = dir_edit::add(&new_data, child, new_name, entry.file_type, geom.block_size)
            .map_err(|error| if error == dir_edit::DirError::Exists { Error::NameExists } else { Error::Invalid })?;
        tx.rewrite_directory(&old_inode, &old_data, &removed)?;
        tx.rewrite_directory(&new_inode, &new_data, &updated)?;
        let child_inode = read_inode_from(device, &geom, child).map_err(|_| Error::Invalid)?;
        if child_inode.mode & 0xf000 == 0x4000 {
            let child_data = read_file_from(device, &geom, &child_inode).map_err(|_| Error::Io)?;
            let removed_parent = dir_edit::remove(&child_data, b"..", geom.block_size).map_err(|_| Error::Invalid)?;
            let updated_child = dir_edit::add(&removed_parent, new_parent, b"..", 2, geom.block_size).map_err(|_| Error::Invalid)?;
            tx.rewrite_directory(&child_inode, &child_data, &updated_child)?;
            let old_offset = inode_offset_from(device, &geom, old_parent).map_err(|_| Error::Invalid)?;
            let new_offset = inode_offset_from(device, &geom, new_parent).map_err(|_| Error::Invalid)?;
            tx.add_u16(old_offset + 0x1a, -1)?;
            tx.add_u16(new_offset + 0x1a, 1)?;
        }
    }
    tx.publish()
}

/// Atomically replaces an existing directory entry and orphans its former inode when needed.
pub fn rename_replace(
    device: &dyn RecoveryDevice, old_parent: u32, old_name: &[u8],
    new_parent: u32, new_name: &[u8], child: u32, replaced: u32,
) -> Result<(), Error> {
    if child == replaced { return Ok(()); }
    let mut tx = Transaction::new(device)?;
    let geom = tx.geometry;
    let child_inode = read_inode_from(device, &geom, child).map_err(|_| Error::Invalid)?;
    let replaced_inode = read_inode_from(device, &geom, replaced).map_err(|_| Error::Invalid)?;
    let child_is_dir = child_inode.mode & 0xf000 == 0x4000;
    if child_is_dir != (replaced_inode.mode & 0xf000 == 0x4000) { return Err(Error::Invalid); }
    if child_is_dir {
        if !matches!(replaced_inode.links, 1 | 2) { return Err(Error::Invalid); }
        let contents = read_file_from(device, &geom, &replaced_inode).map_err(|_| Error::Io)?;
        if !dir_edit::is_empty(&contents).map_err(|_| Error::Invalid)? { return Err(Error::Invalid); }
    }
    let old_inode = read_inode_from(device, &geom, old_parent).map_err(|_| Error::Invalid)?;
    let old_data = read_file_from(device, &geom, &old_inode).map_err(|_| Error::Io)?;
    let entry = dir_edit::parse(&old_data).map_err(|_| Error::Invalid)?.into_iter()
        .find(|entry| entry.name == old_name && entry.ino == child).ok_or(Error::Invalid)?;
    if old_parent == new_parent {
        let without_dest = dir_edit::remove(&old_data, new_name, geom.block_size).map_err(|_| Error::Invalid)?;
        let without_old = dir_edit::remove(&without_dest, old_name, geom.block_size).map_err(|_| Error::Invalid)?;
        let updated = dir_edit::add(&without_old, child, new_name, entry.file_type, geom.block_size).map_err(|_| Error::Invalid)?;
        tx.rewrite_directory(&old_inode, &old_data, &updated)?;
    } else {
        let new_inode = read_inode_from(device, &geom, new_parent).map_err(|_| Error::Invalid)?;
        let new_data = read_file_from(device, &geom, &new_inode).map_err(|_| Error::Io)?;
        let removed = dir_edit::remove(&old_data, old_name, geom.block_size).map_err(|_| Error::Invalid)?;
        let without_dest = dir_edit::remove(&new_data, new_name, geom.block_size).map_err(|_| Error::Invalid)?;
        let added = dir_edit::add(&without_dest, child, new_name, entry.file_type, geom.block_size).map_err(|_| Error::Invalid)?;
        tx.rewrite_directory(&old_inode, &old_data, &removed)?;
        tx.rewrite_directory(&new_inode, &new_data, &added)?;
    }
    if child_is_dir {
        if replaced_inode.links == 2 { tx.drop_link(replaced)?; }
        if old_parent == new_parent {
            let parent = inode_offset_from(device, &geom, old_parent).map_err(|_| Error::Invalid)?;
            tx.add_u16(parent + 0x1a, -1)?;
        } else {
            let child_data = read_file_from(device, &geom, &child_inode).map_err(|_| Error::Io)?;
            let removed = dir_edit::remove(&child_data, b"..", geom.block_size).map_err(|_| Error::Invalid)?;
            let updated = dir_edit::add(&removed, new_parent, b"..", 2, geom.block_size).map_err(|_| Error::Invalid)?;
            tx.rewrite_directory(&child_inode, &child_data, &updated)?;
            let parent = inode_offset_from(device, &geom, old_parent).map_err(|_| Error::Invalid)?;
            tx.add_u16(parent + 0x1a, -1)?;
        }
    }
    tx.drop_link(replaced)?;
    tx.publish()
}

/// Reclaims an unlinked orphan and its allocation metadata in one transaction.
pub fn reclaim(device: &dyn RecoveryDevice, ino: u32) -> Result<(), Error> {
    let mut tx = Transaction::new(device)?;
    let geom = tx.geometry;
    let inode = read_inode_from(device, &geom, ino).map_err(|_| Error::Invalid)?;
    if inode.links != 0 { return Err(Error::Invalid); }
    let chain = collect(device, &geom).map_err(|_| Error::Invalid)?;
    let position = chain.iter().position(|entry| *entry == ino).ok_or(Error::Invalid)?;
    let inode_offset = inode_offset_from(device, &geom, ino).map_err(|_| Error::Invalid)?;
    let next = tx.edit(inode_offset + ORPHAN_NEXT_OFFSET as u64, 4)?.to_vec();
    let prev_offset = if position == 0 { SUPER_BLOCK_OFFSET as u64 + ORPHAN_HEAD_OFFSET as u64 }
        else { inode_offset_from(device, &geom, chain[position - 1]).map_err(|_| Error::Invalid)? + ORPHAN_NEXT_OFFSET as u64 };
    tx.edit(prev_offset, 4)?.copy_from_slice(&next);
    let acl = {
        let field = tx.edit(inode_offset + 0x68, 4)?;
        u32::from_le_bytes(field.try_into().map_err(|_| Error::Invalid)?)
    };
    if inode.flags & crate::reader::INODE_EXTENTS_FLAG != 0 {
        let (extents, nodes) = extent_tree_with_nodes_from(device, &geom, &inode).map_err(|_| Error::Invalid)?;
        for block in nodes { tx.free_block(block)?; }
        for extent in extents {
            for block in extent.physical_block..extent.physical_block + u64::from(extent.len) { tx.free_block(block)?; }
        }
    } else {
        let attribute_sectors = if acl == 0 { 0 } else { (geom.block_size / 512) as u32 };
        if inode.blocks != attribute_sectors { return Err(Error::Invalid); }
    }
    if acl != 0 {
        let offset = u64::from(acl) * geom.block_size as u64;
        let count = {
            let field = tx.edit(offset + 4, 4)?;
            u32::from_le_bytes(field.try_into().map_err(|_| Error::Invalid)?)
        };
        if count == 1 { tx.free_block(u64::from(acl))?; }
        else if count > 1 { tx.add_u32(offset + 4, -1)?; }
        else { return Err(Error::Invalid); }
    }
    let (group, index) = inode_number_to_group(&geom, ino);
    let bitmap = inode_bitmap_offset_from(device, &geom, group).map_err(|_| Error::Invalid)?;
    let byte = tx.edit(bitmap + (index / 8) as u64, 1)?;
    let mask = 1 << (index % 8);
    if byte[0] & mask == 0 { return Err(Error::Invalid); }
    byte[0] &= !mask;
    let descriptor = geom.group_desc_table + group * geom.group_desc_size;
    tx.add_u16(descriptor as u64 + 14, 1)?;
    if inode.mode & 0xf000 == 0x4000 { tx.add_u16(descriptor as u64 + 16, -1)?; }
    tx.add_u32(SUPER_BLOCK_OFFSET as u64 + 16, 1)?;
    tx.edit(inode_offset, geom.inode_size)?.fill(0);
    tx.publish()
}
