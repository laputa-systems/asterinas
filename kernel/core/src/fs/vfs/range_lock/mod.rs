// SPDX-License-Identifier: MPL-2.0

use core::{fmt, sync::atomic::{AtomicU64, Ordering}};

use ostd::sync::{WaitQueue, Waiter, Waker};
pub(crate) use range::{FileRange, OFFSET_MAX};
use range::{FileRangeChange, OverlapWith};

use crate::{fs::file::FileLike, prelude::*, process::{Pid, PidChain, PidNamespace}};

mod range;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RangeLockOwner {
    Process(usize),
    OpenFile(usize),
}

impl RangeLockOwner {
    pub(crate) fn open_file(handle: &crate::fs::file::InodeHandle) -> Self {
        Self::OpenFile(handle as *const _ as usize)
    }

    pub(crate) fn is_open_file(self) -> bool {
        matches!(self, Self::OpenFile(_))
    }
}

/// The metadata of a POSIX advisory file range lock.
#[derive(Clone)]
struct RangeLock {
    /// File-table identity that owns the lock.
    owner: RangeLockOwner,
    /// PID associated with this lock.
    pid: Pid,
    pid_chain: PidChain,
    file: Weak<dyn FileLike>,
    /// Type of the lock: `F_RDLCK` (read lock), `F_WRLCK` (write lock), or `F_UNLCK` (unlock).
    type_: RangeLockType,
    /// Range of the lock which specifies the portion of the file being locked.
    range: FileRange,
}

impl RangeLock {
    fn visible_pid(&self, ns: &PidNamespace) -> Option<Pid> {
        if self.owner.is_open_file() {
            Some(Pid::MAX)
        } else {
            self.pid_chain.nr_in(ns)
        }
    }

    fn conflicts(&self, other: &Self) -> bool {
        self.owner != other.owner
            && self.range.overlap_with(&other.range).is_some()
            && (self.type_ == RangeLockType::WriteLock || other.type_ == RangeLockType::WriteLock)
    }
}

/// Represents a POSIX advisory file range lock in the kernel.
/// Contains metadata about the lock and the processes waiting for it.
/// The lock is associated with a specific range of the file.
pub(crate) struct RangeLockItem {
    id: u64,
    /// The lock data including its properties.
    lock: RangeLock,
    /// Waiters that are being blocked by this lock.
    waitqueue: Arc<WaitQueue>,
}

impl RangeLockItem {
    /// Creates a new range lock instance.
    ///
    /// The new instance will be associated with the current process and the given lock owner.
    pub(crate) fn new(
        owner: RangeLockOwner,
        pid: Pid,
        pid_chain: PidChain,
        file: &Arc<dyn FileLike>,
        type_: RangeLockType,
        range: FileRange,
    ) -> Self {
        let lock = RangeLock {
            owner,
            pid,
            pid_chain,
            file: Arc::downgrade(file),
            type_,
            range,
        };
        Self {
            id: next_lock_id(),
            lock,
            waitqueue: Arc::new(WaitQueue::new()),
        }
    }

    /// Returns the file-table identity that owns the lock.
    pub(crate) fn owner(&self) -> RangeLockOwner {
        self.lock.owner
    }

    /// Sets the file-table identity that owns the lock.
    pub(crate) fn set_owner(&mut self, owner: RangeLockOwner) {
        self.lock.owner = owner;
    }

    /// Returns the process ID reported for the lock.
    pub(crate) fn pid(&self) -> Pid {
        self.lock.pid
    }

    pub(crate) fn visible_pid(&self, ns: &PidNamespace) -> Option<Pid> {
        self.lock.visible_pid(ns)
    }

    /// Sets the process ID reported for the lock.
    pub(crate) fn set_pid(&mut self, pid: Pid) {
        self.lock.pid = pid;
    }

    /// Returns the type of the lock (READ/WRITE/UNLOCK)
    pub(crate) fn type_(&self) -> RangeLockType {
        self.lock.type_
    }

    /// Sets the type of the lock to the specified type
    pub(crate) fn set_type(&mut self, type_: RangeLockType) {
        self.lock.type_ = type_;
    }

    /// Returns the range of the lock
    pub(crate) fn range(&self) -> FileRange {
        self.lock.range
    }

    /// Sets the range of the lock to the specified range
    pub(crate) fn set_range(&mut self, range: FileRange) {
        self.lock.range = range;
    }

    /// Checks if this lock conflicts with another lock
    /// Returns true if there is a conflict, otherwise false
    pub(crate) fn conflict_with(&self, other: &Self) -> bool {
        self.lock.conflicts(&other.lock)
    }

    /// Checks if this lock overlaps with another lock
    /// Returns an Option that contains the overlap details if they overlap
    pub(crate) fn overlap_with(&self, other: &Self) -> Option<OverlapWith> {
        self.range().overlap_with(&other.range())
    }

    /// Merges the range of this lock with another lock's range
    /// If the merge fails, it will trigger a panic
    pub(crate) fn merge_with(&mut self, other: &Self) {
        self.lock
            .range
            .merge(&other.range())
            .expect("merge range failed");
    }

    /// Returns the starting position of the lock range
    pub(crate) fn start(&self) -> usize {
        self.range().start()
    }

    /// Returns the ending position of the lock range
    pub(crate) fn end(&self) -> usize {
        self.range().end()
    }

    /// Sets a new starting position for the lock range
    /// If the range shrinks, it will wake all waiting processes
    pub(crate) fn set_start(&mut self, new_start: usize) {
        let change = self
            .lock
            .range
            .set_start(new_start)
            .expect("invalid new start");
        if let FileRangeChange::Shrunk = change {
            self.waitqueue.wake_all();
        }
    }

    /// Sets a new ending position for the lock range
    /// If the range shrinks, it will wake all waiting processes
    pub(crate) fn set_end(&mut self, new_end: usize) {
        let change = self.lock.range.set_end(new_end).expect("invalid new end");
        if let FileRangeChange::Shrunk = change {
            self.waitqueue.wake_all();
        }
    }
}

/// Implements the drop trait for RangeLockItem
/// Ensures that all waiting processes are woken when this item goes out of scope
impl Drop for RangeLockItem {
    fn drop(&mut self) {
        self.waitqueue.wake_all();
    }
}

/// Implements the Debug trait for RangeLockItem
/// Customizes the output when the item is printed in debug mode
impl Debug for RangeLockItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RangeLock")
            .field("owner", &self.owner())
            .field("pid", &self.pid())
            .field("type_", &self.type_())
            .field("range", &self.range())
            .finish()
    }
}

/// Implements the Clone trait for RangeLockItem
/// Allows creating a copy of the item with the same properties
impl Clone for RangeLockItem {
    fn clone(&self) -> Self {
        Self {
            id: next_lock_id(),
            lock: self.lock.clone(),
            waitqueue: self.waitqueue.clone(),
        }
    }
}

fn next_lock_id() -> u64 {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    NEXT_ID.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .expect("range lock identifiers exhausted")
}

/// List of File POSIX advisory range locks.
///
/// Rule of ordering:
/// Locks are sorted by file-table owner, then by the starting offset.
///
/// Rule of merging:
/// Adjacent and overlapping locks with same owner and type will be merged.
///
/// Rule of updating:
/// New locks with different type will replace or split the overlapping locks
/// if they have same owner.
struct RangeLockState {
    held: Vec<RangeLockItem>,
    waiting: BTreeMap<usize, (RangeLock, u64, Arc<WaitQueue>)>,
}

pub(crate) struct RangeLockList {
    inner: RwMutex<RangeLockState>,
}

impl RangeLockList {
    pub(crate) fn new() -> Self {
        Self {
            inner: RwMutex::new(RangeLockState { held: Vec::new(), waiting: BTreeMap::new() }),
        }
    }

    pub(crate) fn snapshot(&self, ns: &PidNamespace) -> Vec<(RangeLockOwner, Pid, RangeLockType, usize, usize, Vec<(RangeLockOwner, Pid, RangeLockType, usize, usize)>)> {
        let state = self.inner.read();
        let mut rows: Vec<_> = state.held.iter().map(|lock| {
            (lock.owner(), lock.visible_pid(ns), lock.type_(), lock.start(), lock.end(), Vec::new())
        }).collect();
        let blockers: BTreeMap<_, _> = state.held.iter().enumerate().map(|(index, lock)| {
            (lock.id, index)
        }).collect();
        for (waiting, blocker, _) in state.waiting.values() {
            let Some(pid) = waiting.visible_pid(ns) else { continue };
            if let Some(&index) = blockers.get(blocker)
                && waiting.conflicts(&state.held[index].lock)
            {
                rows[index].5.push((waiting.owner, pid, waiting.type_, waiting.range.start(), waiting.range.end()));
            }
        }
        rows.into_iter().filter_map(|(ofd, pid, type_, start, end, waiting)| {
            Some((ofd, pid?, type_, start, end, waiting))
        }).collect()
    }

    pub(crate) fn snapshot_for_handle(
        &self,
        ns: &PidNamespace,
        owner: RangeLockOwner,
        file: &Arc<dyn FileLike>,
    ) -> Vec<(RangeLockOwner, Pid, RangeLockType, usize, usize)> {
        let open_file = file.as_inode_handle_or_err().ok().map(RangeLockOwner::open_file);
        let file = Arc::downgrade(file);
        self.inner.read().held.iter().filter_map(|lock| {
            if lock.owner() != owner && Some(lock.owner()) != open_file { return None; }
            if !lock.lock.file.ptr_eq(&file) { return None; }
            Some((lock.owner(), lock.visible_pid(ns)?, lock.type_(), lock.start(), lock.end()))
        }).collect()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.inner.read().held.is_empty()
    }

    /// Test whether `lock` may be set.
    ///
    /// If there is a conflict, return the conflicting lock.
    /// Otherwise, return a lock with type `Unlock`.
    pub(crate) fn test_lock(&self, lock: RangeLockItem) -> RangeLockItem {
        debug!("test_lock with RangeLock: {:?}", lock);
        let mut req_lock = lock.clone();
        let list = self.inner.read();
        for existing_lock in list.held.iter() {
            if lock.conflict_with(existing_lock) {
                req_lock.set_owner(existing_lock.owner());
                req_lock.set_pid(existing_lock.pid());
                req_lock.lock.pid_chain = existing_lock.lock.pid_chain.clone();
                req_lock.set_type(existing_lock.type_());
                req_lock.set_range(existing_lock.range());
                return req_lock;
            }
        }
        req_lock.set_type(RangeLockType::Unlock);
        req_lock
    }

    /// Attempts to set a lock on the file.
    ///
    /// If no conflicting locks exist, the lock is set and the function returns `Ok(())`.
    /// If a conflicting lock exists:
    /// - If waker is not `None`, it is added to the conflicting lock's waitqueue, and the function returns `EAGAIN`.
    /// - If waker is `None`, the function returns `EAGAIN`.
    fn try_set_lock(&self, req_lock: &RangeLockItem, waker: Option<&Arc<Waker>>) -> Result<()> {
        let mut state = self.inner.write();
        if let Some(waker) = waker
            && let Some((_, _, queue)) = state.waiting.remove(&(Arc::as_ptr(waker) as usize))
        {
            queue.remove(waker);
        }
        if let Some(index) = state.held.iter().position(|lock| req_lock.conflict_with(lock)) {
            if let Some(waker) = waker {
                let queue = state.held[index].waitqueue.clone();
                queue.enqueue(waker.clone());
                let blocker = state.held[index].id;
                state.waiting.insert(Arc::as_ptr(waker) as usize, (req_lock.lock.clone(), blocker, queue));
            }
            Err(errno!(EAGAIN, "the file is locked"))
        } else {
            Self::insert_lock_into_list(&mut state.held, req_lock);
            Ok(())
        }
    }

    /// Sets a lock on the file.
    ///
    /// If the lock is non-blocking and there is a conflict, return `Err(Errno::EAGAIN)`.
    /// Otherwise, block the current process until the lock can be set or it is interrupted by a signal.
    pub(crate) fn set_lock(&self, req_lock: &RangeLockItem, is_nonblocking: bool) -> Result<()> {
        debug!(
            "set_lock with RangeLock: {:?}, is_nonblocking: {}",
            req_lock, is_nonblocking
        );
        if is_nonblocking {
            self.try_set_lock(req_lock, None)
        } else {
            let (waiter, waker) = Waiter::new_pair();
            let result = waiter.pause_until(|| {
                let result = self.try_set_lock(req_lock, Some(&waker));
                if result.is_err_and(|err| err.error() == Errno::EAGAIN) {
                    None
                } else {
                    Some(result)
                }
            });
            let queued = self.inner.write().waiting.remove(&(Arc::as_ptr(&waker) as usize));
            if let Some((_, _, queue)) = queued {
                queue.remove(&waker);
            }
            result?
        }
    }

    /// Insert a lock into the list.
    fn insert_lock_into_list(
        list: &mut Vec<RangeLockItem>,
        lock: &RangeLockItem,
    ) {
        let first_same_owner_idx = match list.iter().position(|lk| lk.owner() == lock.owner()) {
            Some(idx) => idx,
            None => {
                // Can't find existing locks with same owner.
                list.push(lock.clone());
                return;
            }
        };
        // Insert the lock at the start position with same owner, may breaking
        // the rules of RangeLockList.
        // We will handle the inserted lock with next one to adjust the list to
        // obey the rules.
        list.insert(first_same_owner_idx, lock.clone());
        let mut pre_idx = first_same_owner_idx;
        let mut next_idx = pre_idx + 1;
        let mut merged_existing = false;
        loop {
            if next_idx >= list.len() {
                break;
            }

            let (left, right) = list.split_at_mut(next_idx);
            let pre_lock = &mut left[pre_idx];
            let next_lock = &mut right[0];

            if next_lock.owner() != pre_lock.owner() {
                break;
            }
            if next_lock.type_() == pre_lock.type_() {
                // Same type
                if pre_lock.end() < next_lock.start() {
                    break;
                } else if next_lock.end() < pre_lock.start() {
                    list.swap(pre_idx, next_idx);
                    pre_idx += 1;
                    next_idx += 1;
                } else {
                    // Merge adjacent or overlapping locks
                    if merged_existing {
                        pre_lock.merge_with(next_lock);
                        list.remove(next_idx);
                    } else {
                        next_lock.merge_with(pre_lock);
                        list.remove(pre_idx);
                        merged_existing = true;
                    }
                }
            } else {
                // Different type
                if pre_lock.end() <= next_lock.start() {
                    break;
                } else if next_lock.end() <= pre_lock.start() {
                    list.swap(pre_idx, next_idx);
                    pre_idx += 1;
                    next_idx += 1;
                } else {
                    // Split overlapping locks
                    let overlap_with = pre_lock.overlap_with(next_lock).unwrap();
                    match overlap_with {
                        OverlapWith::ToLeft => {
                            next_lock.set_start(pre_lock.end());
                            break;
                        }
                        OverlapWith::InMiddle => {
                            let right_lk = {
                                let mut r_lk = next_lock.clone();
                                r_lk.set_start(pre_lock.end());
                                r_lk
                            };
                            next_lock.set_end(pre_lock.start());
                            list.swap(pre_idx, next_idx);
                            list.insert(next_idx + 1, right_lk);
                            break;
                        }
                        OverlapWith::ToRight => {
                            next_lock.set_end(pre_lock.start());
                            list.swap(pre_idx, next_idx);
                            pre_idx += 1;
                            next_idx += 1;
                        }
                        OverlapWith::Includes => {
                            // New lock can replace the old one
                            list.remove(next_idx);
                        }
                    }
                }
            }
        }
    }

    /// Unlock the lock.
    ///
    /// The lock will be removed from the list.
    /// Adjacent locks will be merged if they have the same owner and type.
    /// Overlapping locks will be split or merged if they have the same owner.
    pub(crate) fn unlock(&self, lock: &RangeLockItem) {
        debug!("unlock with RangeLock: {:?}", lock);
        let mut state = self.inner.write();
        let list = &mut state.held;
        let mut skipped = 0;
        while let Some(idx) = list
            .iter()
            .skip(skipped)
            .position(|lk| lk.owner() == lock.owner())
        {
            // (idx + skipped) is the original position in list
            let idx = idx + skipped;
            let existing_lock = &mut list[idx];

            let overlap_with = match lock.overlap_with(existing_lock) {
                Some(overlap) => overlap,
                None => {
                    skipped = idx + 1;
                    continue;
                }
            };

            match overlap_with {
                OverlapWith::ToLeft => {
                    existing_lock.set_start(lock.end());
                    break;
                }
                OverlapWith::InMiddle => {
                    // Split the lock
                    let right_lk = {
                        let mut r_lk = existing_lock.clone();
                        r_lk.set_start(lock.end());
                        r_lk
                    };
                    existing_lock.set_end(lock.start());
                    list.insert(idx + 1, right_lk);
                    break;
                }
                OverlapWith::ToRight => {
                    existing_lock.set_end(lock.start());
                    skipped = idx + 1;
                }
                OverlapWith::Includes => {
                    // The lock can be deleted from the list
                    list.remove(idx);
                    skipped = idx;
                }
            }
        }
    }

    /// Removes all locks belonging to `owner`.
    pub(crate) fn unlock_all(&self, owner: RangeLockOwner) {
        let mut state = self.inner.write();
        state.held.retain(|lock| lock.owner() != owner);
    }
}

impl Default for RangeLockList {
    fn default() -> Self {
        Self::new()
    }
}

/// Type of file range lock, aligned with Linux kernel.
/// F_RDLCK = 0, F_WRLCK = 1, F_UNLCK = 2,
#[repr(u16)]
#[derive(Clone, Copy, Debug, PartialEq, TryFromInt)]
pub(crate) enum RangeLockType {
    ReadLock = 0,
    WriteLock = 1,
    Unlock = 2,
}
