// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::{AtomicU64, Ordering};

use super::{inode::Inode, inode_ext::InodeExt};
use crate::{prelude::*, process::PidNamespace};

struct Entry {
    inode: Weak<dyn Inode>,
    users: usize,
    generation: u64,
}

static INODES: Mutex<BTreeMap<usize, Entry>> = Mutex::new(BTreeMap::new());

pub(crate) struct Registration {
    key: usize,
    inode: Weak<dyn Inode>,
}

fn inode_key(inode: &Arc<dyn Inode>) -> usize {
    Arc::as_ptr(inode) as *const () as usize
}

pub(crate) fn register(inode: &Arc<dyn Inode>) -> Registration {
    static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
    let generation = NEXT_GENERATION.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .expect("lock registry generations exhausted");
    let key = inode_key(inode);
    let inode = Arc::downgrade(inode);
    let mut entries = INODES.lock();
    let entry = entries.entry(key).or_insert_with(|| Entry {
        inode: inode.clone(),
        users: 0,
        generation,
    });
    entry.users += 1;
    entry.generation = generation;
    Registration { key, inode }
}

impl Drop for Registration {
    fn drop(&mut self) {
        {
            let mut entries = INODES.lock();
            entries.get_mut(&self.key).unwrap().users -= 1;
        }
        if let Some(inode) = self.inode.upgrade() {
            prune(&inode);
        }
    }
}

pub(crate) fn prune(inode: &Arc<dyn Inode>) {
    let key = inode_key(inode);
    let generation = {
        let entries = INODES.lock();
        let Some(entry) = entries.get(&key) else { return };
        if entry.users != 0 { return; }
        entry.generation
    };
    let empty = inode.fs_lock_context().is_none_or(|context| {
        context.range_lock_list().is_empty() && context.flock_list().is_empty()
    });
    if !empty { return; }
    let mut entries = INODES.lock();
    if entries.get(&key).is_some_and(|entry| entry.users == 0 && entry.generation == generation) {
        entries.remove(&key);
    }
}

pub(crate) fn snapshot(ns: &PidNamespace) -> Vec<(Arc<dyn Inode>, Lock, Vec<Lock>)> {
    let inodes: Vec<_> = {
        let entries = INODES.lock();
        entries.values().map(|entry| entry.inode.clone()).collect()
    };
    let mut result = Vec::new();
    for inode in inodes.into_iter().filter_map(|inode| inode.upgrade()) {
        let Some(context) = inode.fs_lock_context() else { continue };
        for (ofd, pid, type_, start, end, waiting) in context.range_lock_list().snapshot(ns) {
            let waiting = waiting.into_iter().map(|(ofd, pid, type_, start, end)| {
                Lock::Range { ofd, pid, type_, start, end }
            }).collect();
            result.push((inode.clone(), Lock::Range { ofd, pid, type_, start, end }, waiting));
        }
        for (pid, type_, waiting) in context.flock_list().snapshot(ns) {
            let waiting = waiting.into_iter().map(|(pid, type_)| Lock::Flock { pid, type_ }).collect();
            result.push((inode.clone(), Lock::Flock { pid, type_ }, waiting));
        }
    }
    result
}

pub(crate) enum Lock {
    Range { ofd: super::range_lock::RangeLockOwner, pid: u32, type_: super::range_lock::RangeLockType, start: usize, end: usize },
    Flock { pid: u32, type_: crate::fs::file::flock::FlockType },
}
