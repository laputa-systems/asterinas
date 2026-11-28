// SPDX-License-Identifier: MPL-2.0

use alloc::{boxed::Box, collections::BTreeMap, string::String, sync::Arc, vec::Vec};
use core::{
    fmt::{self, Debug},
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
};

use aster_block::{
    BlockDeviceMeta, PartitionManager,
    bio::{BioEnqueueError, BioStatus, BioType, SubmittedBio, bio_segment_pool_init},
    request_queue::{BioRequest, BioRequestSingleQueue},
};
use aster_device::common::AnyDevice;
use aster_util::mem_obj_slice::Slice;
use device_id::{DeviceId, MinorId};
use ostd::{
    arch::trap::TrapFrame,
    debug, info,
    mm::{PAGE_SIZE, VmIo, dma::DmaStream},
    sync::{LocalIrqDisabled, SpinLock, SpinLockGuard, WaitQueue},
    timer::{Jiffies, TIMER_FREQ, register_callback_on_cpu},
};

use super::{BlockFeatures, VirtioBlockConfig};
use crate::{
    VIRTIO_BLOCK_MAJOR_ID, VirtioIdentity,
    device::{
        VirtioDeviceError,
        block::{ReqType, RespStatus},
    },
    dma_buf::DmaBuf,
    id_alloc::SyncIdAlloc,
    queue::VirtQueue,
    transport::{ConfigManager, DeviceStatus, DeviceTransport},
};

/// The number of virtio block devices, used to assign minor device numbers.
static NR_BLOCK_DEVICE: AtomicU32 = AtomicU32::new(0);

const VIRTIO_BLK_ID_BYTES: usize = 20;
const GET_ID_POLL_LIMIT: usize = 1 << 20;

#[derive(Debug)]
pub struct BlockDevice {
    device: Arc<DeviceInner>,
    /// The software staging queue.
    queue: BioRequestSingleQueue,
    id: DeviceId,
    name: String,
    serial: String,
    identity: VirtioIdentity,
    transport_parent: Option<Arc<dyn AnyDevice>>,
    partition_manager: PartitionManager,
}

impl BlockDevice {
    /// Returns the formatted device name.
    ///
    /// The device name starts at "vda". The 26th device is "vdz" and the 27th is "vdaa".
    /// The last one for two lettered suffix is "vdzz" which is followed by "vdaaa".
    fn formatted_device_name(mut index: u32) -> String {
        const VIRTIO_DISK_PREFIX: &str = "vd";

        let mut suffix = Vec::new();
        loop {
            suffix.push((b'a' + (index % 26) as u8) as char);
            index /= 26;
            if index == 0 {
                break;
            }
            index -= 1;
        }
        suffix.reverse();
        let mut name = String::from(VIRTIO_DISK_PREFIX);
        name.extend(suffix);
        name
    }

    /// The serial reported by the device through `VIRTIO_BLK_T_GET_ID`.
    pub fn serial(&self) -> &str {
        &self.serial
    }

    /// The cache mode negotiated with the device.
    pub fn cache_mode(&self) -> &'static str {
        if self.device.write_cache_enabled() {
            "write back"
        } else {
            "write through"
        }
    }

    /// Creates a new VirtIO-Block driver and registers it.
    pub(crate) fn init(
        device_transport: DeviceTransport,
        identity: VirtioIdentity,
    ) -> Result<(), VirtioDeviceError> {
        let transport_parent = device_transport.parent_device();
        let device = DeviceInner::init(device_transport)?;
        device.monitor_deadlines();
        let serial = device.read_serial()?;

        let index = NR_BLOCK_DEVICE.fetch_add(1, Ordering::Relaxed);
        let id = DeviceId::new(
            VIRTIO_BLOCK_MAJOR_ID.get().unwrap().get(),
            MinorId::new(index * aster_block::DEVICE_MINORS),
        );
        let name = Self::formatted_device_name(index);

        let max_segments = device.max_segments_per_request();
        let block_device = Arc::new(BlockDevice {
            device,
            queue: BioRequestSingleQueue::with_max_nr_segments_per_bio(max_segments),
            id,
            name,
            serial,
            identity,
            transport_parent,
            partition_manager: PartitionManager::new(),
        });

        aster_block::register(block_device).unwrap();

        bio_segment_pool_init();
        Ok(())
    }

    /// Returns where the device sits and its number among the virtio devices.
    pub fn identity(&self) -> &VirtioIdentity {
        &self.identity
    }

    /// Returns the transport device registered in the device model, if there is one.
    pub fn transport_parent(&self) -> Option<&Arc<dyn AnyDevice>> {
        self.transport_parent.as_ref()
    }

    /// Dequeues a `BioRequest` from the software staging queue and
    /// processes the request.
    pub fn handle_requests(&self) {
        let request = self.queue.dequeue();
        debug!("Handle Request: {:?}", request);
        match request.type_() {
            BioType::Read => self.device.read(request),
            BioType::Write => self.device.write(request),
            BioType::Flush => self.device.flush(request),
        }
    }

    /// Negotiate features for the device specified bits 0~23
    pub(crate) fn negotiate_features(device_features: u64) -> u64 {
        BlockFeatures::negotiated_with_device(device_features).bits()
    }
}

impl aster_block::BlockDevice for BlockDevice {
    fn enqueue(&self, bio: SubmittedBio) -> Result<(), BioEnqueueError> {
        self.queue.enqueue(bio)
    }

    fn io_stats(&self) -> Option<aster_block::stats::IoStatsSnapshot> {
        Some(self.queue.io_stats())
    }

    fn metadata(&self) -> BlockDeviceMeta {
        BlockDeviceMeta {
            max_nr_segments_per_bio: self.queue.max_nr_segments_per_bio(),
            nr_sectors: self.device.config_manager.capacity_sectors(),
        }
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn id(&self) -> DeviceId {
        self.id
    }

    fn partition_manager(&self) -> Option<&PartitionManager> {
        Some(&self.partition_manager)
    }
}

struct DeviceInner {
    config_manager: ConfigManager<VirtioBlockConfig>,
    features: BlockFeatures,
    queue: SpinLock<VirtQueue>,
    transport: SpinLock<DeviceTransport>,
    block_requests: Arc<DmaStream>,
    block_responses: Arc<DmaStream>,
    id_allocator: SyncIdAlloc,
    submissions: SpinLock<BlockSubmissions>,
    poll_after: AtomicU64,
    descriptor_waiters: WaitQueue,
    pending_serial: SpinLock<Option<PendingSerial>>,
}

struct BlockSubmissions {
    requests: BTreeMap<u16, SubmittedRequest>,
    health: QueueHealth,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum QueueHealth {
    Running,
    Resetting,
    Stopped,
}

#[derive(Clone, Copy)]
enum QueueCheck {
    RequestDeadline,
    DeviceNeedsReset,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum SubmissionOrder {
    Queue,
    AfterOutstanding,
}

impl Debug for DeviceInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceInner")
            .field("features", &self.features)
            .finish_non_exhaustive()
    }
}

impl DeviceInner {
    const QUEUE_SIZE: u16 = 64;
    const IO_TIMEOUT_TICKS: u64 = 30 * TIMER_FREQ;

    /// Returns how many data segments one request may carry.
    ///
    /// A request also takes a header and a status descriptor out of the queue.
    fn max_segments_per_request(&self) -> usize {
        self.features.max_segments_per_request(
            self.config_manager.seg_max(),
            Self::QUEUE_SIZE as usize - 2,
        )
    }

    /// Creates and inits the device.
    fn init(mut device_transport: DeviceTransport) -> Result<Arc<Self>, VirtioDeviceError> {
        let config_manager = VirtioBlockConfig::new_manager(device_transport.as_ref());

        let config = config_manager.read_config();
        debug!("virio_blk_config = {:?}", config);

        let features =
            BlockFeatures::negotiated_with_device(device_transport.read_device_features());

        let block_size = if features.contains(BlockFeatures::BLK_SIZE) {
            config_manager.block_size()
        } else {
            // Fall back to standard sector size SECTOR_SIZE (512 bytes)
            // Reference:
            // <https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html#x1-2790004>
            VirtioBlockConfig::sector_size()
        };
        if block_size != VirtioBlockConfig::sector_size() {
            ostd::error!("block size {} is not supported yet", block_size);
            return Err(VirtioDeviceError::UnsupportedConfig);
        }

        let num_queues = device_transport.num_queues();
        if num_queues != 1 {
            // TODO: Support Multi-Queue Block IO Queueing Mechanism
            // (`BlkFeatures::MQ`) to accelerate multi-processor requests for
            // block devices. When SMP is enabled on x86, the feature is on.
            ostd::warn!(
                "Multi-Queue Block IO Queueing Mechanism is not supported yet; using the first queue"
            );
        }

        let queue = VirtQueue::new(0, Self::QUEUE_SIZE, device_transport.as_mut())?;

        let block_requests =
            Arc::new(DmaStream::alloc(1, false).map_err(VirtioDeviceError::ResourceAlloc)?);
        let block_responses =
            Arc::new(DmaStream::alloc(1, false).map_err(VirtioDeviceError::ResourceAlloc)?);
        const {
            assert!(Self::QUEUE_SIZE as usize * REQ_SIZE <= PAGE_SIZE);
            assert!(Self::QUEUE_SIZE as usize * RESP_SIZE <= PAGE_SIZE);
        }

        let device = Arc::new(Self {
            config_manager,
            features,
            queue: SpinLock::new(queue),
            transport: SpinLock::new(device_transport),
            block_requests,
            block_responses,
            id_allocator: SyncIdAlloc::with_capacity(Self::QUEUE_SIZE as usize),
            submissions: SpinLock::new(BlockSubmissions {
                requests: BTreeMap::new(),
                health: QueueHealth::Running,
            }),
            poll_after: AtomicU64::new(u64::MAX),
            descriptor_waiters: WaitQueue::new(),
            pending_serial: SpinLock::new(None),
        });

        let cloned_device = device.clone();
        let handle_irq = move |_: &TrapFrame| {
            cloned_device.handle_irq();
        };

        let cloned_device = device.clone();
        let handle_config_change = move |_: &TrapFrame| {
            cloned_device.handle_config_change();
        };

        {
            let mut transport = device.transport.lock();
            transport.register_cfg_callback(Box::new(handle_config_change))?;
            transport.register_queue_callback(0, Box::new(handle_irq), false)?;
            transport.finish_init();
        }

        Ok(device)
    }

    fn read_serial(self: &Arc<Self>) -> Result<String, VirtioDeviceError> {
        const ID_END: usize = REQ_SIZE + VIRTIO_BLK_ID_BYTES;
        let stream = Arc::new(DmaStream::alloc(1, false).map_err(VirtioDeviceError::ResourceAlloc)?);
        let request = Slice::new(stream.clone(), 0..REQ_SIZE);
        let id = Slice::new(stream.clone(), REQ_SIZE..ID_END);
        let response = Slice::new(stream.clone(), ID_END..ID_END + RESP_SIZE);
        request
            .write_val(
                0,
                &BlockReq {
                    type_: ReqType::GetId as _,
                    reserved: 0,
                    sector: 0,
                },
            )
            .unwrap();
        request.sync_to_device().unwrap();
        response.write_val(0, &BlockResp::default()).unwrap();
        response.sync_to_device().unwrap();

        let mut queue = self.queue.disable_irq().lock();
        let token = queue
            .add_dma_bufs(&[&request], &[&id, &response])
            .expect("serial probe uses an empty block queue");
        if queue.should_notify() {
            queue.notify();
        }
        for _ in 0..GET_ID_POLL_LIMIT {
            if let Ok((returned, _)) = queue.pop_used()
                && returned == token
            {
                drop(queue);
                id.sync_from_device().unwrap();
                response.sync_from_device().unwrap();
                let status: BlockResp = response.read_val(0).unwrap();
                if !matches!(RespStatus::try_from(status.status), Ok(RespStatus::Ok)) {
                    return Ok(String::new());
                }
                let mut raw = [0u8; VIRTIO_BLK_ID_BYTES];
                id.read_bytes(0, &mut raw).unwrap();
                let length = raw.iter().position(|byte| *byte == 0).unwrap_or(raw.len());
                return Ok(String::from_utf8_lossy(&raw[..length]).into_owned());
            }
            core::hint::spin_loop();
        }

        // The device still owns these DMA buffers until it returns the used descriptor.
        *self.pending_serial.lock() = Some(PendingSerial {
            token,
            _stream: stream,
            _device: self.clone(),
        });
        drop(queue);
        self.check_queue_health(QueueCheck::DeviceNeedsReset);
        Err(VirtioDeviceError::ProbeTimedOut)
    }

    /// Handles the IRQ issued from the device.
    fn handle_irq(&self) {
        debug!("block device handle IRQ");
        // When we enter the IRQs handling function,
        // IRQs have already been disabled,
        // so there is no need to call `disable_irq`.
        loop {
            // Pops the complete request
            let complete_request = {
                let mut queue = self.queue.lock();
                let mut submissions = self.submissions.lock();
                if submissions.health == QueueHealth::Stopped {
                    return;
                }
                let Ok((token, _)) = queue.pop_used_with_min_bytes(RESP_SIZE) else {
                    return;
                };
                let mut pending = self.pending_serial.lock();
                if pending.as_ref().is_some_and(|request| request.token == token) {
                    let request = pending.take();
                    drop(pending);
                    drop(submissions);
                    drop(queue);
                    drop(request);
                    continue;
                }
                let request = submissions.requests.remove(&token).unwrap();
                if submissions.health == QueueHealth::Running
                    && request.deadline == self.poll_after.load(Ordering::Relaxed)
                {
                    let earliest = submissions.requests.values().map(|request| request.deadline)
                        .min().unwrap_or(u64::MAX);
                    self.poll_after.store(earliest, Ordering::Relaxed);
                }
                request
            };

            // Handles the response
            let id = complete_request.id as usize;
            let resp_slice =
                Slice::new(&self.block_responses, id * RESP_SIZE..(id + 1) * RESP_SIZE);
            resp_slice.sync_from_device().unwrap();
            let resp: BlockResp = resp_slice.read_val(0).unwrap();
            self.id_allocator.dealloc(id);
            self.descriptor_waiters.wake_one();
            match RespStatus::try_from(resp.status) {
                Ok(RespStatus::Ok) => {}
                _ => {
                    complete_request.bio_request.complete(BioStatus::IoError);
                    continue;
                }
            };

            // Synchronize DMA mapping if read from the device
            if let BioType::Read = complete_request.bio_request.type_() {
                complete_request
                    .bio_request
                    .bios()
                    .flat_map(|bio| bio.segments().iter().map(|segment| segment.dma_slice()))
                    .for_each(|dma_slice| {
                        dma_slice
                            .mem_obj()
                            .sync_from_device(dma_slice.offset().clone())
                            .unwrap()
                    });
            }

            complete_request.bio_request.complete(BioStatus::Complete);
        }
    }

    fn handle_config_change(&self) {
        info!("block device config space change");
        let status = self.transport.lock().read_device_status();
        if status.contains(DeviceStatus::DEVICE_NEEDS_RESET) {
            self.check_queue_health(QueueCheck::DeviceNeedsReset);
        }
    }

    fn monitor_deadlines(self: &Arc<Self>) {
        let device = Arc::downgrade(self);
        register_callback_on_cpu(move || {
            if let Some(device) = device.upgrade()
                && Jiffies::elapsed().as_u64() >= device.poll_after.load(Ordering::Relaxed)
            {
                device.check_queue_health(QueueCheck::RequestDeadline);
            }
        });
    }

    fn check_queue_health(&self, trigger: QueueCheck) {
        let (failed, pending_serial) = {
            let _queue = self.queue.disable_irq().lock();
            let mut submissions = self.submissions.lock();
            if submissions.health == QueueHealth::Stopped {
                return;
            }
            let mut transport = self.transport.lock();
            if submissions.health == QueueHealth::Running {
                if matches!(trigger, QueueCheck::RequestDeadline)
                    && Jiffies::elapsed().as_u64() < self.poll_after.load(Ordering::Relaxed)
                {
                    return;
                }
                submissions.health = QueueHealth::Resetting;
                self.poll_after.store(0, Ordering::Relaxed);
                if let Err(error) = transport.write_device_status(DeviceStatus::empty()) {
                    ostd::warn!("could not reset virtio block device: {:?}", error);
                }
                self.descriptor_waiters.wake_all();
            }

            // Virtio 1.2 section 4.1.4.3 requires observing zero before treating reset as complete.
            // Published BIOs still own buffers that the device may access until that point.
            if transport.read_device_status() != DeviceStatus::empty() {
                return;
            }
            submissions.health = QueueHealth::Stopped;
            self.poll_after.store(u64::MAX, Ordering::Relaxed);
            (
                core::mem::take(&mut submissions.requests),
                self.pending_serial.lock().take(),
            )
        };
        drop(pending_serial);
        for (_, request) in failed {
            self.id_allocator.dealloc(request.id as usize);
            request.bio_request.complete(BioStatus::IoError);
        }
    }

    fn write_cache_enabled(&self) -> bool {
        if self.features.contains(BlockFeatures::CONFIG_WCE) {
            self.config_manager.writeback() != 0
        } else {
            self.features.contains(BlockFeatures::FLUSH)
        }
    }

    fn wait_for_descriptors(
        &self,
        needed: usize,
        order: SubmissionOrder,
    ) -> Option<SpinLockGuard<'_, VirtQueue, LocalIrqDisabled>> {
        debug_assert!(needed <= Self::QUEUE_SIZE as usize);
        self.descriptor_waiters.wait_until(|| {
            let queue = self.queue.disable_irq().lock();
            let submissions = self.submissions.lock();
            if submissions.health != QueueHealth::Running {
                return Some(None);
            }
            let ready = queue.available_desc() >= needed
                && (order == SubmissionOrder::Queue || submissions.requests.is_empty());
            drop(submissions);
            ready.then_some(Some(queue))
        })
    }

    fn publish_request(&self, queue: &mut VirtQueue, token: u16, id: usize, request: BioRequest) {
        let mut submissions = self.submissions.lock();
        let deadline = Jiffies::elapsed().as_u64().saturating_add(Self::IO_TIMEOUT_TICKS);
        submissions.requests.insert(token, SubmittedRequest {
            id: id as u16,
            deadline,
            bio_request: request,
        });
        self.poll_after.fetch_min(deadline, Ordering::Relaxed);
        drop(submissions);
        if queue.should_notify() {
            queue.notify();
        }
    }

    /// Submits a read after enough descriptors are free.
    fn read(&self, bio_request: BioRequest) {
        let id = self.id_allocator.alloc();
        let req_slice = {
            let req_slice = Slice::new(
                self.block_requests.clone(),
                id * REQ_SIZE..(id + 1) * REQ_SIZE,
            );
            let req = BlockReq {
                type_: ReqType::In as _,
                reserved: 0,
                sector: bio_request.sid_range().start.to_raw(),
            };
            req_slice.write_val(0, &req).unwrap();
            req_slice.sync_to_device().unwrap();
            req_slice
        };

        let resp_slice = {
            let resp_slice = Slice::new(
                self.block_responses.clone(),
                id * RESP_SIZE..(id + 1) * RESP_SIZE,
            );
            resp_slice.write_val(0, &BlockResp::default()).unwrap();
            resp_slice.sync_to_device().unwrap();
            resp_slice
        };

        let outputs = {
            let mut outputs: Vec<&dyn DmaBuf> = Vec::with_capacity(bio_request.num_segments() + 1);
            let dma_slices_iter = bio_request.bios().flat_map(|bio| {
                bio.segments()
                    .iter()
                    .map(|segment| segment.dma_slice() as &dyn DmaBuf)
            });
            outputs.extend(dma_slices_iter);
            outputs.push(&resp_slice);
            outputs
        };

        let Some(mut queue) = self.wait_for_descriptors(outputs.len() + 1, SubmissionOrder::Queue) else {
            self.id_allocator.dealloc(id);
            bio_request.complete(BioStatus::IoError);
            return;
        };
        let token = queue.add_dma_bufs(&[&req_slice], &outputs).expect("add queue failed");
        self.publish_request(&mut queue, token, id, bio_request);
    }

    /// Submits a write after enough descriptors are free.
    fn write(&self, bio_request: BioRequest) {
        let id = self.id_allocator.alloc();
        let req_slice = {
            let req_slice = Slice::new(
                self.block_requests.clone(),
                id * REQ_SIZE..(id + 1) * REQ_SIZE,
            );
            let req = BlockReq {
                type_: ReqType::Out as _,
                reserved: 0,
                sector: bio_request.sid_range().start.to_raw(),
            };
            req_slice.write_val(0, &req).unwrap();
            req_slice.sync_to_device().unwrap();
            req_slice
        };

        let resp_slice = {
            let resp_slice = Slice::new(
                self.block_responses.clone(),
                id * RESP_SIZE..(id + 1) * RESP_SIZE,
            );
            resp_slice.write_val(0, &BlockResp::default()).unwrap();
            resp_slice.sync_to_device().unwrap();
            resp_slice
        };

        let inputs = {
            let mut inputs: Vec<&dyn DmaBuf> = Vec::with_capacity(bio_request.num_segments() + 1);
            inputs.push(&req_slice);
            for dma_slice in bio_request
                .bios()
                .flat_map(|bio| bio.segments().iter().map(|segment| segment.dma_slice()))
            {
                dma_slice
                    .mem_obj()
                    .sync_to_device(dma_slice.offset().clone())
                    .unwrap();
                inputs.push(dma_slice as &dyn DmaBuf);
            }
            inputs
        };

        let Some(mut queue) = self.wait_for_descriptors(inputs.len() + 1, SubmissionOrder::Queue) else {
            self.id_allocator.dealloc(id);
            bio_request.complete(BioStatus::IoError);
            return;
        };
        let token = queue.add_dma_bufs(&inputs, &[&resp_slice]).expect("add queue failed");
        self.publish_request(&mut queue, token, id, bio_request);
    }

    /// Flushes writes whose virtio requests preceded this flush.
    fn flush(&self, bio_request: BioRequest) {
        if !self.features.contains(BlockFeatures::FLUSH) {
            let queue = self.queue.disable_irq().lock();
            let status = if self.submissions.lock().health == QueueHealth::Running {
                BioStatus::Complete
            } else {
                BioStatus::IoError
            };
            drop(queue);
            bio_request.complete(status);
            return;
        }

        let id = self.id_allocator.alloc();
        let req_slice = {
            let req_slice = Slice::new(&self.block_requests, id * REQ_SIZE..(id + 1) * REQ_SIZE);
            let req = BlockReq {
                type_: ReqType::Flush as _,
                reserved: 0,
                sector: 0,
            };
            req_slice.write_val(0, &req).unwrap();
            req_slice.sync_to_device().unwrap();
            req_slice
        };

        let resp_slice = {
            let resp_slice =
                Slice::new(&self.block_responses, id * RESP_SIZE..(id + 1) * RESP_SIZE);
            resp_slice.write_val(0, &BlockResp::default()).unwrap();
            resp_slice.sync_to_device().unwrap();
            resp_slice
        };

        // Virtio 1.2 §5.2.6.2 only guarantees persistence for writes completed
        // before the driver sends the flush request.
        let Some(mut queue) = self.wait_for_descriptors(2, SubmissionOrder::AfterOutstanding) else {
            self.id_allocator.dealloc(id);
            bio_request.complete(BioStatus::IoError);
            return;
        };
        let token = queue.add_dma_bufs(&[&req_slice], &[&resp_slice]).expect("add queue failed");
        self.publish_request(&mut queue, token, id, bio_request);
    }
}

struct PendingSerial {
    token: u16,
    _stream: Arc<DmaStream>,
    _device: Arc<DeviceInner>,
}

/// A submitted bio request for callback.
#[derive(Debug)]
struct SubmittedRequest {
    id: u16,
    deadline: u64,
    bio_request: BioRequest,
}

/// VirtIOBlock request.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct BlockReq {
    type_: u32,
    reserved: u32,
    sector: u64,
}

const REQ_SIZE: usize = size_of::<BlockReq>();

/// Response of a VirtIOBlock request.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct BlockResp {
    pub status: u8,
}

const RESP_SIZE: usize = size_of::<BlockResp>();

impl Default for BlockResp {
    fn default() -> Self {
        Self {
            status: RespStatus::_NotReady as _,
        }
    }
}
