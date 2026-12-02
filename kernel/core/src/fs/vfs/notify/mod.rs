// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use atomic_integer_wrapper::define_atomic_version_of_integer_like_type;
use bitflags::bitflags;

use crate::{
    fs::{
        file::{AccessMode, FileCommon, FileLike, InodeType, StatusFlags},
        vfs::path::Path,
    },
    prelude::*,
};

pub(crate) mod inotify;

use crate::fs::vfs::{inode::Inode, inode_ext::InodeExt};
use crate::fs::vfs::file_system::FileSystem;

/// Publishes filesystem events to subscribers.
///
/// Each inode has an associated `FsEventPublisher` that maintains a list of
/// subscribers interested in filesystem events. When an event occurs, the publisher
/// notifies all subscribers whose interesting events match the event.
pub(crate) struct FsEventPublisher {
    /// List of FS event subscribers.
    subscribers: RwLock<Vec<Arc<dyn FsEventSubscriber>>>,
    /// All interesting FS event types (aggregated from all subscribers).
    all_interesting_events: AtomicFsEvents,
    /// Whether this publisher still accepts new subscribers.
    accepts_new_subscribers: AtomicBool,
}

impl Debug for FsEventPublisher {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("FsEventPublisher")
            .field("num_subscribers", &self.subscribers.read().len())
            .finish_non_exhaustive()
    }
}

impl Default for FsEventPublisher {
    fn default() -> Self {
        Self::new()
    }
}

impl FsEventPublisher {
    pub(crate) fn new() -> Self {
        Self {
            subscribers: RwLock::new(Vec::new()),
            all_interesting_events: AtomicFsEvents::new(FsEvents::empty()),
            accepts_new_subscribers: AtomicBool::new(true),
        }
    }

    /// Adds a subscriber to this publisher.
    pub(crate) fn add_subscriber(&self, subscriber: Arc<dyn FsEventSubscriber>) -> bool {
        let mut subscribers = self.subscribers.write();

        // This check must be done after locking `self.subscribers.write()` to avoid race
        // conditions.
        if !self.accepts_new_subscribers.load(Ordering::Relaxed) {
            return false;
        }

        let current = self.all_interesting_events.load(Ordering::Relaxed);
        self.all_interesting_events
            .store(current | subscriber.interesting_events(), Ordering::Relaxed);

        subscriber.on_added();
        subscribers.push(subscriber);

        true
    }

    /// Removes a subscriber from this publisher.
    pub(crate) fn remove_subscriber(&self, subscriber: &Arc<dyn FsEventSubscriber>) -> bool {
        let mut subscribers = self.subscribers.write();

        let Some(index) = subscribers.iter().position(|m| Arc::ptr_eq(m, subscriber)) else {
            return false;
        };
        let (_, dispatch) = subscriber.queue_event(FsEvents::IN_IGNORED, 0, None);
        subscriber.on_removed();
        subscribers.remove(index);
        self.retain_and_recalc_events(&mut subscribers, |_| true);
        drop(subscribers);
        if let Some(dispatch) = dispatch { dispatch.flush_events(); }
        true
    }

    fn unmount_and_remove_subscribers(&self) -> usize {
        self.accepts_new_subscribers.store(false, Ordering::Relaxed);
        let mut subscribers = self.subscribers.write();
        let removed = core::mem::take(&mut *subscribers);
        let mut pending = Vec::new();
        for subscriber in &removed {
            pending.extend(subscriber.queue_event(FsEvents::UNMOUNT, 0, None).1);
            pending.extend(subscriber.queue_event(FsEvents::IN_IGNORED, 0, None).1);
            subscriber.on_removed();
        }
        let count = removed.len();
        self.all_interesting_events.store(FsEvents::empty(), Ordering::Relaxed);
        drop(subscribers);
        flush_pending(pending);
        count
    }

    fn stage_inode_removal(&self) -> Vec<Arc<dyn EventDispatch>> {
        self.accepts_new_subscribers.store(false, Ordering::Relaxed);
        let mut subscribers = self.subscribers.write();
        let removed = core::mem::take(&mut *subscribers);
        let mut pending = Vec::new();
        for subscriber in &removed {
            let (oneshot, dispatch) = subscriber.queue_event(FsEvents::DELETE_SELF, 0, None);
            pending.extend(dispatch);
            if !oneshot { pending.extend(subscriber.queue_event(FsEvents::IN_IGNORED, 0, None).1); }
            subscriber.on_removed();
        }
        self.all_interesting_events.store(FsEvents::empty(), Ordering::Relaxed);
        pending
    }

    /// Broadcasts an event to all the subscribers of this publisher.
    pub(crate) fn publish_event(&self, events: FsEvents, name: Option<Vec<u8>>) {
        self.publish_event_with_cookie(events, 0, name);
    }

    fn publish_event_with_cookie(&self, events: FsEvents, cookie: u32, name: Option<Vec<u8>>) {
        let interesting = self.all_interesting_events.load(Ordering::Relaxed);
        if !interesting.intersects(events) {
            return;
        }

        let mut subscribers = self.subscribers.write();
        let snapshot = subscribers.clone();
        let mut pending = Vec::new();
        for subscriber in &snapshot {
            let (oneshot, dispatch) = subscriber.queue_event(events, cookie, name.clone());
            pending.extend(dispatch);
            if oneshot {
                subscriber.on_removed();
            }
        }
        self.retain_and_recalc_events(&mut subscribers, |m| !m.is_oneshot_and_dead());
        drop(subscribers);
        drop(snapshot);
        flush_pending(pending);
    }

    /// Updates the aggregated events when a subscriber's interesting events change.
    pub(crate) fn update_subscriber_events(
        &self,
        subscriber: &Arc<dyn FsEventSubscriber>,
        update: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        // Take a write lock to avoid race conditions that may change `all_interesting_events` to
        // an outdated value.
        let mut subscribers = self.subscribers.write();
        if !subscribers.iter().any(|existing| Arc::ptr_eq(existing, subscriber)) {
            return Ok(false);
        }
        update()?;
        self.retain_and_recalc_events(&mut subscribers, |_| true);
        Ok(true)
    }

    /// Retains only the subscribers specified by the predicate and recalculates the aggregated
    /// interesting events.
    fn retain_and_recalc_events<F>(
        &self,
        subscribers: &mut Vec<Arc<dyn FsEventSubscriber>>,
        mut pred: F,
    ) where
        F: FnMut(&Arc<dyn FsEventSubscriber>) -> bool,
    {
        let mut new_events = FsEvents::empty();
        subscribers.retain(|subscriber| {
            if pred(subscriber) {
                new_events |= subscriber.interesting_events();
                true
            } else {
                false
            }
        });
        self.all_interesting_events
            .store(new_events, Ordering::Relaxed);
    }

    /// Finds a subscriber and applies an action if found.
    ///
    /// The matcher should return `Some(T)` if the subscriber matches and processing
    /// should stop, or `None` to continue searching.
    #[expect(dead_code)]
    pub(crate) fn find_subscriber_and_process<F, T>(&self, mut matcher: F) -> Option<T>
    where
        F: FnMut(&Arc<dyn FsEventSubscriber>) -> Option<T>,
    {
        let subscribers = self.subscribers.read();
        for subscriber in subscribers.iter() {
            if let Some(result) = matcher(subscriber) {
                return Some(result);
            }
        }
        None
    }
}

/// Represents a subscriber to filesystem events on an `FsEventPublisher`.
///
/// A subscriber receives notifications from a publisher when filesystem events occur
/// that match the subscriber's interesting events. The subscriber specifies which events
/// it is interested in using `FsEvents`, which define the types of events (e.g.,
/// read, write, modify, delete) the subscriber wants to be notified about. When an event
/// occurs, the publisher (attached to an inode) broadcasts it to all subscribers whose
/// interesting events match the event type.
pub(crate) trait FsEventSubscriber: Any + Send + Sync {
    /// Stages a filesystem event and returns its deferred wakeup.
    ///
    /// The first return value indicates that a one-shot subscriber was consumed.
    /// Otherwise, [`Self::is_oneshot_and_dead`] should be implemented correspondingly.
    ///
    /// Invariant: This method must not sleep or perform blocking operations. The publisher
    /// may hold a spin lock when calling this method.
    fn queue_event(&self, events: FsEvents, cookie: u32, name: Option<Vec<u8>>) -> (bool, Option<Arc<dyn EventDispatch>>);

    fn on_added(&self);

    fn on_removed(&self);

    /// Returns the events that this subscriber is interested in.
    fn interesting_events(&self) -> FsEvents;

    /// Returns whether the subscriber is a one-shot subscriber and an event has been
    /// delivered.
    ///
    /// This method should return `true` if and only if a previous call to
    /// [`Self::queue_event`] has already returned `true`.
    fn is_oneshot_and_dead(&self) -> bool {
        false
    }
}

pub(crate) trait EventDispatch: Send + Sync {
    fn flush_events(&self);
}

bitflags! {
    /// Represents filesystem events that have occurred.
    ///
    /// These events are used to notify subscribers about specific filesystem actions.
    /// Subscribers specify which events they are interested in to filter and receive
    /// only the events they care about.
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct FsEvents: u32 {
        const ACCESS         = 0x00000001; // File was accessed
        const MODIFY         = 0x00000002; // File was modified
        const ATTRIB         = 0x00000004; // Metadata changed
        const CLOSE_WRITE    = 0x00000008; // Writable file was closed
        const CLOSE_NOWRITE  = 0x00000010; // Unwritable file closed
        const OPEN           = 0x00000020; // File was opened
        const MOVED_FROM     = 0x00000040; // File was moved from X
        const MOVED_TO       = 0x00000080; // File was moved to Y
        const CREATE         = 0x00000100; // Subfile was created
        const DELETE         = 0x00000200; // Subfile was deleted
        const DELETE_SELF    = 0x00000400; // Self was deleted
        const MOVE_SELF      = 0x00000800; // Self was moved
        const OPEN_EXEC      = 0x00001000; // File was opened for exec
        const UNMOUNT        = 0x00002000; // Inode on umount fs
        const Q_OVERFLOW     = 0x00004000; // Event queued overflowed
        const ERROR          = 0x00008000; // Filesystem Error (fanotify)
        const IN_IGNORED     = 0x00008000; // Last inotify event here (inotify)
        const OPEN_PERM      = 0x00010000; // Open event in a permission hook
        const ACCESS_PERM    = 0x00020000; // Access event in a permissions hook
        const OPEN_EXEC_PERM = 0x00040000; // Open/exec event in a permission hook
        const EVENT_ON_CHILD = 0x08000000; // Set on inode mark that cares about things that happen to its children.
        const RENAME         = 0x10000000; // File was renamed
        const DN_MULTISHOT   = 0x20000000; // dnotify multishot
        const ISDIR          = 0x40000000; // Event occurred against dir
    }
}

impl From<u32> for FsEvents {
    fn from(value: u32) -> Self {
        Self::from_bits_truncate(value)
    }
}

impl From<FsEvents> for u32 {
    fn from(value: FsEvents) -> Self {
        value.bits()
    }
}

define_atomic_version_of_integer_like_type!(FsEvents, {
    #[derive(Debug)]
    pub(super) struct AtomicFsEvents(AtomicU32);
});

/// Notifies that a file was accessed.
pub(crate) fn on_access(file: &Arc<dyn FileLike>) {
    let path = file.path();

    if !path.fs().fs_event_subscriber_stats().has_any_subscribers() {
        return;
    }
    notify_parent(path, FsEvents::ACCESS);
}

/// Notifies that a file was modified.
pub(crate) fn on_modify(file: &Arc<dyn FileLike>) {
    let path = file.path();

    if !path.fs().fs_event_subscriber_stats().has_any_subscribers() {
        return;
    }
    notify_parent(path, FsEvents::MODIFY);
}

/// Notifies that a path's content was changed.
pub(crate) fn on_change(path: &Path) {
    if !path.fs().fs_event_subscriber_stats().has_any_subscribers() {
        return;
    }
    notify_parent(path, FsEvents::MODIFY);
}

/// Notifies that a file was deleted from a directory.
pub(crate) fn on_delete<N: AsRef<[u8]>>(
    dir_inode: &Arc<dyn Inode>,
    inode: &Arc<dyn Inode>,
    name: impl FnOnce() -> N,
) {
    if !dir_inode
        .fs()
        .fs_event_subscriber_stats()
        .has_any_subscribers()
    {
        return;
    }
    if inode.type_() == InodeType::Dir {
        notify_inode_with_name(dir_inode, FsEvents::DELETE | FsEvents::ISDIR, name)
    } else {
        notify_inode_with_name(dir_inode, FsEvents::DELETE, name)
    }
}

/// Notifies that an inode's link count changed.
pub(crate) fn on_link_count(inode: &Arc<dyn Inode>) {
    if !inode.fs().fs_event_subscriber_stats().has_any_subscribers() {
        return;
    }
    notify_inode(inode, FsEvents::ATTRIB);
}

/// Notifies that an inode was removed (link count reached 0).
pub(crate) fn on_inode_removed(inode: &Arc<dyn Inode>) {
    let pending = {
        let mut lifecycle = inode.extension().open_lifecycle.lock();
        lifecycle.removed = true;
        if lifecycle.open_count == 0 {
            inode.fs_event_publisher().map(FsEventPublisher::stage_inode_removal)
        } else {
            None
        }
    };
    if let Some(pending) = pending { flush_pending(pending); }
}

pub(crate) fn register_open_description(inode: &Arc<dyn Inode>) {
    inode.extension().open_lifecycle.lock().open_count += 1;
}

pub(crate) struct OpenReservation(Arc<dyn Inode>);

pub(crate) fn reserve_open_description(inode: &Arc<dyn Inode>) -> Result<OpenReservation> {
    let mut lifecycle = inode.extension().open_lifecycle.lock();
    if lifecycle.removed && lifecycle.open_count == 0 {
        return Err(errno!(ENOENT, "the inode was unlinked before open"));
    }
    lifecycle.open_count += 1;
    Ok(OpenReservation(inode.clone()))
}

impl Drop for OpenReservation {
    fn drop(&mut self) {
        close_description(&self.0);
    }
}

pub(crate) fn close_description(inode: &Arc<dyn Inode>) {
    let pending = {
        let mut lifecycle = inode.extension().open_lifecycle.lock();
        debug_assert!(lifecycle.open_count > 0);
        lifecycle.open_count -= 1;
        if lifecycle.removed && lifecycle.open_count == 0 {
            inode.fs_event_publisher().map(FsEventPublisher::stage_inode_removal)
        } else {
            None
        }
    };
    if let Some(pending) = pending { flush_pending(pending); }
}

fn flush_pending(pending: Vec<Arc<dyn EventDispatch>>) {
    for dispatch in pending { dispatch.flush_events(); }
}

pub(crate) fn on_unmount(fs: &Arc<dyn FileSystem>) {
    let stats = fs.fs_event_subscriber_stats();
    for inode in stats.take_watched_inodes().into_iter().filter_map(|inode| inode.upgrade()) {
        if let Some(publisher) = inode.fs_event_publisher() {
            publisher.unmount_and_remove_subscribers();
        }
    }
}

pub(crate) fn on_move(
    old_dir: &Arc<dyn Inode>,
    new_dir: &Arc<dyn Inode>,
    inode: &Arc<dyn Inode>,
    old_name: &[u8],
    new_name: &[u8],
) {
    if !old_dir.fs().fs_event_subscriber_stats().has_any_subscribers() {
        return;
    }
    static NEXT_COOKIE: AtomicU32 = AtomicU32::new(1);
    let cookie = loop {
        let cookie = NEXT_COOKIE.fetch_add(1, Ordering::Relaxed);
        if cookie != 0 { break cookie; }
    };
    let is_dir = if inode.type_() == InodeType::Dir { FsEvents::ISDIR } else { FsEvents::empty() };
    if let Some(publisher) = old_dir.fs_event_publisher() {
        publisher.publish_event_with_cookie(FsEvents::MOVED_FROM | is_dir, cookie, Some(old_name.to_vec()));
    }
    if let Some(publisher) = new_dir.fs_event_publisher() {
        publisher.publish_event_with_cookie(FsEvents::MOVED_TO | is_dir, cookie, Some(new_name.to_vec()));
    }
    notify_inode(inode, FsEvents::MOVE_SELF);
}

pub(crate) fn on_replaced(inode: &Arc<dyn Inode>) {
    on_link_count(inode);
    match inode.metadata() {
        Ok(metadata) if metadata.nr_hard_links == 0 => on_inode_removed(inode),
        Ok(_) => (),
        Err(error) => error!("failed to inspect renamed inode link count: {:?}", error),
    }
}

/// Notifies that a file was linked to a directory.
pub(crate) fn on_link<N: AsRef<[u8]>>(
    dir_inode: &Arc<dyn Inode>,
    inode: &Arc<dyn Inode>,
    name: impl FnOnce() -> N,
) {
    inode.extension().open_lifecycle.lock().removed = false;
    if !dir_inode
        .fs()
        .fs_event_subscriber_stats()
        .has_any_subscribers()
    {
        return;
    }
    notify_inode(inode, FsEvents::ATTRIB);
    notify_inode_with_name(dir_inode, FsEvents::CREATE, name);
}

/// Notifies that a directory was created.
pub(crate) fn on_mkdir<N: AsRef<[u8]>>(dir_path: &Path, name: impl FnOnce() -> N) {
    if !dir_path
        .fs()
        .fs_event_subscriber_stats()
        .has_any_subscribers()
    {
        return;
    }
    notify_inode_with_name(dir_path.inode(), FsEvents::CREATE | FsEvents::ISDIR, name);
}

/// Notifies that a file was created.
pub(crate) fn on_create<N: AsRef<[u8]>>(file_path: &Path, name: impl FnOnce() -> N) {
    if !file_path
        .fs()
        .fs_event_subscriber_stats()
        .has_any_subscribers()
    {
        return;
    }
    notify_inode_with_name(file_path.inode(), FsEvents::CREATE, name);
}

/// Notifies that a file was opened.
pub(crate) fn on_open(common: &FileCommon) {
    let Some(path) = notifiable_path(common) else {
        return;
    };
    notify_parent(path, FsEvents::OPEN);
}

/// Notifies that a file was closed.
pub(crate) fn on_close(common: &FileCommon) {
    let Some(path) = notifiable_path(common) else {
        return;
    };
    let events = match common.access_mode() {
        AccessMode::O_RDONLY => FsEvents::CLOSE_NOWRITE,
        _ => FsEvents::CLOSE_WRITE,
    };
    notify_parent(path, events);
}

/// Returns the file's path if open/close events should be emitted for it.
///
/// `O_PATH` file descriptors carry `FMODE_NONOTIFY` in Linux's `f_mode` and
/// thus suppress all fsnotify events, so they yield `None`. `None` is also
/// returned when the filesystem has no event subscribers.
fn notifiable_path(common: &FileCommon) -> Option<&Path> {
    if common.status_flags().contains(StatusFlags::O_PATH) {
        return None;
    }
    let path = common.path();
    if !path.fs().fs_event_subscriber_stats().has_any_subscribers() {
        return None;
    }
    Some(path)
}

/// Notifies that a file's attributes changed.
pub(crate) fn on_attr_change(path: &Path) {
    if !path.fs().fs_event_subscriber_stats().has_any_subscribers() {
        return;
    }
    notify_parent(path, FsEvents::ATTRIB);
}

/// Notifies a path's parent and the path itself about filesystem events.
///
/// If the parent is watching or if subscribers have registered interesting events with
/// parent and name information, notifies the parent with child name info.
/// Otherwise, notifies only the child without name information.
/// This function is already called after filesystem checking in the callers.
///
/// The child's real name (from `path.name()`) is used to notify the parent, since
/// FS events do not cross mount boundaries.
fn notify_parent(path: &Path, mut events: FsEvents) {
    if path.inode().type_() == InodeType::Dir {
        events |= FsEvents::ISDIR;
    }

    let parent = path.parent_within_mount();
    if let Some(parent) = parent {
        notify_inode_with_name(parent.inode(), events, || path.name_bytes());
    }
    notify_inode(path.inode(), events);
}

/// Sends a filesystem notification event to all subscribers of an inode.
///
/// This is the main entry point for FS event notification. The VFS layer calls hook-specific
/// functions in `fs/notify/`, which then call this function to broadcast events
/// to all registered subscribers through the inode's publisher.
fn notify_inode(inode: &Arc<dyn Inode>, events: FsEvents) {
    if let Some(publisher) = inode.fs_event_publisher() {
        publisher.publish_event(events, None);
    }
}

/// Sends a filesystem notification event with a name to all subscribers of an inode.
///
/// Similar to `notify_inode`, but includes a name parameter for events that require
/// child name information (e.g., CREATE, DELETE).
fn notify_inode_with_name<N: AsRef<[u8]>>(
    inode: &Arc<dyn Inode>,
    events: FsEvents,
    name: impl FnOnce() -> N,
) {
    if let Some(publisher) = inode.fs_event_publisher() {
        publisher.publish_event(events, Some(name().as_ref().to_vec()));
    }
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;

    struct LockCheckingSubscriber {
        publisher: Weak<FsEventPublisher>,
        this: Weak<LockCheckingSubscriber>,
        staged: SpinLock<Vec<FsEvents>>,
        flushed: SpinLock<Vec<FsEvents>>,
    }

    impl FsEventSubscriber for LockCheckingSubscriber {
        fn queue_event(&self, events: FsEvents, _cookie: u32, _name: Option<Vec<u8>>) -> (bool, Option<Arc<dyn EventDispatch>>) {
            self.staged.lock().push(events);
            (false, self.this.upgrade().map(|subscriber| subscriber as Arc<dyn EventDispatch>))
        }

        fn on_added(&self) {}
        fn on_removed(&self) {}
        fn interesting_events(&self) -> FsEvents { FsEvents::MODIFY }
    }

    impl EventDispatch for LockCheckingSubscriber {
        fn flush_events(&self) {
            let publisher = self.publisher.upgrade().unwrap();
            assert!(publisher.subscribers.try_write().is_some());
            self.flushed.lock().extend(core::mem::take(&mut *self.staged.lock()));
        }

    }

    #[ktest]
    fn callbacks_run_outside_publisher_lock() {
        let publisher = Arc::new(FsEventPublisher::new());
        let subscriber = Arc::new_cyclic(|this| LockCheckingSubscriber {
            publisher: Arc::downgrade(&publisher),
            this: this.clone(),
            staged: SpinLock::new(Vec::new()),
            flushed: SpinLock::new(Vec::new()),
        });
        let erased = subscriber.clone() as Arc<dyn FsEventSubscriber>;
        assert!(publisher.add_subscriber(erased.clone()));
        publisher.publish_event(FsEvents::MODIFY, None);
        assert!(publisher.remove_subscriber(&erased));
        let events = subscriber.flushed.lock().iter().map(|event| event.bits()).collect::<Vec<_>>();
        assert_eq!(events, vec![FsEvents::MODIFY.bits(), FsEvents::IN_IGNORED.bits()]);
    }
}
