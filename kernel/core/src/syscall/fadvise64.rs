// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    fs::file::{StatusFlags, file_table::{RawFileDesc, get_file_fast}},
    prelude::*,
};

#[repr(i32)]
#[derive(Debug, TryFromInt)]
enum FadviseBehavior {
    Normal = 0,
    Random = 1,
    Sequential = 2,
    Willneed = 3,
    Dontneed = 4,
    Noreuse = 5,
}

pub(super) fn sys_fadvise64(
    raw_fd: RawFileDesc,
    offset: i64,
    len: i64,
    advice: i32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, raw_fd.try_into()?);
    if let Ok(handle) = file.as_inode_handle_or_err()
        && handle.status_flags().contains(StatusFlags::O_PATH)
    {
        return Err(errno!(EBADF, "file is opened with O_PATH"));
    }
    if len < 0 {
        return Err(errno!(EINVAL, "negative advice length"));
    }
    let behavior = FadviseBehavior::try_from(advice)
        .map_err(|_| errno!(EINVAL, "invalid fadvise behavior:"))?;

    debug!(
        "raw_fd={}, offset={}, len={}, behavior={:?}",
        raw_fd, offset, len, behavior
    );

    match behavior {
        FadviseBehavior::Normal => {
            warn!("POSIX_FADV_NORMAL is ignored");
        }
        FadviseBehavior::Random => {
            warn!("POSIX_FADV_RANDOM is ignored");
        }
        FadviseBehavior::Sequential => {
            warn!("POSIX_FADV_SEQUENTIAL is ignored");
        }
        FadviseBehavior::Willneed => {
            warn!("POSIX_FADV_WILLNEED is ignored");
        }
        FadviseBehavior::Dontneed => {
            if let Ok(handle) = file.as_inode_handle_or_err() {
                handle.path().inode().advise_dontneed(offset, len as usize);
            }
        }
        FadviseBehavior::Noreuse => {
            warn!("POSIX_FADV_NOREUSE is ignored");
        }
    }

    Ok(SyscallReturn::Return(0))
}
