// SPDX-License-Identifier: MPL-2.0

use aster_bigtcp::wire::{Ipv4Address, Ipv6Address, PortNum};

use crate::{
    net::socket::{
        netlink::NetlinkSocketAddr, packet::PacketSocketAddr, unix::UnixSocketAddr,
        vsock::VsockSocketAddr,
    },
    prelude::*,
};

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum SocketAddr {
    Unix(UnixSocketAddr),
    IPv4(Ipv4Address, PortNum),
    IPv6(Ipv6Address, PortNum, u32),
    Netlink(NetlinkSocketAddr),
    Packet(PacketSocketAddr),
    Vsock(VsockSocketAddr),
}
