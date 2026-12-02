// SPDX-License-Identifier: MPL-2.0

//! Implements `aster_ext4`'s `BlockReader` over a kernel block device.

use core::sync::atomic::{AtomicBool, Ordering};

use aster_block::{
    BLOCK_SIZE, BlockDevice, SECTOR_SIZE,
    access::BlockAccessGuard,
    bio::{BioDirection, BioSegment, BioStatus},
    id::{Bid, Sid},
};
use aster_ext4::{
    SUPER_BLOCK_OFFSET,
    reader::{BlockReader, BlockWriter},
    recovery::{JournalLayout, RecoveryDevice, ReplayDevice, recover_internal_journal},
};
use ostd::mm::io::util::HasVmReaderWriter;

use crate::prelude::*;

pub(super) struct DeviceReader {
    device: Arc<dyn BlockDevice>,
    journal_layout: Mutex<Option<JournalLayout>>,
    io_failed: AtomicBool,
    pending: Mutex<Option<aster_ext4::orphan_tx::PendingCreates>>,
    _block_access: BlockAccessGuard,
    #[cfg(ktest)]
    before_pending: Option<Arc<AtomicBool>>,
}

impl DeviceReader {
    pub(super) fn new(device: Arc<dyn BlockDevice>, block_access: BlockAccessGuard) -> Self {
        Self {
            device, journal_layout: Mutex::new(None), io_failed: AtomicBool::new(false),
            pending: Mutex::new(None), _block_access: block_access,
            #[cfg(ktest)] before_pending: None,
        }
    }

    pub(super) fn mark_io_failed(&self) {
        let mut cached = self.journal_layout.lock();
        self.io_failed.store(true, Ordering::Release);
        cached.take();
    }

    fn read_segment(&self, offset: u64, len: usize) -> Option<(BioSegment, usize)> {
        let offset = usize::try_from(offset).ok()?;
        let end = offset.checked_add(len)?;
        let first = offset / BLOCK_SIZE;
        let last = end.div_ceil(BLOCK_SIZE);
        let nblocks = last.checked_sub(first)?;
        if nblocks == 0 { return None; }
        let segment = BioSegment::alloc(nblocks, BioDirection::FromDevice).ok()?;
        let status = self.device.read_blocks(Bid::new(first as u64), vec![segment.clone()]).ok()?;
        if status != BioStatus::Complete { return None; }
        Some((segment, offset - first * BLOCK_SIZE))
    }

    fn raw(&self) -> RawDevice<'_> { RawDevice(self) }

    pub(super) fn stage_create(&self, parent: u32, name: &[u8], mode: u16) -> Result<u32, aster_ext4::orphan_tx::Error> {
        use aster_ext4::orphan_tx::{Error, PendingCreates, StageError};
        if self.io_failed.load(Ordering::Acquire) { return Err(Error::Publication); }
        #[cfg(ktest)]
        if let Some(signal) = &self.before_pending { signal.store(true, Ordering::Release); }
        let raw = self.raw();
        let mut pending = self.pending.lock();
        if self.io_failed.load(Ordering::Acquire) { return Err(Error::Publication); }
        if pending.is_none() {
            *pending = Some(PendingCreates::new(&raw).map_err(|_| Error::Publication)?);
        }
        let batch = pending.as_mut().ok_or(Error::Publication)?;
        let checkpoint = usize::try_from(batch.checkpoint_offset()).map_err(|_| Error::Publication)?;
        if !self.device.supports_atomic_write(Sid::from_offset(SUPER_BLOCK_OFFSET), 2)
            || !self.device.supports_atomic_write(Sid::from_offset(checkpoint), 1) {
            return Err(Error::Publication);
        }
        let result = match batch.create(&raw, parent, name, mode) {
            Ok(number) => Ok(number),
            Err(StageError::Create(error)) => Err(error),
            Err(StageError::Full) if !batch.is_empty() => {
                batch.publish(&raw)?;
                batch.create(&raw, parent, name, mode).map_err(|error| match error {
                    StageError::Create(error) => error,
                    StageError::Full => Error::Publication,
                })
            }
            Err(StageError::Full) => Err(Error::Publication),
        };
        if self.io_failed.load(Ordering::Acquire) { return Err(Error::Publication); }
        result
    }

    pub(super) fn staged_name_is_absent(&self, parent: u32, name: &[u8]) -> Result<bool> {
        if self.io_failed.load(Ordering::Acquire) { return Err(errno!(EIO, "ext4 device I/O failed")); }
        #[cfg(ktest)]
        if let Some(signal) = &self.before_pending { signal.store(true, Ordering::Release); }
        let pending = self.pending.lock();
        if self.io_failed.load(Ordering::Acquire) { return Err(errno!(EIO, "ext4 device I/O failed")); }
        match pending.as_ref() {
            Some(batch) => batch.name_is_absent(parent, name).map_err(|_| errno!(EIO, "ext4 journal publication failed")),
            None => Ok(false),
        }
    }

    pub(super) fn drain_creates(&self) -> Result<()> {
        if self.io_failed.load(Ordering::Acquire) { return Err(errno!(EIO, "ext4 device I/O failed")); }
        #[cfg(ktest)]
        if let Some(signal) = &self.before_pending { signal.store(true, Ordering::Release); }
        let raw = self.raw();
        let mut pending = self.pending.lock();
        if self.io_failed.load(Ordering::Acquire) { return Err(errno!(EIO, "ext4 device I/O failed")); }
        if let Some(pending) = pending.as_mut() {
            pending.publish(&raw).map_err(|_| errno!(EIO, "ext4 journal publication failed"))?;
        }
        Ok(())
    }

    pub(super) fn sync_checked(&self) -> Result<()> {
        let _pending = self.pending.lock();
        if self.io_failed.load(Ordering::Acquire) { return Err(errno!(EIO, "ext4 device I/O failed")); }
        self.journal_layout.lock().take();
        match self.device.sync() {
            Ok(BioStatus::Complete) => Ok(()),
            Ok(_) => {
                self.mark_io_failed();
                Err(errno!(EIO, "failed to flush block device"))
            }
            Err(error) => {
                self.mark_io_failed();
                Err(error.into())
            }
        }
    }

    fn read_raw_into(&self, offset: u64, buffer: &mut [u8]) -> Option<()> {
        let len = buffer.len();
        usize::try_from(offset).ok()?.checked_add(len)?;
        if len == 0 { return Some(()); }
        let (segment, inner) = self.read_segment(offset, len)?;
        let mut reader = segment.reader().ok()?;
        reader.skip(inner);
        if reader.read(&mut VmWriter::from(buffer)) != len { return None; }
        Some(())
    }

    fn read_raw_windows(&self, offset: u64, len: usize, windows: &[core::ops::Range<usize>]) -> Option<Vec<Vec<u8>>> {
        usize::try_from(offset).ok()?.checked_add(len)?;
        if windows.iter().any(|window| window.start > window.end || window.end > len) { return None; }
        if len == 0 { return Some(windows.iter().map(|_| Vec::new()).collect()); }
        let (segment, inner) = self.read_segment(offset, len)?;
        let mut result = Vec::with_capacity(windows.len());
        for window in windows {
            let mut bytes = vec![0; window.len()];
            let mut reader = segment.reader().ok()?;
            reader.skip(inner.checked_add(window.start)?);
            if reader.read(&mut VmWriter::from(bytes.as_mut_slice())) != bytes.len() { return None; }
            result.push(bytes);
        }
        Some(result)
    }

    fn write_raw_at(&self, offset: u64, data: &[u8]) -> Option<()> {
        if self.io_failed.load(Ordering::Acquire) { return None; }
        self.journal_layout.lock().take();
        let result = (|| {
            let offset = usize::try_from(offset).ok()?;
            let end = offset.checked_add(data.len())?;
            if data.is_empty() {
                return Some(());
            }
            let first = offset / BLOCK_SIZE;
            let last = end.div_ceil(BLOCK_SIZE);
            let nblocks = last.checked_sub(first)?;

            let inner = offset - first * BLOCK_SIZE;
            let total = nblocks * BLOCK_SIZE;
            let mut buffer;
            let payload = if inner == 0 && data.len() == total {
                data
            } else {
                buffer = self.raw().read_at(first as u64 * BLOCK_SIZE as u64, total)?;
                buffer.get_mut(inner..inner.checked_add(data.len())?)?.copy_from_slice(data);
                buffer.as_slice()
            };

            let segment = BioSegment::alloc(nblocks, BioDirection::ToDevice).ok()?;
            {
                let mut writer = segment.writer().ok()?;
                let mut reader = VmReader::from(payload).to_fallible();
                writer.write_fallible(&mut reader).ok()?;
            }
            let status = self
                .device
                .write_blocks(Bid::new(first as u64), vec![segment])
                .ok()?;
            if status != BioStatus::Complete {
                return None;
            }
            Some(())
        })();
        if result.is_none() { self.mark_io_failed(); }
        result
    }

    fn flush_raw(&self) -> Option<()> {
        if self.io_failed.load(Ordering::Acquire) { return None; }
        self.journal_layout.lock().take();
        let result = (|| (self.device.sync().ok()? == BioStatus::Complete).then_some(()))();
        if result.is_none() { self.mark_io_failed(); }
        result
    }

    fn checkpoint_raw(&self, offset: u64, sector: &[u8; SECTOR_SIZE]) -> Option<()> {
        if self.io_failed.load(Ordering::Acquire) { return None; }
        self.journal_layout.lock().take();
        let result = usize::try_from(offset).ok().and_then(|offset| self.device.write_atomic(offset, sector).ok());
        if result.is_none() { self.mark_io_failed(); }
        result
    }

    fn superblock_raw(&self, data: &[u8; 1024]) -> Option<()> {
        if self.io_failed.load(Ordering::Acquire) { return None; }
        self.journal_layout.lock().take();
        let result = self.device.write_atomic(SUPER_BLOCK_OFFSET, data).ok();
        if result.is_none() { self.mark_io_failed(); }
        result
    }

    pub(super) fn recover(&self) -> Result<()> {
        if !self.device.supports_atomic_write(Sid::from_offset(SUPER_BLOCK_OFFSET), 2) {
            return Err(errno!(EOPNOTSUPP, "device cannot atomically replace the ext4 superblock"));
        }
        recover_internal_journal(self).map_err(|error| {
            error!("ext4: journal recovery failed: {error}");
            errno!(EIO, "ext4 journal recovery failed")
        })?;
        Ok(())
    }
}

impl BlockReader for DeviceReader {
    fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        usize::try_from(offset).ok()?.checked_add(len)?;
        let mut buffer = Vec::new();
        buffer.try_reserve_exact(len).ok()?;
        buffer.resize(len, 0);
        self.read_into(offset, &mut buffer)?;
        Some(buffer)
    }

    fn read_into(&self, offset: u64, buffer: &mut [u8]) -> Option<()> {
        if self.io_failed.load(Ordering::Acquire) { return None; }
        let pending = self.pending.lock();
        if self.io_failed.load(Ordering::Acquire) { return None; }
        let result = self.read_raw_into(offset, buffer).and_then(|()| {
            if let Some(pending) = pending.as_ref() { pending.overlay(offset, buffer)?; }
            Some(())
        });
        if result.is_none() { self.mark_io_failed(); }
        result
    }

    fn read_sparse_windows(&self, offset: u64, len: usize, windows: &[core::ops::Range<usize>]) -> Option<Vec<Vec<u8>>> {
        let capacity = u64::try_from(self.device.metadata().nr_sectors).ok()?
            .checked_mul(SECTOR_SIZE as u64)?;
        aster_ext4::reader::read_sparse_windows(self, offset, len, capacity, windows)
    }

    fn read_windows(&self, offset: u64, len: usize, windows: &[core::ops::Range<usize>]) -> Option<Vec<Vec<u8>>> {
        if self.io_failed.load(Ordering::Acquire) { return None; }
        let pending = self.pending.lock();
        if self.io_failed.load(Ordering::Acquire) { return None; }
        let result = self.read_raw_windows(offset, len, windows).and_then(|mut result| {
            if let Some(pending) = pending.as_ref() {
                pending.overlay_windows(offset, windows, &mut result)?;
            }
            Some(result)
        });
        if result.is_none() { self.mark_io_failed(); }
        result
    }

}

impl BlockWriter for DeviceReader {
    fn write_at(&self, offset: u64, data: &[u8]) -> Option<()> {
        let _pending = self.pending.lock();
        self.write_raw_at(offset, data)
    }
}

impl ReplayDevice for DeviceReader {
    fn flush(&self) -> Option<()> {
        let _pending = self.pending.lock();
        self.flush_raw()
    }

    fn write_checkpoint_sector(&self, offset: u64, sector: &[u8; SECTOR_SIZE]) -> Option<()> {
        let _pending = self.pending.lock();
        self.checkpoint_raw(offset, sector)
    }
}

impl RecoveryDevice for DeviceReader {
    fn take_journal_layout(&self) -> Option<JournalLayout> {
        self.journal_layout.lock().take()
    }

    fn put_journal_layout(&self, layout: JournalLayout) {
        let mut cached = self.journal_layout.lock();
        if !self.io_failed.load(Ordering::Acquire) { *cached = Some(layout); }
    }

    fn write_recovered_superblock(&self, data: &[u8; 1024]) -> Option<()> {
        let _pending = self.pending.lock();
        self.superblock_raw(data)
    }
}

struct RawDevice<'a>(&'a DeviceReader);

impl BlockReader for RawDevice<'_> {
    fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(len).ok()?;
        bytes.resize(len, 0);
        self.read_into(offset, &mut bytes)?;
        Some(bytes)
    }
    fn read_into(&self, offset: u64, bytes: &mut [u8]) -> Option<()> {
        if self.0.io_failed.load(Ordering::Acquire) { return None; }
        let result = self.0.read_raw_into(offset, bytes);
        if result.is_none() { self.0.mark_io_failed(); }
        result
    }
    fn read_windows(&self, offset: u64, len: usize, windows: &[core::ops::Range<usize>]) -> Option<Vec<Vec<u8>>> {
        if self.0.io_failed.load(Ordering::Acquire) { return None; }
        let result = self.0.read_raw_windows(offset, len, windows);
        if result.is_none() { self.0.mark_io_failed(); }
        result
    }
    fn read_sparse_windows(&self, offset: u64, len: usize, windows: &[core::ops::Range<usize>]) -> Option<Vec<Vec<u8>>> {
        let capacity = u64::try_from(self.0.device.metadata().nr_sectors).ok()?.checked_mul(SECTOR_SIZE as u64)?;
        aster_ext4::reader::read_sparse_windows(self, offset, len, capacity, windows)
    }
}
impl BlockWriter for RawDevice<'_> {
    fn write_at(&self, offset: u64, data: &[u8]) -> Option<()> { self.0.write_raw_at(offset, data) }
}
impl ReplayDevice for RawDevice<'_> {
    fn flush(&self) -> Option<()> { self.0.flush_raw() }
    fn write_checkpoint_sector(&self, offset: u64, data: &[u8; SECTOR_SIZE]) -> Option<()> {
        self.0.checkpoint_raw(offset, data)
    }
}
impl RecoveryDevice for RawDevice<'_> {
    fn take_journal_layout(&self) -> Option<JournalLayout> { self.0.take_journal_layout() }
    fn put_journal_layout(&self, layout: JournalLayout) { self.0.put_journal_layout(layout); }
    fn write_recovered_superblock(&self, data: &[u8; 1024]) -> Option<()> { self.0.superblock_raw(data) }
}

#[cfg(ktest)]
mod tests {
    use core::sync::atomic::{AtomicUsize, Ordering};
    use aster_block::{BlockDeviceMeta, access::BlockAccess, bio::{BioEnqueueError, SubmittedBio}};
    use device_id::DeviceId;
    use ostd::prelude::ktest;
    use super::*;
    use crate::thread::{Thread, kernel_thread::ThreadOptions};

    #[derive(Debug)]
    struct FailingDevice { requests: AtomicUsize, refuse: bool }
    impl BlockDevice for FailingDevice {
        fn enqueue(&self, bio: SubmittedBio) -> core::result::Result<(), BioEnqueueError> {
            self.requests.fetch_add(1, Ordering::Relaxed);
            if self.refuse { return Err(BioEnqueueError::Refused); }
            bio.complete(BioStatus::IoError);
            Ok(())
        }
        fn metadata(&self) -> BlockDeviceMeta {
            BlockDeviceMeta { max_nr_segments_per_bio: 1, nr_sectors: 64 }
        }
        fn supports_atomic_write(&self, _: Sid, _: u64) -> bool { true }
        fn name(&self) -> &str { "ext4-sticky-test" }
        fn id(&self) -> DeviceId { DeviceId::null() }
    }

    fn pending_waiter_stops_after_concurrent_io_failure() {
        for operation in 0..3 {
            let device = Arc::new(FailingDevice { requests: AtomicUsize::new(0), refuse: false });
            let guard = BlockAccessGuard::acquire(device.as_ref(), BlockAccess::Exclusive).unwrap();
            let mut reader = DeviceReader::new(device.clone(), guard);
            let reached = Arc::new(AtomicBool::new(false));
            reader.before_pending = Some(reached.clone());
            let reader = Arc::new(reader);
            let lock = reader.pending.lock();
            let complete = Arc::new(AtomicBool::new(false));
            let rejected = Arc::new(AtomicBool::new(false));
            let worker_reader = reader.clone();
            let worker_complete = complete.clone();
            let worker_rejected = rejected.clone();
            let _thread = ThreadOptions::new(move || {
                let failed = match operation {
                    0 => worker_reader.drain_creates().is_err(),
                    1 => matches!(worker_reader.stage_create(2, b"file", 0o644), Err(aster_ext4::orphan_tx::Error::Publication)),
                    _ => worker_reader.staged_name_is_absent(2, b"file").is_err(),
                };
                worker_rejected.store(failed, Ordering::Release);
                drop(worker_reader);
                worker_complete.store(true, Ordering::Release);
            }).spawn();
            for _ in 0..100_000 {
                if reached.load(Ordering::Acquire) { break; }
                Thread::yield_now();
            }
            assert!(reached.load(Ordering::Acquire));
            reader.mark_io_failed();
            drop(lock);
            for _ in 0..100_000 {
                if complete.load(Ordering::Acquire) { break; }
                Thread::yield_now();
            }
            assert!(complete.load(Ordering::Acquire));
            assert!(rejected.load(Ordering::Acquire));
            assert_eq!(device.requests.load(Ordering::Relaxed), 0);
        }
    }

    fn raw_operations_stop_after_device_error() {
        let device = Arc::new(FailingDevice { requests: AtomicUsize::new(0), refuse: false });
        let guard = BlockAccessGuard::acquire(device.as_ref(), BlockAccess::Exclusive).unwrap();
        let reader = DeviceReader::new(device.clone(), guard);
        let _lock = reader.pending.lock();
        let raw = reader.raw();
        assert!(raw.read_at(0, 4096).is_none());
        let requests = device.requests.load(Ordering::Relaxed);
        assert!(requests > 0);
        assert!(raw.write_at(0, &[0; 4096]).is_none());
        assert!(raw.flush().is_none());
        assert!(raw.write_checkpoint_sector(0, &[0; 512]).is_none());
        assert!(raw.write_recovered_superblock(&[0; 1024]).is_none());
        assert_eq!(device.requests.load(Ordering::Relaxed), requests);
    }
    fn checked_sync_preserves_the_first_device_error() {
        let device = Arc::new(FailingDevice { requests: AtomicUsize::new(0), refuse: true });
        let guard = BlockAccessGuard::acquire(device.as_ref(), BlockAccess::Exclusive).unwrap();
        let reader = DeviceReader::new(device.clone(), guard);
        assert_eq!(reader.sync_checked().unwrap_err().error(), Errno::EBUSY);
        assert_eq!(reader.sync_checked().unwrap_err().error(), Errno::EIO);
        assert_eq!(device.requests.load(Ordering::Relaxed), 1);
    }

    fn worker_reference_retains_block_access() {
        let device = Arc::new(FailingDevice { requests: AtomicUsize::new(0), refuse: false });
        let guard = BlockAccessGuard::acquire(device.as_ref(), BlockAccess::Exclusive).unwrap();
        let reader = Arc::new(DeviceReader::new(device.clone(), guard));
        let worker_reader = reader.clone();
        drop(reader);
        assert!(BlockAccessGuard::acquire(device.as_ref(), BlockAccess::Exclusive).is_err());
        drop(worker_reader);
        assert!(BlockAccessGuard::acquire(device.as_ref(), BlockAccess::Exclusive).is_ok());
    }

    #[ktest]
    fn ext4_device_error_synchronization() {
        pending_waiter_stops_after_concurrent_io_failure();
        raw_operations_stop_after_device_error();
        checked_sync_preserves_the_first_device_error();
        worker_reference_retains_block_access();
        super::super::fs::tests::writeback_coalesces_in_flight_work();
    }

}
