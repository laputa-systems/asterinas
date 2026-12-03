// SPDX-License-Identifier: MPL-2.0

use core::{
    ptr::NonNull,
    sync::atomic::{AtomicBool, Ordering},
};

use spin::once::Once;

use super::{RcuOption, non_null::NonNullPtr};
use crate::{
    cpu::{CpuSet, PinCurrentCpu},
    prelude::*,
    sync::SpinLock,
    task::atomic_mode::{AsAtomicModeGuard, might_sleep},
};

const MAX_RETIRED_POINTERS: usize = 128;

static STATE: Once<SpinLock<RetirementState>> = Once::new();
static PENDING: AtomicBool = AtomicBool::new(false);

struct RetirementState {
    current: Option<Box<RetiredPointers>>,
    next: Option<Box<RetiredPointers>>,
    spare: [Option<Box<RetiredPointers>>; 2],
    quiescent_cpus: CpuSet,
}

pub(super) fn init() {
    STATE.call_once(|| {
        SpinLock::new(RetirementState {
            current: None,
            next: None,
            spare: core::array::from_fn(|_| Some(Box::new(RetiredPointers::new()))),
            quiescent_cpus: CpuSet::new_empty(),
        })
    });
}

/// Space reserved for removing RCU pointers without allocating callback storage.
pub struct RcuRemovalBatch<'a> {
    retired: &'a mut RetiredPointers,
    remaining: usize,
}

impl RcuRemovalBatch<'_> {
    /// Runs `remove` after reserving space for all requested removals.
    ///
    /// Returns `None` without calling `remove` when the requested space is unavailable.
    /// The closure runs in atomic context and may only update RCU cells through
    /// the supplied batch.
    pub fn try_reserve<T>(
        count: usize,
        remove: impl FnOnce(&mut RcuRemovalBatch<'_>) -> T,
    ) -> Option<T> {
        if count > MAX_RETIRED_POINTERS {
            return None;
        }
        let mut state = STATE.get().unwrap().disable_irq().lock();
        let RetirementState {
            current,
            next,
            spare,
            ..
        } = &mut *state;
        let retired_slot = if current.is_some() { next } else { current };
        if retired_slot.is_none() {
            *retired_slot = spare.iter_mut().find_map(Option::take);
        }
        let retired = retired_slot.as_mut()?;
        if count > MAX_RETIRED_POINTERS - retired.len {
            return None;
        }
        PENDING.store(true, Ordering::Relaxed);
        let mut batch = RcuRemovalBatch {
            retired,
            remaining: count,
        };
        Some(remove(&mut batch))
    }

    /// Unpublishes the pointer in `cell` and drops it after a grace period.
    ///
    /// # Panics
    ///
    /// Panics if the batch has no unused reservation.
    pub fn clear<P: NonNullPtr + Send>(&mut self, cell: &RcuOption<P>) {
        assert!(self.remaining != 0);
        self.remaining -= 1;
        let old = cell.0.ptr.swap(core::ptr::null_mut(), Ordering::AcqRel);
        if let Some(old) = NonNull::new(old) {
            // SAFETY: The swap exclusively unpublishes this pointer. The batch holds the
            // retirement lock, so all CPU reports for its grace period follow removal.
            unsafe { self.retired.push::<P>(old) };
        }
    }

    /// Advances reserved removals and invokes their destructors if their grace period ended.
    ///
    /// Call from task context outside atomic sections. This does not process ordinary RCU callbacks.
    pub fn poll() {
        if !PENDING.load(Ordering::Relaxed) {
            return;
        }
        might_sleep();
        if crate::IN_BOOTSTRAP_CONTEXT.load(Ordering::Relaxed) {
            return;
        }

        // SAFETY: `might_sleep()` verifies that preemption and IRQs are enabled.
        unsafe { finish_grace_period() };
    }
}

/// # Safety
///
/// The current CPU must be outside an RCU read-side critical section.
pub(super) unsafe fn record_quiescent_state() {
    if !PENDING.load(Ordering::Relaxed) {
        return;
    }
    let mut state = STATE.get().unwrap().disable_irq().lock();
    let cpu = state.as_atomic_mode_guard().current_cpu();
    if state.current.is_some() {
        state.quiescent_cpus.add(cpu);
    }
}

/// # Safety
///
/// The current task must be outside an RCU read-side critical section.
pub(super) unsafe fn finish_grace_period() {
    if !PENDING.load(Ordering::Relaxed) {
        return;
    }
    let retired = {
        let mut state = STATE.get().unwrap().disable_irq().lock();
        if state.current.is_none() {
            return;
        }
        let cpu = state.as_atomic_mode_guard().current_cpu();
        state.quiescent_cpus.add(cpu);
        if !state.quiescent_cpus.is_full() {
            return;
        }
        state.quiescent_cpus = CpuSet::new_empty();
        let next = state.next.take();
        PENDING.store(next.is_some(), Ordering::Relaxed);
        core::mem::replace(&mut state.current, next)
    };
    if let Some(mut retired) = retired {
        retired.dispose();
        let mut state = STATE.get().unwrap().disable_irq().lock();
        let spare = state.spare.iter_mut().find(|slot| slot.is_none()).unwrap();
        *spare = Some(retired);
    }
}

struct RetiredPointers {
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
    unsafe fn push<P: NonNullPtr + Send>(&mut self, pointer: NonNull<P::Target>) {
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
