// SPDX-License-Identifier: MPL-2.0

use aster_block::{BlockDevice, access::{BlockAccess, BlockAccessGuard}, bio::BioStatus};
use aster_xfs::{BlockReader, Superblock};

use super::{device::DeviceReader, inode::XfsInode};
use crate::{
    fs::{utils::NAME_MAX, vfs::{file_system::{FileSystem, FsEventSubscriberStats, FsFlags, SuperBlock}, inode::Inode}},
    prelude::*,
};

pub(super) struct Xfs {
    device: Arc<dyn BlockDevice>,
    superblock: Superblock,
    root: Arc<XfsInode>,
    events: FsEventSubscriberStats,
    _access: BlockAccessGuard,
}

impl Xfs {
    pub(super) fn open(device: Arc<dyn BlockDevice>, flags: FsFlags) -> Result<Arc<Self>> {
        let access = BlockAccessGuard::acquire(device.as_ref(), BlockAccess::Shared)?;
        let reader = DeviceReader(device.clone());
        let first = reader.read_at(0, 512).ok_or_else(|| errno!(EIO, "failed to read xfs superblock"))?;
        if first.get(..4) != Some(b"XFSB") { return Err(errno!(EINVAL, "invalid xfs magic")); }
        let sector = first.get(102..104).ok_or_else(|| errno!(EUCLEAN, "invalid xfs superblock"))?;
        let sector_size = usize::from(u16::from_be_bytes([sector[0], sector[1]]));
        if !(512..=32768).contains(&sector_size) || !sector_size.is_power_of_two() { return Err(errno!(EUCLEAN, "invalid xfs sector size")); }
        let raw = reader.read_at(0, sector_size).ok_or_else(|| errno!(EIO, "failed to read xfs superblock"))?;
        let superblock = Superblock::decode(&raw, aster_xfs::MountMode::ReadOnly).map_err(format_error)?;
        for agno in 0..superblock.ag_count() {
            let base = u64::from(agno) * u64::from(superblock.ag_blocks()) * u64::from(superblock.block_size());
            let sector = u64::from(superblock.sector_size());
            let agf = reader.read_at(base + sector, sector_size).ok_or_else(|| errno!(EIO, "failed to read xfs agf"))?;
            let agi = reader.read_at(base + 2 * sector, sector_size).ok_or_else(|| errno!(EIO, "failed to read xfs agi"))?;
            let agfl = reader.read_at(base + 3 * sector, sector_size).ok_or_else(|| errno!(EIO, "failed to read xfs agfl"))?;
            superblock.validate_ag(agno, &agf, &agi, &agfl).map_err(|_| errno!(EIO, "invalid xfs allocation group header"))?;
        }
        if !flags.contains(FsFlags::RDONLY) { return Err(errno!(EROFS, "xfs mounts are read-only")); }
        superblock.check_clean_log(&reader).map_err(format_error)?;
        let root = superblock.read_root(&reader).map_err(format_error)?;
        Ok(Arc::new_cyclic(|weak| Self {
            root: Arc::new(XfsInode::new(weak.clone(), root)),
            device, superblock, events: FsEventSubscriberStats::new(), _access: access,
        }))
    }

    pub(super) fn device(&self) -> &Arc<dyn BlockDevice> { &self.device }
    pub(super) fn reader(&self) -> DeviceReader { DeviceReader(self.device.clone()) }
    pub(super) fn format(&self) -> &Superblock { &self.superblock }
    pub(super) fn block_size(&self) -> usize { self.superblock.block_size() as usize }
}

fn format_error(error: aster_xfs::Error) -> Error {
    match error {
        aster_xfs::Error::Io => errno!(EIO, "failed to read xfs metadata"),
        aster_xfs::Error::BadMagic => errno!(EINVAL, "invalid xfs magic"),
        aster_xfs::Error::Corrupt => errno!(EUCLEAN, "invalid xfs metadata"),
        aster_xfs::Error::NeedsRepair => errno!(EUCLEAN, "xfs filesystem requires repair"),
        aster_xfs::Error::Unsupported => errno!(EINVAL, "unsupported xfs feature"),
        aster_xfs::Error::NeedsRecovery => errno!(EINVAL, "xfs log requires recovery"),
    }
}

impl FileSystem for Xfs {
    fn name(&self) -> &'static str { "xfs" }
    fn sync(&self) -> Result<()> {
        if self.device.sync()? != BioStatus::Complete { return Err(errno!(EIO, "failed to flush block device")); }
        Ok(())
    }
    fn root_inode(&self) -> Arc<dyn Inode> { self.root.clone() }
    fn sb(&self) -> SuperBlock {
        SuperBlock {
            magic: u64::from(aster_xfs::MAGIC), bsize: self.block_size(), blocks: self.superblock.data_blocks() as usize,
            bfree: self.superblock.free_blocks() as usize, bavail: self.superblock.free_blocks() as usize,
            files: self.superblock.inode_count() as usize, ffree: self.superblock.free_inodes() as usize,
            fsid: 0, namelen: NAME_MAX, frsize: self.block_size(), flags: 0, container_dev_id: self.device.id(),
        }
    }
    fn max_name_len(&self) -> usize { NAME_MAX }
    fn flags(&self) -> FsFlags { FsFlags::RDONLY }
    fn fs_event_subscriber_stats(&self) -> &FsEventSubscriberStats { &self.events }
}
