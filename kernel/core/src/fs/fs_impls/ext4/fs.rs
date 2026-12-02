// SPDX-License-Identifier: MPL-2.0

//! Filesystem-level state and VFS `FileSystem` implementation for ext4.

use core::{sync::atomic::{AtomicBool, Ordering}, time::Duration};

use aster_block::{
    BlockDevice,
    access::{BlockAccess, BlockAccessGuard},
};
use aster_ext4::{
    MAGIC as EXT4_MAGIC, check_writable_feature_policy,
    reader::{ROOT_INO, geometry_from, read_inode_with_checksum_from},
};

use super::{device::DeviceReader, inode::Ext4Inode};
use crate::{
    fs::{
        file::InodeType,
        utils::NAME_MAX,
        vfs::{
            file_system::{FileSystem, FsEventSubscriberStats, FsFlags, SuperBlock},
            inode::Inode,
        },
    },
    prelude::*,
    thread::work_queue::{submit_work_item, work_item::WorkItem, WorkPriority},
    time::{clocks::MonotonicClock, timer::{Timeout, Timer, TimerGuard}},
};

pub(super) struct Ext4 {
    device: Arc<dyn BlockDevice>,
    reader: Arc<DeviceReader>,
    info: aster_ext4::Info,
    geometry: aster_ext4::reader::Geometry,
    flags: FsFlags,
    writable: bool,
    pub(super) write_failed: Arc<Mutex<bool>>,
    pub(super) inode_cache: Mutex<BTreeMap<u32, Weak<Ext4Inode>>>,
    fs_event_subscriber_stats: FsEventSubscriberStats,
    root_inode: Arc<Ext4Inode>,
    _create_writeback_timer: Option<Arc<Timer>>,
}

impl Ext4 {
    pub(super) fn open(
        device: Arc<dyn BlockDevice>,
        flags: FsFlags,
        _data: Option<&str>,
    ) -> Result<Arc<Self>> {
        let experimental = cfg!(feature = "ext4_rw_experimental");
        let writable = experimental && !flags.contains(FsFlags::RDONLY);
        let access = if experimental {
            BlockAccess::Exclusive
        } else {
            BlockAccess::Shared
        };
        let block_access = BlockAccessGuard::acquire(device.as_ref(), access)?;
        let reader = Arc::new(DeviceReader::new(device.clone(), block_access));
        let info = analyze_device(&reader, writable)?;
        let geometry = geometry_from(reader.as_ref()).map_err(|error| {
            error!("ext4: invalid geometry: {:?}", error);
            errno!(EINVAL, "invalid ext4 geometry")
        })?;
        let block_size = geometry.block_size;
        if !matches!(block_size, 1024 | 2048 | 4096) {
            return Err(errno!(EINVAL, "unsupported ext4 block size"));
        }
        let raw_root = read_inode_with_checksum_from(
            reader.as_ref(), &geometry, ROOT_INO, info.metadata_checksum_seed,
        )
            .map_err(|_| errno!(EINVAL, "invalid ext4 root inode"))?;
        if !matches!(InodeType::from_raw_mode(raw_root.mode), Ok(InodeType::Dir))
            || raw_root.links == 0
            || raw_root.size == 0
        {
            return Err(errno!(EINVAL, "invalid ext4 root directory"));
        }
        if writable {
            check_writable_feature_policy(&info)
                .map_err(|_| errno!(EOPNOTSUPP, "unsupported experimental ext4 writable features"))?;
        }

        Ok(Arc::new_cyclic(|fs| {
            let root_inode = Arc::new_cyclic(|weak| Ext4Inode::from_raw(fs.clone(), weak.clone(), raw_root));
            let mut inode_cache = BTreeMap::new();
            inode_cache.insert(ROOT_INO, Arc::downgrade(&root_inode));
            let write_failed = Arc::new(Mutex::new(false));
            let create_writeback_timer = writable.then(|| create_writeback_timer(
                Arc::downgrade(&reader), Arc::downgrade(&write_failed),
            ));
            Self {
            device,
            reader,
            info,
            geometry,
            flags: if writable {
                FsFlags::empty()
            } else {
                FsFlags::RDONLY
            },
            writable,
            write_failed,
            inode_cache: Mutex::new(inode_cache),
            fs_event_subscriber_stats: FsEventSubscriberStats::new(),
            root_inode,
            _create_writeback_timer: create_writeback_timer,
        }}))
    }

    pub(super) fn reader(&self) -> &Arc<DeviceReader> {
        &self.reader
    }

    pub(super) fn geometry(&self) -> &aster_ext4::reader::Geometry {
        &self.geometry
    }

    pub(super) fn device(&self) -> &Arc<dyn BlockDevice> {
        &self.device
    }

    pub(super) fn writable(&self) -> bool {
        self.writable
    }

    pub(super) fn metadata_checksum_seed(&self) -> Option<u32> {
        self.info.metadata_checksum_seed
    }

    pub(super) fn drain_creates(&self, failed: &mut bool) -> Result<()> {
        if *failed { return Err(errno!(EIO, "ext4 journal publication failed")); }
        if let Err(error) = self.reader.drain_creates() {
            *failed = true;
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn sync_device(&self) -> Result<()> {
        let mut failed = self.write_failed.lock();
        self.drain_creates(&mut failed)?;
        if let Err(error) = self.reader.sync_checked() {
            *failed = true;
            return Err(error);
        }
        Ok(())
    }

}

fn schedule_create_writeback(work: &Arc<WorkItem>, in_flight: &AtomicBool) -> bool {
    if in_flight.swap(true, Ordering::AcqRel) { return false; }
    if submit_work_item(work.clone(), WorkPriority::Normal) { return true; }
    in_flight.store(false, Ordering::Release);
    false
}

// Weak references keep the worker from suppressing the final mount sync.
fn create_writeback_timer(reader: Weak<DeviceReader>, failed: Weak<Mutex<bool>>) -> Arc<Timer> {
    const INTERVAL: Duration = Duration::from_secs(5);
    let in_flight = Arc::new(AtomicBool::new(false));
    let worker_in_flight = in_flight.clone();
    let work = WorkItem::new(Box::new(move || {
        if let (Some(reader), Some(failed)) = (reader.upgrade(), failed.upgrade()) {
            let mut failed = failed.lock();
            if !*failed && let Err(error) = reader.drain_creates() {
                *failed = true;
                error!("ext4: background create publication failed: {:?}", error);
            }
        }
        worker_in_flight.store(false, Ordering::Release);
    }));
    let timer = MonotonicClock::timer_manager().create_timer(move |_: TimerGuard<'_>| {
        schedule_create_writeback(&work, &in_flight);
    });
    {
        let mut guard = timer.lock();
        guard.set_interval(INTERVAL);
        guard.set_timeout(Timeout::After(INTERVAL));
    }
    timer
}

fn analyze_device(reader: &DeviceReader, writable: bool) -> Result<aster_ext4::Info> {
    let info = match aster_ext4::analyze_from(reader) {
        Err(aster_ext4::Error::NeedsRecovery) if cfg!(feature = "ext4_rw_experimental") => {
            reader.recover()?;
            if !writable { return aster_ext4::analyze_from(reader).map_err(|_| errno!(EINVAL, "ext4 image needs orphan recovery")); }
            let info = aster_ext4::analyze_with_orphans_from(reader)
                .map_err(|_| errno!(EINVAL, "invalid ext4 filesystem after recovery"))?;
            check_writable_feature_policy(&info)
                .map_err(|_| errno!(EOPNOTSUPP, "unsupported experimental ext4 writable features"))?;
            let geometry = geometry_from(reader).map_err(|_| errno!(EINVAL, "invalid ext4 geometry"))?;
            let orphans = aster_ext4::orphan::collect(reader, &geometry)
                .map_err(|_| errno!(EIO, "invalid ext4 orphan list"))?;
            for ino in orphans {
                aster_ext4::orphan_tx::reclaim(reader, ino)
                    .map_err(|_| errno!(EIO, "failed to reclaim ext4 orphan"))?;
            }
            aster_ext4::analyze_from(reader)
        }
        other => other,
    };
    info.map_err(|error| {
        match error {
            aster_ext4::Error::NeedsRecovery | aster_ext4::Error::Unclean => {
                errno!(EINVAL, "ext4 image needs journal recovery")
            }
            aster_ext4::Error::UnsupportedFeature(_) => {
                errno!(EINVAL, "unsupported ext4 incompatible features")
            }
            _ => errno!(EINVAL, "invalid ext4 superblock"),
        }
    })
}

impl FileSystem for Ext4 {
    fn name(&self) -> &'static str {
        "ext4"
    }

    fn sync(&self) -> Result<()> {
        let inodes: Vec<_> = self.inode_cache.lock().values().filter_map(Weak::upgrade).collect();
        for inode in inodes { inode.flush_cached_data()?; }
        self.sync_device()
    }

    fn root_inode(&self) -> Arc<dyn Inode> {
        self.root_inode.clone()
    }

    fn sb(&self) -> SuperBlock {
        let info = &self.info;
        SuperBlock {
            magic: EXT4_MAGIC as u64,
            bsize: info.block_size,
            blocks: info.blocks_count as usize,
            bfree: info.free_blocks_count as usize,
            bavail: info
                .free_blocks_count
                .saturating_sub(info.reserved_blocks_count) as usize,
            files: info.inodes_count as usize,
            ffree: info.free_inodes_count as usize,
            fsid: 0,
            namelen: NAME_MAX,
            frsize: info.block_size,
            flags: 0,
            container_dev_id: self.device.id(),
        }
    }

    fn max_name_len(&self) -> usize {
        NAME_MAX
    }

    fn flags(&self) -> FsFlags {
        self.flags
    }

    fn fs_event_subscriber_stats(&self) -> &FsEventSubscriberStats {
        &self.fs_event_subscriber_stats
    }
}

#[cfg(ktest)]
pub(super) mod tests {
    use core::sync::atomic::{AtomicUsize, Ordering};
    use super::*;
    use crate::thread::Thread;

    pub(in crate::fs::fs_impls::ext4) fn writeback_coalesces_in_flight_work() {
        crate::time::clocks::init_for_ktest();
        crate::thread::work_queue::init_in_first_kthread();
        let in_flight = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let started = Arc::new(AtomicUsize::new(0));
        let worker_flag = in_flight.clone();
        let worker_release = release.clone();
        let worker_started = started.clone();
        let work = WorkItem::new(Box::new(move || {
            worker_started.fetch_add(1, Ordering::AcqRel);
            while !worker_release.load(Ordering::Acquire) { Thread::yield_now(); }
            worker_flag.store(false, Ordering::Release);
        }));
        assert!(schedule_create_writeback(&work, &in_flight));
        for _ in 0..100_000 {
            if started.load(Ordering::Acquire) == 1 { break; }
            Thread::yield_now();
        }
        assert_eq!(started.load(Ordering::Acquire), 1);
        for _ in 0..100 { assert!(!schedule_create_writeback(&work, &in_flight)); }
        assert_eq!(started.load(Ordering::Acquire), 1);
        release.store(true, Ordering::Release);
        for _ in 0..100_000 {
            if !in_flight.load(Ordering::Acquire) { break; }
            Thread::yield_now();
        }
        assert!(!in_flight.load(Ordering::Acquire));
        assert!(schedule_create_writeback(&work, &in_flight));
        for _ in 0..100_000 {
            if started.load(Ordering::Acquire) == 2 { break; }
            Thread::yield_now();
        }
        assert_eq!(started.load(Ordering::Acquire), 2);
    }
}
