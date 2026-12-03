// SPDX-License-Identifier: MPL-2.0

use core::ops::Range;

use super::PageCache;
use crate::prelude::*;

/// Tracks page-aligned buffered write ranges owned by one inode.
/// The caller must serialize admission, copying, and explicit sync for that inode.
/// Overlapping writes consume separate credits, so the count conservatively bounds
/// the pages dirtied by buffered writes. Memory-mapped stores do not use these credits.
#[derive(Debug, Default)]
pub(crate) struct BufferedWriteback {
    pending: VecDeque<Range<usize>>,
    pages: usize,
}

impl BufferedWriteback {
    pub(crate) const BATCH_PAGES: usize = 32;
    pub(crate) const DIRTY_PAGES: usize = 2 * Self::BATCH_PAGES;

    /// Reserves credits for page-aligned ranges before copying, including partial writes.
    pub(crate) fn admit(
        &mut self,
        cache: &PageCache,
        write: Range<usize>,
        tail: Option<Range<usize>>,
    ) -> Result<()> {
        let pages = (write.len() + tail.as_ref().map_or(0, |range| range.len())) / PAGE_SIZE;
        debug_assert!(pages <= Self::BATCH_PAGES);
        while self.pages + pages > Self::DIRTY_PAGES {
            let range = self
                .pending
                .front()
                .expect("dirty page credits must have a pending range");
            let errors = cache.writeback_errors();
            let sequence = errors.snapshot().0;
            if let Err(error) = cache.flush_range(range.clone()) {
                if errors.snapshot().0 == sequence {
                    errors.record(error.error() as i32);
                }
                return Err(error);
            }
            self.pages -= range.len() / PAGE_SIZE;
            self.pending.pop_front();
        }

        self.pending
            .try_reserve(1 + usize::from(tail.is_some()))
            .map_err(|_| errno!(ENOMEM, "cannot track dirty buffered ranges"))?;
        for range in tail.into_iter().chain(core::iter::once(write)) {
            if let Some(last) = self.pending.back_mut()
                && last.end == range.start
                && range.end - last.start <= Self::BATCH_PAGES * PAGE_SIZE
            {
                last.end = range.end;
            } else {
                self.pending.push_back(range);
            }
        }
        self.pages += pages;
        Ok(())
    }

    pub(crate) fn clear(&mut self) {
        self.pending.clear();
        self.pages = 0;
    }
}
