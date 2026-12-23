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
        BlockReader, DirEntry, DiskEntryType, ExtentFileReader, Inode as RawInode,
        block_bitmap_offset_from, fast_symlink, inode_number_to_group,
        inode_offset_from, lookup_from, read_block_bitmap_from, read_dir_from, read_file_from,
        read_inode_with_checksum_from,
    },
    xattr_edit,
    write::{AllocationSize, WriteEngine, WriteError},
};
use io_util::batch::IoBatch;
use ostd::mm::{VmIo, io::util::HasVmReaderWriter};

use super::{device::DeviceReader, fs::Ext4};
use crate::{
    fs::{
        file::{InodeMode, InodeType, StatusFlags, SyncMode},
        utils::DirentVisitor,
        vfs::{
            file_system::FileSystem,
            inode::{Extension, FallocMode, FileOps, Inode, Metadata, RenameMode, SymbolicLink},
            path::Dentry,
            posix_acl::{self, AccessAclUpdate, PosixAcl},
            xattr::{XattrName, XattrNamespace, XattrSetFlags},
        },
    },
    prelude::*,
    process::{Gid, Uid},
    time::FileTime,
    util::ReadWithLen,
    vm::page_cache::{ErrorRecord, LockedCachePage, PageCache, PageCacheBackend, VmoHandle},
};

fn encode_disk_acl(wire: &[u8]) -> Vec<u8> {
    let mut disk = Vec::with_capacity(wire.len());
    disk.extend_from_slice(&1u32.to_le_bytes());
    for entry in wire[4..].as_chunks::<8>().0 {
        let tag = u16::from_le_bytes(entry[..2].try_into().unwrap());
        disk.extend_from_slice(&entry[..if matches!(tag, 2 | 8) { 8 } else { 4 }]);
    }
    disk
}

fn decode_disk_acl(disk: &[u8]) -> Result<Option<PosixAcl>> {
    if disk.len() < 4 || u32::from_le_bytes(disk[..4].try_into().unwrap()) != 1 {
        return Err(errno!(EIO, "invalid ext4 ACL header"));
    }
    let mut wire = Vec::with_capacity(disk.len() * 2);
    wire.extend_from_slice(&2u32.to_le_bytes());
    let mut offset = 4;
    while offset < disk.len() {
        let entry = disk.get(offset..offset + 4).ok_or_else(|| errno!(EIO))?;
        let tag = u16::from_le_bytes(entry[..2].try_into().unwrap());
        wire.extend_from_slice(entry);
        offset += 4;
        match tag {
            1 | 4 | 16 | 32 => wire.extend_from_slice(&u32::MAX.to_le_bytes()),
            2 | 8 => {
                wire.extend_from_slice(disk.get(offset..offset + 4).ok_or_else(|| errno!(EIO))?);
                offset += 4;
            }
            _ => return Err(errno!(EIO, "invalid ext4 ACL tag")),
        }
    }
    PosixAcl::decode(&wire).map_err(|_| errno!(EIO, "invalid ext4 ACL entries"))
}

enum DataWrite {
    Partial,
    Entire,
}

pub(super) struct Ext4Inode {
    fs: Weak<Ext4>,
    page_backend: Arc<Ext4PageBackend>,
    io_lock: Mutex<()>,
    page_cache: Mutex<Option<PageCache>>,
    number: u32,
    mode: AtomicU16,
    uid: AtomicU32,
    gid: AtomicU32,
    size: Arc<AtomicU64>,
    links: AtomicU16,
    blocks: AtomicU32,
    flags: AtomicU32,
    atime: AtomicU32,
    ctime: AtomicU32,
    mtime: AtomicU32,
    generation: AtomicU32,
    extension: Extension,
}

struct Ext4PageBackend {
    fs: Weak<Ext4>,
    inode: Weak<Ext4Inode>,
    number: u32,
    size: Arc<AtomicU64>,
    error_record: Arc<ErrorRecord>,
}

impl Drop for Ext4Inode {
    fn drop(&mut self) {
        let Some(fs) = self.fs.upgrade() else { return };
        if let Some(cache) = self.page_cache.lock().as_ref()
            && let Err(error) = cache.flush_range(0..cache.size())
        {
            error!("ext4: failed to flush inode {} on release: {:?}", self.number, error);
        }
        let mut failed = fs.write_failed.lock();
        {
            let mut cache = fs.inode_cache.lock();
            if cache.get(&self.number).is_some_and(|entry| entry.strong_count() == 0) {
                cache.remove(&self.number);
            }
        }
        if !fs.writable() || *failed { return; }
        if let Err(error) = fs.drain_creates(&mut failed) {
            error!("ext4: failed to publish creates on inode release: {:?}", error);
            return;
        }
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
        let inode = Arc::new_cyclic(|weak| Self::from_raw(Arc::downgrade(&fs), weak.clone(), raw));
        cache.insert(ino, Arc::downgrade(&inode));
        Ok(inode)
    }

    pub(super) fn from_raw(fs: Weak<Ext4>, weak_self: Weak<Self>, raw: RawInode) -> Self {
        let size = Arc::new(AtomicU64::new(raw.size));
        let page_backend = Arc::new(Ext4PageBackend {
            fs: fs.clone(), inode: weak_self, number: raw.number, size: size.clone(),
            error_record: Arc::new(ErrorRecord::default()),
        });
        Self {
            fs,
            page_backend,
            io_lock: Mutex::new(()),
            page_cache: Mutex::new(None),
            number: raw.number,
            mode: AtomicU16::new(raw.mode),
            uid: AtomicU32::new(raw.uid),
            gid: AtomicU32::new(raw.gid),
            size,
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
            XattrNamespace::System => match full {
                posix_acl::ACCESS => return Ok((2, b"")),
                posix_acl::DEFAULT => return Ok((3, b"")),
                _ => return Err(errno!(EOPNOTSUPP, "system ext4 xattrs are unsupported")),
            },
        };
        Ok((index, suffix.as_bytes()))
    }

    fn save_xattr_block(
        &self,
        fs: &Ext4,
        ino: u32,
        block: Option<u64>,
        data: &[u8],
        mode: Option<InodeMode>,
        failed: &mut bool,
    ) -> Result<()> {
        let geom = fs.geometry();
        let size = geom.block_size;
        let empty = data.is_empty() || xattr_edit::names(data).map_err(|_| errno!(EIO, "invalid ext4 xattr block"))?.is_empty();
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
        if let Some(mode) = mode {
            let current = u16::from_le_bytes(raw[..2].try_into().unwrap());
            raw[..2].copy_from_slice(&((current & !0o7777) | mode.bits()).to_le_bytes());
        }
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
            if delta > 0 && !aster_ext4::write::data_block_available(geom, free) {
                return Err(errno!(ENOSPC, "ext4 metadata reserve reached"));
            }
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
        fs.drain_creates(&mut failed)?;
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

    pub(super) fn flush_cached_data(&self) -> Result<()> {
        let _io = self.io_lock.lock();
        if let Some(cache) = self.page_cache.lock().as_ref() { cache.flush_range(0..cache.size())?; }
        Ok(())
    }

    fn publish_data(&self, offset: usize, data: &[u8], completion: DataWrite) -> Result<usize> {
        let fs = self.fs()?;
        let (count, raw) = Self::publish_data_on(&fs, self.number, offset, data, completion)?;
        self.refresh(&raw);
        Ok(count)
    }

    fn publish_data_on(fs: &Ext4, number: u32, offset: usize, data: &[u8], completion: DataWrite) -> Result<(usize, RawInode)> {
        if !fs.writable() { return Err(errno!(EROFS, "ext4 mounts are read-only")); }
        let mut failed = fs.write_failed.lock();
        if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
        fs.drain_creates(&mut failed)?;
        let raw = Self::read_raw(fs, number)?;
        let (group, _) = inode_number_to_group(fs.geometry(), number);
        let engine = WriteEngine::new(fs.reader().as_ref(), fs.reader().as_ref(), fs.geometry(), &raw, group);
        let result = match completion {
            DataWrite::Partial => engine.write_at_published(offset, data, fs.reader().as_ref()),
            DataWrite::Entire => engine.write_all_published(offset, data, fs.reader().as_ref()).map(|()| data.len()),
        };
        match result {
            Ok(count) => Ok((count, Self::read_raw(fs, number)?)),
            Err(WriteError::PublicationFailed) => {
                *failed = true;
                Err(errno!(EIO, "ext4 journal publication failed"))
            }
            Err(WriteError::NoSpace) => Err(errno!(ENOSPC, "ext4 journal or data space exhausted")),
            Err(WriteError::TooLarge) => Err(errno!(EFBIG, "ext4 write exceeds the supported size")),
            Err(_) => Err(errno!(EIO, "ext4 write failed")),
        }
    }
}

impl PageCacheBackend for Ext4PageBackend {
    fn fs_error_record(&self) -> &Arc<ErrorRecord> { &self.error_record }

    fn read_page_async(&self, idx: usize, page: LockedCachePage, _batch: &mut IoBatch) -> Result<()> {
        let offset = idx.checked_mul(PAGE_SIZE).ok_or_else(|| errno!(EINVAL))?;
        if offset as u64 >= self.size.load(Ordering::Acquire) { return Err(errno!(EINVAL)); }
        let fs = self.fs.upgrade().ok_or_else(|| errno!(EIO))?;
        let _write = fs.write_failed.lock();
        let inode = Ext4Inode::read_raw(&fs, self.number)?;
        let file = ExtentFileReader::new(fs.reader().as_ref(), fs.geometry(), &inode)
            .map_err(|_| errno!(EIO, "failed to read ext4 extent map"))?;
        let mut data = vec![0u8; PAGE_SIZE];
        file.read_at(offset as u64, &mut data)
            .map_err(|_| errno!(EIO, "failed to read ext4 page"))?;
        page.writer().write(&mut VmReader::from(data.as_slice()));
        page.set_initialized();
        Ok(())
    }

    fn write_page_async(&self, idx: usize, page: LockedCachePage, _batch: &mut IoBatch) -> Result<()> {
        let Some(offset) = idx.checked_mul(PAGE_SIZE) else { page.set_dirty(); return Err(errno!(EINVAL)); };
        let size = usize::try_from(self.size.load(Ordering::Acquire)).unwrap_or(usize::MAX);
        if offset >= size { page.set_dirty(); return Err(errno!(EINVAL)); }
        let mut data = vec![0u8; PAGE_SIZE.min(size - offset)];
        page.reader().read(&mut VmWriter::from(data.as_mut_slice()));
        let Some(fs) = self.fs.upgrade() else { page.set_dirty(); return Err(errno!(EIO)); };
        match Ext4Inode::publish_data_on(&fs, self.number, offset, &data, DataWrite::Entire) {
            Ok((count, raw)) if count == data.len() => {
                if let Some(inode) = self.inode.upgrade() { inode.refresh(&raw); }
                Ok(())
            }
            Ok(_) => { page.set_dirty(); Err(errno!(ENOSPC)) }
            Err(error) => { page.set_dirty(); Err(error) }
        }
    }
}

impl FileOps for Ext4Inode {
    fn read_at(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        status_flags: StatusFlags,
    ) -> Result<usize> {
        if status_flags.contains(StatusFlags::O_DIRECT) && writer.has_avail()
            && (offset % 512 != 0 || writer.avail() % 512 != 0 || writer.cursor().addr() % 512 != 0)
        {
            return Err(errno!(EINVAL, "unaligned direct I/O"));
        }
        if !writer.has_avail() {
            return Ok(0);
        }
        let _io = self.io_lock.lock();
        let cache = self.page_cache.lock();
        if let Some(cache) = cache.as_ref() {
            if status_flags.contains(StatusFlags::O_DIRECT) {
                cache.flush_range(0..cache.size())?;
            } else {
                let size = self.size();
                if offset >= size { return Ok(0); }
                let len = writer.avail().min(size - offset);
                cache.read_with_len(offset, writer, len)?;
                return Ok(len);
            }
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
        status_flags: StatusFlags,
    ) -> Result<usize> {
        if status_flags.contains(StatusFlags::O_DIRECT) && reader.has_remain()
            && (offset % 512 != 0 || reader.remain() % 512 != 0 || reader.cursor().addr() % 512 != 0)
        {
            return Err(errno!(EINVAL, "unaligned direct I/O"));
        }
        let fs = self.fs()?;
        if !fs.writable() {
            return Err(errno!(EROFS, "ext4 mounts are read-only"));
        }
        let mut data = vec![0u8; reader.remain()];
        let mut writer = VmWriter::from(data.as_mut_slice());
        let written = match reader.read_fallible(&mut writer) {
            Ok(written) | Err((_, written @ 1..)) => written,
            Err((error, _)) => return Err(error.into()),
        };
        data.truncate(written);

        let _io = self.io_lock.lock();
        let mut cache = self.page_cache.lock();
        let old_size = self.size();
        if let Some(cache) = cache.as_ref() { cache.flush_range(0..cache.size())?; }
        let count = self.publish_data(offset, &data, DataWrite::Partial)?;
        if let Some(cache) = cache.as_mut() {
            let new_size = self.size();
            if new_size != old_size { cache.resize(new_size, old_size)?; }
            if count != 0 { cache.write(offset, &mut VmReader::from(&data[..count]).to_fallible())?; }
        }
        Ok(count)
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
            if let Err(error) = visitor.visit_bytes(&entry.name, ino, type_, next) {
                if advanced > offset { return Ok(advanced - offset); }
                return Err(error);
            }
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
        let _io = self.io_lock.lock();
        let mut cache = self.page_cache.lock();
        let old_size = self.size();
        if let Some(cache) = cache.as_mut() {
            cache.flush_range(0..cache.size())?;
            if new_size < old_size { cache.resize(new_size, old_size)?; }
        }
        let result = self.mutate_file(|engine, fs| engine.resize_published(new_size, fs.reader().as_ref()));
        if let Some(cache) = cache.as_mut() {
            if result.is_err() && new_size < old_size { cache.resize(old_size, new_size)?; }
            if result.is_ok() && new_size > old_size { cache.resize(new_size, old_size)?; }
        }
        result
    }

    fn fallocate(&self, mode: FallocMode, offset: usize, len: usize) -> Result<()> {
        let size_policy = match mode {
            FallocMode::Allocate => AllocationSize::Extend,
            FallocMode::AllocateKeepSize => AllocationSize::Keep,
            _ => return Err(errno!(EOPNOTSUPP, "unsupported ext4 fallocate mode")),
        };
        let _io = self.io_lock.lock();
        let mut cache = self.page_cache.lock();
        let old_size = self.size();
        if let Some(cache) = cache.as_ref() { cache.flush_range(0..cache.size())?; }
        self.mutate_file(|engine, fs| engine.allocate_published(offset, len, size_policy, fs.reader().as_ref()))?;
        let new_size = self.size();
        if let Some(cache) = cache.as_mut() && old_size != new_size { cache.resize(new_size, old_size)?; }
        Ok(())
    }

    fn page_cache(&self) -> Option<VmoHandle> {
        if self.file_type().ok()? != InodeType::File { return None; }
        let _io = self.io_lock.lock();
        let mut cache = self.page_cache.lock();
        if cache.is_none() {
            let backend: Weak<dyn PageCacheBackend> = Arc::downgrade(&self.page_backend) as _;
            *cache = Some(PageCache::new_with_backend(self.size(), backend).ok()?);
        }
        Some(cache.as_ref()?.as_vmo().clone_handle())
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

    fn set_atime(&self, _self_dentry: &Dentry, _time: FileTime) -> Result<()> {
        Ok(())
    }

    fn mtime(&self) -> FileTime {
        Self::file_time(self.mtime.load(Ordering::Acquire))
    }

    fn set_mtime(&self, _self_dentry: &Dentry, _time: FileTime) -> Result<()> {
        Ok(())
    }

    fn ctime(&self) -> FileTime {
        Self::file_time(self.ctime.load(Ordering::Acquire))
    }

    fn set_ctime(&self, _self_dentry: &Dentry, _time: FileTime) -> Result<()> {
        Ok(())
    }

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
        let kind = match type_ {
            InodeType::File => aster_ext4::orphan_tx::NewInode::File(mode.bits()),
            InodeType::Dir => aster_ext4::orphan_tx::NewInode::Directory(mode.bits()),
            _ => return Err(errno!(EOPNOTSUPP, "unsupported ext4 inode type")),
        };
        let result = match kind {
            aster_ext4::orphan_tx::NewInode::File(mode) => fs.reader().stage_create(self.number, name, mode),
            aster_ext4::orphan_tx::NewInode::Directory(_) => {
                fs.drain_creates(&mut failed)?;
                aster_ext4::orphan_tx::create(fs.reader().as_ref(), self.number, name, kind)
            }
        };
        let ino = result.map_err(|error| match error {
                aster_ext4::orphan_tx::Error::Publication => { *failed = true; errno!(EIO, "ext4 journal publication failed") }
                aster_ext4::orphan_tx::Error::NameExists => errno!(EEXIST, "ext4 directory entry already exists"),
                aster_ext4::orphan_tx::Error::NoSpace => errno!(ENOSPC, "ext4 filesystem is full"),
                _ => errno!(EIO, "failed to create ext4 inode"),
            })?;
        self.refresh(&Self::read_raw(&fs, self.number)?);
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
        fs.drain_creates(&mut failed)?;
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
        fs.drain_creates(&mut failed)?;
        aster_ext4::orphan_tx::link(fs.reader().as_ref(), self.number, name, old.number, Self::dirent_type(old.type_()))
            .map_err(|error| {
                match error {
                    aster_ext4::orphan_tx::Error::Publication => { *failed = true; errno!(EIO, "ext4 journal publication failed") }
                    aster_ext4::orphan_tx::Error::NameExists => errno!(EEXIST, "ext4 directory entry already exists"),
                    aster_ext4::orphan_tx::Error::NoSpace => errno!(ENOSPC, "ext4 filesystem is full"),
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
        fs.drain_creates(&mut failed)?;
        aster_ext4::orphan_tx::remove_directory(fs.reader().as_ref(), self.number, &child_dentry.name_bytes(), child.number)
            .map_err(|error| {
                if error == aster_ext4::orphan_tx::Error::Publication { *failed = true; }
                errno!(EIO, "failed to remove ext4 directory")
            })?;
        self.refresh(&Self::read_raw(&fs, self.number)?);
        child.refresh(&Self::read_raw(&fs, child.number)?);
        Ok(())
    }

    fn supports_whiteout_rename(&self) -> bool {
        true
    }

    fn rename_bytes(
        &self,
        old_child_dentry: &Dentry,
        new_dir_dentry: &Dentry,
        new_name: &[u8],
        replaced_inode: Option<&Arc<dyn Inode>>,
        mode: RenameMode,
    ) -> Result<()> {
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
        if mode.is_whiteout() {
            let replaced = replaced_inode.map(|inode| inode.downcast_ref::<Ext4Inode>().ok_or_else(|| errno!(EINVAL))).transpose()?;
            let (uid, mut gid) = crate::fs::utils::current_fs_ids();
            if self.mode.load(Ordering::Acquire) & 0o2000 != 0 { gid = self.group()?; }
            let owner = aster_ext4::orphan_tx::WhiteoutOwner { uid: uid.into(), gid: gid.into() };
            let mut failed = fs.write_failed.lock();
            if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
            fs.drain_creates(&mut failed)?;
            aster_ext4::orphan_tx::rename_whiteout(
                fs.reader().as_ref(), self.number, &old_name, new_dir.number, new_name,
                child.number, replaced.map(|inode| inode.number), owner,
            ).map_err(|error| match error {
                aster_ext4::orphan_tx::Error::Publication => { *failed = true; errno!(EIO, "ext4 journal publication failed") }
                aster_ext4::orphan_tx::Error::NoSpace => errno!(ENOSPC, "ext4 filesystem is full"),
                aster_ext4::orphan_tx::Error::NameExists => errno!(EEXIST, "ext4 directory entry already exists"),
                aster_ext4::orphan_tx::Error::IsDirectory => errno!(EISDIR, "target is a directory"),
                aster_ext4::orphan_tx::Error::NotDirectory => errno!(ENOTDIR, "target is not a directory"),
                aster_ext4::orphan_tx::Error::NotEmpty => errno!(ENOTEMPTY, "target directory is not empty"),
                _ => errno!(EIO, "failed to rename ext4 whiteout"),
            })?;
            if let Some(replaced) = replaced { replaced.refresh(&Self::read_raw(&fs, replaced.number)?); }
            self.refresh(&Self::read_raw(&fs, self.number)?);
            if self.number != new_dir.number { new_dir.refresh(&Self::read_raw(&fs, new_dir.number)?); }
            return Ok(());
        }
        if mode == RenameMode::Exchange {
            let target = replaced_inode.and_then(|inode| inode.downcast_ref::<Ext4Inode>())
                .ok_or_else(|| errno!(ENOENT, "exchange target is missing"))?;
            let mut failed = fs.write_failed.lock();
            if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
            fs.drain_creates(&mut failed)?;
            aster_ext4::orphan_tx::exchange(
                fs.reader().as_ref(), self.number, &old_name, child.number,
                new_dir.number, new_name, target.number,
            ).map_err(|error| match error {
                aster_ext4::orphan_tx::Error::Publication => { *failed = true; errno!(EIO, "ext4 journal publication failed") }
                aster_ext4::orphan_tx::Error::NoSpace => errno!(ENOSPC, "ext4 filesystem is full"),
                _ => errno!(EIO, "failed to exchange ext4 directory entries"),
            })?;
            self.refresh(&Self::read_raw(&fs, self.number)?);
            if self.number != new_dir.number { new_dir.refresh(&Self::read_raw(&fs, new_dir.number)?); }
            return Ok(());
        }
        if let Some(replaced_inode) = replaced_inode {
            let replaced = replaced_inode.downcast_ref::<Ext4Inode>().ok_or_else(|| errno!(EINVAL))?;
            let mut failed = fs.write_failed.lock();
            if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
            fs.drain_creates(&mut failed)?;
            aster_ext4::orphan_tx::rename_replace(
                fs.reader().as_ref(), self.number, &old_name, new_dir.number, new_name,
                child.number, replaced.number,
            ).map_err(|error| match error {
                aster_ext4::orphan_tx::Error::Publication => { *failed = true; errno!(EIO, "ext4 journal publication failed") }
                aster_ext4::orphan_tx::Error::NoSpace => errno!(ENOSPC, "ext4 filesystem is full"),
                aster_ext4::orphan_tx::Error::IsDirectory => errno!(EISDIR, "target is a directory"),
                aster_ext4::orphan_tx::Error::NotDirectory => errno!(ENOTDIR, "target is not a directory"),
                aster_ext4::orphan_tx::Error::NotEmpty => errno!(ENOTEMPTY, "target directory is not empty"),
                _ => errno!(EIO, "failed to replace ext4 directory entry"),
            })?;
            replaced.refresh(&Self::read_raw(&fs, replaced.number)?);
            self.refresh(&Self::read_raw(&fs, self.number)?);
            if self.number != new_dir.number { new_dir.refresh(&Self::read_raw(&fs, new_dir.number)?); }
            return Ok(());
        }

        let mut failed = fs.write_failed.lock();
        if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
        fs.drain_creates(&mut failed)?;
        aster_ext4::orphan_tx::rename_move(
            fs.reader().as_ref(), self.number, &old_name, new_dir.number, new_name, child.number,
        ).map_err(|error| {
            match error {
                aster_ext4::orphan_tx::Error::Publication => { *failed = true; errno!(EIO, "ext4 journal publication failed") }
                aster_ext4::orphan_tx::Error::NameExists => errno!(EEXIST, "ext4 directory entry already exists"),
                aster_ext4::orphan_tx::Error::NotFound => errno!(ENOENT, "ext4 directory entry not found"),
                aster_ext4::orphan_tx::Error::NoSpace => errno!(ENOSPC, "ext4 filesystem is full"),
                _ => errno!(EIO, "failed to move ext4 directory entry"),
            }
        })?;
        self.refresh(&Self::read_raw(&fs, self.number)?);
        if self.number != new_dir.number { new_dir.refresh(&Self::read_raw(&fs, new_dir.number)?); }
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
        if fs.reader().staged_name_is_absent(self.number, name)? {
            return Err(errno!(ENOENT, "no such ext4 directory entry"));
        }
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
        if posix_acl::is_acl(name.full_name()) {
            let acl = PosixAcl::decode(&buf)?.ok_or_else(|| errno!(EINVAL))?;
            buf = encode_disk_acl(&acl.encode());
        }
        let mut failed = fs.write_failed.lock();
        if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
        fs.drain_creates(&mut failed)?;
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
        self.save_xattr_block(&fs, self.number, block, &updated, None, &mut failed)
    }

    fn get_xattr(&self, name: XattrName<'_>, value_writer: &mut VmWriter) -> Result<usize> {
        let fs = self.fs()?;
        let (index, suffix) = Self::name_parts(&name)?;
        let block = Self::xattr_block(&fs, self.number)?
            .ok_or_else(|| errno!(ENODATA, "no ext4 xattrs"))?;
        let value = xattr_edit::get(&block.1, index, suffix)
            .map_err(|_| errno!(EIO, "corrupt ext4 xattr block"))?
            .ok_or_else(|| errno!(ENODATA, "ext4 xattr not found"))?;
        let value = if posix_acl::is_acl(name.full_name()) {
            decode_disk_acl(&value)?.ok_or_else(|| errno!(ENODATA))?.encode()
        } else {
            value
        };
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
            .filter(|(index, _)| namespace != XattrNamespace::User || *index != 4)
            .filter_map(|(index, name)| {
                let prefix = match index {
                    1 => "user.",
                    2 => posix_acl::ACCESS,
                    3 => posix_acl::DEFAULT,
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
        fs.drain_creates(&mut failed)?;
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
        self.save_xattr_block(&fs, self.number, Some(block), &updated, None, &mut failed)
    }

    fn access_acl(&self) -> Result<Option<PosixAcl>> {
        posix_acl::read_stored_acl(self)
    }

    fn update_access_acl(&self, _self_dentry: &Dentry, update: AccessAclUpdate) -> Result<()> {
        let fs = self.fs()?;
        if !fs.writable() { return Err(errno!(EROFS)); }
        let mut failed = fs.write_failed.lock();
        if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
        fs.drain_creates(&mut failed)?;
        let (block, current) = match Self::xattr_block(&fs, self.number)? {
            Some((block, data)) => (Some(block), data),
            None => (None, Vec::new()),
        };
        let updated = if let Some(value) = update.value() {
            xattr_edit::set(&current, 2, b"", &encode_disk_acl(value), fs.geometry().block_size, false, false)
                .map_err(|error| match error {
                    xattr_edit::XattrError::TooLarge => errno!(ENOSPC),
                    xattr_edit::XattrError::Unsupported => errno!(EOPNOTSUPP),
                    _ => errno!(EIO),
                })?
        } else if current.is_empty() {
            current
        } else {
            match xattr_edit::remove(&current, 2, b"", fs.geometry().block_size) {
                Ok(data) => data,
                Err(xattr_edit::XattrError::NotFound) => current,
                Err(xattr_edit::XattrError::Unsupported) => return Err(errno!(EOPNOTSUPP)),
                Err(_) => return Err(errno!(EIO)),
            }
        };
        self.save_xattr_block(&fs, self.number, block, &updated, Some(update.mode()), &mut failed)
    }

    fn sync(&self, _mode: SyncMode) -> Result<()> {
        self.flush_cached_data()?;
        self.fs()?.sync_device()
    }

    fn fs(&self) -> Arc<dyn FileSystem> {
        self.fs()
            .expect("ext4 inode outlives its filesystem") as Arc<dyn FileSystem>
    }

    fn extension(&self) -> &Extension {
        &self.extension
    }
}
