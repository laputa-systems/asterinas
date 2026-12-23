// SPDX-License-Identifier: MPL-2.0

//! Storage for unmapped frames that wait for a grace period.
//!
//! Freeing memory must not depend on allocating memory. Frames are therefore
//! collected in page-sized batches, and a reserve of batches covers the time
//! when the heap has nothing left.

use alloc::alloc::{Layout, alloc};
use core::mem::MaybeUninit;

use crate::{
    const_assert,
    mm::{
        PAGE_SIZE,
        frame::{Frame, meta::AnyFrameMeta},
    },
    prelude::*,
};

type AnyFrame = Frame<dyn AnyFrameMeta>;

const FRAMES_PER_BATCH: usize = PAGE_SIZE / size_of::<AnyFrame>() - 2;

const_assert!(size_of::<FrameBatch>() == PAGE_SIZE);

struct FrameBatch {
    next: Option<Box<FrameBatch>>,
    len: usize,
    /// The first `len` entries are initialized.
    frames: [MaybeUninit<AnyFrame>; FRAMES_PER_BATCH],
}

impl FrameBatch {
    /// Allocates an empty batch, or returns `None` if the heap is exhausted.
    fn try_new() -> Option<Box<Self>> {
        // SAFETY: The layout has a non-zero size.
        let ptr = unsafe { alloc(Layout::new::<Self>()) }.cast::<Self>();
        if ptr.is_null() {
            return None;
        }

        // SAFETY: The pointer is valid for writes of `Self` and exclusively
        // owned. `frames` needs no initialization, so all fields are
        // initialized when the box is created. The global allocator returned
        // the pointer for the layout of `Self`.
        unsafe {
            (&raw mut (*ptr).next).write(None);
            (&raw mut (*ptr).len).write(0);
            Some(Box::from_raw(ptr))
        }
    }

    fn drop_frames(&mut self) {
        let len = core::mem::take(&mut self.len);
        for frame in &mut self.frames[..len] {
            // SAFETY: The first `len` entries are initialized. `self.len` is
            // zero now, so no entry is dropped twice.
            unsafe { frame.assume_init_drop() };
        }
    }
}

/// A list of frame batches.
pub(super) struct FrameBatches {
    head: Option<Box<FrameBatch>>,
    num_batches: usize,
}

impl FrameBatches {
    pub(super) const fn new() -> Self {
        Self {
            head: None,
            num_batches: 0,
        }
    }

    pub(super) fn with_empty_batches(num_batches: usize) -> Self {
        let mut batches = Self::new();
        for _ in 0..num_batches {
            batches.push_batch(FrameBatch::try_new().expect("no memory for the frame batches"));
        }
        batches
    }

    pub(super) fn is_empty(&self) -> bool {
        self.head.is_none()
    }

    pub(super) fn num_batches(&self) -> usize {
        self.num_batches
    }

    /// Makes room for one more frame.
    ///
    /// A new batch comes from the heap, or from `reserve` if the heap is
    /// exhausted. This method returns `false` if both have nothing left.
    pub(super) fn try_reserve_frame(&mut self, reserve: &mut FrameBatches) -> bool {
        if let Some(batch) = &self.head
            && batch.len < FRAMES_PER_BATCH
        {
            return true;
        }

        let Some(batch) = FrameBatch::try_new().or_else(|| reserve.pop_batch()) else {
            return false;
        };
        self.push_batch(batch);
        true
    }

    /// Adds a frame.
    ///
    /// # Panics
    ///
    /// Panics if there is no room for the frame.
    pub(super) fn push_frame(&mut self, frame: AnyFrame) {
        let batch = self.head.as_mut().unwrap();
        batch.frames[batch.len].write(frame);
        batch.len += 1;
    }

    /// Removes one batch and drops its frames.
    pub(super) fn pop_and_drop_frames(&mut self) -> Option<Self> {
        let mut batch = self.pop_batch()?;
        batch.drop_frames();

        let mut emptied = Self::new();
        emptied.push_batch(batch);
        Some(emptied)
    }

    /// Moves one batch from `other` to this list.
    pub(super) fn take_batch_from(&mut self, other: &mut Self) {
        if let Some(batch) = other.pop_batch() {
            self.push_batch(batch);
        }
    }

    fn push_batch(&mut self, mut batch: Box<FrameBatch>) {
        batch.next = self.head.take();
        self.head = Some(batch);
        self.num_batches += 1;
    }

    fn pop_batch(&mut self) -> Option<Box<FrameBatch>> {
        let mut batch = self.head.take()?;
        self.head = batch.next.take();
        self.num_batches -= 1;
        Some(batch)
    }
}
