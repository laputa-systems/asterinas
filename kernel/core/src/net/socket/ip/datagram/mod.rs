// SPDX-License-Identifier: MPL-2.0

use core::{
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

use aster_bigtcp::{iface::{InterfaceType, UdpBindMode}, socket::UdpErrorOrigin, wire::{IpAddress, IpEndpoint, Ipv4Address}};
use bound::{BoundDatagram, ReceivedMeta, TaggedSendArgs};
use unbound::{BindOptions, UnboundDatagram};

use super::{addr::IpAddressFamily, ctrl_msg::IpControlMessage, ioctl::ipv4_ioctl};
use crate::{
    events::IoEvents,
    net::{
        iface::iter_all_ifaces,
        route::{is_broadcast_endpoint, lookup_output_route},
        socket::{
            Socket,
            ip::{
                common::{get_ephemeral_endpoint_on, icmp_error_errno, map_unspecified_to_localhost},
                options::{IpOptionSet, IpOptions, Mtu, MtuDiscover, PathMtuDiscovery, Recverr, SetIpLevelOption, V6Only},
            },
            new_udp_socket_common,
            sockstat::{Counted, DATAGRAM_SOCKETS},
            options::{
                BindToDevice, DontRoute, Error as SocketError, ReusePort, SocketMark, SocketOption,
                macros::{sock_option_mut, sock_option_ref},
            },
            private::SocketPrivate,
            util::{
                BoundDevice, ControlMessage, MessageHeader, RecvFlags, RecvOutput, SendFlags,
                SocketAddr,
                datagram_common::{Bound, Inner, select_remote_and_bind},
                options::{
                    GetSocketLevelOption, SetSocketLevelOption, SocketOptionSet, SocketTimeouts,
                    check_current_net_raw, check_current_privileged, timestamping,
                },
            },
        },
    },
    prelude::*,
    process::{posix_thread::AsPosixThread, signal::{PollHandle, Pollable, Pollee}},
    util::{MultiRead, MultiWrite, ioctl::RawIoctl, net::SockType},
};

mod bound;
pub(super) mod observer;
mod unbound;

const SO_EE_ORIGIN_ICMP: u8 = 2;
const IPV4_HEADER_LEN: usize = 20;
const IPV6_HEADER_LEN: usize = 40;
const UDP_HEADER_LEN: usize = 8;
const IPV4_MAX_UDP_PAYLOAD: usize = u16::MAX as usize - IPV4_HEADER_LEN - UDP_HEADER_LEN;
const IPV6_MAX_UDP_PAYLOAD: usize = u16::MAX as usize - UDP_HEADER_LEN;

pub(crate) struct DatagramSocket {
    // Lock order: `inner` first, `options` second
    inner: RwMutex<Inner<UnboundDatagram, BoundDatagram>>,
    family: IpAddressFamily,
    options: RwLock<OptionSet>,
    timeouts: SocketTimeouts,
    tx_timestamp_key: AtomicU32,

    pollee: Pollee,
    common: crate::net::socket::SocketCommon,
    _counted: Counted,
}

#[derive(Clone, Debug)]
struct OptionSet {
    socket: SocketOptionSet,
    ip: IpOptionSet,
    device: BoundDevice,
    dont_route: bool,
    mtu_discover: PathMtuDiscovery,
    packet_options: Option<PacketOptions>,
    mark: u32,
    route_valid: bool,
    v6_only: bool,
    bound_scope: Option<u32>,
    peer_scope: Option<u32>,
}

impl OptionSet {
    fn new() -> Self {
        let socket = SocketOptionSet::new_udp();
        let ip = IpOptionSet::new_udp();
        OptionSet {
            socket,
            ip,
            device: BoundDevice::NONE,
            dont_route: false,
            mtu_discover: PathMtuDiscovery::Want,
            packet_options: None,
            mark: 0,
            route_valid: false,
            v6_only: false,
            bound_scope: None,
            peer_scope: None,
        }
    }
}

enum ScopeUse {
    Bind,
    Destination,
}

#[derive(Clone, Copy)]
enum EndpointUse {
    Bind,
    Connect,
    Send,
}

#[derive(Clone, Debug)]
struct PacketOptions {
    bytes: Vec<u8>,
    source_route: Option<usize>,
}

impl PacketOptions {
    fn parse(input: &[u8]) -> Result<Option<Self>> {
        if input.is_empty() { return Ok(None); }
        if input.len() > 40 { return Err(errno!(EINVAL, "IPv4 options exceed 40 bytes")); }
        let mut bytes = input.to_vec();
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        let mut offset = 0;
        let mut source_route = None;
        while offset < bytes.len() {
            match bytes[offset] {
                0 => { bytes[offset..].fill(0); break; }
                1 => offset += 1,
                131 => {
                    if source_route.is_some() || offset + 3 > bytes.len() {
                        return Err(errno!(EINVAL, "invalid source route option"));
                    }
                    let len = usize::from(bytes[offset + 1]);
                    if len < 7 || (len - 3) % 4 != 0 || bytes[offset + 2] != 4 || offset + len > bytes.len() {
                        return Err(errno!(EINVAL, "invalid source route option"));
                    }
                    source_route = Some(offset);
                    offset += len;
                }
                _ => return Err(errno!(EOPNOTSUPP, "unsupported IPv4 option")),
            }
        }
        if source_route.is_some() { check_current_net_raw()?; }
        Ok(Some(Self { bytes, source_route }))
    }

    fn first_hop(&self) -> Option<Ipv4Address> {
        let offset = self.source_route? + 3;
        Some(Ipv4Address::new(self.bytes[offset], self.bytes[offset + 1], self.bytes[offset + 2], self.bytes[offset + 3]))
    }

    fn wire_options(&self, destination: Ipv4Address) -> Option<aster_bigtcp::socket::UdpIpv4Options> {
        let mut bytes = self.bytes.clone();
        if let Some(offset) = self.source_route {
            let len = usize::from(bytes[offset + 1]);
            bytes.copy_within(offset + 7..offset + len, offset + 3);
            bytes[offset + len - 4..offset + len].copy_from_slice(&destination.octets());
        }
        aster_bigtcp::socket::UdpIpv4Options::new(self.first_hop(), bytes)
    }
}

impl DatagramSocket {
    fn take_pending_error(&self) -> Option<Error> {
        let origin = match &*self.inner.read() {
            Inner::Bound(bound) => bound.take_pending_error(),
            Inner::Unbound(_) => None,
        };
        if origin.is_some() {
            self.pollee.invalidate();
        }
        origin.map(|origin| Error::from(network_error_errno(origin)))
    }

    pub(crate) fn new(is_nonblocking: bool, family: IpAddressFamily) -> Arc<Self> {
        let credentials = current_thread!().as_posix_thread().unwrap().credentials();
        let (common, owner) = new_udp_socket_common(is_nonblocking, credentials.fsuid(), credentials.fsgid());
        let unbound_datagram = UnboundDatagram::new(owner, common.path().inode().ino());
        Arc::new(Self {
            inner: RwMutex::new(Inner::Unbound(unbound_datagram)),
            family,
            options: RwLock::new(OptionSet::new()),
            timeouts: SocketTimeouts::new(),
            tx_timestamp_key: AtomicU32::new(0),
            pollee: Pollee::new(),
            common,
            _counted: Counted::new(&DATAGRAM_SOCKETS),
        })
    }

    fn try_recv(
        &self,
        writer: &mut dyn MultiWrite,
        flags: RecvFlags,
    ) -> Result<(RecvOutput, ReceivedMeta, u32)> {
        if let Some(error) = self.take_pending_error() {
            return Err(error);
        }
        let result = match &*self.inner.read() {
            Inner::Unbound(_) => {
                return Err(errno!(EAGAIN, "the socket is not bound"))
            }
            Inner::Bound(bound_datagram) => {
                let (output, meta) = bound_datagram.try_recv_with_meta(writer, flags)?;
                let ifindex = meta.ifindex;
                (output, meta, ifindex)
            }
        };
        self.pollee.invalidate();

        Ok(result)
    }

    /// Builds the control messages a received datagram carries, as the socket options ask.
    fn received_control_messages(
        &self,
        meta: &ReceivedMeta,
        ifindex: u32,
    ) -> Vec<ControlMessage> {
        let options = self.options.read();
        let mut messages = Vec::new();

        if options.ip.recvttl() {
            messages.push(ControlMessage::Ip(IpControlMessage::TimeToLive(meta.ttl)));
        }
        if options.ip.recvtos() {
            messages.push(ControlMessage::Ip(IpControlMessage::TypeOfService(meta.tos)));
        }

        if options.socket.recv_timestamp_ns() {
            messages.push(ControlMessage::Ip(IpControlMessage::TimestampNs(
                meta.arrived_at,
            )));
        } else if options.socket.recv_timestamp() {
            messages.push(ControlMessage::Ip(IpControlMessage::Timestamp(
                meta.arrived_at,
            )));
        }

        let flags = options.socket.timestamping();
        if flags & timestamping::RX_SOFTWARE != 0 && flags & timestamping::SOFTWARE != 0 {
            messages.push(ControlMessage::Ip(IpControlMessage::Timestamping(
                meta.arrived_at,
            )));
        }

        if options.ip.pktinfo()
            && let Some(IpAddress::Ipv4(address)) = meta.local_address
        {
            messages.push(ControlMessage::Ip(IpControlMessage::PacketInfo {
                ifindex: ifindex as i32,
                local: address.octets(),
                destination: address.octets(),
            }));
        }

        messages
    }

    /// Takes one pending transmit timestamp, as `recvmsg(MSG_ERRQUEUE)` does.
    fn recv_error_queue(
        &self,
        writer: &mut dyn MultiWrite,
        flags: RecvFlags,
    ) -> Result<(RecvOutput, MessageHeader)> {
        let network_error = match &*self.inner.read() {
            Inner::Bound(bound) => bound.pop_network_error(),
            Inner::Unbound(_) => None,
        };
        if let Some(error) = network_error {
            self.pollee.invalidate();
            let copied = writer.write(&mut VmReader::from(error.payload.as_slice()))?;
            let (origin, type_, code, info, offender) = match error.origin {
                UdpErrorOrigin::Icmp { offender: IpAddress::Ipv4(addr), type_, code, info, .. } =>
                    (SO_EE_ORIGIN_ICMP, type_, code, info, Some(addr.octets())),
                UdpErrorOrigin::Icmp { type_, code, info, .. } => (SO_EE_ORIGIN_ICMP, type_, code, info, None),
            };
            let message = IpControlMessage::NetworkError {
                errno: network_error_errno(error.origin) as u32,
                origin, type_, code, info, offender,
            };
            let mut messages = Vec::new();
            let options = self.options.read();
            let time = Duration::from_nanos(error.timestamp_ns);
            if options.ip.recvttl()
                && let UdpErrorOrigin::Icmp { ttl, .. } = error.origin
            {
                messages.push(ControlMessage::Ip(IpControlMessage::TimeToLive(ttl)));
            }
            if options.ip.recvtos()
                && let UdpErrorOrigin::Icmp { tos, .. } = error.origin
            {
                messages.push(ControlMessage::Ip(IpControlMessage::TypeOfService(tos)));
            }
            if options.socket.recv_timestamp_ns() {
                messages.push(ControlMessage::Ip(IpControlMessage::TimestampNs(time)));
            } else if options.socket.recv_timestamp() {
                messages.push(ControlMessage::Ip(IpControlMessage::Timestamp(time)));
            }
            messages.push(ControlMessage::Ip(message));
            let output = RecvOutput::new_for_error_queue(flags, copied, error.payload.len());
            return Ok((output, MessageHeader::new(Some(self.socket_address(error.destination, None)), messages)));
        }
        let stamp = match &*self.inner.read() {
            Inner::Bound(bound_datagram) => bound_datagram.pop_tx_timestamp(),
            Inner::Unbound(_) => None,
        }
        .ok_or_else(|| errno!(EAGAIN, "the error queue is empty"))?;
        self.pollee.invalidate();

        let tx_id = stamp.tag.wrapping_sub(1);
        let time = Duration::from_nanos(stamp.wall_time_ns);
        let messages = vec![
            ControlMessage::Ip(IpControlMessage::Timestamping(time)),
            ControlMessage::Ip(IpControlMessage::TimestampingError { tx_id }),
        ];
        let output = RecvOutput::new_for_error_queue(flags, 0, 0);

        Ok((output, MessageHeader::new(None, messages)))
    }

    fn try_send(
        &self,
        reader: &mut dyn MultiRead,
        remote: Option<&IpEndpoint>,
        flags: SendFlags,
        remote_scope: Option<u32>,
    ) -> Result<usize> {
        if let Some(error) = self.take_pending_error() {
            return Err(error);
        }
        let tx_tag = self.next_tx_tag();
        let (tos, dont_route, mtu_discovery, packet_options, can_broadcast, mark, device, cached_route) = {
            let options = self.options.read();
            (options.ip.tos(), options.dont_route || flags.contains(SendFlags::MSG_DONTROUTE), options.mtu_discover, options.packet_options.clone(), options.socket.broadcast(), options.mark, options.device, remote.is_none() && options.route_valid)
        };
        let option_len = packet_options.as_ref().map_or(0, |options| options.bytes.len());
        let (sent_bytes, iface_to_poll) = select_remote_and_bind(
            &self.inner,
            remote,
            || {
                remote.ok_or_else(|| {
                    errno!(EDESTADDRREQ, "the destination address is not specified",)
                })?;
                self.bind_ephemeral()
            },
            |bound_datagram, remote_endpoint| {
                let remote_endpoint = map_unspecified_to_localhost(*remote_endpoint);
                let ipv6 = matches!(remote_endpoint.addr, IpAddress::Ipv6(_));
                if matches!(remote_endpoint.addr, IpAddress::Ipv6(address) if address.is_multicast()) {
                    return Err(errno!(EOPNOTSUPP, "IPv6 multicast is not supported"));
                }
                let max_payload = if ipv6 { IPV6_MAX_UDP_PAYLOAD } else { IPV4_MAX_UDP_PAYLOAD };
                if reader.sum_lens() + option_len > max_payload {
                    return Err(errno!(EMSGSIZE, "the UDP datagram exceeds the IP length limit"));
                }
                let route_endpoint = IpEndpoint::new(packet_options.as_ref().and_then(PacketOptions::first_hop).map_or(remote_endpoint.addr, IpAddress::Ipv4), remote_endpoint.port);
                if !can_broadcast && !cached_route && is_broadcast_endpoint(&route_endpoint) {
                    return Err(errno!(EACCES, "broadcast requires SO_BROADCAST"));
                }
                let device = device.iface()?.map(|iface| iface.index());
                let scope = if remote.is_some() { remote_scope } else { self.options.read().peer_scope };
                let bound_scope = self.options.read().bound_scope;
                if scope.is_some() && (bound_scope.is_some_and(|index| Some(index) != scope) || device.is_some_and(|index| Some(index) != scope)) {
                    return Err(errno!(EINVAL, "scope conflicts with the bound interface"));
                }
                let (iface, next_hop, route) = lookup_output_route(route_endpoint.addr, mark, dont_route, scope.or(bound_scope).or(device))?;
                if remote.is_none() {
                    let mut options = self.options.write();
                    if options.mark == mark { options.route_valid = true; }
                }
                let path_mtu = iface.path_mtu_for_route(route_endpoint.addr, route);
                let mtu = match mtu_discovery {
                    PathMtuDiscovery::Do | PathMtuDiscovery::Want => path_mtu.mtu,
                    _ => iface.mtu(),
                };
                let header_len = if ipv6 { IPV6_HEADER_LEN } else { IPV4_HEADER_LEN };
                if (ipv6 || matches!(mtu_discovery, PathMtuDiscovery::Do | PathMtuDiscovery::Probe | PathMtuDiscovery::Interface))
                    && reader.sum_lens() + header_len + UDP_HEADER_LEN + option_len > mtu
                {
                    return Err(errno!(EMSGSIZE, "the UDP datagram exceeds the path MTU"));
                }
                let local = bound_datagram.local_endpoint();
                let source = if local.addr.is_unspecified() || is_broadcast_endpoint(&local) {
                    get_ephemeral_endpoint_on(&iface, &route_endpoint)?.addr
                } else {
                    local.addr
                };
                if IpAddressFamily::from(source) != IpAddressFamily::from(remote_endpoint.addr) {
                    return Err(errno!(EAFNOSUPPORT, "source and destination families differ"));
                }
                let fragmentation = match mtu_discovery {
                    PathMtuDiscovery::Dont => aster_bigtcp::socket::UdpFragmentation::Allow(path_mtu.mtu),
                    PathMtuDiscovery::Omit => aster_bigtcp::socket::UdpFragmentation::Allow(iface.mtu()),
                    PathMtuDiscovery::Want if path_mtu.locked || reader.sum_lens() + IPV4_HEADER_LEN + UDP_HEADER_LEN + option_len > path_mtu.mtu => aster_bigtcp::socket::UdpFragmentation::Allow(path_mtu.mtu),
                    _ => aster_bigtcp::socket::UdpFragmentation::DontFragment,
                };
                let ipv4_options = match (&packet_options, remote_endpoint.addr) {
                    (Some(options), IpAddress::Ipv4(destination)) => Some(options.wire_options(destination).ok_or_else(|| Error::from(Errno::EINVAL))?),
                    (Some(_), _) => return Err(errno!(EAFNOSUPPORT, "IPv4 options require an IPv4 destination")),
                    (None, _) => None,
                };
                let sent_bytes = bound_datagram.try_send_tagged(TaggedSendArgs { reader, remote: &remote_endpoint, iface: &iface, source, route, tx_tag, tos, next_hop, fragmentation, ipv4_options })?;
                Ok((sent_bytes, iface))
            },
        )?;

        self.pollee.invalidate();
        iface_to_poll.poll();

        Ok(sent_bytes)
    }
}

fn needs_source_selection(bound: IpAddress, current: IpAddress, destination: IpAddress) -> bool {
    bound.is_unspecified() && (current.is_unspecified() || IpAddressFamily::from(current) != IpAddressFamily::from(destination))
}

impl DatagramSocket {
    fn endpoint(&self, address: SocketAddr, v6_only: bool, use_: EndpointUse) -> Result<(IpEndpoint, Option<u32>)> {
        let (endpoint, scope) = match address {
            SocketAddr::IPv6(address, port, scope) => (IpEndpoint::new(address.into(), port), Some(scope)),
            address => (address.try_into()?, None),
        };
        match (self.family, endpoint.addr) {
            (IpAddressFamily::IPv4, IpAddress::Ipv4(_)) => Ok((endpoint, None)),
            (IpAddressFamily::IPv6, IpAddress::Ipv4(_)) if !matches!(use_, EndpointUse::Bind) && !v6_only => Ok((endpoint, None)),
            (IpAddressFamily::IPv6, IpAddress::Ipv4(_)) if v6_only && matches!(use_, EndpointUse::Send) => Err(errno!(ENETUNREACH, "IPv4 is disabled on this socket")),
            (IpAddressFamily::IPv6, IpAddress::Ipv6(address)) => {
                if let Some(mapped) = address.to_ipv4_mapped() {
                    if v6_only {
                        return Err(match use_ {
                            EndpointUse::Bind => errno!(EINVAL, "IPv4-mapped address on an IPv6-only socket"),
                            EndpointUse::Connect | EndpointUse::Send => errno!(ENETUNREACH, "IPv4 is disabled on this socket"),
                        });
                    }
                    return Ok((IpEndpoint::new(mapped.into(), endpoint.port), None));
                }
                let scope = if address.is_unicast_link_local() { scope.filter(|index| *index != 0) } else { None };
                Ok((endpoint, scope))
            }
            _ => Err(errno!(EAFNOSUPPORT, "address family does not match socket")),
        }
    }

    fn resolve_scope(&self, endpoint: IpEndpoint, scope: Option<u32>, options: &OptionSet, use_: ScopeUse) -> Result<Option<u32>> {
        if !matches!(endpoint.addr, IpAddress::Ipv6(address) if address.is_unicast_link_local()) { return Ok(None); }
        let device = options.device.iface()?.map(|iface| iface.index());
        let scope = scope.or(options.bound_scope).or(device)
            .ok_or_else(|| errno!(EINVAL, "link-local IPv6 address needs an interface"))?;
        if options.bound_scope.is_some_and(|index| index != scope) || device.is_some_and(|index| index != scope) {
            return Err(errno!(EINVAL, "scope conflicts with the bound interface"));
        }
        if !iter_all_ifaces().any(|iface| iface.index() == scope) {
            return Err(match use_ {
                ScopeUse::Bind => errno!(ENODEV, "scope interface does not exist"),
                ScopeUse::Destination => errno!(ENETUNREACH, "scope interface does not exist"),
            });
        }
        Ok(Some(scope))
    }

    fn socket_address(&self, endpoint: IpEndpoint, scope: Option<u32>) -> SocketAddr {
        match (self.family, endpoint.addr) {
            (IpAddressFamily::IPv6, IpAddress::Ipv4(address)) => SocketAddr::IPv6(address.to_ipv6_mapped(), endpoint.port, 0),
            (IpAddressFamily::IPv6, IpAddress::Ipv6(address)) => SocketAddr::IPv6(address, endpoint.port, scope.unwrap_or(0)),
            _ => endpoint.into(),
        }
    }

    fn bind_mode(&self, v6_only: bool) -> UdpBindMode {
        match (self.family, v6_only) {
            (IpAddressFamily::IPv4, _) => UdpBindMode::Ipv4,
            (IpAddressFamily::IPv6, true) => UdpBindMode::Ipv6Only,
            (IpAddressFamily::IPv6, false) => UdpBindMode::DualStack,
        }
    }

    fn bind_ephemeral_locked(&self, inner: &mut Inner<UnboundDatagram, BoundDatagram>, options: &OptionSet) -> Result<()> {
        if matches!(&*inner, Inner::Unbound(_)) {
            let mode = self.bind_mode(options.v6_only);
            inner.bind(&self.family.unspecified_endpoint(), &self.pollee, BindOptions {
                mode, scope: None, can_reuse: options.socket.reuse_addr(), reuse_port: options.socket.reuse_port(), device: options.device,
            })?;
        }
        if let Inner::Bound(bound) = inner {
            bound.set_receive_errors(options.ip.recverr());
            bound.set_ignore_fragmentation_error(options.mtu_discover == PathMtuDiscovery::Dont);
            bound.set_ignore_path_mtu(matches!(options.mtu_discover, PathMtuDiscovery::Interface | PathMtuDiscovery::Omit));
            bound.set_hop_limit(options.ip.ttl().get());
        }
        Ok(())
    }

    fn bind_ephemeral(&self) -> Result<()> {
        let mut inner = self.inner.write();
        let options = self.options.read();
        self.bind_ephemeral_locked(&mut inner, &options)
    }

    fn prepare_remote(&self, address: SocketAddr, use_: EndpointUse) -> Result<(IpEndpoint, Option<u32>)> {
        let mut inner = self.inner.write();
        let options = self.options.read();
        let (endpoint, scope) = self.endpoint(address, options.v6_only, use_)?;
        let scope = self.resolve_scope(endpoint, scope, &options, ScopeUse::Destination)?;
        if matches!(endpoint.addr, IpAddress::Ipv6(address) if address.is_multicast()) {
            return Err(errno!(EOPNOTSUPP, "IPv6 multicast is not supported"));
        }
        if !options.socket.broadcast() && is_broadcast_endpoint(&endpoint) {
            return Err(errno!(EACCES, "broadcast requires SO_BROADCAST"));
        }
        self.bind_ephemeral_locked(&mut inner, &options)?;
        Ok((endpoint, scope))
    }

    fn set_bound_device(&self, device: BoundDevice) -> Result<()> {
        let inner = self.inner.read();
        let mut options = self.options.write();

        if options.device == device {
            return Ok(());
        }
        if options.device.is_bound() {
            check_current_net_raw()?;
        }
        if matches!(&*inner, Inner::Bound(_)) {
            return Err(errno!(EOPNOTSUPP, "a bound socket cannot change the device it is restricted to"));
        }

        options.device = device;
        Ok(())
    }

    /// Returns the tag that asks for a transmit timestamp, or zero when none is requested.
    ///
    /// The tag is the timestamp key plus one, so that it is never zero.
    fn next_tx_tag(&self) -> u32 {
        let flags = self.options.read().socket.timestamping();
        if flags & timestamping::TX_SOFTWARE == 0 || flags & timestamping::SOFTWARE == 0 {
            return 0;
        }
        if flags & timestamping::OPT_ID == 0 {
            return 1;
        }
        self.tx_timestamp_key
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }
}

impl Pollable for DatagramSocket {
    fn poll(&self, mask: IoEvents, poller: Option<&mut PollHandle>) -> IoEvents {
        self.pollee
            .poll_with(mask, poller, || self.inner.read().check_io_events()) | self.common.deferred_error_events()
    }
}

impl SocketPrivate for DatagramSocket {
    fn is_nonblocking(&self) -> bool {
        self.common.is_nonblocking()
    }

    fn protocol_ioctl(&self, raw_ioctl: RawIoctl) -> Result<i32> {
        ipv4_ioctl(raw_ioctl)
    }
}

impl Socket for DatagramSocket {
    fn bind(&self, socket_addr: SocketAddr) -> Result<()> {
        let mut inner = self.inner.write();
        let options = self.options.read();
        let (endpoint, scope) = self.endpoint(socket_addr, options.v6_only, EndpointUse::Bind)?;
        let scope = self.resolve_scope(endpoint, scope, &options, ScopeUse::Bind)?;
        let v6_only = options.v6_only || matches!(endpoint.addr, IpAddress::Ipv6(address) if !address.is_unspecified());
        let (can_reuse, reuse_port, device, mode) =
            (options.socket.reuse_addr(), options.socket.reuse_port(), options.device, self.bind_mode(v6_only));
        drop(options);
        inner.bind(
            &endpoint,
            &self.pollee,
            BindOptions { mode, scope, can_reuse, reuse_port, device },
        )?;
        if let Inner::Bound(bound) = &*inner {
            let mut options = self.options.write();
            options.bound_scope = scope;
            options.v6_only = v6_only;
            bound.set_receive_errors(options.ip.recverr());
            bound.set_ignore_fragmentation_error(options.mtu_discover == PathMtuDiscovery::Dont);
            bound.set_ignore_path_mtu(matches!(options.mtu_discover, PathMtuDiscovery::Interface | PathMtuDiscovery::Omit));
            bound.set_hop_limit(options.ip.ttl().get());
        }
        Ok(())
    }

    fn connect(&self, socket_addr: SocketAddr) -> Result<()> {
        let (endpoint, scope) = self.prepare_remote(socket_addr, EndpointUse::Connect)?;
        let endpoint = map_unspecified_to_localhost(endpoint);
        let can_broadcast = {
            let mut options = self.options.write();
            options.route_valid = false;
            options.socket.broadcast()
        };
        if !can_broadcast && is_broadcast_endpoint(&endpoint) {
            return Err(errno!(
                EACCES,
                "connecting to a broadcast address without SO_BROADCAST is not allowed"
            ));
        }

        self.bind_ephemeral()?;
        let mut inner = self.inner.write();
        let mut options = self.options.write();
        let first_hop = options.packet_options.as_ref().and_then(PacketOptions::first_hop);
        let route_endpoint = IpEndpoint::new(first_hop.map_or(endpoint.addr, IpAddress::Ipv4), endpoint.port);
        let device = options.device.iface()?.map(|iface| iface.index());
        let (iface, _, _) = lookup_output_route(route_endpoint.addr, options.mark, options.dont_route, scope.or(options.bound_scope).or(device))?;
        if let Inner::Bound(bound) = &mut *inner {
            let bound_address = bound.bound_endpoint().addr;
            let local = bound.local_endpoint().addr;
            let needs_source = needs_source_selection(bound_address, local, route_endpoint.addr);
            if !needs_source && matches!(local, IpAddress::Ipv4(address) if address.is_loopback())
                && iface.type_() != InterfaceType::LOOPBACK
            {
                return Err(errno!(EINVAL, "a loopback source cannot use a non-loopback route"));
            }
            if needs_source {
                bound.set_connected_source(get_ephemeral_endpoint_on(&iface, &route_endpoint)?.addr);
            }
        }
        inner.connect(&endpoint, &self.pollee)?;
        options.peer_scope = scope;
        options.route_valid = true;
        Ok(())
    }

    fn addr(&self) -> Result<SocketAddr> {
        let inner = self.inner.read();
        let endpoint = inner.addr().unwrap_or(self.family.unspecified_endpoint());
        let options = self.options.read();
        let scope = if matches!(endpoint.addr, IpAddress::Ipv6(address) if address.is_unicast_link_local()) {
            options.bound_scope.or(options.peer_scope)
        } else { None };
        Ok(self.socket_address(endpoint, scope))
    }

    fn peer_addr(&self) -> Result<SocketAddr> {
        let inner = self.inner.read();
        let endpoint = *inner.peer_addr().ok_or_else(|| errno!(ENOTCONN, "the socket is not connected"))?;
        Ok(self.socket_address(endpoint, self.options.read().peer_scope))
    }

    fn sendmsg(
        &self,
        reader: &mut dyn MultiRead,
        message_header: MessageHeader,
        flags: SendFlags,
    ) -> Result<usize> {
        // TODO: Deal with flags
        if !(flags & !SendFlags::MSG_DONTROUTE).is_all_supported() {
            warn!("unsupported flags: {:?}", flags);
        }

        let MessageHeader {
            addr,
            control_messages,
        } = message_header;

        let (endpoint, scope) = match addr {
            Some(addr) => { let (endpoint, scope) = self.prepare_remote(addr, EndpointUse::Send)?; (Some(endpoint), scope) },
            None => (None, None),
        };

        if let Some(endpoint) = endpoint.as_ref() {
            let can_broadcast = self.options.read().socket.broadcast();
            if !can_broadcast && is_broadcast_endpoint(endpoint) {
                return Err(errno!(
                    EACCES,
                    "sending to a broadcast address without SO_BROADCAST is not allowed"
                ));
            }
        }

        if !control_messages.is_empty() {
            // TODO: Support sending control message
            warn!("sending control message is not supported");
        }

        // TODO: Block if the send buffer is full
        self.try_send(reader, endpoint.as_ref(), flags, scope)
    }

    fn has_error_queue(&self) -> bool { true }

    fn recvmsg(
        &self,
        writer: &mut dyn MultiWrite,
        flags: RecvFlags,
    ) -> Result<(RecvOutput, MessageHeader)> {
        if !(flags & !RecvFlags::MSG_DONTWAIT).is_all_supported() {
            warn!("unsupported flags: {:?}", flags);
        }

        if flags.contains(RecvFlags::MSG_ERRQUEUE) {
            return self.recv_error_queue(writer, flags);
        }

        let (output, meta, ifindex) = if flags.contains(RecvFlags::MSG_DONTWAIT) {
            self.try_recv(writer, flags)?
        } else {
            self.block_on(IoEvents::IN, self.timeouts.recv_timeout(), || {
                self.try_recv(writer, flags)
            })?
        };

        let control_messages = self.received_control_messages(&meta, ifindex);
        let scope = match meta.remote.addr {
            IpAddress::Ipv6(address) if address.is_unicast_link_local() => Some(ifindex),
            _ => None,
        };
        let message_header = MessageHeader::new(Some(self.socket_address(meta.remote, scope)), control_messages);

        Ok((output, message_header))
    }

    fn get_option(&self, option: &mut dyn SocketOption) -> Result<()> {
        sock_option_mut!(match option {
            v6_only @ V6Only => {
                if self.family != IpAddressFamily::IPv6 { return Err(errno!(ENOPROTOOPT, "not an IPv6 socket")); }
                v6_only.set(self.options.read().v6_only);
                return Ok(());
            }
            ip_options @ IpOptions => {
                ip_options.set(self.options.read().packet_options.as_ref().map_or_else(Vec::new, |options| options.bytes.clone()));
                return Ok(());
            }
            mark @ SocketMark => {
                mark.set(self.options.read().mark);
                return Ok(());
            }
            ip_mtu @ Mtu => {
                let remote = *self.inner.read().peer_addr().ok_or_else(|| Error::from(Errno::ENOTCONN))?;
                let (dont_route, first_hop, mark) = {
                    let options = self.options.read();
                    if !options.route_valid { return Err(errno!(ENOTCONN, "the socket has no cached route")); }
                    (options.dont_route, options.packet_options.as_ref().and_then(PacketOptions::first_hop), options.mark)
                };
                let route = IpEndpoint::new(first_hop.map_or(remote.addr, IpAddress::Ipv4), remote.port);
                let device = self.options.read().device.iface()?.map(|iface| iface.index());
                let (iface, _, path) = lookup_output_route(route.addr, mark, dont_route, device)?;
                ip_mtu.set(iface.path_mtu_for_route(remote.addr, path).mtu as i32);
                return Ok(());
            }
            ip_mtu_discover @ MtuDiscover => {
                ip_mtu_discover.set(self.options.read().mtu_discover as i32);
                return Ok(());
            }
            socket_errors @ SocketError => {
                socket_errors.set(self.take_pending_error());
                return Ok(());
            }
            bind_to_device @ BindToDevice => {
                bind_to_device.set(self.options.read().device);
                return Ok(());
            }
            dont_route @ DontRoute => {
                dont_route.set(self.options.read().dont_route);
                return Ok(());
            }
            _ => (),
        });

        let inner = self.inner.read();
        let options = self.options.read();

        // Deal with socket-level options
        match options
            .socket
            .get_option(option, &(&*inner, &self.timeouts))
        {
            Err(err) if err.error() == Errno::ENOPROTOOPT => (),
            res => return res,
        }

        // Deal with IP-level options
        options.ip.get_option(option)
    }

    fn set_option(&self, option: &dyn SocketOption) -> Result<()> {
        sock_option_ref!(match option {
            recverr @ Recverr => {
                if self.family == IpAddressFamily::IPv6 && *recverr.get().unwrap() {
                    return Err(errno!(EOPNOTSUPP, "IPv6 error queues are not supported"));
                }
            }
            v6_only @ V6Only => {
                if self.family != IpAddressFamily::IPv6 { return Err(errno!(ENOPROTOOPT, "not an IPv6 socket")); }
                let inner = self.inner.read();
                if matches!(&*inner, Inner::Bound(_)) { return Err(errno!(EINVAL, "socket is already bound")); }
                self.options.write().v6_only = *v6_only.get().unwrap();
                return Ok(());
            }
            mark @ SocketMark => {
                check_current_net_raw().or_else(|_| check_current_privileged())?;
                let mark = *mark.get().unwrap();
                let mut options = self.options.write();
                if options.mark != mark {
                    options.mark = mark;
                    options.route_valid = false;
                }
                return Ok(());
            }
            ip_options @ IpOptions => {
                let parsed = PacketOptions::parse(ip_options.get().unwrap())?;
                self.options.write().packet_options = parsed;
                return Ok(());
            }
            ip_mtu_discover @ MtuDiscover => {
                let mode = PathMtuDiscovery::try_from(*ip_mtu_discover.get().unwrap())?;
                let inner = self.inner.read();
                self.options.write().mtu_discover = mode;
                if let Inner::Bound(bound) = &*inner {
                    bound.set_ignore_fragmentation_error(mode == PathMtuDiscovery::Dont);
                    bound.set_ignore_path_mtu(matches!(mode, PathMtuDiscovery::Interface | PathMtuDiscovery::Omit));
                }
                return Ok(());
            }
            bind_to_device @ BindToDevice => {
                return self.set_bound_device(*bind_to_device.get().unwrap());
            }
            dont_route @ DontRoute => {
                self.options.write().dont_route = *dont_route.get().unwrap();
                return Ok(());
            }
            reuse_port @ ReusePort => {
                let inner = self.inner.read();
                let enabled = *reuse_port.get().unwrap();
                self.options.write().socket.set_reuse_port(enabled);
                if let Inner::Bound(bound) = &*inner { bound.bound_port().set_reuse_port(enabled); }
                return Ok(());
            }
            _ => (),
        });

        let inner = self.inner.read();
        let mut options = self.options.write();

        // Deal with socket-level options
        let need_iface_poll = match options
            .socket
            .set_option(option, &(&*inner, &self.timeouts))
        {
            Err(err) if err.error() == Errno::ENOPROTOOPT => {
                // Deal with IP-level options
                options.ip.set_option(option, &*inner)?
            }
            Err(err) => return Err(err),
            Ok(need_iface_poll) => need_iface_poll,
        };
        if let Inner::Bound(bound) = &*inner {
            bound.set_receive_errors(options.ip.recverr());
            bound.set_ignore_fragmentation_error(options.mtu_discover == PathMtuDiscovery::Dont);
            bound.set_ignore_path_mtu(matches!(options.mtu_discover, PathMtuDiscovery::Interface | PathMtuDiscovery::Omit));
            bound.set_hop_limit(options.ip.ttl().get());
        }

        let poll = need_iface_poll.then(|| ()).is_some();

        drop(inner);
        drop(options);

        if poll {
            for iface in iter_all_ifaces() { iface.poll(); }
        }

        Ok(())
    }

    fn common(&self) -> &crate::net::socket::SocketCommon {
        &self.common
    }
}

fn network_error_errno(origin: UdpErrorOrigin) -> Errno {
    match origin { UdpErrorOrigin::Icmp { type_, code, .. } => icmp_error_errno(type_, code) }
}

impl GetSocketLevelOption for (&Inner<UnboundDatagram, BoundDatagram>, &SocketTimeouts) {
    fn socket_type(&self) -> SockType {
        SockType::SOCK_DGRAM
    }

    fn is_listening(&self) -> bool {
        false
    }

    fn socket_timeouts(&self) -> Option<&SocketTimeouts> {
        Some(self.1)
    }
}

impl SetSocketLevelOption for (&Inner<UnboundDatagram, BoundDatagram>, &SocketTimeouts) {
    fn set_reuse_addr(&self, reuse_addr: bool) {
        let Inner::Bound(bound) = self.0 else {
            return;
        };

        bound.bound_port().set_can_reuse(reuse_addr);
    }

    fn socket_timeouts(&self) -> Option<&SocketTimeouts> {
        Some(self.1)
    }
}

impl SetIpLevelOption for Inner<UnboundDatagram, BoundDatagram> {
    fn set_hdrincl(&self, _hdrincl: bool) -> Result<()> {
        Err(errno!(
            ENOPROTOOPT,
            "IP_HDRINCL cannot be set on UDP sockets"
        ))
    }
}

#[cfg(ktest)]
mod tests {
    use aster_bigtcp::wire::{Ipv4Address, Ipv6Address};
    use ostd::prelude::ktest;

    use super::needs_source_selection;

    #[ktest]
    fn reconnect_keeps_source_unless_the_address_family_changes() {
        let wildcard = Ipv4Address::UNSPECIFIED.into();
        let v4 = Ipv4Address::LOCALHOST.into();
        let v6 = Ipv6Address::LOCALHOST.into();
        assert!(needs_source_selection(wildcard, wildcard, v4));
        assert!(!needs_source_selection(wildcard, v4, v4));
        assert!(needs_source_selection(wildcard, v4, v6));
        assert!(!needs_source_selection(v4, v4, v6));
    }
}
