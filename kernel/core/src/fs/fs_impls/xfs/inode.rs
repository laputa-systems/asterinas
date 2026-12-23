// SPDX-License-Identifier: MPL-2.0

use device_id::{DeviceId, MajorId, MinorId};
use io_util::batch::IoBatch;
use ostd::mm::{VmIo, io::util::HasVmReaderWriter};

use super::fs::Xfs;
use crate::{
    fs::{
        file::{AccessMode, InodeMode, InodeType, PerOpenFileOps, StatusFlags, SyncMode},
        utils::DirentVisitor,
        vfs::{file_system::FileSystem, inode::{Extension, FallocMode, FileOps, HardLinkability, Inode, Metadata, MknodType, RenameMode, SymbolicLink}, path::Dentry, posix_acl::{self, AccessAclUpdate, PosixAcl}, xattr::{XattrName, XattrNamespace, XattrSetFlags}},
    },
    prelude::*,
    process::{Gid, Uid},
    time::FileTime,
    util::ReadWithLen,
    vm::page_cache::{ErrorRecord, LockedCachePage, PageCache, PageCacheBackend, PageCacheSeek, VmoHandle},
};

pub(super) struct XfsInode {
    fs: Weak<Xfs>,
    raw: aster_xfs::Inode,
    attributes: SpinLock<Attributes>,
    entries: Mutex<Option<Arc<Vec<aster_xfs::DirEntry>>>>,
    mapping: Option<Arc<aster_xfs::FileMapping>>,
    cache: Option<PageCache>,
    _backend: Option<Arc<XfsPageBackend>>,
    extension: Extension,
}

#[derive(Clone, Copy)]
struct Attributes {
    mode: u16,
    ctime: FileTime,
}

struct XfsPageBackend {
    fs: Weak<Xfs>,
    raw: aster_xfs::Inode,
    mapping: Arc<aster_xfs::FileMapping>,
    error_record: Arc<ErrorRecord>,
}

impl PageCacheBackend for XfsPageBackend {
    fn fs_error_record(&self) -> &Arc<ErrorRecord> { &self.error_record }

    fn read_page_async(&self, index: usize, page: LockedCachePage, _batch: &mut IoBatch) -> Result<()> {
        let offset = index.checked_mul(PAGE_SIZE).ok_or_else(|| errno!(EINVAL))?;
        if offset as u64 >= self.raw.size { return Err(errno!(EINVAL)); }
        let fs = self.fs.upgrade().ok_or_else(|| errno!(EIO))?;
        let data = fs.format().read_mapped(&fs.reader(), &self.mapping, offset as u64, PAGE_SIZE).map_err(|_| errno!(EIO))?;
        page.writer().fill_zeros(PAGE_SIZE);
        page.write_bytes(0, &data)?;
        page.set_initialized();
        Ok(())
    }

    fn write_page_async(&self, _index: usize, _page: LockedCachePage, _batch: &mut IoBatch) -> Result<()> {
        Err(errno!(EROFS))
    }
}

impl XfsInode {
    pub(super) fn new(fs: Weak<Xfs>, raw: aster_xfs::Inode) -> Self {
        let attributes = SpinLock::new(Attributes { mode: raw.mode, ctime: Self::file_time(raw.ctime) });
        Self { fs, raw, attributes, entries: Mutex::new(None), mapping: None, cache: None, _backend: None, extension: Extension::new() }
    }

    pub(super) fn apply_committed_mode(&self, permissions: u16, ctime: FileTime) {
        *self.attributes.lock() = Attributes {
            mode: (self.raw.mode & 0o170000) | permissions,
            ctime,
        };
    }

    fn load(fs: &Arc<Xfs>, number: u64) -> Result<Arc<dyn Inode>> {
        if let Some(inode) = fs.inodes().lock().get(&number).and_then(Weak::upgrade) {
            return Ok(inode);
        }
        let raw = fs.format().read_inode(&fs.reader(), number).map_err(|_| errno!(EIO))?;
        let mut file = None;
        if InodeType::from_raw_mode(raw.mode).ok() == Some(InodeType::File) {
            let size = usize::try_from(raw.size).map_err(|_| errno!(EOVERFLOW))?;
            let size = size.checked_add(PAGE_SIZE - 1).ok_or_else(|| errno!(EOVERFLOW))? / PAGE_SIZE * PAGE_SIZE;
            let mapping = Arc::new(fs.format().file_mapping(&fs.reader(), &raw).map_err(|_| errno!(EIO))?);
            let backend = Arc::new(XfsPageBackend { fs: Arc::downgrade(fs), raw: raw.clone(), mapping: mapping.clone(), error_record: Arc::new(ErrorRecord::default()) });
            let weak: Weak<dyn PageCacheBackend> = Arc::downgrade(&backend) as _;
            file = Some((mapping, PageCache::new_with_backend(size, weak)?, backend));
        }
        let mut inodes = fs.inodes().lock();
        if let Some(inode) = inodes.get(&number).and_then(Weak::upgrade) {
            return Ok(inode);
        }
        let mut inode = Self::new(Arc::downgrade(fs), raw);
        if let Some((mapping, cache, backend)) = file {
            inode.mapping = Some(mapping);
            inode.cache = Some(cache);
            inode._backend = Some(backend);
        }
        let inode = Arc::new(inode);
        inodes.insert(number, Arc::downgrade(&inode));
        Ok(inode)
    }

    fn filesystem(&self) -> Result<Arc<Xfs>> {
        self.fs.upgrade().ok_or_else(|| errno!(EIO, "xfs filesystem is gone"))
    }

    fn entries(&self, fs: &Xfs) -> Result<Arc<Vec<aster_xfs::DirEntry>>> {
        if let Some(entries) = self.entries.lock().as_ref() { return Ok(entries.clone()); }
        let entries = Arc::new(fs.format().read_dir(&fs.reader(), &self.raw).map_err(|_| errno!(EIO))?);
        let mut cache = self.entries.lock();
        Ok(cache.get_or_insert(entries).clone())
    }

    fn file_time(time: aster_xfs::Timestamp) -> FileTime {
        FileTime::new(time.seconds, time.nanoseconds as _)
    }

    fn seek_extent(&self, offset: usize, kind: PageCacheSeek) -> Result<usize> {
        if self.type_() != InodeType::File {
            return Err(errno!(EINVAL));
        }
        let size = self.size();
        if offset >= size {
            return Err(errno!(ENXIO));
        }
        if self.raw.is_local() {
            return Ok(match kind {
                PageCacheSeek::Data => offset,
                PageCacheSeek::Hole => size,
            });
        }
        let block_size = self.filesystem()?.block_size();
        let extents = self.mapping.as_ref().ok_or_else(|| errno!(EIO))?.extents();
        let cache = self.cache.as_ref().ok_or_else(|| errno!(EIO))?;
        let mut current = offset;
        for extent in extents {
            let start = usize::try_from(extent.logical).ok()
                .and_then(|block| block.checked_mul(block_size)).ok_or_else(|| errno!(EIO))?;
            if start >= size {
                break;
            }
            let end = usize::try_from(extent.logical + u64::from(extent.blocks)).ok()
                .and_then(|block| block.checked_mul(block_size)).ok_or_else(|| errno!(EIO))?
                .min(size);
            if current >= end {
                continue;
            }
            if current < start {
                if kind == PageCacheSeek::Hole {
                    return Ok(current);
                }
                current = start;
            }
            if extent.unwritten {
                if let Some(found) = cache.seek_cached(current..end, kind) {
                    return Ok(found);
                }
            } else if kind == PageCacheSeek::Data {
                return Ok(current);
            }
            current = end;
        }
        match kind {
            PageCacheSeek::Data => Err(errno!(ENXIO)),
            PageCacheSeek::Hole => Ok(current),
        }
    }

    fn attributes(&self, namespace: XattrNamespace) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let fs = self.filesystem()?;
        let attrs = fs.format().xattrs(&fs.reader(), &self.raw).map_err(|_| errno!(EIO))?;
        let mut result = Vec::new();
        for attr in attrs {
            if attr.flags & 0x88 != 0 || core::str::from_utf8(&attr.name).is_err() { continue; }
            if attr.flags & 2 != 0 {
                if attr.name == b"SGI_ACL_FILE" || attr.name == b"SGI_ACL_DEFAULT" {
                    let name = if attr.name == b"SGI_ACL_FILE" { b"system.posix_acl_access".as_slice() } else { b"system.posix_acl_default".as_slice() };
                    let value = aster_xfs::posix_acl(&attr.value).map_err(|_| errno!(EIO))?;
                    result.push((name.to_vec(), value));
                }
                if namespace == XattrNamespace::User { continue; }
            }
            let prefix = if attr.flags & 2 != 0 { b"trusted.".as_slice() } else if attr.flags & 4 != 0 { b"security.".as_slice() } else { b"user.".as_slice() };
            let mut name = prefix.to_vec();
            name.extend_from_slice(&attr.name);
            result.push((name, attr.value));
        }
        Ok(result)
    }
}

impl Drop for XfsInode {
    fn drop(&mut self) {
        let Some(fs) = self.fs.upgrade() else { return };
        let mut inodes = fs.inodes().lock();
        if inodes.get(&self.raw.number).is_some_and(|entry| entry.strong_count() == 0) {
            inodes.remove(&self.raw.number);
        }
    }
}

impl FileOps for XfsInode {
    fn read_at(&self, offset: usize, writer: &mut VmWriter, _flags: StatusFlags) -> Result<usize> {
        if self.type_() == InodeType::Dir { return Err(errno!(EISDIR)); }
        let cache = self.cache.as_ref().ok_or_else(|| errno!(EINVAL))?;
        let count = self.size().saturating_sub(offset).min(writer.avail());
        cache.read_with_len(offset, writer, count)?;
        Ok(count)
    }
    fn write_at(&self, _offset: usize, _reader: &mut VmReader, _flags: StatusFlags) -> Result<usize> { Err(errno!(EROFS)) }
    fn readdir_at(&self, offset: usize, visitor: &mut dyn DirentVisitor) -> Result<usize> {
        let fs = self.filesystem()?;
        let entries = self.entries(&fs)?;
        let mut current = offset;
        for (index, entry) in entries.iter().enumerate() {
            let next = (index + 1).checked_mul(8).ok_or_else(|| errno!(EOVERFLOW))?;
            if next <= offset { continue; }
            let kind = match entry.file_type { 1 => InodeType::File, 2 => InodeType::Dir, 3 => InodeType::CharDevice, 4 => InodeType::BlockDevice, 5 => InodeType::NamedPipe, 6 => InodeType::Socket, 7 => InodeType::SymLink, _ => InodeType::Unknown };
            if let Err(error) = visitor.visit_bytes(&entry.name, entry.inode, kind, next) {
                if current > offset { return Ok(current - offset); }
                return Err(error);
            }
            current = next;
        }
        Ok(current - offset)
    }
}

impl Inode for XfsInode {
    fn size(&self) -> usize { usize::try_from(self.raw.size).unwrap_or(usize::MAX) }
    fn resize(&self, _dentry: &Dentry, _size: usize) -> Result<()> { Err(errno!(EROFS)) }
    fn fallocate(&self, _mode: FallocMode, _offset: usize, _len: usize) -> Result<()> { Err(errno!(EROFS)) }
    fn create(&self, _dentry: &Dentry, _name: &str, _type: InodeType, _mode: InodeMode) -> Result<Arc<dyn Inode>> { Err(errno!(EROFS)) }
    fn create_bytes(&self, _dentry: &Dentry, _name: &[u8], _type: InodeType, _mode: InodeMode) -> Result<Arc<dyn Inode>> { Err(errno!(EROFS)) }
    fn create_symlink(&self, _dentry: &Dentry, _name: &str, _target: &str, _mode: InodeMode) -> Result<Arc<dyn Inode>> { Err(errno!(EROFS)) }
    fn create_symlink_bytes(&self, _dentry: &Dentry, _name: &[u8], _target: &[u8], _mode: InodeMode) -> Result<Arc<dyn Inode>> { Err(errno!(EROFS)) }
    fn create_tmpfile(&self, _dentry: &Dentry, _mode: InodeMode, _linkability: HardLinkability) -> Result<Arc<dyn Inode>> { Err(errno!(EROFS)) }
    fn mknod(&self, _dentry: &Dentry, _name: &str, _mode: InodeMode, _type: MknodType) -> Result<Arc<dyn Inode>> { Err(errno!(EROFS)) }
    fn mknod_bytes(&self, _dentry: &Dentry, _name: &[u8], _mode: InodeMode, _type: MknodType) -> Result<Arc<dyn Inode>> { Err(errno!(EROFS)) }
    fn link(&self, _dentry: &Dentry, _old: &Dentry, _name: &str) -> Result<()> { Err(errno!(EROFS)) }
    fn link_bytes(&self, _dentry: &Dentry, _old: &Dentry, _name: &[u8]) -> Result<()> { Err(errno!(EROFS)) }
    fn unlink(&self, _dentry: &Dentry) -> Result<()> { Err(errno!(EROFS)) }
    fn rmdir(&self, _dentry: &Dentry) -> Result<()> { Err(errno!(EROFS)) }
    fn rename(&self, _old: &Dentry, _dir: &Dentry, _name: &str, _replaced: Option<&Arc<dyn Inode>>, _mode: RenameMode) -> Result<()> { Err(errno!(EROFS)) }
    fn rename_bytes(&self, _old: &Dentry, _dir: &Dentry, _name: &[u8], _replaced: Option<&Arc<dyn Inode>>, _mode: RenameMode) -> Result<()> { Err(errno!(EROFS)) }
    fn access_acl(&self) -> Result<Option<PosixAcl>> { posix_acl::read_stored_acl(self) }
    fn update_access_acl(&self, _dentry: &Dentry, _update: AccessAclUpdate) -> Result<()> { Err(errno!(EROFS)) }
    fn set_xattr(&self, _dentry: &Dentry, _name: XattrName, _value: &mut VmReader, _flags: XattrSetFlags) -> Result<()> { Err(errno!(EROFS)) }
    fn remove_xattr(&self, _dentry: &Dentry, _name: XattrName) -> Result<()> { Err(errno!(EROFS)) }
    fn metadata(&self) -> Result<Metadata> {
        let fs = self.filesystem()?;
        let attributes = *self.attributes.lock();
        Ok(Metadata {
            ino: self.raw.number, size: self.size(), optimal_block_size: fs.block_size(),
            nr_sectors_allocated: self.raw.blocks.saturating_mul((fs.block_size() / 512) as u64) as usize,
            last_access_at: self.atime(), last_modify_at: self.mtime(), last_meta_change_at: attributes.ctime,
            type_: self.type_(), mode: InodeMode::from_bits_truncate(attributes.mode), nr_hard_links: self.raw.links as usize,
            uid: self.owner()?, gid: self.group()?, container_dev_id: fs.device().id(),
            self_dev_id: if self.type_().is_device() {
                let major = MajorId::try_from((self.raw.rdev >> 18) as u16).map_err(|_| errno!(EIO))?;
                let minor = MinorId::try_from(self.raw.rdev & 0x3ffff).map_err(|_| errno!(EIO))?;
                Some(DeviceId::new(major, minor))
            } else { None }, birth_at: Some(Self::file_time(self.raw.birthtime)),
        })
    }
    fn ino(&self) -> u64 { self.raw.number }
    fn type_(&self) -> InodeType { InodeType::from_raw_mode(self.raw.mode).unwrap_or(InodeType::Unknown) }
    fn mode(&self) -> Result<InodeMode> { Ok(InodeMode::from_bits_truncate(self.attributes.lock().mode)) }
    fn set_mode(&self, _dentry: &Dentry, mode: InodeMode) -> Result<()> {
        let permissions = mode.bits() & 0o7777;
        self.filesystem()?.set_mode(self, permissions)
    }
    fn owner(&self) -> Result<Uid> { Ok(Uid::new(self.raw.uid)) }
    fn set_owner(&self, _dentry: &Dentry, _uid: Uid) -> Result<()> { Err(errno!(EROFS)) }
    fn group(&self) -> Result<Gid> { Ok(Gid::new(self.raw.gid)) }
    fn set_group(&self, _dentry: &Dentry, _gid: Gid) -> Result<()> { Err(errno!(EROFS)) }
    fn set_ownership(
        &self,
        dentry: &Dentry,
        uid: Option<Uid>,
        gid: Option<Gid>,
        mode: Option<InodeMode>,
    ) -> Result<()> {
        if uid.is_some() || gid.is_some() {
            return Err(errno!(EROFS));
        }
        if let Some(mode) = mode {
            self.set_mode(dentry, mode)?;
        }
        Ok(())
    }
    fn atime(&self) -> FileTime { Self::file_time(self.raw.atime) }
    fn set_atime(&self, _dentry: &Dentry, _time: FileTime) -> Result<()> { Err(errno!(EROFS)) }
    fn mtime(&self) -> FileTime { Self::file_time(self.raw.mtime) }
    fn set_mtime(&self, _dentry: &Dentry, _time: FileTime) -> Result<()> { Err(errno!(EROFS)) }
    fn ctime(&self) -> FileTime { self.attributes.lock().ctime }
    fn set_ctime(&self, _dentry: &Dentry, _time: FileTime) -> Result<()> { Err(errno!(EROFS)) }
    fn open(
        &self,
        _dentry: &Dentry,
        access_mode: AccessMode,
        _status_flags: StatusFlags,
    ) -> Option<Result<Box<dyn PerOpenFileOps>>> {
        if self.type_().is_regular_file() && access_mode.is_writable() {
            return Some(Err(errno!(EROFS, "xfs file data is read-only")));
        }
        None
    }
    fn sync(&self, _mode: SyncMode) -> Result<()> { self.filesystem()?.check_running() }
    fn seek_data(&self, offset: usize) -> Result<usize> { self.seek_extent(offset, PageCacheSeek::Data) }
    fn seek_hole(&self, offset: usize) -> Result<usize> { self.seek_extent(offset, PageCacheSeek::Hole) }
    fn page_cache(&self) -> Option<VmoHandle> { self.cache.as_ref().map(|cache| cache.as_vmo().clone_handle()) }
    fn lookup(&self, name: &str) -> Result<Arc<dyn Inode>> { self.lookup_bytes(name.as_bytes()) }
    fn lookup_bytes(&self, name: &[u8]) -> Result<Arc<dyn Inode>> {
        if self.type_() != InodeType::Dir { return Err(errno!(ENOTDIR)); }
        let fs = self.filesystem()?;
        let entries = self.entries(&fs)?;
        let child = entries.iter().find(|entry| entry.name == name).ok_or_else(|| errno!(ENOENT))?;
        Self::load(&fs, child.inode)
    }
    fn read_link(&self) -> Result<SymbolicLink> {
        if self.type_() != InodeType::SymLink { return Err(errno!(EINVAL)); }
        let fs = self.filesystem()?;
        let target = fs.format().read_link(&fs.reader(), &self.raw).map_err(|_| errno!(EIO))?;
        Ok(SymbolicLink::Plain(target))
    }
    fn get_xattr(&self, name: XattrName<'_>, writer: &mut VmWriter) -> Result<usize> {
        let attrs = self.attributes(XattrNamespace::Trusted)?;
        let (_, value) = attrs.iter().find(|(key, _)| key == name.full_name().as_bytes()).ok_or_else(|| errno!(ENODATA))?;
        if writer.avail() == 0 { return Ok(value.len()); }
        if writer.avail() < value.len() { return Err(errno!(ERANGE)); }
        writer.write_fallible(&mut VmReader::from(value.as_slice()))?;
        Ok(value.len())
    }
    fn list_xattr(&self, namespace: XattrNamespace, writer: &mut VmWriter) -> Result<usize> {
        let attrs = self.attributes(namespace)?;
        let total = attrs.iter().map(|(name, _)| name.len() + 1).sum();
        if writer.avail() == 0 { return Ok(total); }
        if writer.avail() < total { return Err(errno!(ERANGE)); }
        for (name, _) in attrs {
            writer.write_fallible(&mut VmReader::from(name.as_slice()))?;
            writer.write_fallible(&mut VmReader::from(&[0u8][..]))?;
        }
        Ok(total)
    }
    fn fs(&self) -> Arc<dyn FileSystem> { self.filesystem().expect("xfs inode outlives its filesystem") }
    fn extension(&self) -> &Extension { &self.extension }
}

#[cfg(ktest)]
mod tests {
    use aster_xfs::{BlockReader, MountMode, Superblock};
    use ostd::prelude::ktest;

    use super::*;

    struct SetIdInode([u8; 512]);

    impl BlockReader for SetIdInode {
        fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
            (offset == 4096 && len == 512).then(|| self.0.to_vec())
        }
    }

    #[ktest]
    fn xfs_refused_chown_preserves_set_id_and_ctime() {
        let uuid = [1; 16];
        let mut superblock = [0u8; 512];
        superblock[..4].copy_from_slice(&aster_xfs::MAGIC.to_be_bytes());
        superblock[4..8].copy_from_slice(&4096u32.to_be_bytes());
        superblock[8..16].copy_from_slice(&8u64.to_be_bytes());
        superblock[32..48].copy_from_slice(&uuid);
        superblock[48..56].copy_from_slice(&2u64.to_be_bytes());
        superblock[84..88].copy_from_slice(&8u32.to_be_bytes());
        superblock[88..92].copy_from_slice(&1u32.to_be_bytes());
        superblock[96..100].copy_from_slice(&1u32.to_be_bytes());
        superblock[100..108].copy_from_slice(&[0, 5, 2, 0, 2, 0, 0, 8]);
        superblock[120..125].copy_from_slice(&[12, 9, 9, 3, 3]);
        let crc = aster_ext4::crc32c(0, &superblock);
        superblock[224..228].copy_from_slice(&crc.to_le_bytes());
        let superblock = Superblock::decode(&superblock, MountMode::ReadOnly).unwrap();

        let mut raw = [0u8; 512];
        raw[..2].copy_from_slice(b"IN");
        raw[2..4].copy_from_slice(&0o104755u16.to_be_bytes());
        raw[4..6].copy_from_slice(&[3, 2]);
        raw[16..20].copy_from_slice(&1u32.to_be_bytes());
        raw[48..52].copy_from_slice(&946684800u32.to_be_bytes());
        raw[152..160].copy_from_slice(&8u64.to_be_bytes());
        raw[160..176].copy_from_slice(&uuid);
        let crc = aster_ext4::crc32c(0, &raw);
        raw[100..104].copy_from_slice(&crc.to_le_bytes());
        let raw = superblock.read_inode(&SetIdInode(raw), 8).unwrap();
        let inode = Arc::new(XfsInode::new(Weak::new(), raw));
        let dentry = Dentry::new_root(inode.clone());
        let ctime = inode.ctime();
        let cleared_mode = Some(InodeMode::from_bits_truncate(0o755));
        for (uid, gid) in [(Some(Uid::new(1)), None), (None, Some(Gid::new(1)))] {
            let result = inode.set_ownership(&dentry, uid, gid, cleared_mode);
            assert_eq!(result.unwrap_err().error(), Errno::EROFS);
            assert_eq!(inode.mode().unwrap().bits(), 0o4755);
            assert_eq!(inode.ctime(), ctime);
        }
    }
}
