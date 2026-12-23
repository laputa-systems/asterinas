// SPDX-License-Identifier: MPL-2.0

use alloc::collections::VecDeque;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use super::{RcuDrop, frames::FrameBatches};
use crate::{
    cpu::{AtomicCpuSet, CpuId, CpuSet, PinCurrentCpu, num_cpus},
    mm::frame::{Frame, meta::AnyFrameMeta},
    prelude::*,
    sync::SpinLock,
    task::atomic_mode::AsAtomicModeGuard,
};

/// The number of frame batches kept in reserve for each CPU.
///
/// Unmapping one contiguous range detaches at most 511 entries at either end
/// on each of the three lower page table levels, and 256 entries on the top
/// level. That is 3322 frames, which fit in seven batches.
const RESERVED_BATCHES_PER_CPU: usize = 8;

/// A RCU monitor ensures the completion of _grace periods_ by keeping track
/// of each CPU's passing _quiescent states_.
pub(super) struct RcuMonitor {
    is_monitoring: AtomicBool,
    is_reserve_low: AtomicBool,
    state: SpinLock<State>,
}

impl RcuMonitor {
    /// Creates a new RCU monitor.
    ///
    /// This function is used to initialize a singleton instance of `RcuMonitor`.
    /// The singleton instance is globally accessible via the `RCU_MONITOR`.
    pub(super) fn new() -> Self {
        Self {
            is_monitoring: AtomicBool::new(false),
            is_reserve_low: AtomicBool::new(false),
            state: SpinLock::new(State::new()),
        }
    }

    pub(super) unsafe fn finish_grace_period(&self) {
        // Fast path
        if !self.is_monitoring.load(Relaxed) {
            return;
        }

        // Check if the current GP is complete after passing the quiescent state
        // on the current CPU. If GP is complete, take the callbacks of the current
        // GP.
        let (callbacks, mut frames) = {
            let mut state = self.state.disable_irq().lock();
            let cpu = state.as_atomic_mode_guard().current_cpu();
            if state.current_gp.is_complete() {
                return;
            }

            state.current_gp.finish_grace_period(cpu);
            if !state.current_gp.is_complete() {
                return;
            }

            // Now that the current GP is complete, take its callbacks
            let current = state.current_gp.take_callbacks();

            // Check if we need to watch for a next GP
            if !state.next_callbacks.is_empty() || !state.next_frames.is_empty() {
                state.restart_gp();
            } else {
                self.is_monitoring.store(false, Relaxed);
            }

            current
        };

        // Invoke the callbacks to notify the completion of GP
        for f in callbacks {
            (f)();
        }

        while let Some(mut emptied) = frames.pop_and_drop_frames() {
            let mut state = self.state.disable_irq().lock();
            if state.reserve.num_batches() < state.reserve_size {
                state.reserve.take_batch_from(&mut emptied);
                let is_low = state.reserve.num_batches() < state.reserve_size;
                self.is_reserve_low.store(is_low, Relaxed);
            }
        }
    }

    /// Drops the frames after the grace period.
    ///
    /// This does not need the heap as long as a batch is left in reserve.
    pub(super) fn drop_frames_after_grace_period(
        &self,
        frames: impl Iterator<Item = RcuDrop<Frame<dyn AnyFrameMeta>>>,
    ) {
        let mut state = self.state.disable_irq().lock();

        for frame in frames {
            let State {
                next_frames,
                reserve,
                ..
            } = &mut *state;
            if !next_frames.try_reserve_frame(reserve) {
                crate::error!("No memory left to track unmapped frames");
                abort();
            }
            // SAFETY: The frame will be dropped after the RCU grace period.
            let (frame, panic_guard) = unsafe { RcuDrop::into_inner(frame) };
            next_frames.push_frame(frame);
            panic_guard.forget();
        }

        if state.reserve.num_batches() < state.reserve_size {
            self.is_reserve_low.store(true, Relaxed);
        }

        if !state.next_frames.is_empty() && state.current_gp.is_complete() {
            state.restart_gp();
            self.is_monitoring.store(true, Relaxed);
        }
    }

    /// Returns whether batches are missing from the reserve.
    pub(super) fn is_reserve_low(&self) -> bool {
        self.is_reserve_low.load(Relaxed)
    }

    pub(super) fn after_grace_period<F>(&self, f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        let mut state = self.state.disable_irq().lock();

        state.next_callbacks.push_back(Box::new(f));

        if !state.current_gp.is_complete() {
            return;
        }

        state.restart_gp();
        self.is_monitoring.store(true, Relaxed);
    }
}

struct State {
    current_gp: GracePeriod,
    next_callbacks: Callbacks,
    next_frames: FrameBatches,
    /// Empty batches for the time when the heap is exhausted.
    reserve: FrameBatches,
    reserve_size: usize,
}

impl State {
    fn new() -> Self {
        let reserve_size = RESERVED_BATCHES_PER_CPU * num_cpus();

        Self {
            current_gp: GracePeriod::new(),
            next_callbacks: VecDeque::new(),
            next_frames: FrameBatches::new(),
            reserve: FrameBatches::with_empty_batches(reserve_size),
            reserve_size,
        }
    }

    fn restart_gp(&mut self) {
        let callbacks = core::mem::take(&mut self.next_callbacks);
        let frames = core::mem::replace(&mut self.next_frames, FrameBatches::new());
        self.current_gp.restart(callbacks, frames);
    }
}

type Callbacks = VecDeque<Box<dyn FnOnce() + Send + 'static>>;

struct GracePeriod {
    callbacks: Callbacks,
    frames: FrameBatches,
    cpu_mask: AtomicCpuSet,
    is_complete: bool,
}

impl GracePeriod {
    fn new() -> Self {
        Self {
            callbacks: Callbacks::new(),
            frames: FrameBatches::new(),
            cpu_mask: AtomicCpuSet::new(CpuSet::new_empty()),
            is_complete: true,
        }
    }

    fn is_complete(&self) -> bool {
        self.is_complete
    }

    fn finish_grace_period(&mut self, this_cpu: CpuId) {
        self.cpu_mask.add(this_cpu, Relaxed);

        if self.cpu_mask.load(Relaxed).is_full() {
            self.is_complete = true;
        }
    }

    fn take_callbacks(&mut self) -> (Callbacks, FrameBatches) {
        (
            core::mem::take(&mut self.callbacks),
            core::mem::replace(&mut self.frames, FrameBatches::new()),
        )
    }

    fn restart(&mut self, callbacks: Callbacks, frames: FrameBatches) {
        self.is_complete = false;
        self.cpu_mask.store(&CpuSet::new_empty(), Relaxed);
        self.callbacks = callbacks;
        self.frames = frames;
    }
}
