// SPDX-License-Identifier: MPL-2.0

use core::ops::Range;

use aster_xfs::{Xattr, journal::{self, AttributeChange, NewKind, XattrChange}};
use device_id::{DeviceId, MajorId, MinorId, decode_device_numbers};
use io_util::batch::IoBatch;
use ostd::mm::{VmIo, io::util::HasVmReaderWriter};

use super::fs::Xfs;
use crate::{
    fs::{
        file::{AccessMode, InodeMode, InodeType, PerOpenFileOps, StatusFlags, SyncMode},
        utils::{DirentVisitor, current_fs_ids},
        vfs::{file_system::FileSystem, inode::{Extension, FallocMode, FileOps, HardLinkability, Inode, MappedExtent, Metadata, MknodType, RenameMode, SymbolicLink, strip_unprivileged_setgid}, path::Dentry, posix_acl::{self, AccessAclUpdate, PosixAcl}, xattr::{XattrName, XattrNamespace, XattrSetFlags, clear_file_priv}},
    },
    prelude::*,
    process::{Gid, Uid},
    time::FileTime,
    util::ReadWithLen,
    vm::page_cache::{LockedCachePage, PageCache, PageCacheBackend, PageCacheSeek, Vmo},
};

/// Limits the kernel memory that one write uses to stage user data.
const MAX_CHUNK_BYTES: usize = 1 << 20;

/// The names of access lists on the disk, as trusted attributes.
const ACCESS_ACL: &[u8] = b"SGI_ACL_FILE";
const DEFAULT_ACL: &[u8] = b"SGI_ACL_DEFAULT";

pub(super) struct XfsInode {
    fs: Weak<Xfs>,
    raw: aster_xfs::Inode,
    attributes: SpinLock<Attributes>,
    entries: Mutex<Option<Arc<Vec<aster_xfs::DirEntry>>>>,
    xattrs: Mutex<Option<Arc<Vec<Xattr>>>>,
    file: Option<FileData>,
    extension: Extension,
}

#[derive(Clone, Copy)]
struct Attributes {
    mode: u16,
    uid: u32,
    gid: u32,
    links: u32,
    size: u64,
    blocks: u64,
    atime: FileTime,
    mtime: FileTime,
    ctime: FileTime,
}

struct FileData {
    /// Writers hold this lock from the disk write until the cache matches.
    cache: RwMutex<PageCache>,
    /// The cache's pages. A task that maps the file takes this without the
    /// lock, because a writer can fault in the same address space.
    vmo: Arc<Vmo>,
    backend: Arc<XfsPageBackend>,
}

/// Fills pages from disk.
///
/// A write reaches the disk before the cache, and files have no writable
/// shared mappings, so a dirty page always matches the disk.
struct XfsPageBackend {
    fs: Weak<Xfs>,
    /// A page fill holds this lock until the page is up to date. A new mapping
    /// waits for it, so that no fill reads blocks that another file got.
    mapping: RwMutex<Arc<aster_xfs::FileMapping>>,
}

impl PageCacheBackend for XfsPageBackend {
    fn read_page_async(&self, index: usize, page: LockedCachePage, _batch: &mut IoBatch) -> Result<()> {
        let offset = index.checked_mul(PAGE_SIZE).ok_or_else(|| errno!(EINVAL))?;
        let fs = self.fs.upgrade().ok_or_else(|| errno!(EIO))?;
        let mapping = self.mapping.read();
        let data = fs.format().read_mapped(&fs.reader(), &mapping, offset as u64, PAGE_SIZE).map_err(|_| errno!(EIO))?;
        page.writer().fill_zeros(PAGE_SIZE);
        page.write_bytes(0, &data)?;
        page.set_up_to_date();
        Ok(())
    }

    fn write_page_async(&self, _index: usize, page: LockedCachePage, _batch: &mut IoBatch) -> Result<()> {
        page.finish_without_writeback();
        Ok(())
    }
}

impl XfsInode {
    pub(super) fn new(fs: Weak<Xfs>, raw: aster_xfs::Inode) -> Self {
        let attributes = SpinLock::new(Attributes::new(&raw));
        Self { fs, raw, attributes, entries: Mutex::new(None), xattrs: Mutex::new(None), file: None, extension: Extension::new() }
    }

    pub(super) fn apply_committed_attributes(&self, change: AttributeChange) {
        let mut attributes = self.attributes.lock();
        if let Some(permissions) = change.permissions { attributes.mode = (self.raw.mode & 0o170000) | permissions; }
        if let Some(uid) = change.uid { attributes.uid = uid; }
        if let Some(gid) = change.gid { attributes.gid = gid; }
        if let Some(time) = change.atime { attributes.atime = Self::file_time(time); }
        if let Some(time) = change.mtime { attributes.mtime = Self::file_time(time); }
        if let Some(time) = change.ctime { attributes.ctime = Self::file_time(time); }
    }

    fn change_attributes(&self, change: AttributeChange) -> Result<()> { self.filesystem()?.set_attributes(self, change) }

    /// Adopts the file's state after a committed write or change of size.
    pub(super) fn apply_committed_change(&self, raw: &aster_xfs::Inode, mapping: aster_xfs::FileMapping) {
        if let Some(file) = &self.file {
            *file.backend.mapping.write() = Arc::new(mapping);
        }
        *self.attributes.lock() = Attributes::new(raw);
    }

    /// Adopts the directory's state after a committed change of its entries.
    pub(super) fn apply_committed_entries(&self, raw: &aster_xfs::Inode, entries: Vec<aster_xfs::DirEntry>) {
        // From here on, `self.raw` no longer has the current entries.
        *self.entries.lock() = Some(Arc::new(entries));
        *self.attributes.lock() = Attributes::new(raw);
    }

    /// Adopts the file's state after a committed change of its names.
    pub(super) fn apply_committed_links(&self, raw: &aster_xfs::Inode) { *self.attributes.lock() = Attributes::new(raw); }

    /// Adopts the file's state after a committed change of its extended attributes.
    pub(super) fn apply_committed_xattrs(&self, raw: &aster_xfs::Inode, xattrs: Vec<Xattr>) {
        // From here on, `self.raw` no longer has the current extended attributes.
        *self.xattrs.lock() = Some(Arc::new(xattrs));
        *self.attributes.lock() = Attributes::new(raw);
    }

    pub(super) fn has_xattr(&self, fs: &Xfs, namespace: journal::XattrNamespace, name: &[u8]) -> Result<bool> {
        Ok(self.xattrs(fs)?.iter().any(|xattr| namespace.has(xattr) && xattr.name == name))
    }

    pub(super) fn permissions(&self) -> u16 { self.attributes.lock().mode & 0o7777 }

    /// Writes one chunk to the disk and then to the page cache.
    fn write_chunk(&self, fs: &Xfs, cache: &mut PageCache, offset: usize, data: &[u8]) -> Result<usize> {
        let old_size = self.size();
        let written = match fs.write_file(self, offset as u64, data) {
            Ok(written) => written,
            Err(error) => {
                // Any of the data can be on the disk, so the cache no longer
                // tells what a later read would find.
                let stale = offset..offset.saturating_add(data.len()).min(cache.size());
                if let Err(cleanup) = cache.invalidate_range(stale) {
                    error!("xfs: stale pages stay after a failed write: {:?}", cleanup);
                }
                return Err(error);
            }
        };
        let new_size = self.size();
        if new_size > old_size {
            // The tail of the old last page is already zero, so nothing after
            // the committed write can fail here.
            cache.resize(new_size, old_size.next_multiple_of(PAGE_SIZE).min(new_size))?;
        }
        let end = offset + written;
        let mut start = offset;
        while start < end {
            let next = (start / PAGE_SIZE + 1).saturating_mul(PAGE_SIZE).min(end);
            if cache.write(start, &mut VmReader::from(&data[start - offset..next - offset]).to_fallible()).is_err() {
                // The next read then takes the page from the disk.
                cache.invalidate_range(start..next)?;
            }
            start = next;
        }
        cache.flush_range(offset..end)?;
        Ok(written)
    }

    /// Changes the size to one that is not smaller, and then the page cache.
    fn grow(&self, fs: &Xfs, cache: &mut PageCache, size: usize) -> Result<()> {
        let old_size = self.size();
        let result = fs.resize_file(self, size as u64);
        // The tail of the old last page is already zero.
        if self.size() > old_size { cache.resize(size, old_size.next_multiple_of(PAGE_SIZE).min(size))?; }
        result
    }

    fn load(fs: &Arc<Xfs>, number: u64) -> Result<Arc<dyn Inode>> {
        // The lock is held across the read. Otherwise another task could load,
        // write and drop the inode in between, and this copy would be stale.
        let mut inodes = fs.inodes().lock();
        if let Some(inode) = inodes.get(&number).and_then(Weak::upgrade) {
            return Ok(inode);
        }
        let raw = fs.format().read_inode(&fs.reader(), number).map_err(|_| errno!(EIO))?;
        // A name of a deleted file is a corruption.
        if raw.links == 0 { return Err(errno!(EIO)); }
        let mut file = None;
        if InodeType::from_raw_mode(raw.mode).ok() == Some(InodeType::File) {
            let size = usize::try_from(raw.size).map_err(|_| errno!(EOVERFLOW))?;
            let size = size.checked_add(PAGE_SIZE - 1).ok_or_else(|| errno!(EOVERFLOW))? / PAGE_SIZE * PAGE_SIZE;
            let mapping = Arc::new(fs.format().file_mapping(&fs.reader(), &raw).map_err(|_| errno!(EIO))?);
            let backend = Arc::new(XfsPageBackend { fs: Arc::downgrade(fs), mapping: RwMutex::new(mapping) });
            let weak: Weak<dyn PageCacheBackend> = Arc::downgrade(&backend) as _;
            let cache = PageCache::new_with_backend(size, weak)?;
            file = Some(FileData { vmo: cache.clone_vmo(), cache: RwMutex::new(cache), backend });
        }
        let mut inode = Self::new(Arc::downgrade(fs), raw);
        inode.file = file;
        let inode = Arc::new(inode);
        inodes.insert(number, Arc::downgrade(&inode));
        Ok(inode)
    }

    fn remove_child(&self, child: &Dentry, removes_directory: bool) -> Result<()> {
        let inode = child.inode().downcast_ref::<Self>().ok_or_else(|| errno!(EXDEV))?;
        match (inode.type_() == InodeType::Dir, removes_directory) {
            (true, false) => return Err(errno!(EISDIR)),
            (false, true) => return Err(errno!(ENOTDIR)),
            _ => {}
        }
        self.filesystem()?.remove_name(self, &child.name_bytes(), inode)
    }

    fn create_kind(&self, name: &[u8], type_: InodeType, kind: NewKind, mode: InodeMode, acls: journal::NewAcls<'_>) -> Result<Arc<dyn Inode>> {
        if self.type_() != InodeType::Dir { return Err(errno!(ENOTDIR)); }
        let fs = self.filesystem()?;
        let (uid, gid) = current_fs_ids();
        let inherits_group = self.mode()?.has_set_gid();
        let gid = if inherits_group { self.group()? } else { gid };
        let mut mode = strip_unprivileged_setgid(type_, mode, gid);
        if inherits_group && type_ == InodeType::Dir { mode |= InodeMode::S_ISGID; }
        let number = fs.create_file(self, name, kind, mode.bits() & 0o7777, uid.into(), gid.into(), acls)?;
        Self::load(&fs, number)
    }

    /// Encodes a device number as XFS stores it, with the minor number in the low 18 bits.
    ///
    /// Major numbers have 9 bits, as in Linux, although the format has room for 14.
    fn raw_device(id: u64) -> Result<u32> {
        let (major, minor) = decode_device_numbers(id);
        if major >= 1 << 9 || minor >= 1 << 18 { return Err(errno!(EINVAL, "xfs cannot store the device number")); }
        Ok(major << 18 | minor)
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

    fn xattrs(&self, fs: &Xfs) -> Result<Arc<Vec<Xattr>>> {
        let mut cache = self.xattrs.lock();
        if let Some(xattrs) = cache.as_ref() { return Ok(xattrs.clone()); }
        let xattrs = Arc::new(fs.format().xattrs(&fs.reader(), &self.raw).map_err(|_| errno!(EIO))?);
        Ok(cache.insert(xattrs).clone())
    }

    fn file_time(time: aster_xfs::Timestamp) -> FileTime {
        FileTime::new(time.seconds, time.nanoseconds as _)
    }

    fn timestamp(time: FileTime) -> aster_xfs::Timestamp {
        aster_xfs::Timestamp { seconds: time.sec(), nanoseconds: time.nsec() }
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
        let file = self.file.as_ref().ok_or_else(|| errno!(EIO))?;
        let cache = file.cache.read();
        let mapping = file.backend.mapping.read().clone();
        let extents = mapping.extents();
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
        let mut result = Vec::new();
        for attr in self.xattrs(&fs)?.iter() {
            if attr.flags & 0x88 != 0 || core::str::from_utf8(&attr.name).is_err() { continue; }
            if attr.flags & 2 != 0 {
                if attr.name == ACCESS_ACL || attr.name == DEFAULT_ACL {
                    let name = if attr.name == ACCESS_ACL { posix_acl::ACCESS } else { posix_acl::DEFAULT };
                    let value = aster_xfs::posix_acl(&attr.value).map_err(|_| errno!(EIO))?;
                    result.push((name.as_bytes().to_vec(), value));
                }
                if namespace == XattrNamespace::User { continue; }
            }
            let prefix = if attr.flags & 2 != 0 { b"trusted.".as_slice() } else if attr.flags & 4 != 0 { b"security.".as_slice() } else { b"user.".as_slice() };
            let mut name = prefix.to_vec();
            name.extend_from_slice(&attr.name);
            result.push((name, attr.value.clone()));
        }
        Ok(result)
    }

    /// Returns the namespace and the name that the disk has for an extended attribute.
    fn stored_name<'a>(name: XattrName<'a>) -> Result<(journal::XattrNamespace, &'a [u8])> {
        let namespace = match name.namespace() {
            XattrNamespace::System => return match name.full_name() {
                posix_acl::ACCESS => Ok((journal::XattrNamespace::Trusted, ACCESS_ACL)),
                posix_acl::DEFAULT => Ok((journal::XattrNamespace::Trusted, DEFAULT_ACL)),
                _ => Err(errno!(EOPNOTSUPP)),
            },
            XattrNamespace::User => journal::XattrNamespace::User,
            XattrNamespace::Trusted => journal::XattrNamespace::Trusted,
            XattrNamespace::Security => journal::XattrNamespace::Security,
        };
        match name.full_name().split_once('.') {
            Some((_, name)) if !name.is_empty() => Ok((namespace, name.as_bytes())),
            _ => Err(errno!(EINVAL, "the attribute has no name")),
        }
    }
}

impl Attributes {
    fn new(raw: &aster_xfs::Inode) -> Self {
        Self {
            mode: raw.mode, uid: raw.uid, gid: raw.gid, links: raw.links, size: raw.size, blocks: raw.blocks,
            atime: XfsInode::file_time(raw.atime), mtime: XfsInode::file_time(raw.mtime), ctime: XfsInode::file_time(raw.ctime),
        }
    }
}

impl Drop for XfsInode {
    fn drop(&mut self) {
        let Some(fs) = self.fs.upgrade() else { return };
        if self.attributes.lock().links == 0 {
            // The next mount can free the file instead.
            if let Err(error) = fs.reclaim_file(self.raw.number) { warn!("xfs: cannot free deleted inode {}: {:?}", self.raw.number, error); }
        }
        let mut inodes = fs.inodes().lock();
        if inodes.get(&self.raw.number).is_some_and(|entry| entry.strong_count() == 0) {
            inodes.remove(&self.raw.number);
        }
    }
}

impl FileOps for XfsInode {
    fn read_at(&self, offset: usize, writer: &mut VmWriter, _flags: StatusFlags) -> Result<usize> {
        if self.type_() == InodeType::Dir { return Err(errno!(EISDIR)); }
        let cache = self.file.as_ref().ok_or_else(|| errno!(EINVAL))?.cache.read();
        let count = self.size().saturating_sub(offset).min(writer.avail());
        cache.read_with_len(offset, writer, count)?;
        Ok(count)
    }
    fn write_at(&self, offset: usize, reader: &mut VmReader, flags: StatusFlags) -> Result<usize> {
        let file = self.file.as_ref().ok_or_else(|| errno!(EINVAL))?;
        let fs = self.filesystem()?;
        let mut cache = file.cache.write();
        // The caller's offset is outdated if another append came first.
        let offset = if flags.contains(StatusFlags::O_APPEND) { self.size() } else { offset };
        let mut written = 0;
        while reader.has_remain() {
            let mut chunk = vec![0; reader.remain().min(MAX_CHUNK_BYTES)];
            let copied = match reader.read_fallible(&mut VmWriter::from(chunk.as_mut_slice())) {
                Ok(copied) => copied,
                Err((error, 0)) if written == 0 => return Err(error.into()),
                Err((_, copied)) => copied,
            };
            let mut stored = 0;
            while stored < copied {
                match self.write_chunk(&fs, &mut cache, offset + written, &chunk[stored..copied]) {
                    Ok(length) => { stored += length; written += length; }
                    Err(error) if written == 0 => return Err(error),
                    Err(_) => return Ok(written),
                }
            }
            if copied < chunk.len() { break; }
        }
        Ok(written)
    }
    fn readdir_at(&self, offset: usize, visitor: &mut dyn DirentVisitor) -> Result<usize> {
        let fs = self.filesystem()?;
        let entries = self.entries(&fs)?;
        let mut current = offset;
        for entry in entries.iter() {
            // An entry keeps its position when others come and go.
            let next = usize::try_from(entry.offset + 1).map_err(|_| errno!(EOVERFLOW))?;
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
    fn size(&self) -> usize { usize::try_from(self.attributes.lock().size).unwrap_or(usize::MAX) }
    fn resize(&self, _dentry: &Dentry, size: usize) -> Result<()> {
        if self.type_() == InodeType::Dir { return Err(errno!(EISDIR)); }
        let file = self.file.as_ref().ok_or_else(|| errno!(EINVAL))?;
        let fs = self.filesystem()?;
        if !fs.is_writable() { return Err(errno!(EROFS)); }
        let mut cache = file.cache.write();
        let old_size = self.size();
        if size >= old_size { return self.grow(&fs, &mut cache, size); }
        // A refusal must not disturb processes that map the file.
        fs.check_resize(self, size as u64)?;
        // Faults do not take the lock. The cache shrinks first, and so waits
        // for those that still read blocks that another file can soon own.
        // The last page stays cached with zeroes after the new end.
        cache.resize(size, old_size)?;
        let result = fs.resize_file(self, size as u64);
        if self.size() == old_size {
            cache.resize(old_size, size)?;
            cache.invalidate_range(size..old_size)?;
        } else {
            cache.flush_range(size..cache.size())?;
        }
        result
    }
    fn fallocate(&self, mode: FallocMode, offset: usize, len: usize) -> Result<()> {
        if self.type_() == InodeType::Dir { return Err(errno!(EISDIR)); }
        let file = self.file.as_ref().ok_or_else(|| errno!(EINVAL))?;
        let fs = self.filesystem()?;
        if !fs.is_writable() { return Err(errno!(EROFS)); }
        let (punches, allocates, keeps_size) = match mode {
            FallocMode::Allocate => (false, true, false),
            FallocMode::AllocateKeepSize => (false, true, true),
            FallocMode::PunchHoleKeepSize => (true, false, true),
            FallocMode::ZeroRange => (true, true, false),
            FallocMode::ZeroRangeKeepSize => (true, true, true),
            _ => return Err(errno!(EOPNOTSUPP, "xfs cannot move or unshare blocks")),
        };
        let end = offset.checked_add(len).ok_or_else(|| errno!(EFBIG))?;
        let mut cache = file.cache.write();
        let grows = !keeps_size && end > self.size();
        if punches {
            let result = fs.punch_file(self, offset as u64, len as u64);
            // A failed call can have cleared a part of the range.
            let stale = offset..end.min(cache.size());
            let evicted = if stale.is_empty() { Ok(()) } else { cache.invalidate_range(stale) };
            result.and(evicted)?;
        }
        // Check the new size first, as its refusal would leave the new blocks behind.
        // A punch can free old blocks that a refusal would be about.
        if grows { fs.check_resize(self, end as u64)?; }
        if allocates { fs.preallocate_file(self, offset as u64, len as u64)?; }
        if grows { self.grow(&fs, &mut cache, end) } else { Ok(()) }
    }
    fn mapped_extents(&self, range: Range<u64>, limit: usize) -> Result<Vec<MappedExtent>> {
        let file = self.file.as_ref().ok_or_else(|| errno!(EOPNOTSUPP))?;
        self.filesystem()?.mapped_extents(range, limit, || file.backend.mapping.read().clone())
    }
    fn clone_contents(&self, dentry: &Dentry, source: &Arc<dyn Inode>) -> Result<()> {
        let source = source.downcast_ref::<Self>().ok_or_else(|| errno!(EXDEV))?;
        let file = self.file.as_ref().ok_or_else(|| errno!(EINVAL))?;
        let fs = self.filesystem()?;
        if !fs.is_writable() { return Err(errno!(EROFS)); }
        if !fs.check_clone(source, self)? { return Ok(()); }
        clear_file_priv(dentry)?;
        let mut cache = file.cache.write();
        let old_size = self.size();
        let result = fs.clone_file(source, self);
        // A failed call can have replaced a part of the contents.
        let refreshed = if cache.size() > 0 { cache.invalidate_range(0..cache.size()) } else { Ok(()) };
        let size = self.size();
        let grown = if size > old_size { cache.resize(size, old_size.next_multiple_of(PAGE_SIZE).min(size)) } else { Ok(()) };
        result.and(refreshed).and(grown)
    }
    fn create(&self, dentry: &Dentry, name: &str, type_: InodeType, mode: InodeMode) -> Result<Arc<dyn Inode>> {
        self.create_bytes(dentry, name.as_bytes(), type_, mode)
    }
    fn create_bytes(&self, _dentry: &Dentry, name: &[u8], type_: InodeType, mode: InodeMode) -> Result<Arc<dyn Inode>> {
        let kind = match type_ {
            InodeType::File => NewKind::Regular,
            InodeType::Dir => NewKind::Directory,
            InodeType::Socket => NewKind::Socket,
            InodeType::NamedPipe => NewKind::Fifo,
            _ => return Err(errno!(EINVAL, "the file needs a target or a device number")),
        };
        self.create_kind(name, type_, kind, mode, Default::default())
    }
    fn create_bytes_with_acls(&self, _dentry: &Dentry, name: &[u8], type_: InodeType, mode: InodeMode, access: Option<&PosixAcl>, default: &PosixAcl) -> Option<Result<Arc<dyn Inode>>> {
        Some((|| {
            let kind = match type_ {
                InodeType::File => NewKind::Regular, InodeType::Dir => NewKind::Directory,
                InodeType::Socket => NewKind::Socket, InodeType::NamedPipe => NewKind::Fifo,
                _ => return Err(errno!(EINVAL)),
            };
            let access = access.map(|acl| aster_xfs::encode_posix_acl(&acl.encode())).transpose().map_err(|_| errno!(EINVAL))?;
            let default = if type_ == InodeType::Dir { Some(aster_xfs::encode_posix_acl(&default.encode()).map_err(|_| errno!(EINVAL))?) } else { None };
            self.create_kind(name, type_, kind, mode, journal::NewAcls { access: access.as_deref(), default: default.as_deref() })
        })())
    }
    fn create_symlink(&self, dentry: &Dentry, name: &str, target: &str, mode: InodeMode) -> Result<Arc<dyn Inode>> {
        self.create_symlink_bytes(dentry, name.as_bytes(), target.as_bytes(), mode)
    }
    fn create_symlink_bytes(&self, _dentry: &Dentry, name: &[u8], target: &[u8], mode: InodeMode) -> Result<Arc<dyn Inode>> {
        // Linux reads a target of the maximum length but does not create one.
        if target.len() >= aster_xfs::MAX_SYMLINK_BYTES { return Err(errno!(ENAMETOOLONG, "the target does not fit in an xfs symbolic link")); }
        self.create_kind(name, InodeType::SymLink, NewKind::Symlink(target), mode, Default::default())
    }
    fn create_tmpfile(&self, _dentry: &Dentry, _mode: InodeMode, _linkability: HardLinkability) -> Result<Arc<dyn Inode>> { Err(errno!(EROFS)) }
    fn mknod(&self, dentry: &Dentry, name: &str, mode: InodeMode, type_: MknodType) -> Result<Arc<dyn Inode>> {
        self.mknod_bytes(dentry, name.as_bytes(), mode, type_)
    }
    fn mknod_bytes(&self, _dentry: &Dentry, name: &[u8], mode: InodeMode, type_: MknodType) -> Result<Arc<dyn Inode>> {
        let (type_, kind) = match type_ {
            MknodType::NamedPipe => (InodeType::NamedPipe, NewKind::Fifo),
            MknodType::CharDevice(id) => (InodeType::CharDevice, NewKind::CharDevice(Self::raw_device(id)?)),
            MknodType::BlockDevice(id) => (InodeType::BlockDevice, NewKind::BlockDevice(Self::raw_device(id)?)),
        };
        self.create_kind(name, type_, kind, mode, Default::default())
    }
    fn mknod_bytes_with_acl(&self, _dentry: &Dentry, name: &[u8], mode: InodeMode, type_: MknodType, access: Option<&PosixAcl>) -> Option<Result<Arc<dyn Inode>>> {
        Some((|| {
            let (type_, kind) = match type_ {
                MknodType::NamedPipe => (InodeType::NamedPipe, NewKind::Fifo),
                MknodType::CharDevice(id) => (InodeType::CharDevice, NewKind::CharDevice(Self::raw_device(id)?)),
                MknodType::BlockDevice(id) => (InodeType::BlockDevice, NewKind::BlockDevice(Self::raw_device(id)?)),
            };
            let access = access.map(|acl| aster_xfs::encode_posix_acl(&acl.encode())).transpose().map_err(|_| errno!(EINVAL))?;
            self.create_kind(name, type_, kind, mode, journal::NewAcls { access: access.as_deref(), default: None })
        })())
    }
    fn link(&self, dentry: &Dentry, old: &Dentry, name: &str) -> Result<()> { self.link_bytes(dentry, old, name.as_bytes()) }
    fn link_bytes(&self, _dentry: &Dentry, old: &Dentry, name: &[u8]) -> Result<()> {
        let file = old.inode().downcast_ref::<Self>().ok_or_else(|| errno!(EXDEV))?;
        if file.type_() == InodeType::Dir { return Err(errno!(EPERM)); }
        self.filesystem()?.add_name(self, name, file)
    }
    fn rename(&self, old: &Dentry, dir: &Dentry, name: &str, replaced: Option<&Arc<dyn Inode>>, mode: RenameMode) -> Result<()> {
        self.rename_bytes(old, dir, name.as_bytes(), replaced, mode)
    }
    fn rename_bytes(&self, old: &Dentry, dir: &Dentry, name: &[u8], replaced: Option<&Arc<dyn Inode>>, mode: RenameMode) -> Result<()> {
        let fs = self.filesystem()?;
        // The caller checked that nothing has the new name if the mode forbids to replace it.
        if fs.is_writable() && !matches!(mode, RenameMode::Replace | RenameMode::NoReplace) {
            return Err(errno!(EINVAL, "xfs cannot exchange names or leave whiteouts"));
        }
        let file = old.inode().downcast_ref::<Self>().ok_or_else(|| errno!(EXDEV))?;
        let new_directory = dir.inode().downcast_ref::<Self>().ok_or_else(|| errno!(EXDEV))?;
        let replaced = replaced.map(|inode| inode.downcast_ref::<Self>().ok_or_else(|| errno!(EXDEV))).transpose()?;
        if let Some(replaced) = replaced {
            match (file.type_() == InodeType::Dir, replaced.type_() == InodeType::Dir) {
                (true, false) => return Err(errno!(ENOTDIR)),
                (false, true) => return Err(errno!(EISDIR)),
                _ => {}
            }
        }
        fs.rename((self, &old.name_bytes()), file, (new_directory, name), replaced)
    }
    fn access_acl(&self) -> Result<Option<PosixAcl>> { posix_acl::read_stored_acl(self) }
    fn update_access_acl(&self, _dentry: &Dentry, update: AccessAclUpdate) -> Result<()> {
        let fs = self.filesystem()?;
        let change = AttributeChange { permissions: Some(update.mode().bits() & 0o7777), ..Default::default() };
        let namespace = journal::XattrNamespace::Trusted;
        let value = update.value().map(aster_xfs::encode_posix_acl).transpose().map_err(|_| errno!(EINVAL))?;
        fs.set_xattr(self, change, XattrChange { namespace, name: ACCESS_ACL, value: value.as_deref() }, XattrSetFlags::CREATE_OR_REPLACE)
    }
    fn set_xattr(&self, dentry: &Dentry, name: XattrName, value: &mut VmReader, flags: XattrSetFlags) -> Result<()> {
        let fs = self.filesystem()?;
        if !fs.is_writable() { return Err(errno!(EROFS)); }
        if name.full_name() == posix_acl::ACCESS {
            return self.update_access_acl(dentry, AccessAclUpdate::set(posix_acl::read_user_acl(value)?, self.mode()?));
        }
        let is_default_acl = name.full_name() == posix_acl::DEFAULT;
        let (namespace, name) = Self::stored_name(name)?;
        let mut bytes = vec![0; value.remain()];
        value.read_fallible(&mut VmWriter::from(bytes.as_mut_slice()))?;
        if is_default_acl {
            bytes = aster_xfs::encode_posix_acl(&bytes).map_err(|_| errno!(EINVAL))?;
        } else if namespace == journal::XattrNamespace::Trusted && [ACCESS_ACL, DEFAULT_ACL].contains(&name) {
            // A malformed list would make all attributes of the file unreadable.
            aster_xfs::posix_acl(&bytes).map_err(|_| errno!(EINVAL))?;
        }
        fs.set_xattr(self, AttributeChange::default(), XattrChange { namespace, name, value: Some(&bytes) }, flags)
    }
    fn remove_xattr(&self, _dentry: &Dentry, name: XattrName) -> Result<()> {
        let fs = self.filesystem()?;
        let (namespace, name) = Self::stored_name(name)?;
        // Every write to a file asks to remove its capabilities, so this must not wait for the journal.
        if !self.has_xattr(&fs, namespace, name)? { return Err(errno!(ENODATA)); }
        let xattr = XattrChange { namespace, name, value: None };
        fs.set_xattr(self, AttributeChange::default(), xattr, XattrSetFlags::REPLACE_ONLY).map_err(|error| match error.error() {
            // A writer takes `EOPNOTSUPP` to mean that the file has no capabilities.
            Errno::EOPNOTSUPP => errno!(EROFS, "xfs cannot change attributes outside the inode"),
            _ => error,
        })
    }
    fn metadata(&self) -> Result<Metadata> {
        let fs = self.filesystem()?;
        let attributes = *self.attributes.lock();
        Ok(Metadata {
            ino: self.raw.number, size: usize::try_from(attributes.size).unwrap_or(usize::MAX), optimal_block_size: fs.block_size(),
            nr_sectors_allocated: attributes.blocks.saturating_mul((fs.block_size() / 512) as u64) as usize,
            last_access_at: attributes.atime, last_modify_at: attributes.mtime, last_meta_change_at: attributes.ctime,
            type_: self.type_(), mode: InodeMode::from_bits_truncate(attributes.mode), nr_hard_links: attributes.links as usize,
            uid: Uid::new(attributes.uid), gid: Gid::new(attributes.gid), container_dev_id: fs.device().id(),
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
        self.change_attributes(AttributeChange { permissions: Some(mode.bits() & 0o7777), ..Default::default() })
    }
    fn owner(&self) -> Result<Uid> { Ok(Uid::new(self.attributes.lock().uid)) }
    fn set_owner(&self, dentry: &Dentry, uid: Uid) -> Result<()> { self.set_ownership(dentry, Some(uid), None, None) }
    fn group(&self) -> Result<Gid> { Ok(Gid::new(self.attributes.lock().gid)) }
    fn set_group(&self, dentry: &Dentry, gid: Gid) -> Result<()> { self.set_ownership(dentry, None, Some(gid), None) }
    fn set_ownership(
        &self,
        _dentry: &Dentry,
        uid: Option<Uid>,
        gid: Option<Gid>,
        mode: Option<InodeMode>,
    ) -> Result<()> {
        let fs = self.filesystem()?;
        let change = AttributeChange {
            permissions: mode.map(|mode| mode.bits() & 0o7777),
            uid: uid.map(u32::from), gid: gid.map(u32::from), ..Default::default()
        };
        // A new owner must not keep the capabilities of a program.
        let (namespace, name) = (journal::XattrNamespace::Security, b"capability");
        if self.type_() == InodeType::Dir { return fs.set_attributes(self, change); }
        fs.set_xattr(self, change, XattrChange { namespace, name, value: None }, XattrSetFlags::CREATE_OR_REPLACE)
    }
    fn set_times(&self, _dentry: &Dentry, atime: Option<FileTime>, mtime: Option<FileTime>, ctime: FileTime) -> Result<()> {
        self.change_attributes(AttributeChange {
            atime: atime.map(Self::timestamp), mtime: mtime.map(Self::timestamp), ctime: Some(Self::timestamp(ctime)),
            ..Default::default()
        })
    }
    fn atime(&self) -> FileTime { self.attributes.lock().atime }
    fn set_atime(&self, _dentry: &Dentry, time: FileTime) -> Result<()> {
        self.change_attributes(AttributeChange { atime: Some(Self::timestamp(time)), ..Default::default() })
    }
    fn mtime(&self) -> FileTime { self.attributes.lock().mtime }
    fn set_mtime(&self, _dentry: &Dentry, time: FileTime) -> Result<()> {
        self.change_attributes(AttributeChange { mtime: Some(Self::timestamp(time)), ..Default::default() })
    }
    fn ctime(&self) -> FileTime { self.attributes.lock().ctime }
    fn set_ctime(&self, _dentry: &Dentry, time: FileTime) -> Result<()> {
        self.change_attributes(AttributeChange { ctime: Some(Self::timestamp(time)), ..Default::default() })
    }
    fn open(
        &self,
        _dentry: &Dentry,
        access_mode: AccessMode,
        _status_flags: StatusFlags,
    ) -> Option<Result<Box<dyn PerOpenFileOps>>> {
        if self.type_().is_regular_file() && access_mode.is_writable() && !self.filesystem().is_ok_and(|fs| fs.is_writable()) {
            return Some(Err(errno!(EROFS, "xfs is mounted read-only")));
        }
        None
    }
    fn supports_shared_writable_mapping(&self) -> bool { false }
    fn sync(&self, _mode: SyncMode) -> Result<()> { self.filesystem()?.check_running() }
    fn seek_data(&self, offset: usize) -> Result<usize> { self.seek_extent(offset, PageCacheSeek::Data) }
    fn seek_hole(&self, offset: usize) -> Result<usize> { self.seek_extent(offset, PageCacheSeek::Hole) }
    fn page_cache(&self) -> Option<Arc<Vmo>> { self.file.as_ref().map(|file| file.vmo.clone()) }
    fn lookup(&self, name: &str) -> Result<Arc<dyn Inode>> { self.lookup_bytes(name.as_bytes()) }
    fn lookup_bytes(&self, name: &[u8]) -> Result<Arc<dyn Inode>> {
        if self.type_() != InodeType::Dir { return Err(errno!(ENOTDIR)); }
        let fs = self.filesystem()?;
        let entries = self.entries(&fs)?;
        let child = entries.iter().find(|entry| entry.name == name).ok_or_else(|| errno!(ENOENT))?;
        Self::load(&fs, child.inode)
    }
    fn unlink(&self, child: &Dentry) -> Result<()> { self.remove_child(child, false) }
    fn rmdir(&self, child: &Dentry) -> Result<()> { self.remove_child(child, true) }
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
    fn xfs_failed_chown_preserves_set_id_and_ctime() {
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
        let crc = aster_xfs::crc32c(0, &superblock);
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
        let crc = aster_xfs::crc32c(0, &raw);
        raw[100..104].copy_from_slice(&crc.to_le_bytes());
        let raw = superblock.read_inode(&SetIdInode(raw), 8).unwrap();
        let inode = Arc::new(XfsInode::new(Weak::new(), raw));
        let dentry = Dentry::new_root(inode.clone());
        let ctime = inode.ctime();
        let cleared_mode = Some(InodeMode::from_bits_truncate(0o755));
        for (uid, gid) in [(Some(Uid::new(1)), None), (None, Some(Gid::new(1)))] {
            let result = inode.set_ownership(&dentry, uid, gid, cleared_mode);
            assert_eq!(result.unwrap_err().error(), Errno::EIO);
            assert_eq!(inode.mode().unwrap().bits(), 0o4755);
            assert_eq!(inode.ctime(), ctime);
        }
    }
}
