// SPDX-License-Identifier: MPL-2.0

use core::ops::Range;

use ostd::{
    sync::{Waiter, Waker},
    timer::{Jiffies, TIMER_FREQ, register_callback_on_cpu},
};
use spin::once::Once;

use super::Vmo;
use crate::{prelude::*, thread::kernel_thread::ThreadOptions};

const CACHES_PER_SCAN: usize = 16;
const PAGES_PER_CACHE: usize = 32;
const SAMPLE_INTERVAL: u64 = TIMER_FREQ / 100;

static CACHES: SpinLock<BTreeMap<usize, Weak<SpinLock<Cache>>>> = SpinLock::new(BTreeMap::new());

#[derive(Debug)]
struct Cache {
    vmo: Arc<Vmo>,
    next_page: u64,
}

#[derive(Debug)]
pub(super) struct ReclaimableCache(Arc<SpinLock<Cache>>);

impl ReclaimableCache {
    pub(super) fn new(vmo: Arc<Vmo>) -> Self {
        let cache = Self(Arc::new(SpinLock::new(Cache { vmo, next_page: 0 })));
        CACHES.lock().insert(cache.key(), Arc::downgrade(&cache.0));
        cache
    }

    pub(super) fn clone_vmo(&self) -> Arc<Vmo> {
        self.0.lock().vmo.clone()
    }

    pub(super) fn reclaim_clean_pages(&self, range: Range<usize>) {
        let Some(mut cache) = self.0.try_lock() else {
            return;
        };
        if let Some(vmo) = Arc::get_mut(&mut cache.vmo) {
            vmo.reclaim_clean_pages(range);
        }
    }

    pub(super) fn key(&self) -> usize {
        Arc::as_ptr(&self.0).addr()
    }
}

impl Drop for ReclaimableCache {
    fn drop(&mut self) {
        CACHES.lock().remove(&self.key());
    }
}

pub(super) fn scan_candidates(next_cache: &mut usize) {
    for _ in 0..CACHES_PER_SCAN {
        let candidate = {
            let caches = CACHES.lock();
            caches
                .range(*next_cache..)
                .next()
                .map(|(&key, cache)| (key, cache.upgrade()))
        };
        let Some((key, candidate)) = candidate else {
            *next_cache = 0;
            break;
        };
        *next_cache = key + 1;
        let Some(candidate) = candidate else {
            continue;
        };
        let Some(mut cache) = candidate.try_lock() else {
            continue;
        };
        let Cache { vmo, next_page } = &mut *cache;
        if let Some(vmo) = Arc::get_mut(vmo) {
            vmo.reclaim_resident_pages(next_page, PAGES_PER_CACHE);
        }
    }
}

/// Starts best-effort reclaim from the BSP after the kernel scheduler is ready.
pub(crate) fn init() {
    static RECLAIM_WAKER: Once<Arc<Waker>> = Once::new();
    let watermark = (crate::vm::mem_total() / 20).clamp(4 * 1024 * 1024, 16 * 1024 * 1024);

    register_callback_on_cpu(move || {
        if Jiffies::elapsed().as_u64().is_multiple_of(SAMPLE_INTERVAL)
            && osdk_frame_allocator::load_total_free_size() < watermark
            && let Some(waker) = RECLAIM_WAKER.get()
        {
            waker.wake_up();
        }
    });

    ThreadOptions::new(move || {
        let (waiter, waker) = Waiter::new_pair();
        RECLAIM_WAKER.call_once(|| waker);
        let mut next_cache = 0;
        loop {
            waiter.wait();
            if osdk_frame_allocator::load_total_free_size() < watermark {
                scan_candidates(&mut next_cache);
            }
        }
    })
    .spawn();
}
