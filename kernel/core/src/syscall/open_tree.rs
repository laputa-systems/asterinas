// SPDX-License-Identifier: MPL-2.0

use super::{SyscallReturn, constants::MAX_FILENAME_LEN};
use crate::{
    fs::{
        file::{DetachedMountFile, FileLike, file_table::{FdFlags, FileTableInsert, RawFileDesc}},
        vfs::path::{EmptyPathStr, FsPath},
    },
    prelude::*,
};

pub(super) fn sys_open_tree(dirfd: RawFileDesc, path_addr: Vaddr, flags: u32, ctx: &Context) -> Result<SyscallReturn> {
    const OPEN_TREE_CLONE: u32 = 1;
    const OPEN_TREE_CLOEXEC: u32 = 0x80000;
    const AT_SYMLINK_NOFOLLOW: u32 = 0x100;
    const AT_NO_AUTOMOUNT: u32 = 0x800;
    const AT_EMPTY_PATH: u32 = 0x1000;
    const AT_RECURSIVE: u32 = 0x8000;
    const KNOWN_FLAGS: u32 = OPEN_TREE_CLONE | OPEN_TREE_CLOEXEC | AT_SYMLINK_NOFOLLOW | AT_NO_AUTOMOUNT | AT_EMPTY_PATH | AT_RECURSIVE;
    if flags & !KNOWN_FLAGS != 0 { return Err(errno!(EINVAL, "unknown open_tree flags")); }
    if flags & AT_RECURSIVE != 0 {
        if flags & OPEN_TREE_CLONE == 0 { return Err(errno!(EINVAL, "recursive open_tree requires clone")); }
        return Err(errno!(EOPNOTSUPP, "recursive open_tree is unsupported"));
    }
    if flags & OPEN_TREE_CLONE == 0 && flags & AT_EMPTY_PATH != 0 {
        let path = ctx.user_space().read_cstring(path_addr, MAX_FILENAME_LEN)?;
        if path.is_empty() { return Err(errno!(EOPNOTSUPP, "empty-path open_tree without clone is unsupported")); }
    }
    if flags & OPEN_TREE_CLONE == 0 {
        let nofollow = if flags & AT_SYMLINK_NOFOLLOW != 0 { 1 << 17 } else { 0 };
        return super::open::sys_openat(dirfd, path_addr, (1 << 21) | nofollow | (flags & OPEN_TREE_CLOEXEC), 0, ctx);
    }
    super::mount::check_mount_api_capability(ctx)?;
    let path = ctx.user_space().read_cstring(path_addr, MAX_FILENAME_LEN)?;
    let fs_path = FsPath::from_fd_at_bytes(dirfd, path.to_bytes(), EmptyPathStr::AllowIfFlag(flags))?;
    let fs_ref = ctx.thread_local.borrow_fs();
    let resolver = fs_ref.resolver().read();
    let path = if flags & AT_SYMLINK_NOFOLLOW != 0 { resolver.lookup_no_follow(&fs_path)? } else { resolver.lookup(&fs_path)? };
    let mount = path.clone_detached_mount(ctx)?;
    let file = Arc::new(DetachedMountFile::new(mount)) as Arc<dyn FileLike>;
    let fd_flags = if flags & OPEN_TREE_CLOEXEC != 0 { FdFlags::CLOEXEC } else { FdFlags::empty() };
    let file_table = ctx.thread_local.borrow_file_table();
    let fd = file_table.lock_and_insert(file, fd_flags)?;
    Ok(SyscallReturn::Return(fd.into()))
}
