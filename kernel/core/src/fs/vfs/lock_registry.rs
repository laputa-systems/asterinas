// SPDX-License-Identifier: MPL-2.0

use super::{inode::Inode, inode_ext::InodeExt};
use crate::{prelude::*, process::PidNamespace};

struct Entry {
    inode: Weak<dyn Inode>,
    users: usize,
}

static INODES: Mutex<BTreeMap<usize, Entry>> = Mutex::new(BTreeMap::new());

pub(crate) struct Registration {
    key: usize,
}

fn inode_key(inode: &Arc<dyn Inode>) -> usize {
    Arc::as_ptr(inode) as *const () as usize
}

pub(crate) fn register(inode: &Arc<dyn Inode>) -> Registration {
    let key = inode_key(inode);
    let mut entries = INODES.lock();
    let entry = entries.entry(key).or_insert_with(|| Entry {
        inode: Arc::downgrade(inode),
        users: 0,
    });
    entry.users += 1;
    Registration { key }
}

fn prune_entry(entries: &mut BTreeMap<usize, Entry>, key: usize) {
    let remove = entries.get(&key).is_some_and(|entry| {
        entry.users == 0 && entry.inode.upgrade().is_none_or(|inode| {
            inode.fs_lock_context().is_none_or(|context| {
                context.range_lock_list().is_empty() && context.flock_list().is_empty()
            })
        })
    });
    if remove {
        entries.remove(&key);
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut entries = INODES.lock();
        entries.get_mut(&self.key).unwrap().users -= 1;
        prune_entry(&mut entries, self.key);
    }
}

pub(crate) fn prune(inode: &Arc<dyn Inode>) {
    prune_entry(&mut INODES.lock(), inode_key(inode));
}

pub(crate) fn snapshot(ns: &PidNamespace) -> Vec<(Arc<dyn Inode>, Lock)> {
    let entries = INODES.lock();
    let mut result = Vec::new();
    for inode in entries.values().filter_map(|entry| entry.inode.upgrade()) {
        let Some(context) = inode.fs_lock_context() else { continue };
        for (pid, type_, start, end) in context.range_lock_list().snapshot(ns) {
            result.push((inode.clone(), Lock::Range { pid, type_, start, end }));
        }
        for (pid, type_) in context.flock_list().snapshot(ns) {
            result.push((inode.clone(), Lock::Flock { pid, type_ }));
        }
    }
    result
}

pub(crate) enum Lock {
    Range { pid: u32, type_: super::range_lock::RangeLockType, start: usize, end: usize },
    Flock { pid: u32, type_: crate::fs::file::flock::FlockType },
}
