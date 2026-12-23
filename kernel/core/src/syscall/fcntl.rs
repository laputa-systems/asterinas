// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    fs::{
        file::{
            FileLike, InodeHandle, StatusFlags, StatusFlagsUpdate,
            file_table::{FdFlags, FileDesc, FileTable, RawFileDesc, WithFileTable, get_file_fast},
        },
        ramfs::memfd::{FileSeals, MemfdInodeHandle},
        vfs::range_lock::{FileRange, OFFSET_MAX, RangeLockHolder, RangeLockItem, RangeLockOwner, RangeLockType},
    },
    prelude::*,
    process::PidNamespace,
};

pub(super) fn sys_fcntl(
    raw_fd: RawFileDesc,
    cmd: i32,
    arg: u64,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let fd = FileDesc::try_from(raw_fd)?;
    let fcntl_cmd = FcntlCmd::try_from(cmd)?;
    debug!("fd = {}, cmd = {:?}, arg = {}", fd, fcntl_cmd, arg);
    match fcntl_cmd {
        FcntlCmd::F_DUPFD => handle_dupfd(fd, arg, FdFlags::empty(), ctx),
        FcntlCmd::F_DUPFD_CLOEXEC => handle_dupfd(fd, arg, FdFlags::CLOEXEC, ctx),
        FcntlCmd::F_GETFD => handle_getfd(fd, ctx),
        FcntlCmd::F_SETFD => handle_setfd(fd, arg, ctx),
        FcntlCmd::F_GETFL => handle_getfl(fd, ctx),
        FcntlCmd::F_SETFL => handle_setfl(fd, arg, ctx),
        FcntlCmd::F_GETLK => handle_getlk(fd, arg, RangeLockKind::Process, ctx),
        FcntlCmd::F_SETLK => handle_setlk(fd, arg, RangeLockKind::Process, true, ctx),
        FcntlCmd::F_SETLKW => handle_setlk(fd, arg, RangeLockKind::Process, false, ctx),
        FcntlCmd::F_OFD_GETLK => handle_getlk(fd, arg, RangeLockKind::OpenFile, ctx),
        FcntlCmd::F_OFD_SETLK => handle_setlk(fd, arg, RangeLockKind::OpenFile, true, ctx),
        FcntlCmd::F_OFD_SETLKW => handle_setlk(fd, arg, RangeLockKind::OpenFile, false, ctx),
        FcntlCmd::F_GETOWN => handle_getown(fd, ctx),
        FcntlCmd::F_SETOWN => handle_setown(fd, arg, ctx),
        FcntlCmd::F_ADD_SEALS => handle_addseal(fd, arg, ctx),
        FcntlCmd::F_GET_SEALS => handle_getseal(fd, ctx),
        FcntlCmd::F_GETPIPE_SZ => handle_pipe_capacity(fd, None, ctx),
        FcntlCmd::F_SETPIPE_SZ => handle_pipe_capacity(fd, Some(arg as u32), ctx),
    }
}

fn handle_pipe_capacity(
    fd: FileDesc,
    requested: Option<u32>,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, fd);
    let inode = file
        .downcast_ref::<InodeHandle>()
        .ok_or_else(|| errno!(EBADF, "the file is not a pipe"))?;
    let capacity = match requested {
        Some(requested) => inode.set_pipe_capacity(requested)?,
        None => inode.pipe_capacity()?,
    };
    Ok(SyscallReturn::Return(capacity as _))
}

fn handle_dupfd(fd: FileDesc, arg: u64, flags: FdFlags, ctx: &Context) -> Result<SyscallReturn> {
    let file_table = ctx.thread_local.borrow_file_table();
    let mut file_table = file_table.write();
    let file = file_table.get_file(fd)?.clone();

    let ceil_fd: FileDesc = (arg as RawFileDesc)
        .try_into()
        .map_err(|_| errno!(EINVAL, "invalid fd"))?;

    let new_fd = match file_table.insert_ceil(file, Some(ceil_fd), flags) {
        Ok(fd) => fd,
        Err((err, file)) => {
            drop(file_table);
            drop(file);
            return Err(err);
        }
    };
    Ok(SyscallReturn::Return(new_fd.into()))
}

fn handle_getfd(fd: FileDesc, ctx: &Context) -> Result<SyscallReturn> {
    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    file_table.read_with(|inner| {
        let fd_flags = inner.get_entry(fd)?.flags();
        Ok(SyscallReturn::Return(fd_flags.bits() as _))
    })
}

fn handle_setfd(fd: FileDesc, arg: u64, ctx: &Context) -> Result<SyscallReturn> {
    let flags = if arg > u64::from(u8::MAX) {
        return Err(errno!(EINVAL, "invalid fd flags"));
    } else {
        FdFlags::from_bits(arg as u8).ok_or_else(|| errno!(EINVAL, "invalid fd flags"))?
    };

    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    file_table.read_with(|inner| {
        inner.get_entry(fd)?.set_flags(flags);
        Ok(SyscallReturn::Return(0))
    })
}

fn handle_getfl(fd: FileDesc, ctx: &Context) -> Result<SyscallReturn> {
    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, fd);

    let status_flags = file.status_flags();
    let access_mode = file.access_mode();
    Ok(SyscallReturn::Return(
        (status_flags.bits() | access_mode as u32) as _,
    ))
}

fn handle_setfl(fd: FileDesc, arg: u64, ctx: &Context) -> Result<SyscallReturn> {
    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, fd);

    let new_flags = StatusFlags::from_bits_truncate(arg as _);
    file.update_status_flags(StatusFlagsUpdate::replace(new_flags))?;

    Ok(SyscallReturn::Return(0))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RangeLockKind {
    Process,
    OpenFile,
}

fn range_lock_holder(
    kind: RangeLockKind,
    process_owner: RangeLockOwner,
    file: &Arc<dyn FileLike>,
    ctx: &Context,
) -> Result<RangeLockHolder> {
    match kind {
        RangeLockKind::Process => {
            let RangeLockOwner::Process(file_table) = process_owner else {
                unreachable!("file table has process lock identity");
            };
            Ok(RangeLockHolder::Process {
                file_table,
                pid_chain: ctx.process.pid_chain().clone(),
            })
        }
        RangeLockKind::OpenFile => {
            let handle = file.as_inode_handle_or_err()?;
            let RangeLockOwner::OpenFile(address) = RangeLockOwner::open_file(handle) else {
                unreachable!("inode handle has open file lock identity");
            };
            Ok(RangeLockHolder::OpenFile(address))
        }
    }
}

fn handle_getlk(fd: FileDesc, arg: u64, kind: RangeLockKind, ctx: &Context) -> Result<SyscallReturn> {
    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let process_owner = FileTable::range_lock_owner(&file_table);
    let file = get_file_fast!(&mut file_table, fd).into_owned();
    if kind == RangeLockKind::OpenFile && file.status_flags().contains(StatusFlags::O_PATH) {
        return Err(errno!(EBADF, "the file is opened as a path"));
    }
    let holder = range_lock_holder(kind, process_owner, &file, ctx)?;

    let lock_mut_ptr = arg as Vaddr;
    let mut lock_mut_c = ctx.user_space().read_val::<c_flock>(lock_mut_ptr)?;
    if kind == RangeLockKind::Process
        && RangeLockType::try_from(lock_mut_c.l_type)? == RangeLockType::Unlock
    {
        return Err(errno!(EINVAL, "invalid flock type for getlk"));
    }
    let range = from_c_flock_and_file(&lock_mut_c, &*file)?;
    let lock_type = RangeLockType::try_from(lock_mut_c.l_type)?;
    if kind == RangeLockKind::OpenFile && lock_mut_c.l_pid != 0 {
        return Err(errno!(EINVAL, "ofd lock pid must be zero"));
    }
    let lock = RangeLockItem::new(holder, &file, lock_type, range);

    let lock = file.as_inode_handle_or_err()?.test_range_lock(lock)?;

    lock_mut_c.copy_from_range_lock(&lock, ctx.process.active_pid_ns());
    ctx.user_space().write_val(lock_mut_ptr, &lock_mut_c)?;

    Ok(SyscallReturn::Return(0))
}

fn handle_setlk(
    fd: FileDesc,
    arg: u64,
    kind: RangeLockKind,
    is_nonblocking: bool,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let process_owner = FileTable::range_lock_owner(&file_table);
    let file = get_file_fast!(&mut file_table, fd).into_owned();
    if kind == RangeLockKind::OpenFile && file.status_flags().contains(StatusFlags::O_PATH) {
        return Err(errno!(EBADF, "the file is opened as a path"));
    }
    let holder = range_lock_holder(kind, process_owner, &file, ctx)?;

    let lock_mut_ptr = arg as Vaddr;
    let lock_mut_c = ctx.user_space().read_val::<c_flock>(lock_mut_ptr)?;
    let range = from_c_flock_and_file(&lock_mut_c, &*file)?;
    let lock_type = RangeLockType::try_from(lock_mut_c.l_type)?;
    let inode_file = file.as_inode_handle_or_err()?;
    inode_file.check_range_lock_access(lock_type)?;
    if kind == RangeLockKind::OpenFile && lock_mut_c.l_pid != 0 {
        return Err(errno!(EINVAL, "ofd lock pid must be zero"));
    }
    let lock = RangeLockItem::new(holder, &file, lock_type, range);
    inode_file.set_range_lock(&lock, is_nonblocking)?;

    if kind == RangeLockKind::OpenFile || lock.type_() == RangeLockType::Unlock {
        return Ok(SyscallReturn::Return(0));
    }
    // A concurrent close will release the range locks for this owner and inode
    // but may miss the new one. If it happens, release the new lock to prevent
    // it from leaking forever.
    let file_is_still_open = file_table.read_with(|table| {
        table
            .get_file(fd)
            .is_ok_and(|current_file| Arc::ptr_eq(current_file, &file))
    });
    if !file_is_still_open {
        inode_file.release_range_locks(process_owner);
        return Err(errno!(
            EBADF,
            "the file descriptor was closed while setting a range lock"
        ));
    }

    Ok(SyscallReturn::Return(0))
}

fn handle_getown(fd: FileDesc, ctx: &Context) -> Result<SyscallReturn> {
    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, fd);

    let pid = file.common().owner().pid().unwrap_or(0);
    Ok(SyscallReturn::Return(pid as _))
}

fn handle_setown(fd: FileDesc, arg: u64, ctx: &Context) -> Result<SyscallReturn> {
    // A process ID is specified as a positive value; a process group ID is specified as a negative value.
    // TODO: Support process groups instead of falling back to processes.
    let pid = (arg as i32).unsigned_abs();
    if pid.cast_signed() < 0 {
        return Err(errno!(EINVAL, "negative PIDs are not valid"));
    }

    let owner_process = if pid == 0 {
        None
    } else {
        Some(
            ctx.process
                .active_pid_ns()
                .lookup_process(pid)
                .ok_or_else(|| errno!(ESRCH, "the process to be a file owner does not exist",))?,
        )
    };

    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, fd);
    file.set_owner(owner_process.as_ref(), ctx);

    Ok(SyscallReturn::Return(0))
}

fn handle_addseal(fd: FileDesc, arg: u64, ctx: &Context) -> Result<SyscallReturn> {
    let new_seals =
        FileSeals::from_bits(arg as u32).ok_or_else(|| errno!(EINVAL, "invalid seals"))?;

    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, fd);

    file.as_inode_handle_or_err()?.add_seals(new_seals)?;

    Ok(SyscallReturn::Return(0))
}

fn handle_getseal(fd: FileDesc, ctx: &Context) -> Result<SyscallReturn> {
    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, fd);

    let file_seals = file.as_inode_handle_or_err()?.get_seals()?;
    Ok(SyscallReturn::Return(file_seals.bits() as _))
}

#[expect(non_camel_case_types)]
#[repr(i32)]
#[derive(Clone, Copy, Debug, TryFromInt)]
enum FcntlCmd {
    F_DUPFD = 0,
    F_GETFD = 1,
    F_SETFD = 2,
    F_GETFL = 3,
    F_SETFL = 4,
    F_GETLK = 5,
    F_SETLK = 6,
    F_SETLKW = 7,
    F_OFD_GETLK = 36,
    F_OFD_SETLK = 37,
    F_OFD_SETLKW = 38,
    F_SETOWN = 8,
    F_GETOWN = 9,
    F_DUPFD_CLOEXEC = 1030,
    F_SETPIPE_SZ = 1031,
    F_GETPIPE_SZ = 1032,
    F_ADD_SEALS = 1033,
    F_GET_SEALS = 1034,
}

#[expect(non_camel_case_types)]
type off_t = i64;

#[expect(non_camel_case_types)]
#[repr(u16)]
#[derive(Clone, Copy, Debug, TryFromInt)]
enum RangeLockWhence {
    SEEK_SET = 0,
    SEEK_CUR = 1,
    SEEK_END = 2,
}

/// C struct for a file range lock in Libc
#[padding_struct]
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct c_flock {
    /// Type of lock: F_RDLCK, F_WRLCK, or F_UNLCK
    pub l_type: u16,
    /// Where `l_start' is relative to
    pub l_whence: u16,
    /// Offset where the lock begins
    pub l_start: off_t,
    /// Size of the locked area, 0 means until EOF
    pub l_len: off_t,
    /// Process holding the lock
    pub l_pid: i32,
}

impl c_flock {
    pub(crate) fn copy_from_range_lock(&mut self, lock: &RangeLockItem, ns: &PidNamespace) {
        self.l_type = lock.type_() as u16;
        if RangeLockType::Unlock != lock.type_() {
            self.l_whence = RangeLockWhence::SEEK_SET as u16;
            self.l_start = lock.start() as off_t;
            self.l_len = if lock.end() == OFFSET_MAX {
                0
            } else {
                lock.range().len() as off_t
            };
            self.l_pid = lock.reported_owner(ns).map_or(0, |owner| owner.pid());
        }
    }
}

/// Create the file range through C flock and opened file reference
fn from_c_flock_and_file(lock: &c_flock, file: &dyn FileLike) -> Result<FileRange> {
    let start = {
        let whence = RangeLockWhence::try_from(lock.l_whence)?;
        match whence {
            RangeLockWhence::SEEK_SET => lock.l_start,
            RangeLockWhence::SEEK_CUR => (file.as_inode_handle_or_err()?.offset() as off_t)
                .checked_add(lock.l_start)
                .ok_or_else(|| errno!(EOVERFLOW, "start overflow"))?,

            RangeLockWhence::SEEK_END => (file.path().inode().metadata()?.size as off_t)
                .checked_add(lock.l_start)
                .ok_or_else(|| errno!(EOVERFLOW, "start overflow"))?,
        }
    };

    if start < 0 {
        return Err(errno!(EINVAL, "invalid start"));
    }

    let (start, end) = match lock.l_len {
        len if len > 0 => {
            let end = start
                .checked_add(len)
                .ok_or_else(|| errno!(EOVERFLOW, "end overflow"))?;
            (start as usize, end as usize)
        }
        0 => (start as usize, OFFSET_MAX),
        len if len < 0 => {
            let end = start;
            // `start + len` won't overflow because `start >= 0` and `len < 0`.
            let new_start = start + len;
            if new_start < 0 {
                return Err(errno!(EINVAL, "invalid len"));
            }
            (new_start as usize, end as usize)
        }
        _ => unreachable!(),
    };

    FileRange::new(start, end)
}
