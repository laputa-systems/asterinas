// SPDX-License-Identifier: MPL-2.0

use super::fs::Xfs;
use crate::{
    fs::{
        file::{InodeMode, InodeType, StatusFlags},
        utils::DirentVisitor,
        vfs::{file_system::FileSystem, inode::{Extension, FileOps, Inode, Metadata}, path::Dentry},
    },
    prelude::*,
    process::{Gid, Uid},
    time::FileTime,
};

pub(super) struct XfsInode {
    fs: Weak<Xfs>,
    raw: aster_xfs::Inode,
    extension: Extension,
}

impl XfsInode {
    pub(super) fn new(fs: Weak<Xfs>, raw: aster_xfs::Inode) -> Self {
        Self { fs, raw, extension: Extension::new() }
    }

    fn filesystem(&self) -> Result<Arc<Xfs>> {
        self.fs.upgrade().ok_or_else(|| errno!(EIO, "xfs filesystem is gone"))
    }

    fn file_time(time: aster_xfs::Timestamp) -> FileTime {
        FileTime::new(time.seconds, time.nanoseconds as _)
    }
}

impl FileOps for XfsInode {
    fn read_at(&self, _offset: usize, _writer: &mut VmWriter, _flags: StatusFlags) -> Result<usize> {
        Err(errno!(EOPNOTSUPP, "xfs file reads are unsupported"))
    }
    fn write_at(&self, _offset: usize, _reader: &mut VmReader, _flags: StatusFlags) -> Result<usize> {
        Err(errno!(EROFS, "xfs mounts are read-only"))
    }
    fn readdir_at(&self, _offset: usize, _visitor: &mut dyn DirentVisitor) -> Result<usize> {
        Err(errno!(EOPNOTSUPP, "xfs directory reads are unsupported"))
    }
}

impl Inode for XfsInode {
    fn size(&self) -> usize { usize::try_from(self.raw.size).unwrap_or(usize::MAX) }
    fn resize(&self, _dentry: &Dentry, _size: usize) -> Result<()> { Err(errno!(EROFS, "xfs mounts are read-only")) }
    fn metadata(&self) -> Result<Metadata> {
        let fs = self.filesystem()?;
        Ok(Metadata {
            ino: self.raw.number, size: self.size(), optimal_block_size: fs.block_size(),
            nr_sectors_allocated: self.raw.blocks.saturating_mul((fs.block_size() / 512) as u64) as usize,
            last_access_at: self.atime(), last_modify_at: self.mtime(), last_meta_change_at: self.ctime(),
            type_: InodeType::Dir, mode: self.mode()?, nr_hard_links: self.raw.links as usize,
            uid: self.owner()?, gid: self.group()?, container_dev_id: fs.device().id(), self_dev_id: None, birth_at: None,
        })
    }
    fn ino(&self) -> u64 { self.raw.number }
    fn type_(&self) -> InodeType { InodeType::Dir }
    fn mode(&self) -> Result<InodeMode> { Ok(InodeMode::from_bits_truncate(self.raw.mode)) }
    fn set_mode(&self, _dentry: &Dentry, _mode: InodeMode) -> Result<()> { Err(errno!(EROFS, "xfs mounts are read-only")) }
    fn owner(&self) -> Result<Uid> { Ok(Uid::new(self.raw.uid)) }
    fn set_owner(&self, _dentry: &Dentry, _uid: Uid) -> Result<()> { Err(errno!(EROFS, "xfs mounts are read-only")) }
    fn group(&self) -> Result<Gid> { Ok(Gid::new(self.raw.gid)) }
    fn set_group(&self, _dentry: &Dentry, _gid: Gid) -> Result<()> { Err(errno!(EROFS, "xfs mounts are read-only")) }
    fn atime(&self) -> FileTime { Self::file_time(self.raw.atime) }
    fn set_atime(&self, _dentry: &Dentry, _time: FileTime) {}
    fn mtime(&self) -> FileTime { Self::file_time(self.raw.mtime) }
    fn set_mtime(&self, _dentry: &Dentry, _time: FileTime) {}
    fn ctime(&self) -> FileTime { Self::file_time(self.raw.ctime) }
    fn set_ctime(&self, _dentry: &Dentry, _time: FileTime) {}
    fn lookup(&self, _name: &str) -> Result<Arc<dyn Inode>> { Err(errno!(EOPNOTSUPP, "xfs directory lookup is unsupported")) }
    fn fs(&self) -> Arc<dyn FileSystem> { self.filesystem().expect("xfs inode outlives its filesystem") }
    fn extension(&self) -> &Extension { &self.extension }
}
