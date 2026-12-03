// SPDX-License-Identifier: MPL-2.0

use alloc::collections::VecDeque;
use core::{
    ptr::NonNull,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};

use super::non_null::NonNullPtr;
use crate::{
    cpu::{AtomicCpuSet, CpuId, CpuSet, PinCurrentCpu},
    prelude::*,
    sync::SpinLock,
    task::atomic_mode::AsAtomicModeGuard,
};

/// A RCU monitor ensures the completion of _grace periods_ by keeping track
/// of each CPU's passing _quiescent states_.
pub(super) struct RcuMonitor {
    is_monitoring: AtomicBool,
    has_reserved_removals: AtomicBool,
    state: SpinLock<State>,
}

impl RcuMonitor {
    pub(super) fn new() -> Self {
        Self {
            is_monitoring: AtomicBool::new(false),
            has_reserved_removals: AtomicBool::new(false),
            state: SpinLock::new(State::new()),
        }
    }

    pub(super) unsafe fn finish_grace_period(&self) {
        if !self.is_monitoring.load(Relaxed) {
            return;
        }

        let pending = {
            let mut state = self.state.disable_irq().lock();
            let cpu = state.as_atomic_mode_guard().current_cpu();
            if state.current_gp.is_complete {
                return;
            }
            state.current_gp.record_quiescent_state(cpu);
            if !state.current_gp.cpu_mask.load(Relaxed).is_full() {
                return;
            }

            state.current_gp.is_complete = true;
            let current = core::mem::take(&mut state.current_gp.pending);
            if state.next.is_empty() {
                self.is_monitoring.store(false, Relaxed);
            } else {
                let next = core::mem::take(&mut state.next);
                state.current_gp.restart(next);
            }
            self.has_reserved_removals
                .store(state.current_gp.pending.retired.is_some(), Relaxed);
            current
        };

        if let Some(mut retired) = pending.retired {
            retired.dispose();
            let mut state = self.state.disable_irq().lock();
            let spare = state.spare.iter_mut().find(|slot| slot.is_none()).unwrap();
            *spare = Some(retired);
        }
        for f in pending.callbacks {
            (f)();
        }
    }

    /// # Safety
    ///
    /// The current CPU must be outside an RCU read-side critical section.
    pub(super) unsafe fn record_quiescent_state(&self) {
        if !self.has_pending_removals() {
            return;
        }
        let mut state = self.state.disable_irq().lock();
        let cpu = state.as_atomic_mode_guard().current_cpu();
        state.current_gp.record_quiescent_state(cpu);
    }

    pub(super) fn with_retirement_space<T>(
        &self,
        count: usize,
        retire: impl FnOnce(&mut RetiredPointers) -> T,
    ) -> Option<T> {
        if count > MAX_RETIRED_POINTERS {
            return None;
        }
        let mut state = self.state.disable_irq().lock();
        let State {
            current_gp,
            next,
            spare,
        } = &mut *state;
        let retired_slot = if current_gp.is_complete {
            current_gp.restart(Pending::default());
            self.is_monitoring.store(true, Relaxed);
            &mut current_gp.pending.retired
        } else {
            &mut next.retired
        };
        if retired_slot.is_none() {
            *retired_slot = spare.iter_mut().find_map(Option::take);
        }
        let retired = retired_slot.as_mut()?;
        if count > MAX_RETIRED_POINTERS - retired.len {
            return None;
        }
        self.has_reserved_removals.store(true, Relaxed);
        Some(retire(retired))
    }

    pub(super) fn has_pending_removals(&self) -> bool {
        self.has_reserved_removals.load(Relaxed)
    }

    pub(super) fn after_grace_period<F>(&self, f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        let mut state = self.state.disable_irq().lock();
        state.next.callbacks.push_back(Box::new(f));

        if state.current_gp.is_complete {
            let next = core::mem::take(&mut state.next);
            state.current_gp.restart(next);
            self.is_monitoring.store(true, Relaxed);
        }
    }
}

struct State {
    current_gp: GracePeriod,
    next: Pending,
    spare: [Option<Box<RetiredPointers>>; 2],
}

impl State {
    fn new() -> Self {
        Self {
            current_gp: GracePeriod::new(),
            next: Pending::default(),
            spare: core::array::from_fn(|_| Some(Box::new(RetiredPointers::new()))),
        }
    }
}

#[derive(Default)]
struct Pending {
    callbacks: VecDeque<Box<dyn FnOnce() + Send + 'static>>,
    retired: Option<Box<RetiredPointers>>,
}

impl Pending {
    fn is_empty(&self) -> bool {
        self.callbacks.is_empty() && self.retired.is_none()
    }
}

const MAX_RETIRED_POINTERS: usize = 128;

pub(super) struct RetiredPointers {
    pointers: [Option<RetiredPointer>; MAX_RETIRED_POINTERS],
    len: usize,
}

impl RetiredPointers {
    fn new() -> Self {
        Self {
            pointers: [const { None }; MAX_RETIRED_POINTERS],
            len: 0,
        }
    }
    /// # Safety
    ///
    /// The pointer must come from `P::into_raw` and be unpublished before the grace period.
    /// The caller must transfer sole responsibility for disposing of it to this queue.
    pub(super) unsafe fn push<P: NonNullPtr + Send>(&mut self, pointer: NonNull<P::Target>) {
        unsafe fn dispose<P: NonNullPtr>(pointer: NonNull<()>) {
            // SAFETY: The queue only calls this function for a pointer encoded from `P`,
            // after a grace period during which that pointer was no longer published.
            drop(unsafe { P::from_raw(pointer.cast()) });
        }

        self.pointers[self.len] = Some(RetiredPointer {
            pointer: pointer.cast(),
            dispose: dispose::<P>,
        });
        self.len += 1;
    }

    fn dispose(&mut self) {
        for data in &mut self.pointers[..self.len] {
            let retired = data.take().unwrap();
            // SAFETY: The containing batch is taken only after its grace period completes.
            unsafe { (retired.dispose)(retired.pointer) };
        }
        self.len = 0;
    }
}

struct RetiredPointer {
    pointer: NonNull<()>,
    dispose: unsafe fn(NonNull<()>),
}

// SAFETY: The pointer owns a `P: Send`, which can be dropped on any CPU. The function pointer
// carries the matching concrete type and only runs after the corresponding grace period.
unsafe impl Send for RetiredPointer {}

struct GracePeriod {
    pending: Pending,
    cpu_mask: AtomicCpuSet,
    is_complete: bool,
}

impl GracePeriod {
    fn new() -> Self {
        Self {
            pending: Pending::default(),
            cpu_mask: AtomicCpuSet::new(CpuSet::new_empty()),
            is_complete: true,
        }
    }

    fn record_quiescent_state(&mut self, this_cpu: CpuId) {
        if !self.is_complete {
            self.cpu_mask.add(this_cpu, Relaxed);
        }
    }

    fn restart(&mut self, pending: Pending) {
        self.is_complete = false;
        self.cpu_mask.store(&CpuSet::new_empty(), Relaxed);
        self.pending = pending;
    }
}
