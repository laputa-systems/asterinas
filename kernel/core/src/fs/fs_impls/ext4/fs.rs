// SPDX-License-Identifier: MPL-2.0

//! Filesystem-level state and VFS `FileSystem` implementation for ext4.

use aster_block::{
    BlockDevice,
    access::{BlockAccess, BlockAccessGuard},
    bio::BioStatus,
};
use aster_ext4::{
    MAGIC as EXT4_MAGIC, check_writable_feature_policy,
    reader::{ROOT_INO, extent_tree_from, geometry_from, read_inode_from, read_inode_with_checksum_from},
};

pub(super) const EXPERIMENTAL_JOURNAL_BLOCKS: usize = 8;

use super::{device::DeviceReader, inode::Ext4Inode};
use crate::{
    fs::{
        file::InodeType,
        utils::NAME_MAX,
        vfs::{
            file_system::{FileSystem, FsEventSubscriberStats, FsFlags, SuperBlock},
            inode::Inode,
        },
    },
    prelude::*,
};

pub(super) struct Ext4 {
    device: Arc<dyn BlockDevice>,
    reader: Arc<DeviceReader>,
    info: aster_ext4::Info,
    geometry: aster_ext4::reader::Geometry,
    flags: FsFlags,
    writable: bool,
    journal_start: u64,
    fs_event_subscriber_stats: FsEventSubscriberStats,
    root_inode: Arc<Ext4Inode>,
    _block_access: BlockAccessGuard,
}

impl Ext4 {
    pub(super) fn open(
        device: Arc<dyn BlockDevice>,
        flags: FsFlags,
        _data: Option<&str>,
    ) -> Result<Arc<Self>> {
        let experimental = cfg!(feature = "ext4_rw_experimental");
        let writable = experimental && !flags.contains(FsFlags::RDONLY);
        let access = if experimental {
            BlockAccess::Exclusive
        } else {
            BlockAccess::Shared
        };
        let block_access = BlockAccessGuard::acquire(device.as_ref(), access)?;
        let reader = Arc::new(DeviceReader::new(device.clone()));
        let info = analyze_device(&reader)?;
        let geometry = geometry_from(reader.as_ref()).map_err(|error| {
            error!("ext4: invalid geometry: {:?}", error);
            errno!(EINVAL, "invalid ext4 geometry")
        })?;
        let block_size = geometry.block_size;
        if !matches!(block_size, 1024 | 2048 | 4096) {
            return Err(errno!(EINVAL, "unsupported ext4 block size"));
        }
        let raw_root = read_inode_with_checksum_from(
            reader.as_ref(), &geometry, ROOT_INO, info.metadata_checksum_seed,
        )
            .map_err(|_| errno!(EINVAL, "invalid ext4 root inode"))?;
        if !matches!(InodeType::from_raw_mode(raw_root.mode), Ok(InodeType::Dir))
            || raw_root.links == 0
            || raw_root.size == 0
        {
            return Err(errno!(EINVAL, "invalid ext4 root directory"));
        }
        let journal_start = if writable {
            check_writable_feature_policy(&info)
                .map_err(|_| errno!(EOPNOTSUPP, "unsupported experimental ext4 writable features"))?;
            let journal_inode = read_inode_from(reader.as_ref(), &geometry, info.journal_inum)
                .map_err(|_| errno!(EINVAL, "cannot read ext4 journal inode"))?;
            let extents = extent_tree_from(reader.as_ref(), &geometry, &journal_inode)
                .map_err(|_| errno!(EINVAL, "cannot read ext4 journal extents"))?;
            let first = extents.first().filter(|extent| {
                extent.logical_block == 0 && !extent.unwritten
                    && usize::from(extent.len) >= EXPERIMENTAL_JOURNAL_BLOCKS
            }).ok_or_else(|| errno!(EINVAL, "ext4 journal prefix is not contiguous"))?;
            first
                .physical_block
                .checked_mul(block_size as u64)
                .ok_or_else(|| errno!(EINVAL, "ext4 journal offset overflow"))?
        } else {
            0
        };

        Ok(Arc::new_cyclic(|fs| Self {
            device,
            reader,
            info,
            geometry,
            flags: if writable {
                FsFlags::empty()
            } else {
                FsFlags::RDONLY
            },
            writable,
            journal_start,
            fs_event_subscriber_stats: FsEventSubscriberStats::new(),
            root_inode: Arc::new(Ext4Inode::from_raw(fs.clone(), raw_root)),
            _block_access: block_access,
        }))
    }

    pub(super) fn reader(&self) -> &Arc<DeviceReader> {
        &self.reader
    }

    pub(super) fn geometry(&self) -> &aster_ext4::reader::Geometry {
        &self.geometry
    }

    pub(super) fn device(&self) -> &Arc<dyn BlockDevice> {
        &self.device
    }

    pub(super) fn writable(&self) -> bool {
        self.writable
    }

    pub(super) fn metadata_checksum_seed(&self) -> Option<u32> {
        self.info.metadata_checksum_seed
    }

    pub(super) fn journal_start(&self) -> u64 {
        self.journal_start
    }
}

fn analyze_device(reader: &DeviceReader) -> Result<aster_ext4::Info> {
    let info = match aster_ext4::analyze_from(reader) {
        Err(aster_ext4::Error::NeedsRecovery) if cfg!(feature = "ext4_rw_experimental") => {
            reader.recover()?;
            aster_ext4::analyze_from(reader)
        }
        other => other,
    };
    info.map_err(|error| {
        match error {
            aster_ext4::Error::NeedsRecovery | aster_ext4::Error::Unclean => {
                errno!(EINVAL, "ext4 image needs journal recovery")
            }
            aster_ext4::Error::UnsupportedFeature(_) => {
                errno!(EINVAL, "unsupported ext4 incompatible features")
            }
            _ => errno!(EINVAL, "invalid ext4 superblock"),
        }
    })
}

impl FileSystem for Ext4 {
    fn name(&self) -> &'static str {
        "ext4"
    }

    fn sync(&self) -> Result<()> {
        if self.device.sync()? != BioStatus::Complete {
            return Err(errno!(EIO, "failed to flush block device"));
        }
        Ok(())
    }

    fn root_inode(&self) -> Arc<dyn Inode> {
        self.root_inode.clone()
    }

    fn sb(&self) -> SuperBlock {
        let info = &self.info;
        SuperBlock {
            magic: EXT4_MAGIC as u64,
            bsize: info.block_size,
            blocks: info.blocks_count as usize,
            bfree: info.free_blocks_count as usize,
            bavail: info
                .free_blocks_count
                .saturating_sub(info.reserved_blocks_count) as usize,
            files: info.inodes_count as usize,
            ffree: info.free_inodes_count as usize,
            fsid: 0,
            namelen: NAME_MAX,
            frsize: info.block_size,
            flags: 0,
            container_dev_id: self.device.id(),
        }
    }

    fn max_name_len(&self) -> usize {
        NAME_MAX
    }

    fn flags(&self) -> FsFlags {
        self.flags
    }

    fn fs_event_subscriber_stats(&self) -> &FsEventSubscriberStats {
        &self.fs_event_subscriber_stats
    }
}
