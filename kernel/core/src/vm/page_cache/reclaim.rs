// SPDX-License-Identifier: MPL-2.0

use core::{
    ops::Range,
    sync::atomic::{AtomicU64, Ordering},
};

use ostd::{sync::RcuRemovalBatch, timer::Jiffies};
use spin::once::Once;

use super::Vmo;
use crate::prelude::*;

const CACHES_PER_SCAN: usize = 16;
const PAGES_PER_CACHE: usize = 32;

static CACHES: SpinLock<BTreeMap<usize, Arc<SpinLock<Cache>>>> = SpinLock::new(BTreeMap::new());

#[derive(Debug)]
struct Cache {
    vmo: Arc<Vmo>,
    next_page: u64,
}

struct Watermarks {
    low: usize,
    target: usize,
}

impl Watermarks {
    fn new(total: usize) -> Self {
        let low = (total / 20).clamp(4 * 1024 * 1024, 16 * 1024 * 1024);
        Self {
            low,
            target: low + low / 4,
        }
    }
}

struct ReclaimState {
    next_cache: usize,
    active: bool,
}

impl ReclaimState {
    const fn new() -> Self {
        Self {
            next_cache: 0,
            active: false,
        }
    }

    /// Continues bounded scans beyond the trigger so the next allocations have free-frame headroom.
    fn should_scan(&mut self, free: usize, watermarks: &Watermarks) -> bool {
        let watermark = if self.active {
            watermarks.target
        } else {
            watermarks.low
        };
        self.active = free < watermark;
        self.active
    }
}

#[derive(Debug)]
pub(super) struct ReclaimableCache(Arc<SpinLock<Cache>>);

impl ReclaimableCache {
    pub(super) fn new(vmo: Arc<Vmo>) -> Self {
        let cache = Self(Arc::new(SpinLock::new(Cache { vmo, next_page: 0 })));
        CACHES.lock().insert(cache.key(), cache.0.clone());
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
        // Borrow the registration so dropping the final VMO reference stays with the cache owner.
        let Some(caches) = CACHES.try_lock() else {
            break;
        };
        let Some((&key, candidate)) = caches.range(*next_cache..).next() else {
            *next_cache = 0;
            break;
        };
        *next_cache = key + 1;
        let Some(mut cache) = candidate.try_lock() else {
            continue;
        };
        let Cache { vmo, next_page } = &mut *cache;
        if let Some(vmo) = Arc::get_mut(vmo) {
            vmo.reclaim_resident_pages(next_page, PAGES_PER_CACHE);
        }
    }
}

/// Performs best-effort reclaim before task-context file I/O or a user page fault.
pub(crate) fn reclaim_under_pressure() {
    static WATERMARKS: Once<Watermarks> = Once::new();
    static LAST_SAMPLE: AtomicU64 = AtomicU64::new(0);
    static RECLAIM: SpinLock<ReclaimState> = SpinLock::new(ReclaimState::new());

    let now = Jiffies::elapsed().as_u64();
    let previous = LAST_SAMPLE.load(Ordering::Relaxed);
    if now <= previous
        || LAST_SAMPLE
            .compare_exchange(previous, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    RcuRemovalBatch::poll();

    let watermarks = WATERMARKS.call_once(|| Watermarks::new(crate::vm::mem_total()));
    if let Some(mut reclaim) = RECLAIM.try_lock()
        && reclaim.should_scan(osdk_frame_allocator::load_total_free_size(), watermarks)
    {
        scan_candidates(&mut reclaim.next_cache);
    }
}

#[cfg(ktest)]
mod test {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn reclaim_continues_to_target_after_crossing_low_watermark() {
        let watermarks = Watermarks::new(256 * 1024 * 1024);
        let Watermarks { low, target } = watermarks;
        let mut state = ReclaimState::new();

        assert!(target > low);
        assert!(!state.should_scan(target + 1, &watermarks));
        assert!(!state.should_scan(low, &watermarks));
        assert!(state.should_scan(low - 1, &watermarks));
        assert!(state.should_scan(low, &watermarks));
        assert!(state.should_scan(target - 1, &watermarks));
        assert!(!state.should_scan(target, &watermarks));
        assert!(!state.should_scan(target + 1, &watermarks));
        assert!(!state.should_scan(target - 1, &watermarks));
        assert!(state.should_scan(low - 1, &watermarks));
    }
}
