// SPDX-License-Identifier: MPL-2.0

use core::{
    num::Wrapping,
    sync::atomic::{AtomicUsize, Ordering},
};

use ostd::{
    mm::{Frame, FrameAllocOptions, io::util::HasVmReaderWriter},
    sync::WaitQueue,
};

use super::quota::{PipeCaller, PipePages, UNPRIVILEGED_MAX_CAPACITY};
use crate::{
    dispatch_ioctl,
    events::IoEvents,
    fs::{
        file::{AccessMode, PerOpenFileOps, SettableStatusFlags, StatusFlags},
        utils::{Endpoint, EndpointState},
        vfs::{inode::FileOps, path::Path},
    },
    prelude::*,
    process::{
        posix_thread::AsPosixThread,
        signal::{
            PollHandle, Pollable,
            constants::SIGPIPE,
            signals::user::{UserSignal, UserSignalKind},
        },
    },
    util::{MultiRead, MultiWrite, ioctl::RawIoctl},
};

/// A handle for a pipe that implements `PerOpenFileOps`.
///
/// Once a handle for a `Pipe` exists, the corresponding pipe object will
/// not be dropped.
pub(in crate::fs) struct PipeHandle {
    inner: Arc<PipeObj>,
    access_mode: AccessMode,
}

impl PipeHandle {
    fn new(inner: Arc<PipeObj>, access_mode: AccessMode) -> Box<Self> {
        Box::new(Self { inner, access_mode })
    }

    fn try_read(&self, writer: &mut VmWriter) -> Result<usize> {
        // `InodeHandle` checks the access mode before calling methods in `PerOpenFileOps`.
        debug_assert!(self.access_mode.is_readable());

        self.inner.reader.try_read(writer)
    }

    fn try_write(&self, reader: &mut VmReader) -> Result<usize> {
        // `InodeHandle` checks the access mode before calling methods in `PerOpenFileOps`.
        debug_assert!(self.access_mode.is_writable());

        self.inner.writer.try_write(reader)
    }

    pub(in crate::fs) fn capacity(&self) -> usize {
        self.inner.reader.buffer.lock().capacity
    }

    pub(in crate::fs) fn set_capacity(&self, requested: u32) -> Result<usize> {
        if requested > 1 << 31 {
            return Err(errno!(EINVAL, "the requested pipe size is invalid"));
        }
        let capacity = (requested as usize).max(PAGE_SIZE).next_power_of_two();
        self.inner.resize(capacity, PipeCaller::current())?;
        Ok(capacity)
    }

    fn bytes_to_read(&self) -> usize {
        self.inner.reader.buffer_len()
    }

    /// Copies up to `max_len` bytes to another pipe without consuming them.
    ///
    /// The caller must have checked that this handle is readable and `output` is writable.
    pub(in crate::fs) fn tee_to(
        &self,
        output: &Self,
        max_len: usize,
        is_nonblocking: bool,
    ) -> Result<usize> {
        debug_assert!(self.access_mode.is_readable());
        debug_assert!(output.access_mode.is_writable());

        if Arc::ptr_eq(&self.inner, &output.inner) {
            return Err(errno!(EINVAL, "a pipe cannot be duplicated into itself"));
        }

        let (reader, writer) = (&self.inner.reader, &output.inner.writer);
        loop {
            let res = reader.try_tee_to(writer, max_len);
            if is_nonblocking || !res.as_ref().is_err_and(|e| e.error() == Errno::EAGAIN) {
                return res;
            }

            reader.wait_events(IoEvents::IN, None, || reader.check_readable())?;
            writer.wait_events(IoEvents::OUT, None, || writer.check_writable())?;
        }
    }
}

impl Pollable for PipeHandle {
    fn poll(&self, mask: IoEvents, mut poller: Option<&mut PollHandle>) -> IoEvents {
        let mut events = IoEvents::empty();

        if self.access_mode.is_readable() {
            events |= self.inner.reader.poll(mask, poller.as_deref_mut());
        }

        if self.access_mode.is_writable() {
            events |= self.inner.writer.poll(mask, poller);
        }

        events
    }
}

impl Drop for PipeHandle {
    fn drop(&mut self) {
        if self.access_mode.is_readable() {
            let old_value = self.inner.num_reader.fetch_sub(1, Ordering::Relaxed);
            if old_value == 1 {
                self.inner.reader.peer_shutdown();
            }
        }

        if self.access_mode.is_writable() {
            let old_value = self.inner.num_writer.fetch_sub(1, Ordering::Relaxed);
            if old_value == 1 {
                self.inner.writer.shutdown();
            }
        }
    }
}

impl FileOps for PipeHandle {
    fn read_at(
        &self,
        _offset: usize,
        writer: &mut VmWriter,
        status_flags: StatusFlags,
    ) -> Result<usize> {
        if !writer.has_avail() {
            // Even the peer endpoint has been closed, reading an empty buffer is
            // still fine.
            return Ok(0);
        }

        if status_flags.contains(StatusFlags::O_NONBLOCK) {
            self.try_read(writer)
        } else {
            self.wait_events(IoEvents::IN, None, || self.try_read(writer))
        }
    }

    fn write_at(
        &self,
        _offset: usize,
        reader: &mut VmReader,
        status_flags: StatusFlags,
    ) -> Result<usize> {
        if !reader.has_remain() {
            // Even the peer endpoint has been closed, writing an empty buffer is
            // still fine.
            return Ok(0);
        }

        if status_flags.contains(StatusFlags::O_NONBLOCK) {
            self.try_write(reader)
        } else {
            self.wait_events(IoEvents::OUT, None, || self.try_write(reader))
        }
    }
}

impl PerOpenFileOps for PipeHandle {
    fn check_seekable(&self) -> Result<()> {
        Err(errno!(ESPIPE, "the inode is a FIFO file"))
    }

    fn is_offset_aware(&self) -> bool {
        false
    }

    fn ioctl(&self, _path: &Path, raw_ioctl: RawIoctl) -> Result<i32> {
        use crate::util::ioctl::common_defs::GetNumBytesToRead;

        dispatch_ioctl!(match raw_ioctl {
            cmd @ GetNumBytesToRead => {
                let bytes_to_read = self.bytes_to_read() as i32;

                cmd.write(&bytes_to_read)?;
                Ok(0)
            }
            _ => Err(errno!(ENOTTY, "the ioctl command is unknown")),
        })
    }

    fn settable_status_flags(&self) -> SettableStatusFlags {
        // TODO: Support "packet" mode for pipes then `O_DIRECT` can be supported.
        SettableStatusFlags::minimal().with_o_async()
    }
}

/// A pipe (FIFO) that provides inter-process communication.
///
/// Pipes are special files that appear in the filesystem and provide a
/// communication channel between processes. It can be opened multiple times
/// for reading, writing, or both.
///
/// A `Pipe` will maintain exactly one **pipe object** that provides actual pipe
/// functionalities when there is at least one handle opened on it.
pub(in crate::fs) struct Pipe {
    pipe: Mutex<PipeInner>,
    wait_queue: WaitQueue,
}

impl Pipe {
    /// Creates a new pipe.
    pub(crate) fn new() -> Self {
        Self {
            pipe: Mutex::new(PipeInner::default()),
            wait_queue: WaitQueue::new(),
        }
    }

    /// Opens the named pipe with the specified access mode and status flags.
    ///
    /// Returns a handle that implements `PerOpenFileOps` for performing I/O operations.
    ///
    /// The open behavior follows POSIX semantics:
    /// - Opening for read-only blocks until a writer opens the pipe.
    /// - Opening for write-only blocks until a reader opens the pipe.
    /// - Opening for read-write never blocks.
    ///
    /// If no handle of this named pipe has existed, the method will create a new pipe object.
    /// Otherwise, it will return a handle that works on the existing pipe object.
    pub(crate) fn open_named(
        &self,
        access_mode: AccessMode,
        status_flags: StatusFlags,
    ) -> Result<Box<dyn PerOpenFileOps>> {
        self.open_handle(access_mode, status_flags, true)
    }

    /// Opens the anonymous pipe with the specified access mode and status flags.
    pub(super) fn open_anon(
        &self,
        access_mode: AccessMode,
        status_flags: StatusFlags,
    ) -> Result<Box<dyn PerOpenFileOps>> {
        self.open_handle(access_mode, status_flags, false)
    }

    /// Opens the pipe and returns a `PipeHandle`.
    fn open_handle(
        &self,
        access_mode: AccessMode,
        status_flags: StatusFlags,
        is_named_pipe: bool,
    ) -> Result<Box<dyn PerOpenFileOps>> {
        check_status_flags(status_flags)?;

        let mut pipe = self.pipe.lock();
        let pipe_obj = pipe.get_or_create_pipe_obj()?;

        let handle = match access_mode {
            AccessMode::O_RDONLY => {
                pipe.read_count += 1;

                let old_value = pipe_obj.num_reader.fetch_add(1, Ordering::Relaxed);
                if old_value == 0 {
                    pipe_obj.reader.peer_activate();
                    self.wait_queue.wake_all();
                }

                let has_writer = pipe_obj.num_writer.load(Ordering::Relaxed) > 0;
                let handle = PipeHandle::new(pipe_obj, access_mode);

                // Reference: <https://elixir.bootlin.com/linux/v6.16.5/source/fs/pipe.c#L1166-L1175>
                if is_named_pipe && !status_flags.contains(StatusFlags::O_NONBLOCK) && !has_writer {
                    let old_write_count = pipe.write_count;
                    drop(pipe);
                    self.wait_queue.pause_until(|| {
                        (old_write_count != self.pipe.lock().write_count).then_some(())
                    })?;
                }

                handle
            }
            AccessMode::O_WRONLY => {
                pipe.write_count += 1;

                let old_num_writer = pipe_obj.num_writer.fetch_add(1, Ordering::Relaxed);
                if old_num_writer == 0 {
                    pipe_obj.writer.activate();
                    self.wait_queue.wake_all();
                }

                let has_reader = pipe_obj.num_reader.load(Ordering::Relaxed) > 0;
                let handle = PipeHandle::new(pipe_obj, access_mode);

                // Reference: <https://elixir.bootlin.com/linux/v6.16.5/source/fs/pipe.c#L1184-L1195>
                if is_named_pipe && !has_reader {
                    if status_flags.contains(StatusFlags::O_NONBLOCK) {
                        return Err(errno!(ENXIO, "no reader is present"));
                    }

                    let old_read_count = pipe.read_count;
                    drop(pipe);
                    self.wait_queue.pause_until(|| {
                        (old_read_count != self.pipe.lock().read_count).then_some(())
                    })?;
                }

                handle
            }
            AccessMode::O_RDWR => {
                pipe.read_count += 1;
                pipe.write_count += 1;

                let old_num_reader = pipe_obj.num_reader.fetch_add(1, Ordering::Relaxed);
                let old_num_writer = pipe_obj.num_writer.fetch_add(1, Ordering::Relaxed);
                if old_num_reader == 0 || old_num_writer == 0 {
                    self.wait_queue.wake_all();
                    pipe_obj.writer.activate();
                }

                PipeHandle::new(pipe_obj, access_mode)
            }
        };

        Ok(handle)
    }
}

pub(in crate::fs) fn check_status_flags(status_flags: StatusFlags) -> Result<()> {
    if status_flags.contains(StatusFlags::O_DIRECT) {
        // TODO: Support "packet" mode for pipes.
        //
        // The `O_DIRECT` flag indicates that the pipe should operate in "packet" mode.
        // "O_DIRECT .. Older kernels that do not support this flag will indicate this via an
        // EINVAL error."
        //
        // See <https://man7.org/linux/man-pages/man2/pipe.2.html>.
        return Err(errno!(EINVAL, "the `O_DIRECT` flag is not supported"));
    }

    // TODO: Setting most of the other flags will succeed on Linux, but their effects need to be
    // validated.

    Ok(())
}

struct PipeObj {
    reader: PipeReader,
    writer: PipeWriter,
    num_reader: AtomicUsize,
    num_writer: AtomicUsize,
    charged_pages: Mutex<PipePages>,
}

impl PipeObj {
    fn new() -> Result<Arc<Self>> {
        let caller = PipeCaller::current();
        let preferred_pages = DEFAULT_PIPE_BUF_SIZE.div_ceil(PAGE_SIZE);
        let charged_pages = PipePages::new(caller.uid, preferred_pages, !caller.can_exceed_user_limit)?;
        let capacity = (charged_pages.count() * PAGE_SIZE).min(DEFAULT_PIPE_BUF_SIZE);
        let (reader, writer) = pair_with_capacity(capacity)?;
        Ok(Arc::new(Self {
            reader,
            writer,
            num_reader: AtomicUsize::new(0),
            num_writer: AtomicUsize::new(0),
            charged_pages: Mutex::new(charged_pages),
        }))
    }

    fn resize(&self, capacity: usize, caller: PipeCaller) -> Result<()> {
        self.resize_with(capacity, caller, PipeBuffer::new)
    }

    fn resize_with(
        &self,
        capacity: usize,
        caller: PipeCaller,
        allocate: impl FnOnce(usize) -> Result<PipeBuffer>,
    ) -> Result<()> {
        let mut charged = self.charged_pages.lock();
        let old_capacity = self.reader.buffer.lock().capacity;
        if capacity == old_capacity {
            return Ok(());
        }
        if capacity > old_capacity
            && capacity > UNPRIVILEGED_MAX_CAPACITY
            && !caller.can_exceed_capacity_limit
        {
            return Err(errno!(EPERM, "pipe capacity exceeds the unprivileged limit"));
        }
        let new_pages = capacity.div_ceil(PAGE_SIZE);
        let old_pages = charged.count();
        let additional = new_pages.saturating_sub(old_pages);
        let reservation = if additional > 0 {
            Some(charged.reserve(additional, !caller.can_exceed_user_limit)?)
        } else {
            None
        };
        let replacement = Arc::new(allocate(capacity)?);
        {
            let mut reader = self.reader.buffer.lock();
            let mut writer = self.writer.buffer.lock();
            reader.copy_to(&replacement)?;
            *reader = replacement.clone();
            *writer = replacement;
        }
        if let Some(reservation) = reservation {
            charged.merge(reservation);
        } else {
            charged.release(old_pages - new_pages);
        }
        drop(charged);
        self.reader.state.notify_read();
        Ok(())
    }
}

#[derive(Default)]
struct PipeInner {
    // Holding a weak reference here ensures that the pipe object (including
    // the buffer data) will be dropped when no handle is open on the pipe.
    // This is consistent with Linux behavior.
    pipe_obj: Weak<PipeObj>,
    read_count: Wrapping<usize>,
    write_count: Wrapping<usize>,
}

impl PipeInner {
    fn get_or_create_pipe_obj(&mut self) -> Result<Arc<PipeObj>> {
        if let Some(pipe_obj) = self.pipe_obj.upgrade() {
            return Ok(pipe_obj);
        }

        let pipe_obj = PipeObj::new()?;
        self.pipe_obj = Arc::downgrade(&pipe_obj);

        Ok(pipe_obj)
    }
}

#[cfg(not(ktest))]
const DEFAULT_PIPE_BUF_SIZE: usize = 65536;
#[cfg(ktest)]
const DEFAULT_PIPE_BUF_SIZE: usize = 2;

/// Maximum number of bytes guaranteed to be written to a pipe atomically.
///
/// If the number of bytes to be written is less than the threshold, the write must be atomic.
/// A non-blocking atomic write may fail with `EAGAIN`, even if there is room for a partial write.
/// In other words, a partial write is not allowed for an atomic write.
///
/// For more details, see the description of `PIPE_BUF` in
/// <https://man7.org/linux/man-pages/man7/pipe.7.html>.
#[cfg(not(ktest))]
const PIPE_BUF: usize = 4096;
#[cfg(ktest)]
const PIPE_BUF: usize = 2;

struct PipeBuffer {
    frames: Vec<Frame<()>>,
    capacity: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
}

impl PipeBuffer {
    fn new(capacity: usize) -> Result<Self> {
        Self::new_with(capacity, || {
            Ok(FrameAllocOptions::new().zeroed(false).alloc_frame()?)
        })
    }

    fn new_with(capacity: usize, mut alloc_frame: impl FnMut() -> Result<Frame<()>>) -> Result<Self> {
        debug_assert!(capacity.is_power_of_two());
        let count = capacity.div_ceil(PAGE_SIZE);
        let mut frames = Vec::new();
        frames.try_reserve_exact(count).map_err(|_| errno!(ENOMEM))?;
        for _ in 0..count {
            frames.push(alloc_frame()?);
        }
        Ok(Self {
            frames,
            capacity,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        })
    }

    fn len(&self) -> usize {
        self.tail
            .load(Ordering::Acquire)
            .wrapping_sub(self.head.load(Ordering::Acquire))
    }

    fn free_len(&self) -> usize {
        self.capacity - self.len()
    }

    fn copy_to(&self, destination: &Self) -> Result<()> {
        let head = self.head.load(Ordering::Relaxed) % self.capacity;
        let len = self.len();
        let new_head = if len == 0 { 0 } else { head % PAGE_SIZE };
        if new_head + len > destination.capacity {
            return Err(errno!(EBUSY, "pipe data occupies too many pages"));
        }

        destination.head.store(new_head, Ordering::Relaxed);
        destination.tail.store(new_head, Ordering::Relaxed);
        let copied = self.peek_to(destination, len)?;
        debug_assert_eq!(copied, len);
        Ok(())
    }

    /// Copies up to `max_len` unread bytes to `destination` without consuming them.
    fn peek_to(&self, destination: &Self, max_len: usize) -> Result<usize> {
        let head = self.head.load(Ordering::Acquire);
        let limit = max_len.min(self.len()).min(destination.free_len());
        let mut copied = 0;
        while copied < limit {
            let offset = head.wrapping_add(copied) % self.capacity;
            let page_offset = offset % PAGE_SIZE;
            let chunk = (limit - copied)
                .min(PAGE_SIZE - page_offset)
                .min(self.capacity - offset);
            let mut source = self.frames[offset / PAGE_SIZE].reader();
            source.skip(page_offset).limit(chunk);
            copied += destination.write(&mut source.to_fallible())?;
        }
        Ok(copied)
    }

    fn read(&self, writer: &mut VmWriter) -> Result<usize> {
        let head = self.head.load(Ordering::Acquire);
        let limit = self.len().min(writer.avail());
        let mut copied = 0;
        while copied < limit {
            let offset = head.wrapping_add(copied) % self.capacity;
            let page_offset = offset % PAGE_SIZE;
            let chunk = (limit - copied)
                .min(PAGE_SIZE - page_offset)
                .min(self.capacity - offset);
            let mut source = self.frames[offset / PAGE_SIZE].reader();
            source.skip(page_offset).limit(chunk);
            copied += writer.write(&mut source)?;
        }
        self.head.store(head.wrapping_add(copied), Ordering::Release);
        Ok(copied)
    }

    fn write(&self, reader: &mut VmReader) -> Result<usize> {
        let tail = self.tail.load(Ordering::Acquire);
        let limit = self.free_len().min(reader.remain());
        let mut copied = 0;
        while copied < limit {
            let offset = tail.wrapping_add(copied) % self.capacity;
            let page_offset = offset % PAGE_SIZE;
            let chunk = (limit - copied)
                .min(PAGE_SIZE - page_offset)
                .min(self.capacity - offset);
            let mut destination = self.frames[offset / PAGE_SIZE].writer();
            destination.skip(page_offset).limit(chunk);
            copied += reader.read(&mut destination)?;
        }
        self.tail.store(tail.wrapping_add(copied), Ordering::Release);
        Ok(copied)
    }
}

fn pair_with_capacity(capacity: usize) -> Result<(PipeReader, PipeWriter)> {
    let buffer = Arc::new(PipeBuffer::new(capacity)?);
    let (producer_state, consumer_state) =
        Endpoint::new_pair(EndpointState::default(), EndpointState::default());

    Ok((
        PipeReader::new(buffer.clone(), consumer_state),
        PipeWriter::new(buffer, producer_state),
    ))
}

struct PipeReader {
    buffer: Mutex<Arc<PipeBuffer>>,
    state: Endpoint<EndpointState>,
}

impl PipeReader {
    fn new(buffer: Arc<PipeBuffer>, state: Endpoint<EndpointState>) -> Self {
        Self {
            buffer: Mutex::new(buffer),
            state,
        }
    }

    fn try_read(&self, writer: &mut VmWriter) -> Result<usize> {
        let read = || self.buffer.lock().read(writer);

        let read_len = self.state.read_with(read)?;
        if read_len > 0 {
            self.state.notify_read();
        }

        Ok(read_len)
    }

    fn try_tee_to(&self, writer: &PipeWriter, max_len: usize) -> Result<usize> {
        if self.check_readable()? == 0 {
            return Ok(0);
        }

        writer.try_write_with(|| {
            // `PipeObj::resize` also locks the reader before the writer.
            let source = self.buffer.lock();
            let destination = writer.buffer.lock();
            source.peek_to(&destination, max_len)
        })
    }

    /// Returns the number of unread bytes, which is zero only at the end of the file.
    fn check_readable(&self) -> Result<usize> {
        self.state.read_with(|| Ok(self.buffer_len()))
    }

    fn buffer_len(&self) -> usize {
        self.buffer.lock().len()
    }

    fn peer_shutdown(&self) {
        self.state.peer_shutdown();
    }

    fn peer_activate(&self) {
        self.state.peer_activate();
    }

    fn check_io_events(&self) -> IoEvents {
        let mut events = IoEvents::empty();
        if self.state.is_peer_shutdown() {
            events |= IoEvents::HUP;
        }
        if self.buffer.lock().len() > 0 {
            events |= IoEvents::IN;
        }
        events
    }
}

impl Pollable for PipeReader {
    fn poll(&self, mask: IoEvents, poller: Option<&mut PollHandle>) -> IoEvents {
        self.state
            .poll_with(mask, poller, || self.check_io_events())
    }
}

struct PipeWriter {
    buffer: Mutex<Arc<PipeBuffer>>,
    state: Endpoint<EndpointState>,
}

impl PipeWriter {
    fn new(buffer: Arc<PipeBuffer>, state: Endpoint<EndpointState>) -> Self {
        Self {
            buffer: Mutex::new(buffer),
            state,
        }
    }

    fn try_write(&self, reader: &mut VmReader) -> Result<usize> {
        self.try_write_with(|| {
            let buffer = self.buffer.lock();
            if reader.remain() <= PIPE_BUF && buffer.free_len() < reader.remain() {
                // No sufficient space for an atomic write
                return Ok(0);
            }
            buffer.write(reader)
        })
    }

    fn try_write_with(&self, write: impl FnOnce() -> Result<usize>) -> Result<usize> {
        let res = self.state.write_with(write);
        if res.is_ok() {
            self.state.notify_write();
        }
        if res.is_err_and(|e| e.error() == Errno::EPIPE)
            && let Some(posix_thread) = current_thread!().as_posix_thread()
        {
            posix_thread.enqueue_signal(Box::new(UserSignal::new(
                SIGPIPE,
                UserSignalKind::Kill,
                posix_thread.process().pid(),
                posix_thread.credentials().ruid(),
            )));
        }

        res
    }

    /// Checks that a write would not block, which includes one that fails with `EPIPE`.
    fn check_writable(&self) -> Result<()> {
        if self.state.is_shutdown() || self.buffer.lock().free_len() > 0 {
            Ok(())
        } else {
            Err(errno!(EAGAIN, "the channel is full"))
        }
    }

    fn shutdown(&self) {
        self.state.shutdown();
    }

    fn activate(&self) {
        self.state.activate();
    }

    fn check_io_events(&self) -> IoEvents {
        if self.state.is_shutdown() {
            IoEvents::ERR | IoEvents::OUT
        } else if self.buffer.lock().free_len() >= PIPE_BUF {
            IoEvents::OUT
        } else {
            IoEvents::empty()
        }
    }
}

impl Pollable for PipeWriter {
    fn poll(&self, mask: IoEvents, poller: Option<&mut PollHandle>) -> IoEvents {
        self.state
            .poll_with(mask, poller, || self.check_io_events())
    }
}

#[cfg(ktest)]
mod test {
    use core::sync::atomic::{self, AtomicBool};

    use ostd::prelude::*;

    use super::*;
    use crate::{
        prelude::Result,
        thread::{Thread, kernel_thread::ThreadOptions},
    };

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum Ordering {
        WriteThenRead,
        ReadThenWrite,
    }

    fn test_blocking<W, R>(write: W, read: R, ordering: Ordering)
    where
        W: FnOnce(Box<dyn PerOpenFileOps>) + Send + 'static,
        R: FnOnce(Box<dyn PerOpenFileOps>) + Send + 'static,
    {
        let pipe = Pipe::new();
        let reader = pipe
            .open_anon(AccessMode::O_RDONLY, StatusFlags::empty())
            .unwrap();
        let writer = pipe
            .open_anon(AccessMode::O_WRONLY, StatusFlags::empty())
            .unwrap();

        let signal_writer = Arc::new(AtomicBool::new(false));
        let signal_reader = signal_writer.clone();

        let writer = ThreadOptions::new(move || {
            if ordering == Ordering::ReadThenWrite {
                while !signal_writer.load(atomic::Ordering::Relaxed) {
                    Thread::yield_now();
                }
            } else {
                signal_writer.store(true, atomic::Ordering::Relaxed);
            }

            write(writer);
        })
        .spawn();

        let reader = ThreadOptions::new(move || {
            if ordering == Ordering::WriteThenRead {
                while !signal_reader.load(atomic::Ordering::Relaxed) {
                    Thread::yield_now();
                }
            } else {
                signal_reader.store(true, atomic::Ordering::Relaxed);
            }

            read(reader);
        })
        .spawn();

        writer.join();
        reader.join();
    }

    #[ktest]
    fn failed_pipe_buffer_allocation_releases_frames() {
        let frame = FrameAllocOptions::new().alloc_frame().unwrap();
        let mut calls = 0;
        let result = PipeBuffer::new_with(2 * PAGE_SIZE, || {
            calls += 1;
            if calls == 1 {
                Ok(frame.clone())
            } else {
                Err(errno!(ENOMEM))
            }
        });
        assert_eq!(result.err().unwrap().error(), Errno::ENOMEM);
        assert_eq!(calls, 2);
        assert_eq!(frame.reference_count(), 1);
    }

    #[ktest]
    fn pipe_resize_failure_keeps_shared_buffer_and_data() {
        let pipe = PipeObj::new().unwrap();
        pipe.resize(2 * PAGE_SIZE, PipeCaller::current()).unwrap();
        let original = pipe.reader.buffer.lock().clone();
        let mut input = vec![0xa5; PAGE_SIZE];
        let mut output = vec![0; PAGE_SIZE];
        assert_eq!(
            original.write(&mut VmReader::from(input.as_slice()).to_fallible()).unwrap(),
            PAGE_SIZE
        );
        input.fill(0x5a);
        assert_eq!(
            original.write(&mut VmReader::from(input.as_slice()).to_fallible()).unwrap(),
            PAGE_SIZE
        );
        assert_eq!(
            original.read(&mut VmWriter::from(output.as_mut_slice()).to_fallible()).unwrap(),
            PAGE_SIZE
        );
        input.fill(0xb6);
        assert_eq!(
            original.write(&mut VmReader::from(input.as_slice()).to_fallible()).unwrap(),
            PAGE_SIZE
        );

        let frame = FrameAllocOptions::new().alloc_frame().unwrap();
        let mut calls = 0;
        let failure = pipe.resize_with(4 * PAGE_SIZE, PipeCaller::current(), |capacity| {
            PipeBuffer::new_with(capacity, || {
                calls += 1;
                if calls == 1 {
                    Ok(frame.clone())
                } else {
                    Err(errno!(ENOMEM))
                }
            })
        });
        assert_eq!(failure.unwrap_err().error(), Errno::ENOMEM);
        assert_eq!(frame.reference_count(), 1);
        assert!(Arc::ptr_eq(&original, &pipe.reader.buffer.lock()));
        assert!(Arc::ptr_eq(&original, &pipe.writer.buffer.lock()));
        assert_eq!(pipe.charged_pages.lock().count(), 2);

        pipe.resize(4 * PAGE_SIZE, PipeCaller::current()).unwrap();
        let resized = pipe.reader.buffer.lock();
        assert!(Arc::ptr_eq(&resized, &pipe.writer.buffer.lock()));
        for expected in [0x5a, 0xb6] {
            assert_eq!(
                resized.read(&mut VmWriter::from(output.as_mut_slice()).to_fallible()).unwrap(),
                PAGE_SIZE
            );
            assert!(output.iter().all(|byte| *byte == expected));
        }
    }

    #[ktest]
    fn pipe_crosses_pages_and_wraps() {
        let buffer = PipeBuffer::new(2 * PAGE_SIZE).unwrap();
        let input: Vec<u8> = (0..2 * PAGE_SIZE).map(|i| (i % 251) as u8).collect();
        let mut first = vec![0; PAGE_SIZE + 7];
        assert_eq!(buffer.write(&mut VmReader::from(input.as_slice()).to_fallible()).unwrap(), input.len());
        assert_eq!(buffer.read(&mut VmWriter::from(first.as_mut_slice()).to_fallible()).unwrap(), first.len());
        assert_eq!(first, input[..first.len()]);
        assert_eq!(buffer.write(&mut VmReader::from(&input[..first.len()]).to_fallible()).unwrap(), first.len());
        let mut output = vec![0; input.len()];
        assert_eq!(buffer.read(&mut VmWriter::from(output.as_mut_slice()).to_fallible()).unwrap(), output.len());
        assert_eq!(&output[..input.len() - first.len()], &input[first.len()..]);
        assert_eq!(&output[input.len() - first.len()..], &input[..first.len()]);
    }

    #[ktest]
    fn nonblocking_writes_preserve_atomicity_and_short_counts() {
        let pipe = Pipe::new();
        let reader = pipe.open_anon(AccessMode::O_RDONLY, StatusFlags::O_NONBLOCK).unwrap();
        let writer = pipe.open_anon(AccessMode::O_WRONLY, StatusFlags::O_NONBLOCK).unwrap();
        let write_nonblocking = |input: &[u8]| {
            writer.write_at(
                0,
                &mut VmReader::from(input).to_fallible(),
                StatusFlags::O_NONBLOCK,
            )
        };
        assert_eq!(write_nonblocking(&[1, 2, 3]).unwrap(), 2);
        let mut first = [0; 1];
        assert_eq!(read(reader.as_ref(), &mut first).unwrap(), 1);
        assert_eq!(first, [1]);
        assert_eq!(write_nonblocking(&[3, 4]).unwrap_err().error(), Errno::EAGAIN);
        assert_eq!(write_nonblocking(&[3, 4, 5]).unwrap(), 1);
        let mut output = [0; 2];
        assert_eq!(read(reader.as_ref(), &mut output).unwrap(), 2);
        assert_eq!(output, [2, 3]);
    }

    #[ktest]
    fn read_empty() {
        test_blocking(
            |writer| {
                assert_eq!(write(writer.as_ref(), &[1]).unwrap(), 1);
            },
            |reader| {
                let mut buf = [0; 1];
                assert_eq!(read(reader.as_ref(), &mut buf).unwrap(), 1);
                assert_eq!(&buf, &[1]);
            },
            Ordering::ReadThenWrite,
        );
    }

    #[ktest]
    fn write_full() {
        test_blocking(
            |writer| {
                assert_eq!(write(writer.as_ref(), &[1, 2, 3]).unwrap(), 2);
                assert_eq!(write(writer.as_ref(), &[2]).unwrap(), 1);
            },
            |reader| {
                let mut buf = [0; 3];
                assert_eq!(read(reader.as_ref(), &mut buf).unwrap(), 2);
                assert_eq!(&buf[..2], &[1, 2]);
                assert_eq!(read(reader.as_ref(), &mut buf).unwrap(), 1);
                assert_eq!(&buf[..1], &[2]);
            },
            Ordering::WriteThenRead,
        );
    }

    #[ktest]
    fn read_closed() {
        test_blocking(
            drop,
            |reader| {
                let mut buf = [0; 1];
                assert_eq!(read(reader.as_ref(), &mut buf).unwrap(), 0);
            },
            Ordering::ReadThenWrite,
        );
    }

    #[ktest]
    fn write_closed() {
        test_blocking(
            |writer| {
                assert_eq!(write(writer.as_ref(), &[1, 2, 3]).unwrap(), 2);
                assert_eq!(
                    write(writer.as_ref(), &[2]).unwrap_err().error(),
                    Errno::EPIPE
                );
            },
            drop,
            Ordering::WriteThenRead,
        );
    }

    #[ktest]
    fn write_atomicity() {
        test_blocking(
            |writer| {
                assert_eq!(write(writer.as_ref(), &[1]).unwrap(), 1);
                assert_eq!(write(writer.as_ref(), &[1, 2]).unwrap(), 2);
            },
            |reader| {
                let mut buf = [0; 3];
                assert_eq!(read(reader.as_ref(), &mut buf).unwrap(), 1);
                assert_eq!(&buf[..1], &[1]);
                assert_eq!(read(reader.as_ref(), &mut buf).unwrap(), 2);
                assert_eq!(&buf[..2], &[1, 2]);
            },
            Ordering::WriteThenRead,
        );
    }

    fn read(reader: &dyn PerOpenFileOps, buf: &mut [u8]) -> Result<usize> {
        reader.read_at(
            0,
            &mut VmWriter::from(buf).to_fallible(),
            StatusFlags::empty(),
        )
    }

    fn write(writer: &dyn PerOpenFileOps, buf: &[u8]) -> Result<usize> {
        writer.write_at(
            0,
            &mut VmReader::from(buf).to_fallible(),
            StatusFlags::empty(),
        )
    }
}
