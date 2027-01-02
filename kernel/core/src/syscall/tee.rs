// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    fs::file::{
        InodeHandle, StatusFlags,
        file_table::{RawFileDesc, WithFileTable},
    },
    prelude::*,
};

pub(super) fn sys_tee(
    in_fd: RawFileDesc,
    out_fd: RawFileDesc,
    len: usize,
    flags: u32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    debug!(
        "in_fd = {}, out_fd = {}, len = {:#x}, flags = {:#x}",
        in_fd, out_fd, len, flags
    );

    let flags = SpliceFlags::from_bits(flags)
        .ok_or_else(|| errno!(EINVAL, "the splice flags are invalid"))?;
    if len == 0 {
        return Ok(SyscallReturn::Return(0));
    }

    let (in_file, out_file) = ctx
        .thread_local
        .borrow_file_table_mut()
        .read_with(|inner| {
            let in_file = inner.get_file(in_fd.try_into()?)?.clone();
            let out_file = inner.get_file(out_fd.try_into()?)?.clone();
            Ok::<_, Error>((in_file, out_file))
        })?;

    if !in_file.access_mode().is_readable() || !out_file.access_mode().is_writable() {
        return Err(errno!(EBADF, "the files are not open for copying"));
    }
    let (Some(in_handle), Some(out_handle)) = (
        in_file.downcast_ref::<InodeHandle>(),
        out_file.downcast_ref::<InodeHandle>(),
    ) else {
        return Err(errno!(EINVAL, "both files must be pipes"));
    };

    let is_nonblocking = flags.contains(SpliceFlags::SPLICE_F_NONBLOCK)
        || (in_file.status_flags() | out_file.status_flags()).contains(StatusFlags::O_NONBLOCK);
    let copied = in_handle.tee_to(out_handle, len, is_nonblocking)?;
    Ok(SyscallReturn::Return(copied as _))
}

bitflags! {
    struct SpliceFlags: u32 {
        const SPLICE_F_MOVE = 1;
        const SPLICE_F_NONBLOCK = 2;
        const SPLICE_F_MORE = 4;
        const SPLICE_F_GIFT = 8;
    }
}
