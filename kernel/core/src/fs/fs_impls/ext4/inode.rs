// SPDX-License-Identifier: MPL-2.0

//! VFS `Inode` and `FileOps` implementations for ext4 inodes.
//!
//! Cached scalar attributes are atomic so a write can refresh them without a
//! lock held across block I/O. Extent-dependent operations re-read the raw
//! inode from the device on demand, so a write is immediately visible to the
//! next read or lookup even when the VFS reuses the same inode object.

use core::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, Ordering};

use aster_ext4::{
    dir_edit,
    extent_edit::BlockAllocator,
    reader::{
        BlockReader, BlockWriter, DirEntry, DiskEntryType, EXTENT_MAGIC, ExtentFileReader,
        INODE_EXTENTS_FLAG, Inode as RawInode,
        block_bitmap_offset_from, extent_tree_from, fast_symlink, inode_bitmap_offset_from, inode_number_to_group,
        inode_offset_from, lookup_from, read_block_bitmap_from, read_dir_from, read_file_from,
        read_inode_bitmap_from, read_inode_with_checksum_from,
    },
    xattr_edit,
    write::{AllocationSize, WriteEngine, WriteError},
};

use super::{device::DeviceReader, fs::Ext4};
use crate::{
    fs::{
        file::{InodeMode, InodeType, StatusFlags, SyncMode},
        utils::DirentVisitor,
        vfs::{
            file_system::FileSystem,
            inode::{Extension, FallocMode, FileOps, Inode, Metadata, RenameMode, SymbolicLink},
            path::Dentry,
            xattr::{XattrName, XattrNamespace, XattrSetFlags},
        },
    },
    prelude::*,
    process::{Gid, Uid},
    time::FileTime,
};

pub(super) struct Ext4Inode {
    fs: Weak<Ext4>,
    number: u32,
    mode: AtomicU16,
    uid: AtomicU32,
    gid: AtomicU32,
    size: AtomicU64,
    links: AtomicU16,
    blocks: AtomicU32,
    flags: AtomicU32,
    atime: AtomicU32,
    ctime: AtomicU32,
    mtime: AtomicU32,
    generation: AtomicU32,
    extension: Extension,
}

impl Drop for Ext4Inode {
    fn drop(&mut self) {
        let Some(fs) = self.fs.upgrade() else { return };
        let mut failed = fs.write_failed.lock();
        {
            let mut cache = fs.inode_cache.lock();
            if cache.get(&self.number).is_some_and(|entry| entry.strong_count() == 0) {
                cache.remove(&self.number);
            }
        }
        if !fs.writable() || *failed { return; }
        match Self::read_raw(&fs, self.number) {
            Ok(raw) if raw.links == 0 => {
                if let Err(error) = aster_ext4::orphan_tx::reclaim(fs.reader().as_ref(), self.number) {
                    *failed = true;
                    error!("ext4: failed to reclaim orphan {}: {:?}", self.number, error);
                }
            }
            Ok(_) => {}
            Err(error) => {
                *failed = true;
                error!("ext4: failed to read inode {} on release: {:?}", self.number, error);
            }
        }
    }
}

impl Ext4Inode {
    pub(super) fn try_new(fs: Arc<Ext4>, ino: u32) -> Result<Arc<dyn Inode>> {
        if let Some(inode) = fs.inode_cache.lock().get(&ino).and_then(Weak::upgrade) {
            return Ok(inode);
        }
        let _write = fs.write_failed.lock();
        if let Some(inode) = fs.inode_cache.lock().get(&ino).and_then(Weak::upgrade) {
            return Ok(inode);
        }
        let raw = Self::read_raw(&fs, ino)?;
        if raw.links == 0 { return Err(errno!(ENOENT, "ext4 inode is unlinked")); }
        let mut cache = fs.inode_cache.lock();
        if let Some(inode) = cache.get(&ino).and_then(Weak::upgrade) {
            return Ok(inode);
        }
        let inode = Arc::new(Self::from_raw(Arc::downgrade(&fs), raw));
        cache.insert(ino, Arc::downgrade(&inode));
        Ok(inode)
    }

    pub(super) fn from_raw(fs: Weak<Ext4>, raw: RawInode) -> Self {
        Self {
            fs,
            number: raw.number,
            mode: AtomicU16::new(raw.mode),
            uid: AtomicU32::new(raw.uid),
            gid: AtomicU32::new(raw.gid),
            size: AtomicU64::new(raw.size),
            links: AtomicU16::new(raw.links),
            blocks: AtomicU32::new(raw.blocks),
            flags: AtomicU32::new(raw.flags),
            atime: AtomicU32::new(raw.atime),
            ctime: AtomicU32::new(raw.ctime),
            mtime: AtomicU32::new(raw.mtime),
            generation: AtomicU32::new(raw.generation),
            extension: Extension::new(),
        }
    }

    fn read_raw(fs: &Ext4, ino: u32) -> Result<RawInode> {
        read_inode_with_checksum_from(
            fs.reader().as_ref(), fs.geometry(), ino, fs.metadata_checksum_seed(),
        )
        .map_err(|_| errno!(EIO, "failed to read ext4 inode"))
    }

    fn raw(&self) -> Result<RawInode> {
        let fs = self.fs()?;
        Self::read_raw(&fs, self.number)
    }

    fn refresh(&self, raw: &RawInode) {
        self.mode.store(raw.mode, Ordering::Release);
        self.uid.store(raw.uid, Ordering::Release);
        self.gid.store(raw.gid, Ordering::Release);
        self.size.store(raw.size, Ordering::Release);
        self.links.store(raw.links, Ordering::Release);
        self.blocks.store(raw.blocks, Ordering::Release);
        self.flags.store(raw.flags, Ordering::Release);
        self.atime.store(raw.atime, Ordering::Release);
        self.ctime.store(raw.ctime, Ordering::Release);
        self.mtime.store(raw.mtime, Ordering::Release);
        self.generation.store(raw.generation, Ordering::Release);
    }

    fn fs(&self) -> Result<Arc<Ext4>> {
        self.fs.upgrade().ok_or_else(|| errno!(EIO, "ext4 filesystem is gone"))
    }

    fn create_published(&self, fs: &Ext4, name: &[u8], type_: InodeType, mode: InodeMode, failed: &mut bool) -> Result<u32> {
        let geom = fs.geometry();
        let size = geom.block_size;
        let reader = fs.reader().as_ref();
        let mut inode_bitmap = read_inode_bitmap_from(reader, geom, 0).map_err(|_| errno!(EIO))?;
        let mut inode_allocator = BlockAllocator::from_bitmap(&inode_bitmap, geom.inodes_per_group);
        let index = inode_allocator.allocate().ok_or_else(|| errno!(ENOSPC))? as usize;
        let ino = u32::try_from(index + 1).map_err(|_| errno!(ENOSPC))?;
        inode_bitmap[index / 8] |= 1 << (index % 8);
        let parent = Self::read_raw(fs, self.number)?;
        let contents = read_file_from(reader, geom, &parent).map_err(|_| errno!(EIO))?;
        let updated = dir_edit::add(&contents, ino, name, Self::dirent_type(type_), size)
            .map_err(|_| errno!(EEXIST))?;
        if updated.len() != size || contents.len() != size { return Err(errno!(ENOSPC)); }
        let extents = extent_tree_from(reader, geom, &parent).map_err(|_| errno!(EIO))?;
        let first = extents.iter().find(|extent| extent.logical_block == 0 && !extent.unwritten)
            .ok_or_else(|| errno!(EIO))?.physical_block;
        let inode_offset = inode_offset_from(reader, geom, ino).map_err(|_| errno!(EIO))?;
        let parent_offset = inode_offset_from(reader, geom, self.number).map_err(|_| errno!(EIO))?;
        let inode_block = inode_offset / size as u64;
        let parent_block = parent_offset / size as u64;
        let mut inode_data = reader.read_at(inode_block * size as u64, size).ok_or_else(|| errno!(EIO))?;
        let mut parent_data = if inode_block == parent_block { Vec::new() } else {
            reader.read_at(parent_block * size as u64, size).ok_or_else(|| errno!(EIO))?
        };
        let start = (inode_offset % size as u64) as usize;
        let raw = &mut inode_data[start..start + geom.inode_size];
        raw.fill(0);
        raw[0..2].copy_from_slice(&(mode.bits() | type_ as u16).to_le_bytes());
        let is_dir = type_ == InodeType::Dir;
        raw[0x1a..0x1c].copy_from_slice(&(if is_dir { 2u16 } else { 1u16 }).to_le_bytes());
        raw[0x20..0x24].copy_from_slice(&INODE_EXTENTS_FLAG.to_le_bytes());
        raw[0x28..0x2a].copy_from_slice(&EXTENT_MAGIC.to_le_bytes());
        raw[0x2c..0x2e].copy_from_slice(&4u16.to_le_bytes());
        let mut block_bitmap = read_block_bitmap_from(reader, geom, 0).map_err(|_| errno!(EIO))?;
        let mut child_data = Vec::new();
        let mut child_block = 0;
        if is_dir {
            let mut allocator = BlockAllocator::from_bitmap(&block_bitmap, geom.usable_blocks(0));
            let bit = allocator.allocate().ok_or_else(|| errno!(ENOSPC))? as usize;
            block_bitmap[bit / 8] |= 1 << (bit % 8);
            child_block = geom.first_data_block + bit as u64;
            raw[4..8].copy_from_slice(&(size as u32).to_le_bytes());
            raw[0x1c..0x20].copy_from_slice(&((size / 512) as u32).to_le_bytes());
            raw[0x2a..0x2c].copy_from_slice(&1u16.to_le_bytes());
            raw[0x38..0x3a].copy_from_slice(&1u16.to_le_bytes());
            raw[0x3a..0x3c].copy_from_slice(&((child_block >> 32) as u16).to_le_bytes());
            raw[0x3c..0x40].copy_from_slice(&(child_block as u32).to_le_bytes());
            child_data = dir_edit::add(&vec![0; size], ino, b".", Self::dirent_type(type_), size).map_err(|_| errno!(EIO))?;
            child_data = dir_edit::add(&child_data, self.number, b"..", Self::dirent_type(type_), size).map_err(|_| errno!(EIO))?;
            let parent_raw = if inode_block == parent_block { &mut inode_data } else { &mut parent_data };
            let start = (parent_offset % size as u64) as usize;
            let links = u16::from_le_bytes(parent_raw[start + 0x1a..start + 0x1c].try_into().unwrap())
                .checked_add(1).ok_or_else(|| errno!(EMLINK))?;
            parent_raw[start + 0x1a..start + 0x1c].copy_from_slice(&links.to_le_bytes());
        }
        let descriptor_offset = geom.group_desc_table;
        let descriptor_block = descriptor_offset / size;
        let mut descriptor = reader.read_at((descriptor_block * size) as u64, size).ok_or_else(|| errno!(EIO))?;
        let desc = &mut descriptor[descriptor_offset % size..descriptor_offset % size + geom.group_desc_size];
        let free_inodes = u16::from_le_bytes(desc[14..16].try_into().unwrap()).checked_sub(1).ok_or_else(|| errno!(EIO))?;
        desc[14..16].copy_from_slice(&free_inodes.to_le_bytes());
        if is_dir {
            let free_blocks = u16::from_le_bytes(desc[12..14].try_into().unwrap()).checked_sub(1).ok_or_else(|| errno!(EIO))?;
            let dirs = u16::from_le_bytes(desc[16..18].try_into().unwrap()).checked_add(1).ok_or_else(|| errno!(EIO))?;
            desc[12..14].copy_from_slice(&free_blocks.to_le_bytes());
            desc[16..18].copy_from_slice(&dirs.to_le_bytes());
        }
        let superblock_block = aster_ext4::SUPER_BLOCK_OFFSET / size;
        let mut superblock = reader.read_at((superblock_block * size) as u64, size).ok_or_else(|| errno!(EIO))?;
        let sb = &mut superblock[aster_ext4::SUPER_BLOCK_OFFSET % size..][..1024];
        let free_inodes = u32::from_le_bytes(sb[16..20].try_into().unwrap()).checked_sub(1).ok_or_else(|| errno!(EIO))?;
        sb[16..20].copy_from_slice(&free_inodes.to_le_bytes());
        if is_dir {
            let free_blocks = u32::from_le_bytes(sb[12..16].try_into().unwrap()).checked_sub(1).ok_or_else(|| errno!(EIO))?;
            sb[12..16].copy_from_slice(&free_blocks.to_le_bytes());
        }
        let inode_bitmap_offset = inode_bitmap_offset_from(reader, geom, 0).map_err(|_| errno!(EIO))?;
        let block_bitmap_offset = block_bitmap_offset_from(reader, geom, 0).map_err(|_| errno!(EIO))?;
        let mut metadata = vec![
            aster_ext4::jbd2::internal::MetadataBlock { fs_block: superblock_block as u64, data: &superblock },
            aster_ext4::jbd2::internal::MetadataBlock { fs_block: inode_block, data: &inode_data },
            aster_ext4::jbd2::internal::MetadataBlock { fs_block: inode_bitmap_offset / size as u64, data: &inode_bitmap },
            aster_ext4::jbd2::internal::MetadataBlock { fs_block: descriptor_block as u64, data: &descriptor },
            aster_ext4::jbd2::internal::MetadataBlock { fs_block: first, data: &updated },
        ];
        if is_dir {
            metadata.push(aster_ext4::jbd2::internal::MetadataBlock { fs_block: child_block, data: &child_data });
            metadata.push(aster_ext4::jbd2::internal::MetadataBlock { fs_block: block_bitmap_offset / size as u64, data: &block_bitmap });
            if parent_block != inode_block {
                metadata.push(aster_ext4::jbd2::internal::MetadataBlock { fs_block: parent_block, data: &parent_data });
            }
        }
        aster_ext4::recovery::publish_internal_transaction(reader, &[], &metadata)
            .map_err(|_| { *failed = true; errno!(EIO, "ext4 journal publication failed") })?;
        self.refresh(&Self::read_raw(fs, self.number)?);
        Ok(ino)
    }

    fn write_inode_data(fs: &Ext4, ino: u32, data: &[u8]) -> Result<()> {
        let mut failed = fs.write_failed.lock();
        if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
        let raw = Self::read_raw(fs, ino)?;
        let (group, _) = inode_number_to_group(fs.geometry(), ino);
        let engine = WriteEngine::new(
            fs.reader().as_ref(),
            fs.reader().as_ref(),
            fs.geometry(),
            &raw,
            group,
        );
        engine
            .write_all_published(0, data, fs.reader().as_ref())
            .map_err(|error| {
                if error == WriteError::PublicationFailed { *failed = true; }
                errno!(EIO, "failed to write ext4 inode data")
            })?;
        Ok(())
    }

    fn rewrite_dir(&self, fs: &Ext4, data: &[u8]) -> Result<()> {
        Self::write_inode_data(fs, self.number, data)?;
        self.refresh(&Self::read_raw(fs, self.number)?);
        Ok(())
    }

    fn adjust_links(fs: &Ext4, ino: u32, delta: i16) -> Result<()> {
        let geom = fs.geometry();
        let offset = inode_offset_from(fs.reader().as_ref(), geom, ino)
            .map_err(|_| errno!(EIO, "ext4 inode is out of range"))?;
        let mut raw = fs
            .reader()
            .read_at(offset, geom.inode_size)
            .ok_or_else(|| errno!(EIO, "failed to read ext4 inode"))?;
        let current = u16::from_le_bytes(
            raw.get(0x1A..0x1C)
                .ok_or_else(|| errno!(EIO, "short ext4 inode"))?
                .try_into()
                .unwrap(),
        );
        let updated = if delta < 0 {
            current.saturating_sub(delta.unsigned_abs())
        } else {
            current.saturating_add(delta as u16)
        };
        raw[0x1A..0x1C].copy_from_slice(&updated.to_le_bytes());
        fs.reader()
            .write_at(offset, &raw)
            .ok_or_else(|| errno!(EIO, "failed to update ext4 link count"))?;
        Ok(())
    }

    fn dirent_type(type_: InodeType) -> u8 {
        match type_ {
            InodeType::File => 1,
            InodeType::Dir => 2,
            InodeType::CharDevice => 3,
            InodeType::BlockDevice => 4,
            InodeType::NamedPipe => 5,
            InodeType::Socket => 6,
            InodeType::SymLink => 7,
            InodeType::Unknown => 0,
        }
    }

    fn xattr_block(fs: &Ext4, ino: u32) -> Result<Option<(u64, Vec<u8>)>> {
        let geom = fs.geometry();
        let geom = fs.geometry();
        let inode_offset = inode_offset_from(fs.reader().as_ref(), geom, ino)
            .map_err(|_| errno!(EIO, "ext4 inode is out of range"))?;
        let raw = fs
            .reader()
            .read_at(inode_offset, geom.inode_size)
            .ok_or_else(|| errno!(EIO, "failed to read ext4 inode"))?;
        let block_lo = u32::from_le_bytes(
            raw.get(0x68..0x6C)
                .ok_or_else(|| errno!(EIO, "short ext4 inode"))?
                .try_into()
                .unwrap(),
        );
        let block_hi = if geom.group_desc_size >= aster_ext4::GROUP_DESC_SIZE_64 {
            u16::from_le_bytes(raw[0x76..0x78].try_into().unwrap())
        } else {
            0
        };
        let block = (u64::from(block_hi) << 32) | u64::from(block_lo);
        if block == 0 {
            return Ok(None);
        }
        if block >= geom.blocks_count {
            return Err(errno!(EIO, "ext4 xattr block is outside the volume"));
        }
        let offset = block
            .checked_mul(geom.block_size as u64)
            .ok_or_else(|| errno!(EINVAL, "ext4 xattr block overflow"))?;
        let data = fs
            .reader()
            .read_at(offset, geom.block_size)
            .ok_or_else(|| errno!(EIO, "failed to read ext4 xattr block"))?;
        if let Some(seed) = fs.metadata_checksum_seed() {
            xattr_edit::verify_checksum(&data, block, seed)
                .map_err(|_| errno!(EIO, "ext4 xattr checksum mismatch"))?;
        }
        Ok(Some((block, data)))
    }

    fn name_parts<'a>(name: &'a XattrName<'a>) -> Result<(u8, &'a [u8])> {
        let full = name.full_name();
        let suffix = full.split_once('.').map(|(_, rest)| rest).unwrap_or(full);
        let index = match name.namespace() {
            XattrNamespace::User => 1,
            XattrNamespace::Trusted => 4,
            XattrNamespace::Security => 6,
            XattrNamespace::System => {
                return Err(errno!(EOPNOTSUPP, "system ext4 xattrs are unsupported"));
            }
        };
        Ok((index, suffix.as_bytes()))
    }

    fn save_xattr_block(
        &self,
        fs: &Ext4,
        ino: u32,
        block: Option<u64>,
        data: &[u8],
        failed: &mut bool,
    ) -> Result<()> {
        let geom = fs.geometry();
        let size = geom.block_size;
        let empty = xattr_edit::names(data).map_err(|_| errno!(EIO, "invalid ext4 xattr block"))?.is_empty();
        let group = match block {
            Some(block) => usize::try_from(block.checked_sub(geom.first_data_block).ok_or_else(|| errno!(EIO))?
                / geom.blocks_per_group as u64).map_err(|_| errno!(EIO))?,
            None => inode_number_to_group(geom, ino).0,
        };
        let bitmap_offset = block_bitmap_offset_from(fs.reader().as_ref(), geom, group)
            .map_err(|_| errno!(EIO, "failed to locate ext4 block bitmap"))?;
        let mut bitmap = read_block_bitmap_from(fs.reader().as_ref(), geom, group)
            .map_err(|_| errno!(EIO, "failed to read ext4 block bitmap"))?;
        let mut old_shared = Vec::new();
        if let Some(block) = block {
            let mut old = fs.reader().read_at(block * size as u64, size).ok_or_else(|| errno!(EIO))?;
            let count = u32::from_le_bytes(old[4..8].try_into().unwrap());
            if count == 0 { return Err(errno!(EIO)); }
            if count > 1 {
                old[4..8].copy_from_slice(&(count - 1).to_le_bytes());
                old_shared = old;
            }
        }
        let shared = !old_shared.is_empty();
        let mut delta = 0i32;
        let sector_delta = match (block, empty) {
            (None, false) => 1,
            (Some(_), true) => -1,
            _ => 0,
        };
        let target = match (block, empty, shared) {
            (Some(_), true, true) | (None, true, _) => None,
            (Some(block), true, false) => {
                let group_start = geom.first_data_block + group as u64 * geom.blocks_per_group as u64;
                let index = usize::try_from(block.checked_sub(group_start).ok_or_else(|| errno!(EIO))?)
                    .map_err(|_| errno!(EIO))?;
                let byte = bitmap.get_mut(index / 8).ok_or_else(|| errno!(EIO))?;
                if *byte & (1 << (index % 8)) == 0 { return Err(errno!(EIO)); }
                *byte &= !(1 << (index % 8));
                delta = -1;
                None
            }
            (Some(block), false, false) => Some(block),
            (_, false, _) => {
                let mut allocator = BlockAllocator::from_bitmap(&bitmap, geom.usable_blocks(group));
                let index = allocator.allocate().ok_or_else(|| errno!(ENOSPC))? as usize;
                bitmap[index / 8] |= 1 << (index % 8);
                delta = 1;
                Some(geom.first_data_block + group as u64 * geom.blocks_per_group as u64 + index as u64)
            }
        };
        let inode_offset = inode_offset_from(fs.reader().as_ref(), geom, ino)
            .map_err(|_| errno!(EIO, "ext4 inode is out of range"))?;
        let inode_block_offset = inode_offset / size as u64 * size as u64;
        let mut inode_block = fs.reader().read_at(inode_block_offset, size).ok_or_else(|| errno!(EIO))?;
        let start = (inode_offset - inode_block_offset) as usize;
        let raw = inode_block.get_mut(start..start + geom.inode_size).ok_or_else(|| errno!(EIO))?;
        let acl = u32::try_from(target.unwrap_or(0)).map_err(|_| errno!(EOPNOTSUPP))?;
        raw[0x68..0x6c].copy_from_slice(&acl.to_le_bytes());
        let sectors = u32::from_le_bytes(raw[0x1c..0x20].try_into().unwrap());
        let sectors = if sector_delta > 0 { sectors.checked_add((size / 512) as u32) }
            else if sector_delta < 0 { sectors.checked_sub((size / 512) as u32) }
            else { Some(sectors) }.ok_or_else(|| errno!(EIO))?;
        raw[0x1c..0x20].copy_from_slice(&sectors.to_le_bytes());
        let desc_offset = geom.group_desc_table + group * geom.group_desc_size;
        let desc_block_offset = desc_offset / size * size;
        let mut desc_block = fs.reader().read_at(desc_block_offset as u64, size).ok_or_else(|| errno!(EIO))?;
        let desc = &mut desc_block[desc_offset % size..desc_offset % size + geom.group_desc_size];
        let free = u16::from_le_bytes(desc[12..14].try_into().unwrap());
        let free = if delta > 0 { free.checked_sub(1) } else if delta < 0 { free.checked_add(1) } else { Some(free) }
            .ok_or_else(|| errno!(EIO))?;
        desc[12..14].copy_from_slice(&free.to_le_bytes());
        let superblock_block = aster_ext4::SUPER_BLOCK_OFFSET / size;
        let mut superblock = Vec::new();
        if delta != 0 {
            superblock = fs.reader().read_at((superblock_block * size) as u64, size).ok_or_else(|| errno!(EIO))?;
            let start = aster_ext4::SUPER_BLOCK_OFFSET % size + 12;
            let free = u32::from_le_bytes(superblock[start..start + 4].try_into().unwrap());
            let free = if delta > 0 { free.checked_sub(1) } else { free.checked_add(1) }.ok_or_else(|| errno!(EIO))?;
            superblock[start..start + 4].copy_from_slice(&free.to_le_bytes());
        }
        let mut metadata = vec![aster_ext4::jbd2::internal::MetadataBlock {
            fs_block: inode_block_offset / size as u64, data: &inode_block,
        }];
        if let Some(target) = target {
            metadata.push(aster_ext4::jbd2::internal::MetadataBlock { fs_block: target, data });
        }
        if shared {
            metadata.push(aster_ext4::jbd2::internal::MetadataBlock { fs_block: block.ok_or_else(|| errno!(EIO))?, data: &old_shared });
        }
        if delta != 0 {
            metadata.push(aster_ext4::jbd2::internal::MetadataBlock { fs_block: superblock_block as u64, data: &superblock });
            metadata.push(aster_ext4::jbd2::internal::MetadataBlock { fs_block: bitmap_offset / size as u64, data: &bitmap });
            metadata.push(aster_ext4::jbd2::internal::MetadataBlock { fs_block: desc_block_offset as u64 / size as u64, data: &desc_block });
        }
        aster_ext4::recovery::publish_internal_transaction(fs.reader().as_ref(), &[], &metadata)
            .map_err(|_| { *failed = true; errno!(EIO, "ext4 journal publication failed") })?;
        self.refresh(&Self::read_raw(fs, ino)?);
        Ok(())
    }

    fn mutate_file(&self, operation: impl FnOnce(&WriteEngine<'_, DeviceReader, DeviceReader>, &Ext4) -> core::result::Result<(), WriteError>) -> Result<()> {
        let fs = self.fs()?;
        if !fs.writable() { return Err(errno!(EROFS, "ext4 mounts are read-only")); }
        let mut failed = fs.write_failed.lock();
        if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
        let raw = Self::read_raw(&fs, self.number)?;
        let (group, _) = inode_number_to_group(fs.geometry(), self.number);
        let engine = WriteEngine::new(fs.reader().as_ref(), fs.reader().as_ref(), fs.geometry(), &raw, group);
        match operation(&engine, &fs) {
            Ok(()) => { self.refresh(&Self::read_raw(&fs, self.number)?); Ok(()) }
            Err(WriteError::PublicationFailed) => { *failed = true; Err(errno!(EIO, "ext4 journal publication failed")) }
            Err(WriteError::NoSpace) => Err(errno!(ENOSPC, "ext4 journal or data space exhausted")),
            Err(WriteError::TooLarge) => Err(errno!(EFBIG, "ext4 range exceeds the supported size")),
            Err(_) => Err(errno!(EIO, "ext4 file update failed")),
        }
    }

    fn read_all(&self) -> Result<Vec<u8>> {
        let fs = self.fs()?;
        let raw = Self::read_raw(&fs, self.number)?;
        read_file_from(fs.reader().as_ref(), fs.geometry(), &raw)
            .map_err(|_| errno!(EIO, "failed to read ext4 file data"))
    }

    fn file_type(&self) -> Result<InodeType> {
        InodeType::from_raw_mode(self.mode.load(Ordering::Acquire))
    }

    fn file_time(seconds: u32) -> FileTime {
        FileTime::new(i64::from(seconds), 0)
    }
}

impl FileOps for Ext4Inode {
    fn read_at(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        if !writer.has_avail() {
            return Ok(0);
        }
        let fs = self.fs()?;
        let inode = Self::read_raw(&fs, self.number)?;
        if offset as u64 >= inode.size {
            return Ok(0);
        }
        let file = ExtentFileReader::new(fs.reader().as_ref(), fs.geometry(), &inode)
            .map_err(|_| errno!(EIO, "failed to read ext4 extent map"))?;
        let mut transferred = 0;
        let mut buffer = vec![0u8; PAGE_SIZE.min(writer.avail())];
        while writer.has_avail() {
            let len = buffer.len().min(writer.avail());
            let count = match file.read_at(offset as u64 + transferred as u64, &mut buffer[..len]) {
                Ok(0) => break,
                Ok(count) => count,
                Err(_) if transferred != 0 => break,
                Err(_) => return Err(errno!(EIO, "failed to read ext4 file data")),
            };
            match writer.write_fallible(&mut VmReader::from(&buffer[..count])) {
                Ok(written) => transferred += written,
                Err((error, 0)) if transferred == 0 => return Err(error.into()),
                Err((_, written)) => return Ok(transferred + written),
            }
        }
        Ok(transferred)
    }

    fn write_at(
        &self,
        offset: usize,
        reader: &mut VmReader,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        let fs = self.fs()?;
        if !fs.writable() {
            return Err(errno!(EROFS, "ext4 mounts are read-only"));
        }
        let mut data = vec![0u8; reader.remain()];
        let mut writer = VmWriter::from(data.as_mut_slice());
        let written = reader.read_fallible(&mut writer)?;
        data.truncate(written);

        let mut failed = fs.write_failed.lock();
        if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
        let raw = Self::read_raw(&fs, self.number)?;
        let (group, _) = inode_number_to_group(fs.geometry(), self.number);
        let engine = WriteEngine::new(
            fs.reader().as_ref(),
            fs.reader().as_ref(),
            fs.geometry(),
            &raw,
            group,
        );
        let result = engine.write_at_published(offset, &data, fs.reader().as_ref());
        match result {
            Ok(count) => {
                self.refresh(&Self::read_raw(&fs, self.number)?);
                Ok(count)
            }
            Err(WriteError::PublicationFailed) => {
                *failed = true;
                Err(errno!(EIO, "ext4 journal publication failed"))
            }
            Err(WriteError::NoSpace) => Err(errno!(ENOSPC, "ext4 journal or data space exhausted")),
            Err(WriteError::TooLarge) => Err(errno!(EFBIG, "ext4 write exceeds the supported size")),
            Err(_) => Err(errno!(EIO, "ext4 write failed")),
        }
    }

    fn readdir_at(&self, offset: usize, visitor: &mut dyn DirentVisitor) -> Result<usize> {
        let fs = self.fs()?;
        let raw = Self::read_raw(&fs, self.number)?;
        let entries: Vec<DirEntry> = read_dir_from(fs.reader().as_ref(), fs.geometry(), &raw)
            .map_err(|_| errno!(EIO, "failed to read ext4 directory"))?;
        if entries.is_empty() {
            return Ok(0);
        }
        let mut advanced = 0usize;
        let mut current = offset;
        for (index, entry) in entries.iter().enumerate() {
            let byte_offset = index * 8;
            let next = byte_offset + 8;
            if next <= current {
                continue;
            }
            let ino = entry.ino as u64;
            let type_ = match entry.file_type {
                DiskEntryType::File => InodeType::File,
                DiskEntryType::Dir => InodeType::Dir,
                DiskEntryType::CharDevice => InodeType::CharDevice,
                DiskEntryType::BlockDevice => InodeType::BlockDevice,
                DiskEntryType::Fifo => InodeType::NamedPipe,
                DiskEntryType::Socket => InodeType::Socket,
                DiskEntryType::Symlink => InodeType::SymLink,
                _ => InodeType::Unknown,
            };
            visitor.visit_bytes(&entry.name, ino, type_, next)?;
            current = next;
            advanced = next;
        }
        let _ = &mut current;
        Ok(advanced.saturating_sub(offset))
    }
}

impl Inode for Ext4Inode {
    fn size(&self) -> usize {
        usize::try_from(self.size.load(Ordering::Acquire)).unwrap_or(usize::MAX)
    }

    fn resize(&self, _self_dentry: &Dentry, new_size: usize) -> Result<()> {
        self.mutate_file(|engine, fs| engine.resize_published(new_size, fs.reader().as_ref()))
    }

    fn fallocate(&self, mode: FallocMode, offset: usize, len: usize) -> Result<()> {
        let size_policy = match mode {
            FallocMode::Allocate => AllocationSize::Extend,
            FallocMode::AllocateKeepSize => AllocationSize::Keep,
            _ => return Err(errno!(EOPNOTSUPP, "unsupported ext4 fallocate mode")),
        };
        self.mutate_file(|engine, fs| engine.allocate_published(offset, len, size_policy, fs.reader().as_ref()))
    }

    fn metadata(&self) -> Result<Metadata> {
        let fs = self.fs()?;
        Ok(Metadata {
            ino: u64::from(self.number),
            size: self.size(),
            optimal_block_size: fs.geometry().block_size,
            nr_sectors_allocated: self.blocks.load(Ordering::Acquire) as usize,
            last_access_at: Self::file_time(self.atime.load(Ordering::Acquire)),
            last_modify_at: Self::file_time(self.mtime.load(Ordering::Acquire)),
            last_meta_change_at: Self::file_time(self.ctime.load(Ordering::Acquire)),
            type_: self.file_type()?,
            mode: InodeMode::from_bits_truncate(self.mode.load(Ordering::Acquire)),
            nr_hard_links: self.links.load(Ordering::Acquire) as usize,
            uid: Uid::new(self.uid.load(Ordering::Acquire)),
            gid: Gid::new(self.gid.load(Ordering::Acquire)),
            container_dev_id: fs.device().id(),
            self_dev_id: None,
            birth_at: None,
        })
    }

    fn ino(&self) -> u64 {
        u64::from(self.number)
    }

    fn type_(&self) -> InodeType {
        self.file_type().unwrap_or(InodeType::Unknown)
    }

    fn mode(&self) -> Result<InodeMode> {
        Ok(InodeMode::from_bits_truncate(self.mode.load(Ordering::Acquire)))
    }

    fn set_mode(&self, _self_dentry: &Dentry, _mode: InodeMode) -> Result<()> {
        Err(errno!(EROFS, "ext4 mounts are read-only"))
    }

    fn owner(&self) -> Result<Uid> {
        Ok(Uid::new(self.uid.load(Ordering::Acquire)))
    }

    fn set_owner(&self, _self_dentry: &Dentry, _uid: Uid) -> Result<()> {
        Err(errno!(EROFS, "ext4 mounts are read-only"))
    }

    fn group(&self) -> Result<Gid> {
        Ok(Gid::new(self.gid.load(Ordering::Acquire)))
    }

    fn set_group(&self, _self_dentry: &Dentry, _gid: Gid) -> Result<()> {
        Err(errno!(EROFS, "ext4 mounts are read-only"))
    }

    fn atime(&self) -> FileTime {
        Self::file_time(self.atime.load(Ordering::Acquire))
    }

    fn set_atime(&self, _self_dentry: &Dentry, _time: FileTime) {}

    fn mtime(&self) -> FileTime {
        Self::file_time(self.mtime.load(Ordering::Acquire))
    }

    fn set_mtime(&self, _self_dentry: &Dentry, _time: FileTime) {}

    fn ctime(&self) -> FileTime {
        Self::file_time(self.ctime.load(Ordering::Acquire))
    }

    fn set_ctime(&self, _self_dentry: &Dentry, _time: FileTime) {}

    fn create(
        &self,
        _self_dentry: &Dentry,
        name: &str,
        type_: InodeType,
        mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        self.create_bytes(_self_dentry, name.as_bytes(), type_, mode)
    }

    fn create_bytes(
        &self,
        _self_dentry: &Dentry,
        name: &[u8],
        type_: InodeType,
        mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        if self.type_() != InodeType::Dir {
            return Err(errno!(ENOTDIR));
        }
        let fs = self.fs()?;
        if !fs.writable() {
            return Err(errno!(EROFS, "ext4 mounts are read-only"));
        }
        let mut failed = fs.write_failed.lock();
        if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
        let ino = self.create_published(&fs, name, type_, mode, &mut failed)?;
        drop(failed);
        Ext4Inode::try_new(fs, ino)
    }

    fn unlink(&self, child_dentry: &Dentry) -> Result<()> {
        if self.type_() != InodeType::Dir {
            return Err(errno!(ENOTDIR));
        }
        let fs = self.fs()?;
        if !fs.writable() {
            return Err(errno!(EROFS, "ext4 mounts are read-only"));
        }
        let child = child_dentry
            .inode()
            .downcast_ref::<Ext4Inode>()
            .ok_or_else(|| errno!(EINVAL))?;
        let mut failed = fs.write_failed.lock();
        if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
        aster_ext4::orphan_tx::unlink(fs.reader().as_ref(), self.number, &child_dentry.name_bytes(), child.number)
            .map_err(|error| {
                match error {
                    aster_ext4::orphan_tx::Error::Publication => { *failed = true; errno!(EIO, "ext4 journal publication failed") }
                    aster_ext4::orphan_tx::Error::NotFound => errno!(ENOENT, "ext4 directory entry not found"),
                    _ => errno!(EIO, "failed to unlink ext4 inode"),
                }
            })?;
        child.refresh(&Self::read_raw(&fs, child.number)?);
        Ok(())
    }

    fn link_bytes(&self, _self_dentry: &Dentry, old_dentry: &Dentry, name: &[u8]) -> Result<()> {
        if self.type_() != InodeType::Dir {
            return Err(errno!(ENOTDIR));
        }
        let fs = self.fs()?;
        if !fs.writable() {
            return Err(errno!(EROFS, "ext4 mounts are read-only"));
        }
        let old = old_dentry.inode().downcast_ref::<Ext4Inode>().ok_or_else(|| errno!(EINVAL))?;
        if old.type_() == InodeType::Dir {
            return Err(errno!(EPERM, "hard links to directories are not allowed"));
        }
        let mut failed = fs.write_failed.lock();
        if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
        aster_ext4::orphan_tx::link(fs.reader().as_ref(), self.number, name, old.number, Self::dirent_type(old.type_()))
            .map_err(|error| {
                match error {
                    aster_ext4::orphan_tx::Error::Publication => { *failed = true; errno!(EIO, "ext4 journal publication failed") }
                    aster_ext4::orphan_tx::Error::NameExists => errno!(EEXIST, "ext4 directory entry already exists"),
                    _ => errno!(EIO, "failed to link ext4 inode"),
                }
            })?;
        old.refresh(&Self::read_raw(&fs, old.number)?);
        Ok(())
    }

    fn rmdir(&self, child_dentry: &Dentry) -> Result<()> {
        if self.type_() != InodeType::Dir {
            return Err(errno!(ENOTDIR));
        }
        let fs = self.fs()?;
        if !fs.writable() {
            return Err(errno!(EROFS, "ext4 mounts are read-only"));
        }
        let child = child_dentry
            .inode()
            .downcast_ref::<Ext4Inode>()
            .ok_or_else(|| errno!(EINVAL))?;
        if child.type_() != InodeType::Dir {
            return Err(errno!(ENOTDIR));
        }
        let raw = Self::read_raw(&fs, child.number)?;
        let content = read_file_from(fs.reader().as_ref(), fs.geometry(), &raw)
            .map_err(|_| errno!(EIO, "failed to read ext4 directory"))?;
        if !dir_edit::is_empty(&content).map_err(|_| errno!(EIO, "corrupt ext4 directory"))? {
            return Err(errno!(ENOTEMPTY, "ext4 directory is not empty"));
        }
        let mut failed = fs.write_failed.lock();
        if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
        aster_ext4::orphan_tx::remove_directory(fs.reader().as_ref(), self.number, &child_dentry.name_bytes(), child.number)
            .map_err(|error| {
                if error == aster_ext4::orphan_tx::Error::Publication { *failed = true; }
                errno!(EIO, "failed to remove ext4 directory")
            })?;
        self.refresh(&Self::read_raw(&fs, self.number)?);
        child.refresh(&Self::read_raw(&fs, child.number)?);
        Ok(())
    }

    fn rename_bytes(
        &self,
        old_child_dentry: &Dentry,
        new_dir_dentry: &Dentry,
        new_name: &[u8],
        replaced_inode: Option<&Arc<dyn Inode>>,
        mode: RenameMode,
    ) -> Result<()> {
        if mode == RenameMode::Exchange {
            return Err(errno!(EINVAL, "ext4 exchange rename is not supported"));
        }
        let fs = self.fs()?;
        if !fs.writable() {
            return Err(errno!(EROFS, "ext4 mounts are read-only"));
        }
        if self.type_() != InodeType::Dir {
            return Err(errno!(ENOTDIR));
        }
        let new_dir = new_dir_dentry
            .inode()
            .downcast_ref::<Ext4Inode>()
            .ok_or_else(|| errno!(EINVAL))?;
        if new_dir.type_() != InodeType::Dir {
            return Err(errno!(ENOTDIR));
        }
        let child = old_child_dentry
            .inode()
            .downcast_ref::<Ext4Inode>()
            .ok_or_else(|| errno!(EINVAL))?;
        if child.number == new_dir.number || child.number == self.number {
            return Err(errno!(EINVAL, "cannot rename a directory into itself"));
        }

        let old_name = old_child_dentry.name_bytes();
        if let Some(replaced_inode) = replaced_inode {
            let replaced = replaced_inode.downcast_ref::<Ext4Inode>().ok_or_else(|| errno!(EINVAL))?;
            let mut failed = fs.write_failed.lock();
            if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
            aster_ext4::orphan_tx::rename_replace(
                fs.reader().as_ref(), self.number, &old_name, new_dir.number, new_name,
                child.number, replaced.number,
            ).map_err(|error| {
                if error == aster_ext4::orphan_tx::Error::Publication { *failed = true; }
                errno!(EIO, "failed to replace ext4 directory entry")
            })?;
            replaced.refresh(&Self::read_raw(&fs, replaced.number)?);
            self.refresh(&Self::read_raw(&fs, self.number)?);
            if self.number != new_dir.number { new_dir.refresh(&Self::read_raw(&fs, new_dir.number)?); }
            return Ok(());
        }

        if self.number == new_dir.number {
            let data = self.read_all()?;
            let renamed = if old_name == new_name {
                data
            } else {
                dir_edit::rename_entry(&data, &old_name, new_name, fs.geometry().block_size)
                    .map_err(|_| errno!(EEXIST, "ext4 directory entry already exists"))?
            };
            self.rewrite_dir(&fs, &renamed)?;
        } else {
            if child.type_() == InodeType::Dir {
                let parent = u32::try_from(new_dir.number).map_err(|_| errno!(EINVAL))?;
                let child_data = child.read_all()?;
                let without_parent =
                    dir_edit::remove(&child_data, b"..", fs.geometry().block_size)
                        .map_err(|_| errno!(EIO, "corrupt ext4 directory"))?;
                let updated_child = dir_edit::add(
                    &without_parent,
                    parent,
                    b"..",
                    Self::dirent_type(InodeType::Dir),
                    fs.geometry().block_size,
                )
                .map_err(|_| errno!(EIO, "failed to update ext4 parent entry"))?;
                Self::write_inode_data(&fs, child.number, &updated_child)?;
            }

            let old_data = self.read_all()?;
            let removed = dir_edit::remove(&old_data, &old_name, fs.geometry().block_size)
                .map_err(|_| errno!(ENOENT, "ext4 directory entry not found"))?;
            self.rewrite_dir(&fs, &removed)?;
            let new_data = new_dir.read_all()?;
            let added = dir_edit::add(
                &new_data,
                child.number,
                new_name,
                Self::dirent_type(child.type_()),
                fs.geometry().block_size,
            )
            .map_err(|_| errno!(EEXIST, "ext4 directory entry already exists"))?;
            new_dir.rewrite_dir(&fs, &added)?;
            if child.type_() == InodeType::Dir {
                Self::adjust_links(&fs, self.number, -1)?;
                Self::adjust_links(&fs, new_dir.number, 1)?;
                self.refresh(&Self::read_raw(&fs, self.number)?);
                new_dir.refresh(&Self::read_raw(&fs, new_dir.number)?);
            }
        }
        Ok(())
    }

    fn lookup(&self, name: &str) -> Result<Arc<dyn Inode>> {
        self.lookup_bytes(name.as_bytes())
    }

    fn lookup_bytes(&self, name: &[u8]) -> Result<Arc<dyn Inode>> {
        if self.type_() != InodeType::Dir {
            return Err(errno!(ENOTDIR));
        }
        let fs = self.fs()?;
        let raw = Self::read_raw(&fs, self.number)?;
        let ino = lookup_from(fs.reader().as_ref(), fs.geometry(), &raw, name)
            .ok_or_else(|| errno!(ENOENT, "no such ext4 directory entry"))?;
        Ext4Inode::try_new(fs, ino)
    }

    fn read_link(&self) -> Result<SymbolicLink> {
        if self.type_() != InodeType::SymLink {
            return Err(errno!(EINVAL, "not a symbolic link"));
        }
        let raw = self.raw()?;
        if let Some(target) = fast_symlink(&raw) {
            return Ok(SymbolicLink::Plain(target));
        }
        Ok(SymbolicLink::Plain(self.read_all()?))
    }

    fn set_xattr(
        &self,
        _self_dentry: &Dentry,
        name: XattrName<'_>,
        value_reader: &mut VmReader,
        flags: XattrSetFlags,
    ) -> Result<()> {
        let fs = self.fs()?;
        if !fs.writable() {
            return Err(errno!(EROFS, "ext4 mounts are read-only"));
        }
        if fs.metadata_checksum_seed().is_some() {
            return Err(errno!(EOPNOTSUPP, "checksummed ext4 xattrs cannot be edited"));
        }
        let mut buf = vec![0u8; value_reader.remain()];
        let mut writer = VmWriter::from(buf.as_mut_slice());
        let value_len = value_reader.read_fallible(&mut writer)?;
        buf.truncate(value_len);
        let mut failed = fs.write_failed.lock();
        if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
        let (index, suffix) = Self::name_parts(&name)?;
        let (block, current) = match Self::xattr_block(&fs, self.number)? {
            Some(entry) => (Some(entry.0), entry.1),
            None => (None, Vec::new()),
        };
        let updated = xattr_edit::set(
            &current,
            index,
            suffix,
            &buf,
            fs.geometry().block_size,
            flags.contains(XattrSetFlags::REPLACE_ONLY),
            flags.contains(XattrSetFlags::CREATE_ONLY),
        )
        .map_err(|error| match error {
            xattr_edit::XattrError::NotFound => errno!(ENODATA, "ext4 xattr not found"),
            xattr_edit::XattrError::Exists => errno!(EEXIST, "ext4 xattr already exists"),
            xattr_edit::XattrError::TooLarge => errno!(ENOSPC, "ext4 xattr block is full"),
            xattr_edit::XattrError::Unsupported => errno!(EOPNOTSUPP, "ext4 xattr block cannot be edited"),
            _ => errno!(EIO, "corrupt ext4 xattr block"),
        })?;
        self.save_xattr_block(&fs, self.number, block, &updated, &mut failed)
    }

    fn get_xattr(&self, name: XattrName<'_>, value_writer: &mut VmWriter) -> Result<usize> {
        let fs = self.fs()?;
        let (index, suffix) = Self::name_parts(&name)?;
        let block = Self::xattr_block(&fs, self.number)?
            .ok_or_else(|| errno!(ENODATA, "no ext4 xattrs"))?;
        let value = xattr_edit::get(&block.1, index, suffix)
            .map_err(|_| errno!(EIO, "corrupt ext4 xattr block"))?
            .ok_or_else(|| errno!(ENODATA, "ext4 xattr not found"))?;
        let value_len = value.len();
        if value_writer.avail() == 0 {
            return Ok(value_len);
        }
        if value_len > value_writer.avail() {
            return Err(errno!(ERANGE, "the xattr value buffer is too small"));
        }
        value_writer.write_fallible(&mut VmReader::from(value.as_slice()))?;
        Ok(value_len)
    }

    fn list_xattr(&self, namespace: XattrNamespace, list_writer: &mut VmWriter) -> Result<usize> {
        let fs = self.fs()?;
        let Some(block) = Self::xattr_block(&fs, self.number)? else {
            return Ok(0);
        };
        let names = xattr_edit::names(&block.1)
            .map_err(|_| errno!(EIO, "corrupt ext4 xattr block"))?;
        let selected: Vec<Vec<u8>> = names
            .into_iter()
            .filter(|(index, _)| namespace != XattrNamespace::User || *index == 1)
            .filter_map(|(index, name)| {
                let prefix = match index {
                    1 => "user.",
                    4 => "trusted.",
                    6 => "security.",
                    _ => return None,
                };
                let mut full = prefix.as_bytes().to_vec();
                full.extend_from_slice(name.as_bytes());
                full.push(0);
                Some(full)
            })
            .collect();
        let total: usize = selected.iter().map(Vec::len).sum();
        if list_writer.avail() == 0 {
            return Ok(total);
        }
        if total > list_writer.avail() {
            return Err(errno!(ERANGE, "the xattr list buffer is too small"));
        }
        for entry in &selected {
            list_writer.write_fallible(&mut VmReader::from(entry.as_slice()))?;
        }
        Ok(total)
    }

    fn remove_xattr(&self, _self_dentry: &Dentry, name: XattrName) -> Result<()> {
        let fs = self.fs()?;
        if !fs.writable() {
            return Err(errno!(EROFS, "ext4 mounts are read-only"));
        }
        let mut failed = fs.write_failed.lock();
        if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
        let (index, suffix) = Self::name_parts(&name)?;
        let (block, current) = Self::xattr_block(&fs, self.number)?
            .ok_or_else(|| errno!(ENODATA, "no ext4 xattrs"))?;
        if fs.metadata_checksum_seed().is_some() {
            return Err(errno!(EOPNOTSUPP, "checksummed ext4 xattrs cannot be edited"));
        }
        let updated = xattr_edit::remove(&current, index, suffix, fs.geometry().block_size)
            .map_err(|error| match error {
                xattr_edit::XattrError::NotFound => errno!(ENODATA, "ext4 xattr not found"),
                xattr_edit::XattrError::Unsupported => errno!(EOPNOTSUPP, "ext4 xattr block cannot be edited"),
                _ => errno!(EIO, "invalid ext4 xattr block"),
            })?;
        self.save_xattr_block(&fs, self.number, Some(block), &updated, &mut failed)
    }

    fn sync(&self, _mode: SyncMode) -> Result<()> {
        self.fs()?.sync()
    }

    fn fs(&self) -> Arc<dyn FileSystem> {
        self.fs()
            .expect("ext4 inode outlives its filesystem") as Arc<dyn FileSystem>
    }

    fn extension(&self) -> &Extension {
        &self.extension
    }
}
