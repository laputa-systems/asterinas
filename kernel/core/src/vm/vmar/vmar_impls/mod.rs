// SPDX-License-Identifier: MPL-2.0

mod access_alien;
mod fork;
mod locked_ranges;
pub(super) mod lock;
pub(super) mod map;
pub(super) mod page_fault;
mod protect;
mod query;
pub(super) mod remap;
mod unmap;

use core::{
    array,
    ops::Range,
    sync::atomic::{AtomicU8, AtomicUsize, Ordering},
};

use align_ext::AlignExt;
use aster_util::per_cpu_counter::PerCpuCounter;
use ostd::{cpu::CpuId, mm::VmSpace};

use super::{
    Rmap, RmapEntry, VMAR_CAP_ADDR, VMAR_LOWEST_ADDR,
    interval_set::{Interval, IntervalSet},
    is_userspace_vaddr, is_userspace_vaddr_range,
    util::{self, get_intersected_range},
    vm_mapping::{MappedMemory, MappedVmo, VmMapping},
};
use crate::{
    prelude::*,
    process::{INIT_STACK_SIZE, Process, ProcessVm, ResourceType},
    vm::page_cache::VmoHandle,
};

/// The upper bound for allocations under the `MAP_32BIT` mmap flag.
#[cfg(target_arch = "x86_64")]
const MAP_32BIT_HIGH_LIMIT: Vaddr = 0x8000_0000;

const MEMBARRIER_UNREGISTERED: u8 = 0;
const MEMBARRIER_REGISTERING: u8 = 1;
const MEMBARRIER_READY: u8 = 2;

/// The VMAR (used to be Virtual Memory Address Region, but now an orphan
/// initialism).
///
/// A VMAR is the address space of a process.
pub(crate) struct Vmar {
    /// VMAR inner
    inner: RwMutex<VmarInner>,
    /// The attached `VmSpace`
    vm_space: Arc<VmSpace>,
    /// The RSS counters
    rss_counters: [PerCpuCounter; NUM_RSS_COUNTERS],
    /// The process VM
    process_vm: ProcessVm,
    /// The number of handles that this `Vmar` has (see [`super::VmarHandle`])
    num_handles: AtomicUsize,
    membarrier_private_expedited: AtomicU8,
    /// Weak self reference
    weak_self: Weak<Self>,
}

pub(crate) struct MemoryUsage {
    pub(crate) virtual_bytes: usize,
    pub(crate) locked_bytes: usize,
    pub(crate) anonymous_resident_pages: usize,
    pub(crate) file_resident_pages: usize,
}

impl Vmar {
    /// Creates a new VMAR.
    ///
    /// This method should only be invoked by [`super::VmarHandle`].
    pub(super) fn new(process_vm: ProcessVm) -> Arc<Self> {
        let inner = VmarInner::new();
        let vm_space = VmSpace::new();
        let rss_counters = array::from_fn(|_| PerCpuCounter::new());
        Arc::new_cyclic(move |weak_self| Vmar {
            inner: RwMutex::new(inner),
            vm_space: Arc::new(vm_space),
            rss_counters,
            process_vm,
            num_handles: AtomicUsize::new(1),
            membarrier_private_expedited: AtomicU8::new(MEMBARRIER_UNREGISTERED),
            weak_self: weak_self.clone(),
        })
    }

    pub(crate) fn begin_private_expedited_registration(&self) {
        let _ = self.membarrier_private_expedited.compare_exchange(MEMBARRIER_UNREGISTERED, MEMBARRIER_REGISTERING, Ordering::SeqCst, Ordering::SeqCst);
    }

    pub(crate) fn finish_private_expedited_registration(&self) {
        self.membarrier_private_expedited.store(MEMBARRIER_READY, Ordering::SeqCst);
    }

    pub(crate) fn private_expedited_registered(&self) -> bool {
        self.membarrier_private_expedited.load(Ordering::SeqCst) == MEMBARRIER_READY
    }

    pub(crate) fn private_expedited_needs_switch_barrier(&self) -> bool {
        self.membarrier_private_expedited.load(Ordering::SeqCst) != MEMBARRIER_UNREGISTERED
    }

    /// Returns mapped and resident memory statistics in bytes and pages.
    pub(crate) fn memory_usage(&self) -> MemoryUsage {
        let inner = self.inner.read();
        MemoryUsage {
            virtual_bytes: inner.total_vm,
            locked_bytes: inner.locked_ranges.bytes(),
            anonymous_resident_pages: self.rss_counters[RssType::Anon as usize].sum_all_cpus(),
            file_resident_pages: self.rss_counters[RssType::File as usize].sum_all_cpus(),
        }
    }

    pub(crate) fn private_writable_mapping_bytes(&self) -> usize {
        self.inner.read().vm_mappings.iter()
            .filter(|mapping| mapping.is_private_writable())
            .map(|mapping| mapping.map_size())
            .sum()
    }

    /// Returns the attached `VmSpace`.
    pub(crate) fn vm_space(&self) -> &Arc<VmSpace> {
        &self.vm_space
    }

    /// Returns the attached `ProcessVm`.
    pub(crate) fn process_vm(&self) -> &ProcessVm {
        &self.process_vm
    }

    /// Returns whether this VMAR has multiple handles.
    pub(crate) fn has_multiple_handles(&self) -> bool {
        self.num_handles.load(Ordering::Relaxed) > 1
    }

    /// Increases the number of handles.
    ///
    /// This method should only be invoked by [`super::VmarHandle`].
    pub(super) fn inc_num_handles(&self) {
        let old_num_handles = self.num_handles.fetch_add(1, Ordering::Relaxed);
        debug_assert_ne!(old_num_handles, 0);
    }

    /// Decreases the number of handles.
    ///
    /// This method should only be invoked by [`super::VmarHandle`].
    pub(super) fn dec_num_handles(&self) {
        let old_num_handles = self.num_handles.fetch_sub(1, Ordering::Relaxed);
        debug_assert_ne!(old_num_handles, 0);
        if old_num_handles == 1 {
            // Clear all the mappings. The last process using this VMAR exited
            // or executed a new program, so this VMAR no longer has a handle.
            self.clear();
        }
    }

    fn add_rss_counter(&self, rss_type: RssType, val: isize) {
        // There are races but updating a remote counter won't cause any problems.
        let cpu_id = CpuId::current_racy();
        self.rss_counters[rss_type as usize].add_on_cpu(cpu_id, val);
    }
}

/// The type representing categories of Resident Set Size (RSS).
///
/// Reference: <https://elixir.bootlin.com/linux/v6.16.5/source/include/linux/mm_types_task.h#L26-L32>
#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, TryFromInt)]
pub(crate) enum RssType {
    File = 0,
    Anon = 1,
}

const NUM_RSS_COUNTERS: usize = 2;

pub(super) struct RssDelta<'a> {
    delta: [isize; NUM_RSS_COUNTERS],
    operated_vmar: &'a Vmar,
}

impl<'a> RssDelta<'a> {
    pub(super) fn new(operated_vmar: &'a Vmar) -> Self {
        Self {
            delta: [0; NUM_RSS_COUNTERS],
            operated_vmar,
        }
    }

    pub(super) fn add(&mut self, rss_type: RssType, increment: isize) {
        self.delta[rss_type as usize] += increment;
    }

    fn get(&self, rss_type: RssType) -> isize {
        self.delta[rss_type as usize]
    }
}

impl Drop for RssDelta<'_> {
    fn drop(&mut self) {
        for i in 0..NUM_RSS_COUNTERS {
            let rss_type = RssType::try_from(i as u32).unwrap();
            let delta = self.get(rss_type);
            self.operated_vmar.add_rss_counter(rss_type, delta);
        }
    }
}

/// A holder for a reverse mapping entry that is to be removed.
///
/// This holds the [`VmoHandle`], so the lock guard for reverse mappings can
/// have a correct lifetime (see [`Self::remove`]).
#[must_use]
struct RmapToRemove {
    vmo: Option<VmoHandle>,
}

impl RmapToRemove {
    pub(self) fn new(vmo: Option<VmoHandle>) -> Self {
        Self { vmo }
    }

    pub(self) fn remove(&mut self, vmar: &Vmar, addr: Vaddr) -> Option<MutexGuard<'_, Rmap>> {
        let mut rmap = self.vmo.as_ref()?.rmap().lock();
        rmap.remove(vmar.weak_self.clone(), addr);
        Some(rmap)
    }
}

struct VmarInner {
    /// The mapped pages and associated metadata.
    ///
    /// When inserting a `VmMapping` into this set, use `insert_try_merge` to
    /// auto-merge adjacent and compatible mappings, or `insert_without_try_merge`
    /// if the mapping is known not mergeable with any neighboring mappings.
    vm_mappings: IntervalSet<Vaddr, VmMapping>,
    /// The total mapped memory in bytes.
    total_vm: usize,
    locked_ranges: locked_ranges::LockedRanges,
}

impl VmarInner {
    const fn new() -> Self {
        Self {
            vm_mappings: IntervalSet::new(),
            total_vm: 0,
            locked_ranges: locked_ranges::LockedRanges::new(),
        }
    }

    /// Returns `Ok` if the calling process may expand its mapped
    /// memory by the passed size.
    fn check_extra_size_fits_rlimit(&self, expand_size: usize) -> Result<()> {
        let Some(process) = Process::current() else {
            // When building a `Process`, the kernel task needs to build
            // some `VmMapping`s, in which case this branch is reachable.
            return Ok(());
        };

        let rlimit_as = process
            .resource_limits()
            .get_rlimit(ResourceType::RLIMIT_AS)
            .get_cur();

        if rlimit_as.saturating_sub(self.total_vm as u64) < expand_size as u64 {
            return Err(errno!(ENOMEM, "the address space size limit is reached"));
        }
        Ok(())
    }

    /// Checks whether `addr..addr + size` is covered by a single `VmMapping`,
    /// and returns the address of the single `VmMapping` if successful.
    fn check_lies_in_single_mapping(&self, addr: Vaddr, size: usize) -> Result<Vaddr> {
        if let Some(vm_mapping) = self
            .vm_mappings
            .find_one(&addr)
            .filter(|vm_mapping| vm_mapping.map_end() - addr >= size)
        {
            Ok(vm_mapping.map_to_addr())
        } else {
            Err(errno!(EFAULT, "the range must lie in a single mapping"))
        }
    }

    /// Inserts a `VmMapping` into the `Vmar`, without attempting to merge with
    /// neighboring mappings.
    ///
    /// The caller must ensure that the given `VmMapping` is not mergeable with
    /// any neighboring mappings.
    ///
    /// Make sure the insertion doesn't exceed address space limit.
    fn insert_without_try_merge(
        &mut self,
        vmar: &Vmar,
        vm_mapping: VmMapping,
        rmap: Option<&mut Rmap>,
    ) {
        self.total_vm += vm_mapping.map_size();

        if let Some(rmap) = rmap {
            rmap.insert(
                vmar.weak_self.clone(),
                RmapEntry {
                    vaddr: vm_mapping.map_to_addr(),
                    offset: vm_mapping.vmo().unwrap().offset(),
                    size: vm_mapping.map_size(),
                    map_mode: vm_mapping.map_mode(),
                },
            );
        }
        self.vm_mappings.insert(vm_mapping);
    }

    /// Inserts a `VmMapping` into the `Vmar`, and attempts to merge it with
    /// neighboring mappings.
    ///
    /// This method will try to merge the `VmMapping` with neighboring mappings
    /// that are adjacent and compatible, in order to reduce fragmentation.
    ///
    /// Make sure the insertion doesn't exceed address space limit.
    fn insert_try_merge(
        &mut self,
        vmar: &Vmar,
        vm_mapping: VmMapping,
        mut rmap: Option<&mut Rmap>,
    ) {
        self.total_vm += vm_mapping.map_size();
        let mut vm_mapping = vm_mapping;
        let addr = vm_mapping.map_to_addr();

        if let Some(prev) = self.vm_mappings.find_prev(&addr)
            && self.locked_ranges.contains(prev.map_end() - 1)
                == self.locked_ranges.contains(vm_mapping.map_to_addr())
        {
            let (new_mapping, to_remove) = vm_mapping.try_merge_with(prev);
            vm_mapping = new_mapping;
            if let Some(addr) = to_remove {
                self.vm_mappings.remove(&addr);
                if let Some(rmap) = rmap.as_deref_mut() {
                    rmap.remove(vmar.weak_self.clone(), addr);
                }
            }
        }

        if let Some(next) = self.vm_mappings.find_next(&addr)
            && self.locked_ranges.contains(vm_mapping.map_end() - 1)
                == self.locked_ranges.contains(next.map_to_addr())
        {
            let (new_mapping, to_remove) = vm_mapping.try_merge_with(next);
            vm_mapping = new_mapping;
            if let Some(addr) = to_remove {
                self.vm_mappings.remove(&addr);
                if let Some(rmap) = rmap.as_deref_mut() {
                    rmap.remove(vmar.weak_self.clone(), addr);
                }
            }
        }

        if let Some(rmap) = rmap {
            rmap.insert(
                vmar.weak_self.clone(),
                RmapEntry {
                    vaddr: vm_mapping.map_to_addr(),
                    offset: vm_mapping.vmo().unwrap().offset(),
                    size: vm_mapping.map_size(),
                    map_mode: vm_mapping.map_mode(),
                },
            );
        }
        self.vm_mappings.insert(vm_mapping);
    }

    fn split_mapping_at(&mut self, vmar: &Vmar, addr: Vaddr) {
        let Some(mapping) = self.vm_mappings.find_one(&addr) else {
            return;
        };
        let start = mapping.map_to_addr();
        if start == addr {
            return;
        }
        let (mapping, mut rmap_to_remove) = self.remove(&start).unwrap();
        let mut rmap = rmap_to_remove.remove(vmar, start);
        let (left, right) = mapping.split(addr);
        self.insert_without_try_merge(vmar, left, rmap.as_deref_mut());
        self.insert_without_try_merge(vmar, right, rmap.as_deref_mut());
    }

    fn merge_mapping_at(&mut self, vmar: &Vmar, addr: Vaddr) {
        let mapping = self.vm_mappings.find_one(&addr).or_else(|| {
            self.vm_mappings.find_prev(&addr).filter(|mapping| mapping.map_end() == addr)
        });
        let Some(start) = mapping.map(|mapping| mapping.map_to_addr()) else {
            return;
        };
        let (mapping, mut rmap_to_remove) = self.remove(&start).unwrap();
        let mut rmap = rmap_to_remove.remove(vmar, start);
        self.insert_try_merge(vmar, mapping, rmap.as_deref_mut());
    }

    /// Removes a `VmMapping` based on the provided key from the `Vmar`.
    fn remove(&mut self, key: &Vaddr) -> Option<(VmMapping, RmapToRemove)> {
        let vm_mapping = self.vm_mappings.remove(key)?;
        self.total_vm -= vm_mapping.map_size();

        let rmap_to_remove =
            RmapToRemove::new(vm_mapping.vmo_for_rmap().map(VmoHandle::clone_handle));

        Some((vm_mapping, rmap_to_remove))
    }

    /// Finds a set of [`VmMapping`]s that intersect with the provided range.
    fn query(&self, range: &Range<Vaddr>) -> impl Iterator<Item = &VmMapping> {
        self.vm_mappings.find(range)
    }

    /// Calculates the total amount of overlap between `VmMapping`s
    /// and the provided range.
    fn count_overlap_size(&self, range: Range<Vaddr>) -> usize {
        let mut sum_overlap_size = 0;
        for vm_mapping in self.vm_mappings.find(&range) {
            let vm_mapping_range = vm_mapping.range();
            let intersected_range = get_intersected_range(&range, &vm_mapping_range);
            sum_overlap_size += intersected_range.end - intersected_range.start;
        }
        sum_overlap_size
    }

    /// Allocates a free region for mapping with a specific offset and size.
    ///
    /// If the provided range is already occupied, return an error.
    fn alloc_free_region_exact(&mut self, offset: Vaddr, size: usize) -> Result<Range<Vaddr>> {
        if self
            .vm_mappings
            .find(&(offset..offset + size))
            .next()
            .is_some()
        {
            return Err(errno!(
                EEXIST,
                "the range contains pages that are already mapped"
            ));
        }

        Ok(offset..(offset + size))
    }

    /// Allocates a free region for mapping with a specific offset and size.
    ///
    /// If the provided range is already occupied, this function truncates all
    /// the mappings that intersect with the range.
    fn alloc_free_region_exact_truncate(
        &mut self,
        vmar: &Vmar,
        offset: Vaddr,
        size: usize,
        rss_delta: &mut RssDelta,
    ) -> Range<Vaddr> {
        let range = offset..offset + size;
        self.locked_ranges.remove(&range);

        let mut mappings_to_remove = Vec::new();
        for vm_mapping in self.vm_mappings.find(&range) {
            mappings_to_remove.push(vm_mapping.map_to_addr());
        }

        for vm_mapping_addr in mappings_to_remove {
            let (vm_mapping, mut rmap_to_remove) = self.remove(&vm_mapping_addr).unwrap();
            let mut rmap = rmap_to_remove.remove(vmar, vm_mapping_addr);

            let vm_mapping_range = vm_mapping.range();
            let intersected_range = get_intersected_range(&range, &vm_mapping_range);

            let (left, taken, right) = vm_mapping.split_range(&intersected_range);
            if let Some(left) = left {
                self.insert_without_try_merge(vmar, left, rmap.as_deref_mut());
            }
            if let Some(right) = right {
                self.insert_without_try_merge(vmar, right, rmap.as_deref_mut());
            }

            // Keep the rmap lock until PTE removal and TLB synchronization finish
            // so reclaim cannot mistake pages still mapped.
            rss_delta.add(taken.rss_type(), -(taken.unmap(&vmar.vm_space) as isize));

            // Note that `rmap` must be dropped before `taken`. Otherwise,
            // there is a possibility of a deadlock because a device mapping
            // may attempt to access its reverse mappings in `Drop`.
            drop(rmap);
            drop(taken);
        }

        range
    }

    /// Allocates a free region for mapping, searching from high address to low address.
    ///
    /// If no such region is found, return an error.
    fn alloc_free_region(&mut self, size: usize, align: usize) -> Result<Range<Vaddr>> {
        // This value represents the highest possible address for a new mapping.
        // For simplicity, we use a fixed value `2048` here. The value contains the following considerations:
        // - The stack fixed padding size.
        // - The stack random padding size.
        // - The future growth of the stack.
        // FIXME: This value should consider the process's actual stack configuration, which may
        // exist in `ResourceLimits`.
        let high_limit = VMAR_CAP_ADDR - INIT_STACK_SIZE - PAGE_SIZE * 2048;
        let low_limit = VMAR_LOWEST_ADDR;
        self.alloc_free_region_in_range(size, align, low_limit, high_limit)
    }

    /// Allocates a free region for mapping that resides below 2 GiB.
    ///
    /// This is specifically used for supporting the `MAP_32BIT` mmap flag.
    #[cfg(target_arch = "x86_64")]
    fn alloc_free_region_below_2gib(&mut self, size: usize, align: usize) -> Result<Range<Vaddr>> {
        let high_limit = MAP_32BIT_HIGH_LIMIT.min(VMAR_CAP_ADDR);
        let low_limit = VMAR_LOWEST_ADDR;
        self.alloc_free_region_in_range(size, align, low_limit, high_limit)
    }

    /// Core logic for `alloc_free_region` and `alloc_free_region_below_2gib`.
    ///
    /// Searches for a free region in `[low_limit, high_limit)`, from high to low.
    fn alloc_free_region_in_range(
        &mut self,
        size: usize,
        align: usize,
        low_limit: Vaddr,
        high_limit: Vaddr,
    ) -> Result<Range<Vaddr>> {
        fn try_alloc_in_hole(
            hole_start: Vaddr,
            hole_end: Vaddr,
            size: usize,
            align: usize,
        ) -> Option<Range<Vaddr>> {
            let start = hole_end.checked_sub(size)?.align_down(align);
            if start >= hole_start {
                Some(start..start + size)
            } else {
                None
            }
        }

        let mut prev_vm_mapping_start = high_limit;
        for vm_mapping in self.vm_mappings.iter().rev() {
            let hole_start = vm_mapping.range().end.max(low_limit);
            let hole_end = prev_vm_mapping_start.min(high_limit);

            if let Some(region) = try_alloc_in_hole(hole_start, hole_end, size, align) {
                return Ok(region);
            }

            prev_vm_mapping_start = vm_mapping.range().start;
            if prev_vm_mapping_start <= low_limit {
                break;
            }
        }

        // Check the hole between `low_limit` and the lowest mapping.
        if prev_vm_mapping_start > low_limit {
            let hole_start = low_limit;
            let hole_end = prev_vm_mapping_start.min(high_limit);
            if let Some(region) = try_alloc_in_hole(hole_start, hole_end, size, align) {
                return Ok(region);
            }
        }

        Err(errno!(ENOMEM, "no free region for mapping can be found"))
    }

    /// Splits and unmaps the found mapping if the new size is smaller.
    /// Enlarges the last mapping if the new size is larger.
    fn resize_mapping(
        &mut self,
        vmar: &Vmar,
        map_addr: Vaddr,
        old_size: usize,
        new_size: usize,
        rss_delta: &mut RssDelta,
    ) -> Result<()> {
        debug_assert_eq!(map_addr % PAGE_SIZE, 0);
        debug_assert_eq!(old_size % PAGE_SIZE, 0);
        debug_assert_eq!(new_size % PAGE_SIZE, 0);

        if new_size == 0 {
            return Err(errno!(EINVAL, "resizing a mapping to zero is invalid"));
        }

        if new_size == old_size {
            return Ok(());
        }

        if !is_userspace_vaddr_range(map_addr, new_size) {
            return Err(errno!(EINVAL, "the address range is not in userspace"));
        }

        if new_size < old_size {
            // Shrink the mapping. The old mapping is larger.
            if map_addr.checked_add(old_size).is_none() {
                return Err(errno!(EINVAL, "the address range overflows"));
            }
            self.alloc_free_region_exact_truncate(
                vmar,
                map_addr + new_size,
                old_size - new_size,
                rss_delta,
            );
            return Ok(());
        }

        // Expand the mapping. The old mapping is smaller.
        let old_map_end = map_addr + old_size;
        self.alloc_free_region_exact(old_map_end, new_size - old_size)
            .map_err(|_| errno!(ENOMEM, "the range contains pages that are already mapped",))?;

        let last_mapping = self.vm_mappings.find_one(&(old_map_end - 1)).unwrap();
        let last_mapping_addr = last_mapping.map_to_addr();
        debug_assert_eq!(last_mapping.map_end(), old_map_end);

        if !last_mapping.can_expand() {
            return Err(errno!(EFAULT, "device mappings cannot be expanded"));
        }

        self.check_extra_size_fits_rlimit(new_size - old_size)?;
        let (last_mapping, mut rmap_to_remove) = self.remove(&last_mapping_addr).unwrap();
        let mut rmap = rmap_to_remove.remove(vmar, last_mapping_addr);
        let last_mapping = last_mapping.enlarge(new_size - old_size);
        self.insert_try_merge(vmar, last_mapping, rmap.as_deref_mut());
        Ok(())
    }
}
