// SPDX-License-Identifier: MPL-2.0
use alloc::fmt;
use core::ptr;

use ostd::sync::{WaitQueue, Waiter, Waker};

use super::{FileLike, InodeHandle};
use crate::{prelude::*, process::{PidChain, PidNamespace}};

pub(crate) type FlockSnapshotRow = (u32, FlockType, Vec<(u32, FlockType)>);

/// Represents a file lock (FLOCK) with an owner and type.
#[derive(Clone)]
struct Flock {
    /// Owner of the lock, which is an opened file descriptor.
    owner: Weak<dyn FileLike>,
    /// Type of the lock, either shared or exclusive.
    type_: FlockType,
    pid: PidChain,
}

impl Flock {
    fn conflicts(&self, other: &Self) -> bool {
        !self.owner.ptr_eq(&other.owner)
            && (self.type_ == FlockType::ExclusiveLock || other.type_ == FlockType::ExclusiveLock)
    }
}

/// Represents a Flock item that can be held in a list of file locks.
/// Each FlockItem contains a lock and a wait queue for threads that are blocked by the lock.
pub(crate) struct FlockItem {
    lock: Flock,
    /// A wait queue for any threads that are blocked by this lock.
    waitqueue: Arc<WaitQueue>,
}

impl FlockItem {
    /// Creates a new FlockItem with the specified owner and lock type.
    pub(crate) fn new(owner: &Arc<dyn FileLike>, type_: FlockType, pid: PidChain) -> Self {
        Self {
            lock: Flock {
                owner: Arc::downgrade(owner),
                type_,
                pid,
            },
            waitqueue: Arc::new(WaitQueue::new()),
        }
    }

    pub(crate) fn visible_pid(&self, ns: &PidNamespace) -> Option<u32> {
        self.lock.pid.nr_in(ns)
    }

    pub(crate) fn type_(&self) -> FlockType {
        self.lock.type_
    }

    /// Checks if this lock has the same owner as another lock.
    pub(crate) fn same_owner_with(&self, other: &Self) -> bool {
        self.lock.owner.ptr_eq(&other.lock.owner)
    }

    /// Returns true if this lock conflicts with another lock.
    /// Two locks conflict if they have different owners and at least one of them is an exclusive lock.
    pub(crate) fn conflict_with(&self, other: &Self) -> bool {
        self.lock.conflicts(&other.lock)
    }

    /// Wakes all threads that are waiting for this lock.
    pub(crate) fn wake_all(&self) {
        self.waitqueue.wake_all();
    }
}

impl Clone for FlockItem {
    fn clone(&self) -> Self {
        Self {
            lock: self.lock.clone(),
            waitqueue: self.waitqueue.clone(),
        }
    }
}

/// When a FlockItem is dropped, it wakes all threads that are waiting for the lock.
impl Drop for FlockItem {
    fn drop(&mut self) {
        self.waitqueue.wake_all();
    }
}

impl Debug for FlockItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Flock")
            .field("owner", &self.lock.owner.as_ptr())
            .field("type_", &self.lock.type_)
            .finish()
    }
}

/// Represents a list of non-POSIX file advisory locks (FLOCK).
/// The list is used to manage file locks and resolve conflicts between them.
struct FlockState {
    held: Vec<FlockItem>,
    waiting: BTreeMap<usize, (Flock, usize, Arc<WaitQueue>)>,
}

pub(crate) struct FlockList {
    inner: Mutex<FlockState>,
}

impl FlockList {
    /// Creates a new FlockList.
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(FlockState { held: Vec::new(), waiting: BTreeMap::new() }),
        }
    }

    pub(crate) fn snapshot(&self, ns: &PidNamespace) -> Vec<FlockSnapshotRow> {
        let state = self.inner.lock();
        let mut rows: Vec<_> = state.held.iter().map(|lock| {
            let pid = if lock.lock.owner.strong_count() == 0 { None } else { lock.visible_pid(ns) };
            (pid, lock.type_(), Vec::new())
        }).collect();
        let blockers: BTreeMap<_, _> = state.held.iter().enumerate().map(|(index, lock)| {
            (Arc::as_ptr(&lock.waitqueue) as usize, index)
        }).collect();
        for (waiting, blocker, _) in state.waiting.values() {
            let Some(pid) = waiting.pid.nr_in(ns) else { continue };
            if let Some(&index) = blockers.get(blocker)
                && waiting.conflicts(&state.held[index].lock)
            {
                rows[index].2.push((pid, waiting.type_));
            }
        }
        rows.into_iter().filter_map(|(pid, type_, waiting)| Some((pid?, type_, waiting))).collect()
    }

    pub(crate) fn snapshot_for_handle(&self, ns: &PidNamespace, handle: &InodeHandle) -> Vec<(u32, FlockType)> {
        self.inner.lock().held.iter().filter_map(|lock| {
            if !ptr::eq(lock.lock.owner.as_ptr() as *const InodeHandle, handle as *const InodeHandle) {
                return None;
            }
            Some((lock.visible_pid(ns)?, lock.type_()))
        }).collect()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.inner.lock().held.is_empty()
    }

    /// Attempts to set a lock on the file.
    ///
    /// If no conflicting locks exist, the lock is set and the function returns `Ok(())`.
    /// If a conflicting lock exists:
    /// - If waker is not `None`, it is added to the conflicting lock's waitqueue, and the function returns `EAGAIN`.
    /// - If waker is `None`, the function returns `EAGAIN`.
    fn try_set_lock(&self, req_lock: &FlockItem, waker: Option<&Arc<Waker>>) -> Result<()> {
        let mut state = self.inner.lock();
        if let Some(waker) = waker
            && let Some((_, _, queue)) = state.waiting.remove(&(Arc::as_ptr(waker) as usize))
        {
            queue.remove(waker);
        }
        if let Some(index) = state.held.iter().position(|lock| req_lock.conflict_with(lock)) {
            if let Some(waker) = waker {
                let queue = state.held[index].waitqueue.clone();
                queue.enqueue(waker.clone());
                let blocker = Arc::as_ptr(&state.held[index].waitqueue) as usize;
                state.waiting.insert(Arc::as_ptr(waker) as usize, (req_lock.lock.clone(), blocker, queue));
            }
            Err(errno!(EAGAIN, "the file is locked"))
        } else {
            match state.held.iter().position(|lock| req_lock.same_owner_with(lock)) {
                Some(index) => state.held[index] = req_lock.clone(),
                None => state.held.push(req_lock.clone()),
            }
            Ok(())
        }
    }

    /// Sets a lock on the file.
    ///
    /// If no conflicting locks exist, the lock is set and the function returns `Ok(())`.
    /// If is_nonblocking is true and a conflicting lock exists, the function returns `EAGAIN`.
    /// Otherwise, the function waits until the lock can be acquired or until it is interrupted by a signal.
    pub(crate) fn set_lock(&self, req_lock: FlockItem, is_nonblocking: bool) -> Result<()> {
        debug!(
            "set_lock with Flock: {:?}, is_nonblocking: {}",
            req_lock, is_nonblocking
        );
        if is_nonblocking {
            self.try_set_lock(&req_lock, None)
        } else {
            let (waiter, waker) = Waiter::new_pair();
            let result = waiter.pause_until(|| {
                let result = self.try_set_lock(&req_lock, Some(&waker));
                if result.is_err_and(|err| err.error() == Errno::EAGAIN) {
                    None
                } else {
                    Some(result)
                }
            });
            let queued = self.inner.lock().waiting.remove(&(Arc::as_ptr(&waker) as usize));
            if let Some((_, _, queue)) = queued {
                queue.remove(&waker);
            }
            result?
        }
    }

    /// Unlocks the specified owner, waking any waiting threads.
    /// If the owner is no longer valid, the lock is removed from the list.
    /// If the owner is valid, the lock is removed from the list and all threads waiting for the lock are woken.
    /// The function does nothing if the owner is not found in the list.
    /// The function is called when the file is closed or the lock is released.
    pub(crate) fn unlock(&self, req_owner: &InodeHandle) {
        debug!("unlock with owner: {:?}", req_owner as *const InodeHandle);
        let mut state = self.inner.lock();
        state.held.retain(|lock| {
            let owner = &lock.lock.owner;
            let remove = owner.strong_count() == 0
                || ptr::eq(owner.as_ptr() as *const InodeHandle, req_owner as *const InodeHandle);
            if remove {
                lock.wake_all();
            }
            !remove
        });
    }
}

impl Default for FlockList {
    fn default() -> Self {
        Self::new()
    }
}

/// Represents the type of a Flock - either shared or exclusive.
#[repr(u16)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FlockType {
    /// Represents a shared lock.
    SharedLock = 0,
    /// Represents an exclusive lock.
    ExclusiveLock = 1,
}
