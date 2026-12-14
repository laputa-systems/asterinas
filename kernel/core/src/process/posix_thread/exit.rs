// SPDX-License-Identifier: MPL-2.0

use ostd::{arch::cpu::context::UserContext, mm::VmIo, task::Task};

use super::{
    AsPosixThread, ThreadLocal,
    futex::{FutexVisibility, futex_wake},
    ptrace::PtraceEvent,
    robust_list::{RobustListHead, wake_robust_futex},
};

use crate::{
    context::current_userspace,
    prelude::*,
    process::{
        PidNamespace, TermStatus,
        exit::{drop_after, exit_process},
        namespace::pid_ns::pid_ns_graph_lock,
        signal::{
            constants::SIGKILL,
            sig_num::SigNum,
            signals::kernel::KernelSignal,
        },
        task_set::TaskSet,
    },
    thread::{AsThread, Tid},
};

/// Exits the current POSIX thread.
///
/// # Panics
///
/// If the current thread is not a POSIX thread, this method will panic.
pub(crate) fn do_exit(term_status: TermStatus, ctx: &Context, user_ctx: &mut UserContext) {
    exit_internal(term_status, false, ctx, user_ctx);
}

/// Kills all threads and exits the current POSIX process.
///
/// # Panics
///
/// If the current thread is not a POSIX thread, this method will panic.
pub(crate) fn do_exit_group(term_status: TermStatus, ctx: &Context, user_ctx: &mut UserContext) {
    exit_internal(term_status, true, ctx, user_ctx);
}

/// Terminates the process with a fatal signal using group-exit arbitration.
///
/// Used for fatal seccomp decisions (`SECCOMP_RET_KILL_PROCESS` and
/// strict-mode violations, which use `SIGSYS` and `SIGKILL` respectively).
pub(crate) fn do_seccomp_exit_group(
    signal: SigNum,
    ctx: &Context,
    user_ctx: &mut UserContext,
) {
    do_seccomp_exit(signal, true, ctx, user_ctx);
}

/// Terminates the current thread after a fatal seccomp decision.
///
/// Used for `SECCOMP_RET_KILL_THREAD` and for `SECCOMP_RET_TRAP` when SIGSYS
/// can not be delivered to the thread.
pub(crate) fn do_seccomp_exit_thread(
    signal: SigNum,
    ctx: &Context,
    user_ctx: &mut UserContext,
) {
    do_seccomp_exit(signal, false, ctx, user_ctx);
}

fn do_seccomp_exit(
    signal: SigNum,
    is_exiting_group: bool,
    ctx: &Context,
    user_ctx: &mut UserContext,
) {
    exit_internal(TermStatus::Killed(signal), is_exiting_group, ctx, user_ctx);
}

/// Exits the current POSIX thread or process.
//
// A mutable reference to `user_ctx` is needed because exiting a traced thread
// may trigger a "exit" ptrace-event-stop, which snapshots the current user
// register state and may later restore tracer-updated registers.
fn exit_internal(
    term_status: TermStatus,
    is_exiting_group: bool,
    ctx: &Context,
    user_ctx: &mut UserContext,
) {
    let exit_code = term_status.as_u32();
    ctx.posix_thread
        .ptrace_may_stop_on(PtraceEvent::Exit(exit_code), ctx, user_ctx);

    let current_task = Task::current().unwrap();
    let current_thread = current_task.as_thread().unwrap();
    let posix_thread = current_thread.as_posix_thread().unwrap();
    let thread_local = current_task.as_thread_local().unwrap();
    let posix_process = posix_thread.process();
    // Non-main threads are removed from the per-namespace tables at thread exit;
    // the main thread stays until the process is reaped (see `reap_zombie_child`).
    let tid_chain =
        (posix_thread.tid() != posix_process.pid()).then(|| posix_thread.tid_chain().clone());

    let is_last_thread = {
        let _pid_ns_graph_guard = tid_chain.as_ref().map(|_| pid_ns_graph_lock().lock());
        let mut children = posix_process.children().lock();
        let mut tasks = posix_process.tasks().lock();
        let has_exited_group = tasks.has_exited_group();
        let in_evecve = tasks.in_execve();

        if is_exiting_group && !has_exited_group && !in_evecve {
            sigkill_other_threads(&current_task, &tasks);
            tasks.set_exited_group();
        }

        // According to Linux's behavior, the last thread's exit code will become the process's
        // exit code, so here we should just overwrite the old value (if any).
        if !has_exited_group && !in_evecve {
            posix_process.status().set_exit_code(exit_code);
        }

        posix_thread.set_exit_code(exit_code);

        // We should only change the thread status when running as the thread, so no race
        // conditions can occur in between.
        if current_thread.is_exited() {
            return;
        }
        current_thread.exit();

        let is_last_thread = tasks.remove_exited(&current_task);
        if let Some(tid_chain) = tid_chain.as_ref() {
            PidNamespace::remove_thread_across_namespaces_with_pid_ns_graph_lock(tid_chain);
        }
        if let Some(sibling) = tasks.as_slice().iter().find_map(|task| {
            let thread = task.as_thread().unwrap();
            (!thread.is_exited()).then_some(thread)
        })
            && let Some(children) = children.as_mut() {
                for relation in children.values_mut() {
                    if relation.parent_thread.as_ptr() == Arc::as_ptr(current_thread) {
                        relation.parent_thread = Arc::downgrade(sibling);
                    }
                }
            }
        is_last_thread
    };

    // This is put after `current_thread.exit()`,
    // so `attach_tracee` will observe that the tracer has exited while
    // holding the `tracees` lock, and can not race with `clear_tracees`.
    posix_thread.clear_tracees();

    let tracer = posix_thread.tracer();
    if let Some(tracer_thread) = &tracer {
        tracer_thread
            .as_posix_thread()
            .unwrap()
            .process()
            .children_wait_queue()
            .wake_all();
    }

    wake_clear_ctid(thread_local);

    wake_robust_list(thread_local, posix_thread.tid());

    // Drop fields in `PosixThread`.
    drop_after!(posix_thread.file_table().lock().take());
    drop_after!(posix_thread.fs.write().take());
    drop_after!(posix_thread.ns_proxy().lock().take());

    // Drop fields in `ThreadLocal`.
    if thread_local.vmar().borrow().as_ref().is_some_and(|vmar| vmar.private_expedited_needs_switch_barrier()) {
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    }
    drop_after!(thread_local.vmar().borrow_mut().take());
    drop_after!(thread_local.remove_file_table());
    drop_after!(thread_local.remove_fs());
    drop_after!(thread_local.remove_ns_proxy());

    if is_last_thread {
        exit_process(&posix_process, posix_thread.credentials().ruid(), tracer);
    }
}

/// Sends `SIGKILL` to all other threads in the current process.
pub(in crate::process) fn sigkill_other_threads(current_task: &Task, task_set: &TaskSet) {
    debug_assert!(
        task_set
            .as_slice()
            .iter()
            .any(|task| core::ptr::eq(current_task, task.as_ref()))
    );

    for task in task_set.as_slice() {
        if core::ptr::eq(current_task, task.as_ref()) {
            continue;
        }
        task.as_posix_thread()
            .unwrap()
            .enqueue_signal(Box::new(KernelSignal::new(SIGKILL)));
    }
}

/// Writes zero to `clear_child_tid` and performs a futex wake.
fn wake_clear_ctid(thread_local: &ThreadLocal) {
    let clear_ctid = thread_local.clear_child_tid().get();

    if clear_ctid == 0 {
        return;
    }

    let _ = current_userspace!()
        .write_val(clear_ctid, &0u32)
        .inspect_err(|err| debug!("exit: cannot clear the child TID: {:?}", err));
    let _ = futex_wake(clear_ctid, 1, FutexVisibility::Shared)
        .inspect_err(|err| debug!("exit: cannot wake the futex on the child TID: {:?}", err));

    thread_local.clear_child_tid().set(0);
}

/// Walks the robust futex list, marking futex dead and waking waiters.
///
/// This corresponds to Linux's `exit_robust_list`. Errors are silently ignored.
fn wake_robust_list(thread_local: &ThreadLocal, tid: Tid) {
    let head_ptr = match thread_local.robust_list().borrow_mut().take() {
        Some(head_ptr) => head_ptr,
        None => return,
    };
    if head_ptr == 0 {
        return;
    }

    // Re-read the head from userspace: userspace mutates it after `set_robust_list` whenever
    // robust mutexes are locked or unlocked, so a copy taken at `set_robust_list` time would be
    // stale.
    let user_space = CurrentUserSpace::new(thread_local);
    let list_head = match user_space.read_val::<RobustListHead>(head_ptr) {
        Ok(list_head) => list_head,
        Err(err) => {
            debug!(
                "exit: cannot read the robust list head at {:#x}: {:?}",
                head_ptr, err
            );
            return;
        }
    };

    debug!("exit: wake up the robust list: {:?}", list_head);
    for futex_addr in list_head.futexes() {
        if let Err(err) = wake_robust_futex(futex_addr, tid) {
            debug!(
                "exit: cannot wake the robust futex at {:#x}: {:?}",
                futex_addr, err
            );
            return;
        }
    }
}
