// SPDX-License-Identifier: MPL-2.0

use alloc::collections::{BTreeMap, btree_map::Entry};
use core::{fmt, num::NonZeroUsize};

use device_id::DeviceId;
use ostd::sync::Mutex;

use crate::BlockDevice;

/// Access held by a filesystem, a stacked device, or an operation on a raw disk.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlockAccess {
    Shared,
    Exclusive,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BlockAccessConflict;

impl fmt::Display for BlockAccessConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("block device has a conflicting access claim")
    }
}

impl core::error::Error for BlockAccessConflict {}

/// Keeps an access claim until dropped. A partition shares the claim of its parent disk.
#[must_use]
#[derive(Debug)]
pub struct BlockAccessGuard {
    disk: DeviceId,
}

impl BlockAccessGuard {
    /// Acquires an access claim for a disk or one of its partitions.
    ///
    /// # Errors
    /// Returns a conflict when an exclusive claimant or incompatible existing
    /// holder prevents the requested access.
    pub fn acquire(device: &dyn BlockDevice, access: BlockAccess) -> Result<Self, BlockAccessConflict> {
        let disk = device.partition_disk().map_or_else(|| device.id(), |disk| disk.id());
        Self::acquire_disk(disk, access)
    }

    fn acquire_disk(disk: DeviceId, access: BlockAccess) -> Result<Self, BlockAccessConflict> {
        let mut claims = DISK_CLAIMS.lock();
        match claims.entry(disk) {
            Entry::Vacant(entry) => {
                entry.insert(match access {
                    BlockAccess::Shared => Claims::Shared(NonZeroUsize::MIN),
                    BlockAccess::Exclusive => Claims::Exclusive,
                });
            }
            Entry::Occupied(mut entry) => match (entry.get_mut(), access) {
                (Claims::Shared(count), BlockAccess::Shared) => {
                    *count = count.checked_add(1).ok_or(BlockAccessConflict)?;
                }
                _ => return Err(BlockAccessConflict),
            },
        }
        Ok(Self { disk })
    }
}

impl Drop for BlockAccessGuard {
    fn drop(&mut self) {
        let mut claims = DISK_CLAIMS.lock();
        let Entry::Occupied(mut entry) = claims.entry(self.disk) else {
            unreachable!("a live block access guard always has a claim");
        };
        if let Claims::Shared(count) = entry.get_mut()
            && let Some(remaining) = NonZeroUsize::new(count.get() - 1)
        {
            *count = remaining;
            return;
        }
        entry.remove();
    }
}

enum Claims {
    Shared(NonZeroUsize),
    Exclusive,
}

static DISK_CLAIMS: Mutex<BTreeMap<DeviceId, Claims>> = Mutex::new(BTreeMap::new());

#[cfg(ktest)]
mod tests {
    use alloc::sync::Arc;

    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn exclusive_access_waits_for_all_shared_holders_to_release_the_disk() {
        let disk = DeviceId::null();
        let first = BlockAccessGuard::acquire_disk(disk, BlockAccess::Shared).unwrap();
        let second = BlockAccessGuard::acquire_disk(disk, BlockAccess::Shared).unwrap();
        assert!(BlockAccessGuard::acquire_disk(disk, BlockAccess::Exclusive).is_err());
        drop(first);
        assert!(BlockAccessGuard::acquire_disk(disk, BlockAccess::Exclusive).is_err());
        drop(second);

        let exclusive = Arc::new(BlockAccessGuard::acquire_disk(disk, BlockAccess::Exclusive).unwrap());
        let worker = exclusive.clone();
        drop(exclusive);
        assert!(BlockAccessGuard::acquire_disk(disk, BlockAccess::Shared).is_err());
        assert!(BlockAccessGuard::acquire_disk(disk, BlockAccess::Exclusive).is_err());
        drop(worker);
        assert!(BlockAccessGuard::acquire_disk(disk, BlockAccess::Shared).is_ok());
    }
}
