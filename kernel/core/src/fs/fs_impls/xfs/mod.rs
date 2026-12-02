// SPDX-License-Identifier: MPL-2.0

use aster_systree::SysNode;
use device_id::DeviceId;

use self::fs::Xfs;
use crate::{
    fs::vfs::{
        file_system::FileSystem,
        registry::{FsCache, FsCreationCtx, FsProperties, FsType},
    },
    prelude::*,
};

mod device;
mod fs;
mod inode;

pub(crate) fn init() {
    crate::fs::vfs::registry::register(&XFS_TYPE).unwrap();
}

pub(in crate::fs) struct XfsType {
    cache: FsCache<DeviceId>,
}

pub(in crate::fs) static XFS_TYPE: XfsType = XfsType { cache: FsCache::new() };

impl FsType for XfsType {
    type Key = DeviceId;

    fn name(&self) -> &'static str { "xfs" }
    fn properties(&self) -> FsProperties { FsProperties::NEED_DISK }

    fn create(&self, ctx: &mut FsCreationCtx) -> Result<Arc<dyn FileSystem>> {
        Xfs::open(ctx.resolve_block_device()?.clone(), ctx.flags()).map(|fs| fs as Arc<dyn FileSystem>)
    }

    fn obtain_key_and_cache(&self, ctx: &mut FsCreationCtx) -> Option<(DeviceId, &FsCache<DeviceId>)> {
        Some((ctx.resolve_block_device().ok()?.id(), &self.cache))
    }

    fn sysnode(&self) -> Option<Arc<dyn SysNode>> { None }
}
