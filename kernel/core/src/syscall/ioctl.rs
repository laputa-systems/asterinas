// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    context::current_userspace,
    dispatch_ioctl,
    fs::{
        self,
        file::{
            FileLike, InodeHandle, InodeType, StatusFlags,
            file_table::{FdFlags, RawFileDesc, WithFileTable, get_file_fast},
        },
    },
    prelude::*,
    process::{
        ResourceType,
        posix_thread::FileTableRefMut,
        signal::{constants::SIGXFSZ, signals::kernel::KernelSignal},
    },
    util::ioctl::RawIoctl,
};

pub(super) fn sys_ioctl(
    raw_fd: RawFileDesc,
    cmd: u32,
    arg: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let raw_ioctl = RawIoctl::new(cmd, arg);
    debug!("raw_fd = {}, raw_ioctl = {:#x?}", raw_fd, raw_ioctl,);

    let mut file_table = ctx.thread_local.borrow_file_table_mut();

    // First, handle the ioctl command that affects the file descriptor.
    if let Some(res) = handle_fd_ioctl(&mut file_table, raw_fd, raw_ioctl, ctx) {
        res?;
        return Ok(SyscallReturn::Return(0));
    }

    let file = get_file_fast!(&mut file_table, raw_fd.try_into()?);

    // Then, handle the ioctl command the affects the file description.
    let res = if let Some(res) = handle_file_ioctl(&**file, raw_ioctl) {
        res?;
        0
    } else {
        let file_owned = file.into_owned();
        // We have to drop `file_table` because some I/O command will modify the file table
        // (e.g., TIOCGPTPEER).
        drop(file_table);
        file_owned.ioctl(raw_ioctl)?
    };

    Ok(SyscallReturn::Return(res as _))
}

mod ioctl_defs {
    use crate::{
        ioc,
        util::ioctl::{InData, InOutData, NoData, PassByVal},
    };

    // Reference: <https://elixir.bootlin.com/linux/v6.18/source/include/uapi/asm-generic/ioctls.h>

    pub(super) type SetNonBlocking    = ioc!(FIONBIO,  0x5421, InData<i32>);
    pub(super) type SetAsync          = ioc!(FIOASYNC, 0x5452, InData<i32>);

    pub(super) type SetNotCloseOnExec = ioc!(FIONCLEX, 0x5450, NoData);
    pub(super) type SetCloseOnExec    = ioc!(FIOCLEX,  0x5451, NoData);

    // Reference: <https://elixir.bootlin.com/linux/v6.18/source/include/uapi/linux/fs.h>
    pub(super) type CloneFile         = ioc!(FICLONE,  0x94, 9, InData<i32, PassByVal>);

    // Reference: <https://elixir.bootlin.com/linux/v6.18/source/include/uapi/linux/fiemap.h>
    pub(super) type MapExtents        = ioc!(FS_IOC_FIEMAP, b'f', 11, InOutData<super::CExtentMap>);
}

fn handle_fd_ioctl(
    file_table: &mut FileTableRefMut,
    raw_fd: RawFileDesc,
    raw_ioctl: RawIoctl,
    ctx: &Context,
) -> Option<Result<()>> {
    use ioctl_defs::*;

    dispatch_ioctl!(match raw_ioctl {
        SetNotCloseOnExec => {
            // Clears the close-on-exec flag of the file.
            // Follow the implementation of `fcntl()`.

            Some(file_table.read_with(|inner| {
                let entry = inner.get_entry(raw_fd.try_into()?)?;
                // FIXME: This is racy.
                entry.set_flags(entry.flags() - FdFlags::CLOEXEC);
                Ok(())
            }))
        }
        SetCloseOnExec => {
            // Sets the close-on-exec flag of the file.
            // Follow the implementation of `fcntl()`.

            Some(file_table.read_with(|inner| {
                let entry = inner.get_entry(raw_fd.try_into()?)?;
                // FIXME: This is racy.
                entry.set_flags(entry.flags() | FdFlags::CLOEXEC);
                Ok(())
            }))
        }
        cmd @ CloneFile => {
            let files = file_table.read_with(|inner| {
                let source = inner.get_file(cmd.get().try_into()?)?.clone();
                let destination = inner.get_file(raw_fd.try_into()?)?.clone();
                Ok::<_, Error>((source, destination))
            });
            Some(files.and_then(|(source, destination)| clone_file(&source, &destination, ctx)))
        }
        _ => None,
    })
}

fn clone_file(source: &Arc<dyn FileLike>, destination: &Arc<dyn FileLike>, ctx: &Context) -> Result<()> {
    if source.status_flags().contains(StatusFlags::O_PATH)
        || destination.status_flags().contains(StatusFlags::O_PATH)
    {
        return Err(errno!(EBADF, "a file is opened as a path"));
    }
    let (Some(source_handle), Some(destination_handle)) = (
        source.downcast_ref::<InodeHandle>(),
        destination.downcast_ref::<InodeHandle>(),
    ) else {
        return Err(errno!(EINVAL, "both files must be regular files"));
    };
    let (source_inode, destination_inode) = (
        source_handle.path().inode(),
        destination_handle.path().inode(),
    );

    if !Arc::ptr_eq(&source_inode.fs(), &destination_inode.fs()) {
        return Err(errno!(EXDEV, "the files are on different file systems"));
    }
    if !source.access_mode().is_readable()
        || !destination.access_mode().is_writable()
        || destination.status_flags().contains(StatusFlags::O_APPEND)
    {
        return Err(errno!(EBADF, "the files are not open for cloning"));
    }
    if source_inode.type_() == InodeType::Dir || destination_inode.type_() == InodeType::Dir {
        return Err(errno!(EISDIR, "a file is a directory"));
    }
    if source_inode.type_() != InodeType::File || destination_inode.type_() != InodeType::File {
        return Err(errno!(EINVAL, "both files must be regular files"));
    }

    let max_file_size = ctx.process.resource_limits().get_rlimit(ResourceType::RLIMIT_FSIZE).get_cur();
    let source_size = source_inode.size() as u64;
    if source_size > max_file_size {
        // Like Linux, this treats a limit that allows a part of the contents as an invalid range.
        if max_file_size > 0 {
            return Err(errno!(EINVAL, "the source exceeds the file size limit"));
        }
        ctx.posix_thread.enqueue_signal(Box::new(KernelSignal::new(SIGXFSZ)));
        return Err(errno!(EFBIG, "the file size limit has been reached"));
    }

    destination_inode.clone_contents(destination_handle.path().dentry(), source_inode)?;
    fs::vfs::notify::on_access(source);
    fs::vfs::notify::on_modify(destination);
    Ok(())
}

fn handle_file_ioctl(file: &dyn FileLike, raw_ioctl: RawIoctl) -> Option<Result<()>> {
    use ioctl_defs::*;

    dispatch_ioctl!(match raw_ioctl {
        cmd @ SetNonBlocking => {
            let handler = || {
                let is_nonblocking = cmd.read()? != 0;

                file.update_status_nonblock(is_nonblocking);
                Ok(())
            };
            Some(handler())
        }
        cmd @ SetAsync => {
            let handler = || {
                let is_async = cmd.read()? != 0;

                // Setting the `O_ASYNC` flag will cause the kernel to send the owner process a
                // `SIGIO` signal when input/output is possible. The user should first call
                // `fcntl(fd, F_SETOWN, pid)` to specify the process to be notified.
                file.update_status_async(is_async)
            };
            Some(handler())
        }
        cmd @ MapExtents => {
            let handler = || {
                let mut map = cmd.read()?;
                let result = map_extents(file, &mut map, raw_ioctl.arg() + size_of::<CExtentMap>());
                // The caller learns from the flags which of them were refused.
                cmd.write(&map)?;
                result
            };
            Some(handler())
        }
        _ => None,
    })
}

/// `struct fiemap` without the array of extents that follows it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct CExtentMap {
    start: u64,
    length: u64,
    flags: u32,
    nr_mapped: u32,
    capacity: u32,
    reserved: u32,
}

/// `struct fiemap_extent`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct CExtent {
    offset: u64,
    device_offset: u64,
    length: u64,
    reserved64: [u64; 2],
    flags: u32,
    reserved: [u32; 3],
}

bitflags! {
    struct ExtentMapFlags: u32 {
        /// Asks for the extents of data that is not on the device yet.
        ///
        /// File systems give data its blocks before they accept it.
        const SYNC  = 0x1;
        const CACHE = 0x4;
    }
}

bitflags! {
    struct ExtentFlags: u32 {
        const LAST      = 0x1;
        const UNWRITTEN = 0x800;
        const SHARED    = 0x2000;
    }
}

/// Writes the extents of a file to the user space array at `array`, or only counts them if it has no capacity.
fn map_extents(file: &dyn FileLike, map: &mut CExtentMap, array: Vaddr) -> Result<()> {
    if file.status_flags().contains(StatusFlags::O_PATH) {
        return Err(errno!(EBADF, "the file is opened as a path"));
    }
    let Some(handle) = file.downcast_ref::<InodeHandle>() else {
        return Err(errno!(EOPNOTSUPP, "the file has no extents"));
    };
    let capacity = map.capacity as usize;
    if capacity > u32::MAX as usize / size_of::<CExtent>() {
        return Err(errno!(EINVAL, "the array of extents is too large"));
    }
    if map.length == 0 {
        return Err(errno!(EINVAL, "the range is empty"));
    }
    let max_offset = i64::MAX as u64;
    if map.start >= max_offset {
        return Err(errno!(EFBIG, "the range starts after the largest file"));
    }
    map.nr_mapped = 0;
    let refused = map.flags & !ExtentMapFlags::all().bits();
    if refused != 0 {
        map.flags = refused;
        return Err(errno!(EBADR, "the flags are not supported"));
    }

    let inode = handle.path().inode();
    let end = map.start.saturating_add(map.length).min(max_offset);
    // One more extent than fits tells whether the array has the last one.
    let limit = if capacity == 0 { usize::MAX } else { capacity + 1 };
    let extents = inode.mapped_extents(map.start..end, limit)?;
    let nr_mapped = if capacity == 0 { extents.len() } else { extents.len().min(capacity) };
    map.nr_mapped = nr_mapped as u32;
    if capacity == 0 {
        return Ok(());
    }

    for (index, extent) in extents[..nr_mapped].iter().enumerate() {
        let mut flags = ExtentFlags::empty();
        flags.set(ExtentFlags::LAST, index + 1 == extents.len());
        flags.set(ExtentFlags::UNWRITTEN, extent.is_unwritten);
        flags.set(ExtentFlags::SHARED, extent.is_shared);
        let entry = CExtent {
            offset: extent.offset,
            device_offset: extent.device_offset,
            length: extent.length,
            reserved64: [0; 2],
            flags: flags.bits(),
            reserved: [0; 3],
        };
        current_userspace!().write_val(array + index * size_of::<CExtent>(), &entry)?;
    }
    Ok(())
}
