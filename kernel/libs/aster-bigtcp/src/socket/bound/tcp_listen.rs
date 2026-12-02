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
    errors::tcp::ListenError,
    ext::Ext,
    iface::{BindPortConfig, BoundTcpPort, PacketSlice, PollableIfaceMut},
    socket::{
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

pub(super) struct TcpBacklog<E: Ext> {
    socket: Box<RawTcpSocket>,
    max_conn: usize,
    pub(super) connecting: BTreeMap<ConnectionKey, TcpConnection<E>>,
    pub(super) connected: Vec<TcpConnection<E>>,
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
                connected: Vec::new(),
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
    pub fn accept(&self) -> Option<(TcpConnection<E>, IpEndpoint)> {
        let accepted = {
            let mut backlog = self.0.inner.backlog.lock();
            backlog.connected.pop()?
        };

        let remote_endpoint = {
            // The lock on `accepted` cannot be locked after locking `self`, otherwise we might get
            // a deadlock due to inconsistent lock order problems.
            let mut socket = accepted.0.inner.lock();

            socket.listener = None;

            // A queued connection may have been reset, which clears smoltcp's internal endpoint tuple.
            // Use the saved connection key so that it can still be accepted.
            accepted.0.connection_key().remote_endpoint()
        };

        let (recv, send, recv_storage, send_storage) = accepted.raw_with(|socket| {
            (socket.recv_capacity(), socket.send_capacity(),
             socket.recv_storage_capacity(), socket.send_storage_capacity())
        });
        if recv > recv_storage {
            if let Some(storage) = allocate_buffer(recv.saturating_add(TCP_WINDOW_ROUNDING_RESERVE).min(1 << 30)) {
                accepted.set_recv_buffer(recv, storage);
            }
        }
        if send > send_storage {
            if let Some(storage) = allocate_buffer(send) {
                accepted.set_send_buffer(send, storage);
            }
        }

        Some((accepted, remote_endpoint))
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
                core::mem::take(&mut socket.connected),
            )
        };

        // The lock on `connecting`/`connected` cannot be locked after locking `self`, otherwise we
        // might get a deadlock due to inconsistent lock order problems.
        connecting.values().for_each(|socket| socket.reset());
        connected.iter().for_each(|socket| socket.reset());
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
