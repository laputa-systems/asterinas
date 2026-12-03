// SPDX-License-Identifier: MPL-2.0

use crate::{
    prelude::*,
    process::{Uid, UserNamespace, credentials::capabilities::CapSet, posix_thread::AsPosixThread},
    security::lsm::hooks::{self, CapableContext},
    thread::Thread,
};

pub(super) const UNPRIVILEGED_MAX_CAPACITY: usize = 1024 * 1024;
const USER_SOFT_PAGE_LIMIT: usize = 16_384;
const MIN_DEFAULT_PAGES: usize = 2;

static USER_PAGES: Mutex<Vec<(Uid, usize)>> = Mutex::new(Vec::new());

pub(super) struct PipeCaller {
    pub(super) uid: Uid,
    pub(super) can_exceed_capacity_limit: bool,
    pub(super) can_exceed_user_limit: bool,
}

impl PipeCaller {
    pub(super) fn current() -> Self {
        if let Some(thread) = Thread::current()
            && let Some(posix_thread) = thread.as_posix_thread()
        {
            let initial_namespace = UserNamespace::get_init_singleton();
            let capable = |capability| {
                hooks::on_capable(CapableContext::new(
                    initial_namespace.as_ref(),
                    posix_thread,
                    capability,
                ))
                .is_ok()
            };
            let can_exceed_capacity_limit = capable(CapSet::SYS_RESOURCE);
            return Self {
                uid: posix_thread.credentials().ruid(),
                can_exceed_capacity_limit,
                can_exceed_user_limit: can_exceed_capacity_limit || capable(CapSet::SYS_ADMIN),
            };
        }
        Self {
            uid: Uid::new_root(),
            can_exceed_capacity_limit: true,
            can_exceed_user_limit: true,
        }
    }
}

pub(super) struct PipePages {
    owner: Uid,
    count: usize,
}

impl PipePages {
    pub(super) fn new(owner: Uid, preferred: usize, enforce_limit: bool) -> Result<Self> {
        let mut accounts = USER_PAGES.lock();
        let usage = Self::user_usage(&mut accounts, owner)?;
        let pages = if enforce_limit && usage.saturating_add(preferred) > USER_SOFT_PAGE_LIMIT {
            MIN_DEFAULT_PAGES.min(preferred)
        } else {
            preferred
        };
        *usage = usage.checked_add(pages).ok_or_else(|| errno!(ENOMEM))?;
        Ok(Self { owner, count: pages })
    }

    pub(super) fn count(&self) -> usize {
        self.count
    }

    pub(super) fn reserve(&self, additional: usize, enforce_limit: bool) -> Result<Self> {
        let mut accounts = USER_PAGES.lock();
        let usage = Self::user_usage(&mut accounts, self.owner)?;
        let new_usage = usage.checked_add(additional).ok_or_else(|| errno!(ENOMEM))?;
        if enforce_limit && new_usage > USER_SOFT_PAGE_LIMIT {
            return Err(errno!(EPERM, "pipe capacity exceeds the user page limit"));
        }
        *usage = new_usage;
        Ok(Self { owner: self.owner, count: additional })
    }

    pub(super) fn merge(&mut self, mut reserved: Self) {
        debug_assert_eq!(self.owner, reserved.owner);
        self.count += core::mem::take(&mut reserved.count);
    }

    pub(super) fn release(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        let mut accounts = USER_PAGES.lock();
        let index = accounts
            .iter()
            .position(|(uid, _)| *uid == self.owner)
            .expect("a charged pipe keeps its owner's account");
        accounts[index].1 -= count;
        self.count -= count;
        if accounts[index].1 == 0 {
            accounts.swap_remove(index);
        }
    }

    fn user_usage(accounts: &mut Vec<(Uid, usize)>, owner: Uid) -> Result<&mut usize> {
        let index = if let Some(index) = accounts.iter().position(|(uid, _)| *uid == owner) {
            index
        } else {
            accounts.try_reserve(1).map_err(|_| errno!(ENOMEM))?;
            accounts.push((owner, 0));
            accounts.len() - 1
        };
        Ok(&mut accounts[index].1)
    }
}

impl Drop for PipePages {
    fn drop(&mut self) {
        self.release(self.count);
    }
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn pipe_quota_charges_owner_and_releases_unused_reservations() {
        let owner = Uid::new(65_533);
        let mut existing = PipePages::new(owner, USER_SOFT_PAGE_LIMIT - 2, true).unwrap();
        let attempt = existing.reserve(2, true).unwrap();
        assert_eq!(existing.reserve(1, true).err().unwrap().error(), Errno::EPERM);
        let small = PipePages::new(owner, 16, true).unwrap();
        assert_eq!(small.count(), 2);
        drop(small);
        drop(attempt);

        let reserved = existing.reserve(2, true).unwrap();
        existing.merge(reserved);
        assert_eq!(existing.count(), USER_SOFT_PAGE_LIMIT);
        assert_eq!(existing.reserve(1, true).err().unwrap().error(), Errno::EPERM);
        existing.release(1);
        assert!(existing.reserve(1, true).is_ok());
        drop(existing);

        let fresh = PipePages::new(owner, 16, true).unwrap();
        assert_eq!(fresh.count(), 16);
    }
}
