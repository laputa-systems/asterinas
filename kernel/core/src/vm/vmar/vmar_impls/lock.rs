// SPDX-License-Identifier: MPL-2.0

use core::ops::Range;

use super::{RssDelta, Vmar, page_fault::PageFaultInfo};
use crate::{prelude::*, vm::perms::VmPerms};

#[derive(Clone, Copy)]
pub(crate) struct MemlockLimit {
    bytes: u64,
    privileged: bool,
}

impl MemlockLimit {
    pub(crate) fn new(bytes: u64, privileged: bool) -> Self {
        Self { bytes, privileged }
    }

    pub(super) fn allows(&self, bytes: usize) -> bool {
        self.privileged || bytes as u64 <= self.bytes / PAGE_SIZE as u64 * PAGE_SIZE as u64
    }
}

impl Vmar {
    pub(crate) fn lock_memory(&self, range: Range<Vaddr>, limit: MemlockLimit) -> Result<()> {
        if !limit.privileged && limit.bytes == 0 {
            return Err(errno!(EPERM, "memory locking is not permitted"));
        }
        if range.is_empty() {
            return Ok(());
        }
        {
            let mut inner = self.inner.write();
            let new_bytes = range.len() - inner.locked_ranges.intersection_bytes(&range);
            let locked_bytes = inner.locked_ranges.bytes().saturating_add(new_bytes);
            if !limit.allows(locked_bytes) {
                return Err(errno!(ENOMEM, "memory locking limit exceeded"));
            }
            let mut next = range.start;
            let mut ranges = Vec::new();
            for mapping in inner.vm_mappings.find(&range) {
                if mapping.map_to_addr() > next {
                    break;
                }
                let end = mapping.map_end().min(range.end);
                if mapping.can_expand() {
                    ranges.push(next..end);
                }
                next = end;
            }
            for range in ranges {
                inner.split_mapping_at(self, range.start);
                inner.split_mapping_at(self, range.end);
                inner.locked_ranges.insert(range.clone());
                inner.merge_mapping_at(self, range.start);
                inner.merge_mapping_at(self, range.end);
            }
            if next < range.end {
                return Err(errno!(ENOMEM, "memory locking range is not mapped"));
            }
        }

        self.populate_locked(range)
    }

    pub(super) fn populate_locked(&self, range: Range<Vaddr>) -> Result<()> {
        let inner = self.inner.read();
        let mut rss_delta = RssDelta::new(self);
        for mapping in inner.vm_mappings.find(&range) {
            let start = range.start.max(mapping.map_to_addr());
            let end = range.end.min(mapping.map_end());
            if inner.locked_ranges.intersection_bytes(&(start..end)) == 0 {
                continue;
            }
            if !mapping.perms().intersects(VmPerms::ALL_PERMS) {
                return Err(errno!(ENOMEM, "memory locking range is inaccessible"));
            }
            let perms = if mapping.is_private_writable() {
                VmPerms::WRITE
            } else {
                VmPerms::READ
            };
            for addr in (start..end).step_by(PAGE_SIZE) {
                if !inner.locked_ranges.contains(addr) {
                    continue;
                }
                let fault = PageFaultInfo::new(addr, perms).force();
                mapping.handle_page_fault(&self.vm_space, &fault, &mut rss_delta)
                    .map_err(|err| match err.error() {
                        Errno::ENOMEM => errno!(EAGAIN, "could not populate locked memory"),
                        _ => errno!(ENOMEM, "could not populate locked memory"),
                    })?;
            }
        }
        Ok(())
    }

    pub(super) fn populate_locked_for_remap(&self, range: Range<Vaddr>) {
        // Linux mremap ignores individual page population failures after a successful resize.
        for addr in (range.start..range.end).step_by(PAGE_SIZE) {
            let _ = self.populate_locked(addr..addr + PAGE_SIZE);
        }
    }

    pub(crate) fn unlock_memory(&self, range: Range<Vaddr>) -> Result<()> {
        if range.is_empty() {
            return Ok(());
        }
        let mut inner = self.inner.write();
        let mut next = range.start;
        for mapping in inner.vm_mappings.find(&range) {
            if mapping.map_to_addr() > next {
                break;
            }
            next = mapping.map_end().min(range.end);
        }
        if next > range.start {
            inner.split_mapping_at(self, range.start);
            inner.split_mapping_at(self, next);
            inner.locked_ranges.remove(&(range.start..next));
            inner.merge_mapping_at(self, range.start);
            inner.merge_mapping_at(self, next);
        }
        if next < range.end {
            return Err(errno!(ENOMEM, "memory unlocking range is not mapped"));
        }
        Ok(())
    }
}
