// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    fs::file::file_table::{FdFlags, RawFileDesc, get_file_fast},
    net::socket::{Socket, util::{RecvFlags, RecvOutput}},
    prelude::*,
    util::net::CUserMsgHdr,
};

pub(super) fn sys_recvmsg(
    sockfd: RawFileDesc,
    user_msghdr_ptr: Vaddr,
    flags: i32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let user_space = ctx.user_space();
    let mut c_user_msghdr: CUserMsgHdr = user_space.read_val(user_msghdr_ptr)?;
    let flags = RecvFlags::from_bits_truncate(flags);

    debug!(
        "sockfd = {}, user_msghdr = {:x?}, flags = {:?}",
        sockfd, c_user_msghdr, flags
    );

    let file = {
        let mut file_table = ctx.thread_local.borrow_file_table_mut();
        get_file_fast!(&mut file_table, sockfd.try_into()?).into_owned()
    };
    let socket = file.as_socket_or_err()?;
    let output = receive_one_message(socket, &mut c_user_msghdr, flags, &user_space)?;
    user_space.write_val(user_msghdr_ptr, &c_user_msghdr)?;
    Ok(SyscallReturn::Return(output.len() as _))
}

pub(super) fn receive_one_message(
    socket: &dyn Socket,
    header: &mut CUserMsgHdr,
    flags: RecvFlags,
    user_space: &CurrentUserSpace,
) -> Result<RecvOutput> {
    let (output, message_header) = {
        let mut writer = header.copy_writer_array_from_user(user_space)?;
        if (!flags.contains(RecvFlags::MSG_ERRQUEUE) || !socket.has_error_queue())
            && let Some(error) = socket.common().take_deferred_socket_error()
        {
            return Err(error);
        }
        socket.recvmsg(&mut writer, flags)?
    };
    header.msg_namelen = header.write_socket_addr_to_user(message_header.addr())?;
    let (control_len, control_flags) = header.write_control_messages_to_user(
        message_header.control_messages(),
        received_fd_flags(flags),
        user_space,
    )?;
    header.msg_controllen = control_len as _;
    header.msg_flags = (output.flags() | control_flags).bits().cast_unsigned();
    Ok(output)
}

fn received_fd_flags(flags: RecvFlags) -> FdFlags {
    if flags.contains(RecvFlags::MSG_CMSG_CLOEXEC) {
        FdFlags::CLOEXEC
    } else {
        FdFlags::empty()
    }
}
