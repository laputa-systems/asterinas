// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::{Ordering, fence};

use ostd::{cpu::CpuSet, smp::inter_processor_call, task::disable_preempt};

use super::SyscallReturn;
use crate::prelude::*;

const PRIVATE_EXPEDITED: u32 = 1 << 3;
const REGISTER_PRIVATE_EXPEDITED: u32 = 1 << 4;

fn remote_barrier() {
    fence(Ordering::SeqCst);
}

fn synchronize_cpus() {
    let _preempt = disable_preempt();
    fence(Ordering::SeqCst);
    inter_processor_call(&CpuSet::new_full(), remote_barrier).wait();
    fence(Ordering::SeqCst);
}

pub(super) fn sys_membarrier(command: u32, flags: u32, _cpu_id: i32, ctx: &Context) -> Result<SyscallReturn> {
    if flags != 0 {
        return Err(errno!(EINVAL, "unsupported membarrier flags"));
    }
    match command {
        0 => Ok(SyscallReturn::Return((PRIVATE_EXPEDITED | REGISTER_PRIVATE_EXPEDITED) as _)),
        REGISTER_PRIVATE_EXPEDITED => {
            let user_space = ctx.user_space();
            let vmar = user_space.vmar();
            if vmar.begin_private_expedited_registration() {
                synchronize_cpus();
                vmar.finish_private_expedited_registration();
            } else {
                while !vmar.private_expedited_registered() {
                    core::hint::spin_loop();
                }
            }
            Ok(SyscallReturn::Return(0))
        }
        PRIVATE_EXPEDITED => {
            if !ctx.user_space().vmar().private_expedited_registered() {
                return Err(errno!(EPERM, "private expedited membarrier is not registered"));
            }
            synchronize_cpus();
            Ok(SyscallReturn::Return(0))
        }
        _ => Err(errno!(EINVAL, "unsupported membarrier command")),
    }
}
