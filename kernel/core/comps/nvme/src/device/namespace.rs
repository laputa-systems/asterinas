// SPDX-License-Identifier: MPL-2.0

use aster_block::SECTOR_SIZE;

#[derive(Debug)]
pub(super) struct NvmeNamespace {
    /// Namespace ID reported by the controller.
    pub id: u32,
    /// Total number of logical blocks (NSZE).
    pub nsze: u64,
    pub power_fail_write_unit: u64,
    pub power_fail_boundary: u64,
    pub boundary_offset: u64,
}

impl NvmeNamespace {
    pub(super) fn supports_atomic_write(&self, start: u64, sectors: u64) -> bool {
        if sectors == 0 || sectors > self.power_fail_write_unit {
            return false;
        }
        let Some(end) = start.checked_add(sectors) else {
            return false;
        };
        if end > self.nsze {
            return false;
        }

        if self.power_fail_boundary == 0 || end <= self.boundary_offset {
            return true;
        }
        if start < self.boundary_offset {
            return false;
        }
        (start - self.boundary_offset) / self.power_fail_boundary
            == (end - 1 - self.boundary_offset) / self.power_fail_boundary
    }
}

/// Logical block size in bytes (`2^LBADS` from the active LBA format).
///
/// For now this must match [`SECTOR_SIZE`] so the block layer and NVMe LBAs align.
pub(super) const LBA_SIZE: usize = SECTOR_SIZE;

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn power_fail_atomic_writes_respect_namespace_size_and_boundaries() {
        let namespace = NvmeNamespace {
            id: 1,
            nsze: 20,
            power_fail_write_unit: 4,
            power_fail_boundary: 8,
            boundary_offset: 2,
        };
        assert!(namespace.supports_atomic_write(0, 2));
        assert!(namespace.supports_atomic_write(2, 4));
        assert!(namespace.supports_atomic_write(6, 4));
        assert!(namespace.supports_atomic_write(18, 2));
        assert!(!namespace.supports_atomic_write(0, 0));
        assert!(!namespace.supports_atomic_write(0, 3));
        assert!(!namespace.supports_atomic_write(6, 5));
        assert!(!namespace.supports_atomic_write(8, 4));
        assert!(!namespace.supports_atomic_write(18, 3));
    }
}
