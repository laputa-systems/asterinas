// SPDX-License-Identifier: MPL-2.0

//! Tests for clean-page eviction and dirty-page retention during invalidation.
//!
//! Flushing supplies a clean page or an in-flight writeback as preparation;
//! these cases assert whether eviction removes or retains the cached data.

use alloc::vec;

use ostd::{mm::VmIo, prelude::ktest};

use super::base::{self, IoCompletion, IoKind, MockPageCacheBackend};
use crate::{
    prelude::*,
    thread::kernel_thread::ThreadOptions,
    vm::page_cache::{
        CachePageExt, PageCache, PageCacheBackend, PageCacheVmo, VmoMapMode,
        reclaim::scan_candidates,
    },
};

/// Leaves successfully written pages clean, unlocked, and eligible for eviction.
#[ktest]
fn reloads_clean_page() {
    let backend = MockPageCacheBackend::new(1);
    let page_cache = base::new_backend_page_cache(&backend, 1);
    let pattern = vec![0x45; PAGE_SIZE];
    page_cache.write_bytes(0, &pattern).unwrap();

    page_cache.flush_range(0..PAGE_SIZE).unwrap();

    assert_eq!(backend.write_count(0), 1);
    assert_eq!(backend.persisted_page_bytes(0), pattern);
    let (page, _) = page_cache
        .clone_vmo()
        .try_commit_page(0, VmoMapMode::SharedRead)
        .unwrap();
    {
        let locked_page = page
            .try_lock_guard()
            .expect("completed page is still locked");
        assert!(locked_page.state().is_up_to_date());
        assert!(!locked_page.is_writing_back());
    }

    page_cache.evict_range(0..PAGE_SIZE).unwrap();
    let refreshed_pattern = vec![0x67; PAGE_SIZE];
    backend.set_persisted_page_bytes(0, &refreshed_pattern);
    let mut read_buffer = vec![0; PAGE_SIZE];
    page_cache.read_bytes(0, &mut read_buffer).unwrap();
    assert_eq!(backend.read_count(0), 1);
    assert_eq!(read_buffer, refreshed_pattern);
}

/// Retains a page re-dirtied before invalidation reaches its eviction step.
#[ktest]
fn invalidation_keeps_redirty() {
    let backend = MockPageCacheBackend::new(1);
    backend.set_completion(IoKind::Write, IoCompletion::Deferred);
    let page_cache = base::new_locked_backend_page_cache(&backend, 1);
    let vmo = page_cache.read().clone_vmo();
    let first_pattern = vec![0x11; PAGE_SIZE];
    let latest_pattern = vec![0x33; PAGE_SIZE];
    page_cache.write().write_bytes(0, &first_pattern).unwrap();
    let (page, _) = vmo.try_commit_page(0, VmoMapMode::SharedRead).unwrap();

    let result = Arc::new(Mutex::new(None::<Result<()>>));
    let invalidate_thread = {
        let page_cache = page_cache.clone();
        let result = result.clone();
        ThreadOptions::new(move || {
            *result.lock() = Some(page_cache.read().invalidate_range(0..PAGE_SIZE));
        })
        .spawn()
    };

    backend.wait_for_deferred_bios(IoKind::Write, 1);
    // A mapped store bypasses the outer lock while invalidation waits for I/O.
    base::write_first_page_via_vmo(&vmo, &latest_pattern);
    assert!(page.state().is_dirty());
    assert!(backend.complete_next_deferred_bio(IoKind::Write, true));
    invalidate_thread.join();

    assert!(result.lock().take().unwrap().is_ok());
    {
        let locked_page = page.lock_guard();
        assert!(locked_page.state().is_dirty());
        assert!(!locked_page.is_writing_back());
    }
    let mut read_buffer = vec![0; PAGE_SIZE];
    page_cache.read().read_bytes(0, &mut read_buffer).unwrap();
    assert_eq!(read_buffer, latest_pattern);
    assert_eq!(backend.read_count(0), 0);
    assert_eq!(backend.write_count(0), 1);

    // The page retained by invalidation must remain eligible for writeback.
    backend.set_completion(IoKind::Write, IoCompletion::Immediate);
    page_cache.read().flush_range(0..PAGE_SIZE).unwrap();
    assert_eq!(backend.write_count(0), 2);
    assert_eq!(backend.persisted_page_bytes(0), latest_pattern);
}

/// Reclaim drops only idle clean pages and permits a later backend reload.
#[ktest]
fn reclaim_skips_dirty_locked_and_referenced_pages() {
    let backend = MockPageCacheBackend::new(4);
    let mut page_cache = base::new_backend_page_cache(&backend, 4);
    let original = vec![0x45; PAGE_SIZE];
    let replacement = vec![0x67; PAGE_SIZE];
    for index in 0..4 {
        backend.set_persisted_page_bytes(index, &original);
        let mut bytes = vec![0; PAGE_SIZE];
        page_cache.read_bytes(index * PAGE_SIZE, &mut bytes).unwrap();
        assert_eq!(bytes, original);
    }
    let vmo = page_cache.clone_vmo();
    let (referenced, _) = vmo.try_commit_page(PAGE_SIZE, VmoMapMode::SharedRead).unwrap();
    let (locked_page, _) = vmo.try_commit_page(2 * PAGE_SIZE, VmoMapMode::SharedRead).unwrap();
    drop(vmo);
    let locked = locked_page.lock_guard();
    page_cache.write_bytes(3 * PAGE_SIZE, &replacement).unwrap();

    page_cache.reclaim_clean_range(0..4 * PAGE_SIZE);
    for index in 0..4 {
        backend.set_persisted_page_bytes(index, &replacement);
    }
    let mut bytes = vec![0; PAGE_SIZE];
    page_cache.read_bytes(0, &mut bytes).unwrap();
    assert_eq!(bytes, replacement);
    assert_eq!(backend.read_count(0), 2);
    page_cache.read_bytes(PAGE_SIZE, &mut bytes).unwrap();
    assert_eq!(bytes, original);
    assert_eq!(backend.read_count(1), 1);
    drop(locked);
    drop(locked_page);
    page_cache.read_bytes(2 * PAGE_SIZE, &mut bytes).unwrap();
    assert_eq!(bytes, original);
    assert_eq!(backend.read_count(2), 1);
    page_cache.read_bytes(3 * PAGE_SIZE, &mut bytes).unwrap();
    assert_eq!(bytes, replacement);
    assert_eq!(backend.read_count(3), 1);
    drop(referenced);
}

/// One request examines at most its first 64 page indices.
#[ktest]
fn reclaim_scan_is_bounded() {
    const PAGE_COUNT: usize = 65;
    let backend = MockPageCacheBackend::new(PAGE_COUNT);
    let mut page_cache = base::new_backend_page_cache(&backend, PAGE_COUNT);
    let original = vec![0x12; PAGE_SIZE];
    let replacement = vec![0x34; PAGE_SIZE];
    let mut bytes = vec![0; PAGE_SIZE];
    for index in [0, PAGE_COUNT - 1] {
        backend.set_persisted_page_bytes(index, &original);
        page_cache.read_bytes(index * PAGE_SIZE, &mut bytes).unwrap();
        backend.set_persisted_page_bytes(index, &replacement);
    }
    page_cache.reclaim_clean_range(0..PAGE_COUNT * PAGE_SIZE);
    page_cache.read_bytes(0, &mut bytes).unwrap();
    assert_eq!(bytes, replacement);
    page_cache.read_bytes((PAGE_COUNT - 1) * PAGE_SIZE, &mut bytes).unwrap();
    assert_eq!(bytes, original);
}

/// VMO consumers and weak references exclude best-effort reclamation.
#[ktest]
fn reclaim_requires_exclusive_vmo() {
    let backend = MockPageCacheBackend::new(1);
    let mut page_cache = base::new_backend_page_cache(&backend, 1);
    let original = vec![0x12; PAGE_SIZE];
    let replacement = vec![0x34; PAGE_SIZE];
    backend.set_persisted_page_bytes(0, &original);
    let mut bytes = vec![0; PAGE_SIZE];
    page_cache.read_bytes(0, &mut bytes).unwrap();
    backend.set_persisted_page_bytes(0, &replacement);

    let vmo = page_cache.clone_vmo();
    page_cache.reclaim_clean_range(0..PAGE_SIZE);
    drop(vmo);
    let weak = Arc::downgrade(&page_cache.clone_vmo());
    page_cache.reclaim_clean_range(0..PAGE_SIZE);
    page_cache.read_bytes(0, &mut bytes).unwrap();
    assert_eq!(bytes, original);
    drop(weak);
    page_cache.reclaim_clean_range(0..PAGE_SIZE);
    page_cache.read_bytes(0, &mut bytes).unwrap();
    assert_eq!(bytes, replacement);
}

#[ktest]
fn pressure_reclaim_resumes_across_sparse_files_and_respects_vmo_owners() {
    const LAST_PAGE: usize = 80;
    let backend = MockPageCacheBackend::new(LAST_PAGE + 1);
    let backend_dyn: Arc<dyn PageCacheBackend> = backend.clone();
    let page_cache = PageCache::new_with_reclaimable_backend(
        (LAST_PAGE + 1) * PAGE_SIZE,
        Arc::downgrade(&backend_dyn),
    )
    .unwrap();
    let PageCacheVmo::Reclaimable(cache) = &page_cache.0 else {
        panic!("pressure-reclaimable cache was not registered");
    };
    let key = cache.key();
    let scan = || {
        let mut next_cache = key;
        scan_candidates(&mut next_cache);
    };

    let mut buffer = vec![0; PAGE_SIZE];
    for index in (0..32).chain([LAST_PAGE]) {
        page_cache.read_bytes(index * PAGE_SIZE, &mut buffer).unwrap();
    }
    let dirty = vec![0x35; PAGE_SIZE];
    page_cache.write_bytes(0, &dirty).unwrap();

    let vmo = page_cache.clone_vmo();
    let weak = Arc::downgrade(&vmo);
    scan();
    assert_eq!(vmo.nr_committed_pages(), 33);
    drop(vmo);
    scan();
    assert_eq!(page_cache.clone_vmo().nr_committed_pages(), 33);
    drop(weak);

    let (referenced, _) = page_cache
        .clone_vmo()
        .try_commit_page(PAGE_SIZE, VmoMapMode::SharedRead)
        .unwrap();
    scan();
    assert_eq!(page_cache.clone_vmo().nr_committed_pages(), 3);
    scan();
    assert_eq!(page_cache.clone_vmo().nr_committed_pages(), 2);
    drop(referenced);
    scan();
    assert_eq!(page_cache.clone_vmo().nr_committed_pages(), 1);
    page_cache.read_bytes(0, &mut buffer).unwrap();
    assert_eq!(buffer, dirty);
    assert_eq!(backend.read_count(0), 1);
    page_cache.read_bytes(LAST_PAGE * PAGE_SIZE, &mut buffer).unwrap();
    assert_eq!(backend.read_count(LAST_PAGE), 2);
}
