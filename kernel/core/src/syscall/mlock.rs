// SPDX-License-Identifier: MPL-2.0

use align_ext::AlignExt;

use super::SyscallReturn;
use crate::{
    prelude::*,
    process::{ResourceType, UserNamespace, credentials::capabilities::CapSet},
    security::lsm::hooks as lsm_hooks,
    vm::vmar::{MemlockLimit, VMAR_CAP_ADDR},
};

pub(super) fn sys_mlock(addr: Vaddr, len: usize, ctx: &Context) -> Result<SyscallReturn> {
    let limit = memlock_limit(ctx);
    let range = lock_range(addr, len)?;
    ctx.user_space().vmar().lock_memory(range, limit)?;
    Ok(SyscallReturn::Return(0))
}

pub(super) fn memlock_limit(ctx: &Context) -> MemlockLimit {
    let limit = ctx.process.resource_limits().get_rlimit(ResourceType::RLIMIT_MEMLOCK).get_cur();
    let user_ns = UserNamespace::get_init_singleton();
    let privileged = lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
        user_ns.as_ref(), ctx.posix_thread, CapSet::IPC_LOCK,
    )).is_ok();
    MemlockLimit::new(limit, privileged)
}

pub(super) fn sys_munlock(addr: Vaddr, len: usize, ctx: &Context) -> Result<SyscallReturn> {
    let range = lock_range(addr, len)?;
    ctx.user_space().vmar().unlock_memory(range)?;
    Ok(SyscallReturn::Return(0))
}

fn lock_range(addr: Vaddr, len: usize) -> Result<core::ops::Range<Vaddr>> {
    let start = addr.align_down(PAGE_SIZE);
    let end = addr.checked_add(len)
        .and_then(|end| end.checked_add(PAGE_SIZE - 1))
        .map(|end| end.align_down(PAGE_SIZE))
        .filter(|end| *end <= VMAR_CAP_ADDR)
        .ok_or_else(|| errno!(ENOMEM, "memory locking range overflows"))?;
    Ok(start..end)
}
