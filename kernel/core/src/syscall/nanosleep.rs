// SPDX-License-Identifier: MPL-2.0

use core::time::Duration;

use ostd::{mm::VmIo, sync::Waiter};

use super::{ClockId, SyscallReturn, clock_gettime::read_clock};
use crate::{
    prelude::*,
    time::{
        TIMER_ABSTIME, clockid_t,
        clocks::{BootTimeClock, MonotonicClock, RealTimeClock},
        timer::Timeout,
        timespec_t,
        wait::ManagedTimeout,
    },
};

#[derive(Clone, Copy)]
pub(crate) struct SleepRestartBlock {
    clockid: clockid_t,
    deadline: Duration,
    remain_timespec_addr: Vaddr,
}

pub(super) fn sys_restart_syscall(ctx: &Context) -> Result<SyscallReturn> {
    let Some(block) = ctx.thread_local.restart_block().take() else {
        return Err(errno!(EINTR, "no sleep to restart"));
    };
    sleep_until(block, ctx)
}

pub(super) fn sys_nanosleep(
    request_timespec_addr: Vaddr,
    remain_timespec_addr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let clockid = ClockId::CLOCK_MONOTONIC;

    do_clock_nanosleep(
        clockid as clockid_t,
        false,
        request_timespec_addr,
        remain_timespec_addr,
        ctx,
    )
}

pub(super) fn sys_clock_nanosleep(
    clockid: clockid_t,
    flags: i32,
    request_timespec_addr: Vaddr,
    remain_timespec_addr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let is_abs_time = (flags & TIMER_ABSTIME) != 0;

    do_clock_nanosleep(
        clockid,
        is_abs_time,
        request_timespec_addr,
        remain_timespec_addr,
        ctx,
    )
}

fn do_clock_nanosleep(
    clockid: clockid_t,
    is_abs_time: bool,
    request_timespec_addr: Vaddr,
    remain_timespec_addr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let request_time = {
        let timespec = ctx
            .user_space()
            .read_val::<timespec_t>(request_timespec_addr)?;
        Duration::try_from(timespec)?
    };

    debug!(
        "clockid = {:?}, is_abs_time = {}, request_time = {:?}, remain_timespec_addr = 0x{:x}",
        clockid, is_abs_time, request_time, remain_timespec_addr
    );

    let clockid =
        if !is_abs_time && (clockid == ClockId::CLOCK_REALTIME as clockid_t || clockid == ClockId::CLOCK_TAI as clockid_t)
        {
            ClockId::CLOCK_MONOTONIC as clockid_t
        } else {
            clockid
        };
    let start_time = read_clock(clockid, ctx)?;
    let deadline = if is_abs_time {
        request_time
    } else {
        start_time.saturating_add(request_time)
    };
    ctx.thread_local.restart_block().set(None);
    sleep_until(
        SleepRestartBlock {
            clockid,
            deadline,
            remain_timespec_addr: if is_abs_time {
                0
            } else {
                remain_timespec_addr
            },
        },
        ctx,
    )
}

fn sleep_until(block: SleepRestartBlock, ctx: &Context) -> Result<SyscallReturn> {
    let SleepRestartBlock {
        clockid,
        deadline,
        remain_timespec_addr,
    } = block;
    read_clock(clockid, ctx)?;

    // FIXME: sleeping thread can only be interrupted by signals that will call signal handler or terminate
    // current process. i.e., the signals that should be ignored will not interrupt sleeping thread.
    let waiter = Waiter::new_pair().0;

    let timer_manager = {
        let clock_id = ClockId::try_from(clockid)?;
        match clock_id {
            ClockId::CLOCK_BOOTTIME => BootTimeClock::timer_manager(),
            ClockId::CLOCK_MONOTONIC => MonotonicClock::timer_manager(),
            ClockId::CLOCK_REALTIME => RealTimeClock::timer_manager(),
            ClockId::CLOCK_TAI => crate::time::clocks::TaiClock::timer_manager(),
            // FIXME: We should better not expose this profiling timer manager.
            ClockId::CLOCK_PROCESS_CPUTIME_ID => {
                ctx.process.timer_manager().prof_timer().timer_manager()
            }
            // Linux returns `EOPNOTSUPP` for `CLOCK_THREAD_CPUTIME_ID`,
            // `CLOCK_MONOTONIC_RAW`, and the low-resolution coarse clocks.
            ClockId::CLOCK_THREAD_CPUTIME_ID
            | ClockId::CLOCK_MONOTONIC_RAW
            | ClockId::CLOCK_REALTIME_COARSE
            | ClockId::CLOCK_MONOTONIC_COARSE => {
                return Err(errno!(
                    EOPNOTSUPP,
                    "unsupported clockid for clock_nanosleep"
                ));
            }
        }
    };

    let mut managed_timeout = ManagedTimeout::new_with_manager(Timeout::When(deadline), timer_manager);
    managed_timeout.freeze();
    let res = waiter.pause_until_or_timeout(|| None, managed_timeout.clone());

    match res {
        Err(e) if e.error() == Errno::ETIME => Ok(SyscallReturn::Return(0)),
        Err(e) if e.error() == Errno::ERESTARTSYS => {
            let remaining_duration = managed_timeout.remain();

            if remaining_duration.is_zero() {
                return Ok(SyscallReturn::Return(0));
            }

            if remain_timespec_addr != 0 {
                let remaining_timespec = timespec_t::from(remaining_duration);
                ctx.user_space()
                    .write_val(remain_timespec_addr, &remaining_timespec)?;
            }

            ctx.thread_local.restart_block().set(Some(block));
            Err(errno!(ErestartRestartblock, "sleep was interrupted"))
        }
        Ok(()) | Err(_) => unreachable!(),
    }
}
