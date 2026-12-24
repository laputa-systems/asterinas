// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    fs,
    fs::{
        file::{
            AccessMode, CreationFlags, FileLike, InodeHandle, InodeMode, InodeType, OpenArgs,
            StatusFlags,
            file_table::{FdFlags, FileTableInsert, RawFileDesc},
        },
        vfs::{
            inode::HardLinkability,
            path::{
                AT_FDCWD, EmptyPathStr, FsPath, LookupResult, OpenResolveFlags, PathResolver,
                Path, path_lookup_read_lock,
            },
        },
    },
    prelude::*,
    syscall::constants::MAX_FILENAME_LEN,
    util::CopyCompat,
};

pub(super) fn sys_openat(
    dirfd: RawFileDesc,
    path_addr: Vaddr,
    flags: u32,
    mode: u16,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let path = ctx.user_space().read_cstring(path_addr, MAX_FILENAME_LEN)?;
    debug!(
        "dirfd = {}, path = {:?}, flags = {}, mode = {}",
        dirfd, path, flags, mode
    );
    let file_handle = {
        let fs_path = FsPath::from_fd_at_bytes(dirfd, path.to_bytes(), EmptyPathStr::Reject)?;

        let fs_ref = ctx.thread_local.borrow_fs();
        let umask = fs_ref.umask().get();

        let path_resolver = fs_ref.resolver().read();
        do_open(
            &path_resolver,
            dirfd,
            &fs_path,
            OpenArgs::from_flags_and_mode(flags, InodeMode::from_bits_truncate(mode))?,
            OpenResolveFlags::empty(),
            umask,
        )
        .map_err(|err| match err.error() {
            Errno::EINTR => errno!(ERESTARTSYS),
            _ => err,
        })?
    };

    let fd = {
        let file_table = ctx.thread_local.borrow_file_table();
        let fd_flags =
            if CreationFlags::from_bits_truncate(flags).contains(CreationFlags::O_CLOEXEC) {
                FdFlags::CLOEXEC
            } else {
                FdFlags::empty()
            };
        file_table.lock_and_insert(file_handle.clone(), fd_flags)?
    };
    fs::vfs::notify::on_open(file_handle.common());
    Ok(SyscallReturn::Return(fd.into()))
}

pub(super) fn sys_open(
    path_addr: Vaddr,
    flags: u32,
    mode: u16,
    ctx: &Context,
) -> Result<SyscallReturn> {
    sys_openat(AT_FDCWD, path_addr, flags, mode, ctx)
}

pub(super) fn sys_openat2(
    dirfd: RawFileDesc,
    path_addr: Vaddr,
    how_addr: Vaddr,
    size: usize,
    ctx: &Context,
) -> Result<SyscallReturn> {
    if size < size_of::<OpenHow>() {
        return Err(errno!(EINVAL, "open_how is too small"));
    }
    if size > PAGE_SIZE {
        return Err(errno!(E2BIG, "open_how is too large"));
    }

    let how = ctx.user_space().read_val_compat::<OpenHow>(how_addr, size)?;
    if how.flags > u32::MAX as u64 {
        return Err(errno!(EINVAL, "open flags contain unsupported bits"));
    }
    let flags = how.flags as u32;
    if flags & !OPENAT2_SUPPORTED_FLAGS != 0 {
        return Err(errno!(EINVAL, "open flags contain unsupported bits"));
    }
    if flags & StatusFlags::O_PATH.bits() != 0 && flags & !OPENAT2_PATH_FLAGS != 0 {
        return Err(errno!(EINVAL, "O_PATH is combined with unsupported flags"));
    }
    let Some(resolve) = OpenResolveFlags::from_bits(how.resolve) else {
        return Err(errno!(EINVAL, "resolve flags contain unsupported bits"));
    };
    if resolve.contains(OpenResolveFlags::BENEATH | OpenResolveFlags::IN_ROOT) {
        return Err(errno!(EINVAL, "BENEATH and IN_ROOT cannot be combined"));
    }
    let creates_file = flags & (CreationFlags::O_CREAT.bits() | CreationFlags::O_TMPFILE.bits()) != 0;
    if creates_file {
        if how.mode & !OPENAT2_MODE_MASK != 0 {
            return Err(errno!(EINVAL, "mode contains unsupported bits"));
        }
    } else if how.mode != 0 {
        return Err(errno!(EINVAL, "mode requires O_CREAT or O_TMPFILE"));
    }

    let path = ctx.user_space().read_cstring(path_addr, MAX_FILENAME_LEN)?;
    debug!("dirfd = {}, path = {:?}, how = {:?}", dirfd, path, how);

    let file_handle = {
        let fs_ref = ctx.thread_local.borrow_fs();
        let path_resolver = fs_ref.resolver().read();
        // Keep path ancestry stable until the file is opened. Directory renames and mount
        // topology changes take the write side of these locks.
        let _path_lookup_guard = path_lookup_read_lock();
        let umask = fs_ref.umask().get();
        let open_args = OpenArgs::from_flags_and_mode(flags, InodeMode::from_bits_truncate(how.mode as u16))?;
        let fs_path = FsPath::from_fd_at_bytes(dirfd, path.to_bytes(), EmptyPathStr::Reject)?;
        do_open(&path_resolver, dirfd, &fs_path, open_args, resolve, umask)
            .map_err(|err| match err.error() {
                Errno::EINTR => Error::new(Errno::ERESTARTSYS),
                _ => err,
            })?
    };

    let fd = {
        let file_table = ctx.thread_local.borrow_file_table();
        let fd_flags = if CreationFlags::from_bits_truncate(flags).contains(CreationFlags::O_CLOEXEC)
        {
            FdFlags::CLOEXEC
        } else {
            FdFlags::empty()
        };
        file_table.lock_and_insert(file_handle.clone(), fd_flags)?
    };
    fs::vfs::notify::on_open(file_handle.common());
    Ok(SyscallReturn::Return(fd.into()))
}

const OPENAT2_SUPPORTED_FLAGS: u32 =
    CreationFlags::all().bits() | StatusFlags::all().bits() | 0b11;
const OPENAT2_PATH_FLAGS: u32 = StatusFlags::O_PATH.bits()
    | CreationFlags::O_DIRECTORY.bits()
    | CreationFlags::O_NOFOLLOW.bits()
    | CreationFlags::O_CLOEXEC.bits();
const OPENAT2_MODE_MASK: u64 = 0o7777;

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

pub(super) fn sys_creat(path_addr: Vaddr, mode: u16, ctx: &Context) -> Result<SyscallReturn> {
    let flags =
        AccessMode::O_WRONLY as u32 | CreationFlags::O_CREAT.bits() | CreationFlags::O_TRUNC.bits();
    sys_openat(AT_FDCWD, path_addr, flags, mode, ctx)
}

/// The number of times one open retries after losing a creation race.
///
/// A file system can refuse to create a name that its own lookup does not find. For example, exFAT
/// compares names case-insensitively on creation only, and a virtiofs server may answer the two
/// requests differently. Retrying never succeeds there, so the open must fail with `EEXIST`.
const MAX_CREATION_RETRIES: usize = 32;

fn do_open(
    path_resolver: &PathResolver,
    dirfd: RawFileDesc,
    fs_path: &FsPath,
    open_args: OpenArgs,
    resolve: OpenResolveFlags,
    umask: u16,
) -> Result<Arc<dyn FileLike>> {
    let lookup = path_resolver.open_lookup(dirfd, fs_path, open_args.follow_tail_link(), resolve)?;
    if open_args.is_tmpfile() {
        return match lookup()? {
            LookupResult::Resolved(path) => do_open_tmpfile(&path, &open_args, umask),
            LookupResult::AtParent(_) => Err(errno!(ENOENT, "the directory does not exist")),
        };
    }

    let mut creation_retries = 0;
    loop {
        let result = match lookup()? {
            LookupResult::Resolved(path) => return Ok(Arc::new(path.open(open_args)?)),
            LookupResult::AtParent(result) => result,
        };
        if !open_args.creation_flags.contains(CreationFlags::O_CREAT)
            || open_args.status_flags.contains(StatusFlags::O_PATH)
        {
            return Err(errno!(ENOENT, "the file does not exist"));
        }
        if result.target_is_dir() {
            return Err(errno!(
                EISDIR,
                "O_CREAT is specified but the file is a directory"
            ));
        }

        let (parent, tail_name) = result.into_parent_and_basename();
        let _mount_writer = parent.check_mount_writable()?;
        let new_path = match parent.new_child_bytes_inheriting(
            &tail_name, InodeType::File, open_args.inode_mode, umask,
        ) {
            Ok(path) => path,
            Err(err) if err.error() == Errno::EEXIST
                && !open_args.creation_flags.contains(CreationFlags::O_EXCL)
                && creation_retries < MAX_CREATION_RETRIES =>
            {
                creation_retries += 1;
                continue;
            }
            Err(err) => return Err(err),
        };
        fs::vfs::notify::on_create(&parent, || tail_name.clone());

        return Ok(Arc::new(InodeHandle::new_unchecked_access(
            new_path,
            open_args.access_mode,
            open_args.status_flags,
        )?));
    }
}

fn do_open_tmpfile(
    dir_path: &Path,
    open_args: &OpenArgs,
    umask: u16,
) -> Result<Arc<dyn FileLike>> {
    // `O_EXCL` with `O_TMPFILE` is allowed by Linux, but it prevents the tmpfile
    // from being linked later by `linkat(..., AT_EMPTY_PATH)`.
    // Reference: <https://man7.org/linux/man-pages/man2/open.2.html>.
    let hard_linkability = if open_args.creation_flags.contains(CreationFlags::O_EXCL) {
        HardLinkability::Unlinkable
    } else {
        HardLinkability::Linkable
    };
    let _mount_writer = dir_path.check_mount_writable()?;
    let tmpfile_path = dir_path.create_tmpfile_inheriting(open_args.inode_mode, umask, hard_linkability)?;

    let handle = InodeHandle::new_unchecked_access(
        tmpfile_path,
        open_args.access_mode,
        open_args.status_flags,
    )?;
    fs::vfs::notify::on_inode_removed(handle.path().inode());
    Ok(Arc::new(handle))
}
