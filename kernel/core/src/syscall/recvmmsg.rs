// SPDX-License-Identifier: MPL-2.0

use core::time::Duration;

use ostd::mm::VmIo;

use super::{SyscallReturn, recvmsg::receive_one_message};
use crate::{
    fs::file::file_table::RawFileDesc,
    net::socket::util::RecvFlags,
    prelude::*,
    time::{Clock, clocks::MonotonicClock, timespec_t},
    util::net::CUserMsgHdr,
};

#[padding_struct]
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct CMmsgHdr {
    msg_hdr: CUserMsgHdr,
    msg_len: u32,
}

pub(super) fn sys_recvmmsg(
    sockfd: RawFileDesc,
    messages: Vaddr,
    count: u32,
    flags: i32,
    timeout_addr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    if flags & i32::MIN != 0 {
        return Err(errno!(EINVAL, "compatibility receive flags are invalid"));
    }
    let user_space = ctx.user_space();
    let mut remaining = if timeout_addr == 0 {
        None
    } else {
        Some(Duration::try_from(user_space.read_val::<timespec_t>(timeout_addr)?)?)
    };
    let deadline = remaining.map(|duration| MonotonicClock::get().read_time().saturating_add(duration));
    let file = {
        let file_table = ctx.thread_local.borrow_file_table();
        let table = file_table.read();
        table.get_file(sockfd.try_into()?)?.clone()
    };
    let socket = file.as_socket_or_err()?;
    let mut flags = RecvFlags::from_bits_truncate(flags);
    let wait_for_one = flags.contains(RecvFlags::MSG_WAITFORONE);
    flags.remove(RecvFlags::MSG_WAITFORONE);
    if !flags.contains(RecvFlags::MSG_ERRQUEUE)
        && let Some(error) = socket.common().take_deferred_socket_error()
    {
        return Err(error);
    }
    let mut received = 0u32;
    let mut error = None;
    while received < count {
        let result = (|| {
            let offset = (received as usize).checked_mul(size_of::<CMmsgHdr>())
                .and_then(|offset| messages.checked_add(offset))
                .ok_or_else(|| errno!(EFAULT, "message array address overflows"))?;
            let mut header = user_space.read_val::<CUserMsgHdr>(offset)?;
            let output = receive_one_message(socket, &mut header, flags, &user_space)?;
            user_space.write_val(offset, &header)?;
            let length_addr = offset.checked_add(core::mem::offset_of!(CMmsgHdr, msg_len))
                .ok_or_else(|| errno!(EFAULT, "message length address overflows"))?;
            user_space.write_val(length_addr, &(output.len() as u32))?;
            Ok::<_, Error>(output)
        })();
        let output = match result {
            Ok(output) => output,
            Err(err) => {
                error = Some(err);
                break;
            }
        };
        received += 1;
        if wait_for_one {
            flags.insert(RecvFlags::MSG_DONTWAIT);
        }
        if let Some(deadline) = deadline {
            let time_left = deadline.saturating_sub(MonotonicClock::get().read_time());
            remaining = Some(time_left);
            if time_left.is_zero() {
                break;
            }
        }
        if output.flags().contains(RecvFlags::MSG_OOB) {
            break;
        }
    }
    if received == 0 {
        if let Some(error) = error {
            return Err(error);
        }
    } else {
        if let Some(error) = error
            && error.error() != Errno::EAGAIN
        {
            socket.common().set_deferred_socket_error(error);
        }
        if let Some(remaining) = remaining {
            user_space.write_val(timeout_addr, &timespec_t::from(remaining))?;
        }
    }
    Ok(SyscallReturn::Return(received as _))
}
