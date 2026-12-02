// SPDX-License-Identifier: MPL-2.0

use super::{SyscallReturn, constants::MAX_FILENAME_LEN};
use crate::{
    fs::{file::file_table::RawFileDesc, vfs::path::Path},
    prelude::*,
    util::CopyCompat,
};

#[repr(C)]
#[derive(Clone, Copy, Pod)]
struct MountAttr {
    attr_set: u64,
    attr_clr: u64,
    propagation: u64,
    userns_fd: u64,
}

pub(super) fn sys_mount_setattr(dirfd: RawFileDesc, path_addr: Vaddr, flags: u32, attr_addr: Vaddr, size: usize, ctx: &Context) -> Result<SyscallReturn> {
    const AT_EMPTY_PATH: u32 = 0x1000;
    const MOUNT_ATTR_RDONLY: u64 = 1;
    if flags != AT_EMPTY_PATH { return Err(errno!(EOPNOTSUPP, "unsupported mount_setattr flags")); }
    if size < size_of::<MountAttr>() { return Err(errno!(EINVAL, "mount_attr is too small")); }
    if size > PAGE_SIZE { return Err(errno!(E2BIG, "mount_attr is too large")); }
    super::mount::check_mount_api_capability(ctx)?;
    let attr = ctx.user_space().read_val_compat::<MountAttr>(attr_addr, size)?;
    if (attr.attr_set | attr.attr_clr) & !MOUNT_ATTR_RDONLY != 0 || attr.propagation != 0 || attr.userns_fd != 0 {
        return Err(errno!(EOPNOTSUPP, "unsupported mount attributes"));
    }
    let path = ctx.user_space().read_cstring(path_addr, MAX_FILENAME_LEN)?;
    if !path.is_empty() { return Err(errno!(EOPNOTSUPP, "mount_setattr requires an empty path")); }
    let mount = super::move_mount::get_detached_mount(dirfd, ctx)?;
    if attr.attr_set & MOUNT_ATTR_RDONLY != 0 {
        Path::new_root(mount).set_mount_readonly(true, ctx)?;
    } else if attr.attr_clr & MOUNT_ATTR_RDONLY != 0 {
        Path::new_root(mount).set_mount_readonly(false, ctx)?;
    }
    Ok(SyscallReturn::Return(0))
}
