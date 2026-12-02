// SPDX-License-Identifier: MPL-2.0

use alloc::{boxed::Box, collections::btree_map::BTreeMap, sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicU32, Ordering};

use aster_softirq::BottomHalfDisabled;
use ostd::sync::SpinLock;
use smoltcp::{
    socket::PollAt,
    time::Duration,
    wire::{IpEndpoint, IpRepr, TcpRepr},
};

use super::{
    common::{Inner, NeedIfacePoll, Socket, SocketBg},
    tcp_conn::{TcpConnection, TcpConnectionBg, TcpConnectionInner, TcpProcessResult},
};
use crate::{
    diagnostic::{TcpDiagnosticIdentity, TcpSocketSnapshot, TcpState},
    errors::tcp::{AcceptError, ListenError},
    ext::Ext,
    iface::{BindPortConfig, BoundTcpPort, PacketSlice, PollableIfaceMut},
    socket::{
        event::SocketEvents,
        option::{RawTcpOption, RawTcpSetOption},
        unbound::{RawTcpSocket, TCP_RECV_BUF_LEN, TCP_SEND_BUF_LEN, TCP_WINDOW_ROUNDING_RESERVE, new_tcp_socket},
    },
    socket_table::{ConnectionKey, ListenerKey},
};

pub type TcpListener<E> = Socket<TcpListenerInner<E>, E>;

fn allocate_buffer(size: usize) -> Option<Vec<u8>> {
    let mut storage = Vec::new();
    storage.try_reserve_exact(size).ok()?;
    storage.resize(size, 0);
    Some(storage)
}

fn bounded_passive_storage(storage: Vec<u8>, maximum: usize) -> Vec<u8> {
    if storage.len() <= maximum {
        storage
    } else {
        allocate_buffer(maximum).unwrap_or_default()
    }
}

#[cfg(ktest)]
mod test {
    use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

    use ostd::{prelude::ktest, task::{Task, TaskOptions}};

    use super::*;

    #[ktest]
    fn failed_buffer_allocation_requeues_the_reserved_connection() {
        let mut queue = ConnectedQueue::new();
        queue.push(1);
        queue.push(2);
        let (first_slot, first) = queue.reserve().unwrap();
        let (second_slot, second) = queue.reserve().unwrap();
        assert_eq!((first, second), (2, 1));
        assert_eq!(queue.len(), 2);
        let mut calls = 0;
        let allocation = prepare_accepted_buffers(64, 32, 8, 8, |size| {
            calls += 1;
            (calls == 1).then(|| alloc::vec![0; size])
        });
        assert_eq!(allocation, Err(AcceptError::NoMemory));
        queue.push(3);
        assert_eq!(queue.restore(first_slot, first), Ok(()));
        let (slot, retried) = queue.reserve().unwrap();
        assert_eq!(retried, first);
        queue.complete(slot);
        assert_eq!(queue.restore(second_slot, second), Ok(()));
        let (slot, retried) = queue.reserve().unwrap();
        assert_eq!(retried, second);
        queue.complete(slot);
        let (slot, remaining) = queue.reserve().unwrap();
        assert_eq!(remaining, 3);
        queue.complete(slot);
        assert_eq!(queue.len(), 0);
        let buffers = prepare_accepted_buffers(64, 32, 8, 8, allocate_buffer).unwrap();
        assert_eq!(buffers.0.unwrap().len(), 64 + TCP_WINDOW_ROUNDING_RESERVE);
        assert_eq!(buffers.1.unwrap().len(), 32);
    }

    #[ktest]
    fn closed_listener_rejects_a_failed_reservation() {
        let mut queue = ConnectedQueue::new();
        queue.push(9);
        let (slot, pending) = queue.reserve().unwrap();
        drop(queue.close());
        assert_eq!(queue.restore(slot, pending), Err(9));
        assert!(queue.is_empty());
        assert_eq!(queue.len(), 0);
    }

    #[ktest]
    fn concurrent_accept_failure_restores_only_its_own_connection() {
        let mut initial = ConnectedQueue::new();
        initial.push(1);
        initial.push(2);
        let queue = Arc::new(SpinLock::<_, BottomHalfDisabled>::new(initial));
        let entered = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicUsize::new(0));
        let failed_id = Arc::new(AtomicU32::new(0));
        for failing in [true, false] {
            let queue = queue.clone();
            let entered = entered.clone();
            let release = release.clone();
            let done = done.clone();
            let failed_id = failed_id.clone();
            TaskOptions::new(move || {
                let (slot, id) = queue.lock().reserve().unwrap();
                entered.fetch_add(1, Ordering::SeqCst);
                while !release.load(Ordering::SeqCst) { Task::yield_now(); }
                if failing {
                    assert_eq!(prepare_accepted_buffers(64, 32, 8, 8, |_| None), Err(AcceptError::NoMemory));
                    failed_id.store(id, Ordering::SeqCst);
                    assert_eq!(queue.lock().restore(slot, id), Ok(()));
                } else {
                    queue.lock().complete(slot);
                }
                done.fetch_add(1, Ordering::SeqCst);
            }).data(()).spawn().unwrap();
        }
        while entered.load(Ordering::SeqCst) != 2 { Task::yield_now(); }
        assert_eq!(queue.lock().len(), 2);
        release.store(true, Ordering::SeqCst);
        while done.load(Ordering::SeqCst) != 2 { Task::yield_now(); }
        let mut queue = queue.lock();
        let (slot, retried) = queue.reserve().unwrap();
        assert_eq!(retried, failed_id.load(Ordering::SeqCst));
        queue.complete(slot);
        assert_eq!(queue.len(), 0);
    }
}

fn prepare_accepted_buffers(
    recv: usize,
    send: usize,
    recv_storage: usize,
    send_storage: usize,
    mut allocate: impl FnMut(usize) -> Option<Vec<u8>>,
) -> Result<(Option<Vec<u8>>, Option<Vec<u8>>), AcceptError> {
    let rx = if recv > recv_storage {
        Some(allocate(recv.saturating_add(TCP_WINDOW_ROUNDING_RESERVE).min(1 << 30))
            .ok_or(AcceptError::NoMemory)?)
    } else {
        None
    };
    let tx = if send > send_storage {
        Some(allocate(send).ok_or(AcceptError::NoMemory)?)
    } else {
        None
    };
    Ok((rx, tx))
}

pub(super) struct ConnectedQueue<T> {
    slots: Vec<ConnectedSlot<T>>,
    ready: Option<usize>,
    free: Option<usize>,
    available: usize,
    reserved: usize,
    closed: bool,
}

enum ConnectedSlot<T> {
    Ready(T, Option<usize>),
    Reserved,
    Free(Option<usize>),
}

impl<T> ConnectedQueue<T> {
    fn new() -> Self {
        Self { slots: Vec::new(), ready: None, free: None, available: 0, reserved: 0, closed: false }
    }

    fn reserve(&mut self) -> Option<(usize, T)> {
        let index = self.ready?;
        let ConnectedSlot::Ready(entry, next) = core::mem::replace(&mut self.slots[index], ConnectedSlot::Reserved) else {
            unreachable!();
        };
        self.ready = next;
        self.available -= 1;
        self.reserved += 1;
        Some((index, entry))
    }

    fn complete(&mut self, index: usize) {
        debug_assert!(self.reserved > 0);
        self.reserved -= 1;
        if !self.closed {
            debug_assert!(matches!(self.slots[index], ConnectedSlot::Reserved));
            self.slots[index] = ConnectedSlot::Free(self.free);
            self.free = Some(index);
        }
    }

    fn restore(&mut self, index: usize, entry: T) -> Result<(), T> {
        debug_assert!(self.reserved > 0);
        self.reserved -= 1;
        if self.closed { return Err(entry); }
        debug_assert!(matches!(self.slots[index], ConnectedSlot::Reserved));
        self.slots[index] = ConnectedSlot::Ready(entry, self.ready);
        self.ready = Some(index);
        self.available += 1;
        Ok(())
    }

    fn close(&mut self) -> Vec<ConnectedSlot<T>> {
        self.closed = true;
        self.ready = None;
        self.free = None;
        self.available = 0;
        core::mem::take(&mut self.slots)
    }

    fn len(&self) -> usize { self.available + self.reserved }
    fn is_empty(&self) -> bool { self.available == 0 }

    pub(super) fn push(&mut self, entry: T) {
        let index = if let Some(index) = self.free {
            let ConnectedSlot::Free(next) = &self.slots[index] else { unreachable!(); };
            self.free = *next;
            self.slots[index] = ConnectedSlot::Ready(entry, self.ready);
            index
        } else {
            let index = self.slots.len();
            self.slots.push(ConnectedSlot::Ready(entry, self.ready));
            index
        };
        self.ready = Some(index);
        self.available += 1;
    }
}

pub(super) struct TcpBacklog<E: Ext> {
    socket: Box<RawTcpSocket>,
    max_conn: usize,
    pub(super) connecting: BTreeMap<ConnectionKey, TcpConnection<E>>,
    pub(super) connected: ConnectedQueue<TcpConnection<E>>,
}

/// States needed by [`TcpListenerBg`].
pub struct TcpListenerInner<E: Ext> {
    pub(super) backlog: SpinLock<TcpBacklog<E>, BottomHalfDisabled>,
    listener_key: ListenerKey,
    mark: AtomicU32,
    diagnostic: Arc<TcpDiagnosticIdentity>,
}

impl<E: Ext> TcpListenerInner<E> {
    fn new(backlog: TcpBacklog<E>, listener_key: ListenerKey, mark: u32, diagnostic: Arc<TcpDiagnosticIdentity>) -> Self {
        Self {
            backlog: SpinLock::new(backlog),
            listener_key,
            mark: AtomicU32::new(mark),
            diagnostic,
        }
    }
}

impl<E: Ext> Inner<E> for TcpListenerInner<E> {
    type BoundPort = BoundTcpPort<E>;
    type Observer = E::TcpEventObserver;

    fn on_drop(this: &Arc<SocketBg<Self, E>>) {
        debug_assert_eq!(
            Arc::strong_count(this),
            1,
            "a listener must be closed before dropping"
        );
    }
}

pub(crate) type TcpListenerBg<E> = SocketBg<TcpListenerInner<E>, E>;

impl<E: Ext> TcpListenerBg<E> {
    pub(crate) fn diagnostic_snapshot(&self) -> TcpSocketSnapshot {
        let (read_queue, write_queue, telemetry) = {
            let backlog = self.inner.backlog.lock();
            (backlog.connected.len().min(u32::MAX as usize) as u32,
             backlog.max_conn.min(u32::MAX as usize) as u32,
             backlog.socket.telemetry(smoltcp::time::Instant::from_millis(ostd::timer::Jiffies::elapsed().as_duration().as_millis() as i64)))
        };
        let (cookie, inode, uid) = self.inner.diagnostic.values();
        let local = self.bound.endpoint();
        let remote = IpEndpoint::new(match local.addr {
            smoltcp::wire::IpAddress::Ipv4(_) => core::net::Ipv4Addr::UNSPECIFIED.into(),
            smoltcp::wire::IpAddress::Ipv6(_) => core::net::Ipv6Addr::UNSPECIFIED.into(),
        }, 0);
        TcpSocketSnapshot { telemetry, cgroup: self.inner.diagnostic.cgroup(), family: self.inner.diagnostic.family(), local, remote, state: TcpState::Listen, read_queue, write_queue,
            cookie, inode, uid, shutdown: 0, orphan: self.inner.diagnostic.orphaned() }
    }

    pub(crate) fn mark(&self) -> u32 { self.inner.mark.load(Ordering::Acquire) }
}


impl<E: Ext> TcpListener<E> {
    /// Listens at a specified endpoint.
    ///
    /// Polling the iface is _not_ required after this method succeeds.
    pub fn new_listen(
        bound: BoundTcpPort<E>,
        max_conn: usize,
        option: &RawTcpOption,
        observer: E::TcpEventObserver,
        diagnostic: Arc<TcpDiagnosticIdentity>,
    ) -> Result<Self, (BoundTcpPort<E>, ListenError)> {
        let local_endpoint = bound.endpoint();

        let iface = bound.iface().clone();
        let mut sockets = iface.common().sockets();

        let listener_key = ListenerKey::new(local_endpoint.addr, local_endpoint.port);

        if sockets.lookup_listener(&listener_key).is_some() {
            return Err((bound, ListenError::AddressInUse));
        }

        let socket = {
            let Some(mut socket) = new_tcp_socket(option.recv_buf.min(TCP_RECV_BUF_LEN), option.send_buf.min(TCP_SEND_BUF_LEN)) else {
                return Err((bound, ListenError::NoMemory));
            };
            socket.set_passive_buffer_limits(option.recv_buf, option.send_buf);

            option.apply(&mut socket);

            if let Err(err) = socket.listen(local_endpoint) {
                return Err((bound, err.into()));
            }

            socket
        };

        let inner = {
            let backlog = TcpBacklog {
                socket,
                max_conn,
                connecting: BTreeMap::new(),
                connected: ConnectedQueue::new(),
            };

            TcpListenerInner::new(backlog, listener_key, option.mark, diagnostic)
        };

        let listener = Self::new(bound, inner);
        listener.init_observer(observer);
        let res = sockets.insert_listener(listener.inner().clone());
        debug_assert!(res.is_ok());

        Ok(listener)
    }

    /// Accepts a TCP connection.
    ///
    /// Polling the iface is _not_ required after this method succeeds.
    ///
    /// # Errors
    /// Returns [`AcceptError::NoMemory`] if allocation fails; an open listener requeues the connection.
    pub fn accept(&self) -> Result<Option<(TcpConnection<E>, IpEndpoint)>, AcceptError> {
        let (reservation, accepted) = {
            let mut backlog = self.0.inner.backlog.lock();
            let Some(accepted) = backlog.connected.reserve() else { return Ok(None); };
            accepted
        };

        let (recv, send, recv_storage, send_storage) = accepted.raw_with(|socket| {
            (socket.recv_capacity(), socket.send_capacity(),
             socket.recv_storage_capacity(), socket.send_storage_capacity())
        });
        let (rx, tx) = match prepare_accepted_buffers(recv, send, recv_storage, send_storage, allocate_buffer) {
            Ok(buffers) => buffers,
            Err(error) => {
                let restored = self.0.inner.backlog.lock().connected.restore(reservation, accepted);
                match restored {
                    Ok(()) => self.0.notify_events(SocketEvents::CAN_RECV),
                    Err(connection) => {
                        connection.reset();
                        connection.iface().poll();
                    }
                }
                return Err(error);
            }
        };
        if let Some(storage) = rx { accepted.set_recv_buffer(recv, storage); }
        if let Some(storage) = tx { accepted.set_send_buffer(send, storage); }
        self.0.inner.backlog.lock().connected.complete(reservation);
        let remote_endpoint = {
            let mut socket = accepted.0.inner.lock();
            socket.listener = None;
            accepted.0.connection_key().remote_endpoint()
        };
        Ok(Some((accepted, remote_endpoint)))
    }

    /// Returns whether there is a TCP connection to accept.
    ///
    /// It's the caller's responsibility to deal with race conditions when using this method.
    pub fn can_accept(&self) -> bool {
        !self.0.inner.backlog.lock().connected.is_empty()
    }

    /// Closes the listener.
    ///
    /// Polling the iface is _always_ required after this method succeeds.
    ///
    /// Note that this method must be called before dropping the TCP listener to avoid resource
    /// leakage.
    pub fn close(&self) {
        // A TCP listener can be removed immediately.
        self.0.bound.iface().common().remove_tcp_listener(&self.0);

        let (connecting, connected) = {
            let mut socket = self.0.inner.backlog.lock();
            (
                core::mem::take(&mut socket.connecting),
                socket.connected.close(),
            )
        };

        // The lock on `connecting`/`connected` cannot be locked after locking `self`, otherwise we
        // might get a deadlock due to inconsistent lock order problems.
        connecting.values().for_each(|socket| socket.reset());
        connected.iter().for_each(|slot| {
            if let ConnectedSlot::Ready(socket, _) = slot { socket.reset(); }
        });
    }
}

impl<E: Ext> RawTcpSetOption for TcpListener<E> {
    fn mark(&self) -> u32 { self.0.inner.mark.load(Ordering::Acquire) }
    fn route_valid(&self) -> bool { false }
    fn set_mark(&self, mark: u32) { self.0.inner.mark.store(mark, Ordering::Release); }

    fn set_send_buffer(&self, limit: usize, storage: Vec<u8>) {
        let storage = bounded_passive_storage(storage, limit.min(TCP_SEND_BUF_LEN));
        let mut backlog = self.0.inner.backlog.lock();
        let recv = backlog.socket.recv_capacity();
        let effective = limit.min(backlog.socket.send_storage_capacity().max(storage.len()));
        backlog.socket.set_send_buffer(effective, storage);
        backlog.socket.set_passive_buffer_limits(recv, limit);
    }

    fn set_recv_buffer(&self, limit: usize, storage: Vec<u8>) -> NeedIfacePoll {
        let storage = bounded_passive_storage(storage, limit.min(TCP_RECV_BUF_LEN) + TCP_WINDOW_ROUNDING_RESERVE);
        let mut backlog = self.0.inner.backlog.lock();
        let send = backlog.socket.send_capacity();
        let effective = limit.min(backlog.socket.recv_storage_capacity().max(storage.len()));
        backlog.socket.set_recv_buffer(effective, storage);
        backlog.socket.set_passive_buffer_limits(limit, send);
        NeedIfacePoll::FALSE
    }

    fn set_keep_alive(&self, interval: Option<Duration>) -> NeedIfacePoll {
        let mut backlog = self.0.inner.backlog.lock();
        backlog.socket.set_keep_alive(interval);

        NeedIfacePoll::FALSE
    }

    fn set_nagle_enabled(&self, enabled: bool) {
        let mut backlog = self.0.inner.backlog.lock();
        backlog.socket.set_nagle_enabled(enabled);
    }
}

impl<E: Ext> TcpListenerBg<E> {
    pub(crate) const fn listener_key(&self) -> &ListenerKey {
        &self.inner.listener_key
    }
}

impl<E: Ext> TcpListenerBg<E> {
    /// Tries to process an incoming packet and returns whether the packet is processed.
    pub(crate) fn process(
        self: &Arc<Self>,
        iface: &mut PollableIfaceMut<E>,
        ip_repr: &IpRepr,
        tcp_repr: &TcpRepr,
        payload: PacketSlice<'_>,
    ) -> (TcpProcessResult, Option<Arc<TcpConnectionBg<E>>>) {
        let mut backlog = self.inner.backlog.lock();

        if !backlog
            .socket
            .accepts(iface.context_mut(), ip_repr, tcp_repr)
        {
            return (TcpProcessResult::NotProcessed, None);
        }

        // FIXME: According to the Linux implementation, `max_conn` is the upper bound of
        // `connected.len()`. We currently limit it to `connected.len() + connecting.len()` for
        // simplicity.
        if backlog.connected.len() + backlog.connecting.len() >= backlog.max_conn {
            return (TcpProcessResult::Processed, None);
        }

        let result = match backlog
            .socket
            .process(iface.context_mut(), ip_repr, tcp_repr, payload)
        {
            None => TcpProcessResult::Processed,
            Some((ip_repr, tcp_repr)) => TcpProcessResult::ProcessedWithReply(ip_repr, tcp_repr),
        };

        if backlog.socket.state() == smoltcp::socket::tcp::State::Listen {
            return (result, None);
        }

        let recv = backlog.socket.recv_capacity();
        let send = backlog.socket.send_capacity();
        let Some(mut new_socket) = new_tcp_socket(recv.min(TCP_RECV_BUF_LEN), send.min(TCP_SEND_BUF_LEN)) else {
            let endpoint = backlog.socket.listen_endpoint();
            backlog.socket.abort();
            backlog.socket.listen(endpoint).unwrap();
            backlog.socket.set_tsval_generator(Some(|| ostd::timer::Jiffies::elapsed().as_duration().as_millis() as u32));
            return (TcpProcessResult::Processed, None);
        };
        new_socket.set_passive_buffer_limits(recv, send);
        RawTcpOption::inherit(&backlog.socket, &mut new_socket);
        new_socket.listen(backlog.socket.listen_endpoint()).unwrap();

        let conn = TcpConnection::new_cyclic(
            self.bound
                .iface()
                .bind_tcp(BindPortConfig::new_backlog(self.bound.endpoint()))
                .unwrap(),
            |weak| {
                TcpConnectionInner::new(
                    core::mem::replace(&mut backlog.socket, new_socket),
                    Some(self.clone()),
                    weak,
                    self.inner.mark.load(Ordering::Acquire),
                    self.inner.diagnostic.child(),
                )
            },
        );
        let conn_bg = conn.inner().clone();

        let old_conn = backlog.connecting.insert(*conn_bg.connection_key(), conn);
        debug_assert!(old_conn.is_none());

        iface.update_next_poll_at_ms(&conn_bg, PollAt::Now);

        (result, Some(conn_bg))
    }
}
