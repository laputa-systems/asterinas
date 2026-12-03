// SPDX-License-Identifier: MPL-2.0

use ostd::mm::{
    Frame, FrameAllocOptions,
    io::{Infallible, util::HasVmReaderWriter},
};

use super::{MultiRead, MultiWrite};
use crate::prelude::*;

/// Independently allocated pages addressed as a wrapping byte buffer.
///
/// Callers serialize access to overlapping ranges and track which bytes have been written.
pub(crate) struct PagedBuffer {
    frames: Vec<Frame<()>>,
    capacity: usize,
}

impl PagedBuffer {
    pub(crate) fn new(capacity: usize) -> Result<Self> {
        Self::new_with(capacity, || {
            Ok(FrameAllocOptions::new().zeroed(false).alloc_frame()?)
        })
    }

    pub(crate) fn new_with(
        capacity: usize,
        mut alloc_frame: impl FnMut() -> Result<Frame<()>>,
    ) -> Result<Self> {
        debug_assert!(capacity.is_power_of_two());
        let count = capacity.div_ceil(PAGE_SIZE);
        let mut frames = Vec::new();
        frames.try_reserve_exact(count).map_err(|_| errno!(ENOMEM))?;
        for _ in 0..count {
            frames.push(alloc_frame()?);
        }
        Ok(Self { frames, capacity })
    }

    pub(crate) fn capacity(&self) -> usize {
        self.capacity
    }

    pub(crate) fn reader(&self, offset: usize, limit: usize) -> VmReader<'_, Infallible> {
        let mut reader = self.frames[offset / PAGE_SIZE].reader();
        reader.skip(offset % PAGE_SIZE).limit(limit.min(self.capacity - offset));
        reader
    }

    pub(crate) fn writer(&self, offset: usize, limit: usize) -> VmWriter<'_, Infallible> {
        let mut writer = self.frames[offset / PAGE_SIZE].writer();
        writer.skip(offset % PAGE_SIZE).limit(limit.min(self.capacity - offset));
        writer
    }

    pub(crate) fn read(
        &self,
        position: usize,
        limit: usize,
        output: &mut dyn MultiWrite,
    ) -> Result<usize> {
        let mut copied = 0;
        while copied < limit {
            let offset = position.wrapping_add(copied) % self.capacity;
            let mut source = self.reader(offset, limit - copied);
            let chunk = source.remain();
            let len = output.write(&mut source)?;
            copied += len;
            if len < chunk {
                break;
            }
        }
        Ok(copied)
    }

    pub(crate) fn write(
        &self,
        position: usize,
        limit: usize,
        input: &mut dyn MultiRead,
    ) -> Result<usize> {
        let mut copied = 0;
        while copied < limit {
            let offset = position.wrapping_add(copied) % self.capacity;
            let mut destination = self.writer(offset, limit - copied);
            let chunk = destination.avail();
            let len = input.read(&mut destination)?;
            copied += len;
            if len < chunk {
                break;
            }
        }
        Ok(copied)
    }
}
