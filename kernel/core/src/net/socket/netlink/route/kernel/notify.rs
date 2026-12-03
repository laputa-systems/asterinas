// SPDX-License-Identifier: MPL-2.0

//! Notifications that route netlink delivers to the link, IPv4 address and IPv4 route groups.

use core::net::Ipv4Addr;

use aster_bigtcp::{
    iface::{InterfaceFlags, Ipv4NeighborRemoval, Ipv4NeighborState},
    wire::EthernetAddress,
};

use super::{
    addr::{ipv4_to_addr, ipv6_to_addr},
    link::{LinkStats, iface_to_new_link},
    route::record_to_route,
    rule::record_to_rule,
};
use crate::{
    net::{
        iface::{Iface, config::InterfaceAddress, config_ipv6::InterfaceIpv6Address},
        route::{RouteRecord, RuleRecord},
        socket::netlink::{
            GroupIdSet,
            message::{CMsgSegHdr, CSegmentType, NewRequestFlags},
            route::message::{NdMsg, NeighAttr, NeighSegment, RtnlMessage, RtnlSegment},
            table::{NetlinkRouteProtocol, SupportedNetlinkProtocol},
        },
    },
    prelude::*,
    util::net::CSocketAddrFamily,
};

/// The group of link notifications (`RTMGRP_LINK`).
const LINK_GROUP: u32 = 0x1;
/// The group of IPv4 address notifications (`RTMGRP_IPV4_IFADDR`).
const IPV4_ADDRESS_GROUP: u32 = 0x10;
/// The group of IPv4 route notifications (`RTMGRP_IPV4_ROUTE`).
const IPV4_ROUTE_GROUP: u32 = 0x40;
const IPV6_ADDRESS_GROUP: u32 = 0x100;
const IPV6_ROUTE_GROUP: u32 = 0x400;
const IPV4_RULE_GROUP: u32 = 0x80;
const NEIGHBOR_GROUP: u32 = 0x4;

/// The request that caused a change, whose sequence number and port a notification about an
/// address or a user route echoes. A change that no request caused has neither.
#[derive(Clone, Copy)]
pub(in crate::net) struct RequestOrigin {
    seq: u32,
    pid: u32,
}

impl RequestOrigin {
    pub(in crate::net) const KERNEL: Self = Self { seq: 0, pid: 0 };

    pub(in crate::net) const fn request(header: &CMsgSegHdr) -> Self {
        Self {
            seq: header.seq,
            pid: header.pid,
        }
    }
}

/// A change of network state that user space can subscribe to.
pub(in crate::net) enum NetworkEvent {
    LinkChanged {
        iface: Arc<Iface>,
        changed_flags: InterfaceFlags,
    },
    AddressAdded {
        address: InterfaceAddress,
        origin: RequestOrigin,
    },
    AddressRemoved {
        address: InterfaceAddress,
        origin: RequestOrigin,
    },
    Ipv6AddressAdded {
        address: InterfaceIpv6Address,
    },
    Ipv6AddressRemoved {
        address: InterfaceIpv6Address,
    },
    RouteAdded {
        route: RouteRecord,
        origin: RequestOrigin,
    },
    RouteRemoved {
        route: RouteRecord,
        origin: RequestOrigin,
    },
    RuleAdded {
        rule: RuleRecord,
        origin: RequestOrigin,
    },
    RuleRemoved {
        rule: RuleRecord,
        origin: RequestOrigin,
    },
    NeighborAdded {
        iface: Arc<Iface>,
        address: Ipv4Addr,
        mac: EthernetAddress,
        flags: u16,
        origin: RequestOrigin,
    },
    NeighborRemoved {
        iface: Arc<Iface>,
        address: Ipv4Addr,
        removal: Ipv4NeighborRemoval,
        origin: RequestOrigin,
    },
}

/// Delivers the events in order to the sockets that joined the groups they belong to.
///
/// Callers publish while they hold the lock that ordered the changes, so notifications reach every
/// socket in the order the changes happened.
pub(in crate::net) fn publish_network_events(events: Vec<NetworkEvent>) {
    dispatch_network_events(events, |group, message| {
        NetlinkRouteProtocol::multicast(group, message).unwrap();
    });
}

/// Enqueues messages in configuration order and returns a wakeup to run after releasing
/// the locks that ordered the changes.
pub(in crate::net) fn enqueue_network_events(events: Vec<NetworkEvent>) -> impl FnOnce() {
    let mut wakeups = Vec::new();
    dispatch_network_events(events, |group, message| {
        NetlinkRouteProtocol::enqueue_multicast(group, message, &mut wakeups);
    });
    move || {
        for wakeup in wakeups {
            wakeup.wake();
        }
    }
}

fn dispatch_network_events(
    events: Vec<NetworkEvent>,
    mut deliver: impl FnMut(GroupIdSet, RtnlMessage),
) {
    for event in events {
        let (segment, group) = match &event {
            NetworkEvent::LinkChanged {
                iface,
                changed_flags,
            } => (
                RtnlSegment::NewLink(iface_to_new_link(
                    &notification_header(RequestOrigin::KERNEL),
                    iface,
                    changed_flags.bits(),
                    LinkStats::Included,
                )),
                LINK_GROUP,
            ),
            NetworkEvent::AddressAdded { address, origin } => (
                RtnlSegment::NewAddr(ipv4_to_addr(
                    &notification_header(*origin),
                    CSegmentType::NEWADDR,
                    address,
                )),
                IPV4_ADDRESS_GROUP,
            ),
            NetworkEvent::AddressRemoved { address, origin } => (
                RtnlSegment::DelAddr(ipv4_to_addr(
                    &notification_header(*origin),
                    CSegmentType::DELADDR,
                    address,
                )),
                IPV4_ADDRESS_GROUP,
            ),
            NetworkEvent::Ipv6AddressAdded { address } => (
                RtnlSegment::NewAddr(ipv6_to_addr(
                    &notification_header(RequestOrigin::KERNEL),
                    CSegmentType::NEWADDR,
                    address,
                )),
                IPV6_ADDRESS_GROUP,
            ),
            NetworkEvent::Ipv6AddressRemoved { address } => (
                RtnlSegment::DelAddr(ipv6_to_addr(
                    &notification_header(RequestOrigin::KERNEL),
                    CSegmentType::DELADDR,
                    address,
                )),
                IPV6_ADDRESS_GROUP,
            ),
            NetworkEvent::RouteAdded { route, origin } => {
                let mut segment =
                    record_to_route(&notification_header(*origin), CSegmentType::NEWROUTE, route);
                segment.header_mut().flags =
                    (NewRequestFlags::CREATE | NewRequestFlags::EXCL).bits();
                let group = if matches!(route.destination, core::net::IpAddr::V6(_)) {
                    IPV6_ROUTE_GROUP
                } else {
                    IPV4_ROUTE_GROUP
                };
                (RtnlSegment::NewRoute(segment), group)
            }
            NetworkEvent::RouteRemoved { route, origin } => (
                RtnlSegment::DelRoute(record_to_route(
                    &notification_header(*origin),
                    CSegmentType::DELROUTE,
                    route,
                )),
                if matches!(route.destination, core::net::IpAddr::V6(_)) {
                    IPV6_ROUTE_GROUP
                } else {
                    IPV4_ROUTE_GROUP
                },
            ),
            NetworkEvent::RuleAdded { rule, origin } => (
                RtnlSegment::NewRule(record_to_rule(
                    &notification_header(*origin),
                    CSegmentType::NEWRULE,
                    rule,
                )),
                IPV4_RULE_GROUP,
            ),
            NetworkEvent::RuleRemoved { rule, origin } => (
                RtnlSegment::DelRule(record_to_rule(
                    &notification_header(*origin),
                    CSegmentType::DELRULE,
                    rule,
                )),
                IPV4_RULE_GROUP,
            ),
            NetworkEvent::NeighborAdded {
                iface,
                address,
                mac,
                flags,
                origin,
            } => (
                neighbor_added_segment(iface, *address, *mac, *flags, *origin),
                NEIGHBOR_GROUP,
            ),
            NetworkEvent::NeighborRemoved {
                iface,
                address,
                removal,
                origin,
            } => (
                neighbor_removed_segment(iface, *address, *removal, *origin),
                NEIGHBOR_GROUP,
            ),
        };

        let message = RtnlMessage::new(vec![segment]);
        debug!("netlink route notification: {:?}", message);
        deliver(GroupIdSet::new(group), message);
    }
}

fn notification_header(origin: RequestOrigin) -> CMsgSegHdr {
    CMsgSegHdr {
        len: 0,
        type_: 0,
        flags: 0,
        seq: origin.seq,
        pid: origin.pid,
    }
}

fn neighbor_added_segment(
    iface: &Arc<Iface>,
    address: Ipv4Addr,
    mac: EthernetAddress,
    flags: u16,
    origin: RequestOrigin,
) -> RtnlSegment {
    let mut header = notification_header(origin);
    header.type_ = CSegmentType::NEWNEIGH as u16;
    header.flags = flags;
    let segment = NeighSegment::new(
        header,
        NdMsg {
            family: CSocketAddrFamily::AF_INET as u8,
            _pad1: 0,
            _pad2: 0,
            ifindex: iface.index() as i32,
            state: 0x80,
            flags: 0,
            type_: 0,
        },
        vec![NeighAttr::Dst(address), NeighAttr::Lladdr(mac.0)],
    );
    RtnlSegment::NewNeigh(segment)
}

fn neighbor_removed_segment(
    iface: &Arc<Iface>,
    address: Ipv4Addr,
    removal: Ipv4NeighborRemoval,
    origin: RequestOrigin,
) -> RtnlSegment {
    let (state, attrs) = match removal {
        Ipv4NeighborRemoval::Resolved { ether, state } => (
            match state {
                Ipv4NeighborState::Permanent => 0x80,
                Ipv4NeighborState::Reachable => 0x02,
                _ => 0x02,
            },
            vec![NeighAttr::Dst(address), NeighAttr::Lladdr(ether.0)],
        ),
        Ipv4NeighborRemoval::Unresolved => (0x01, vec![NeighAttr::Dst(address)]),
        _ => (0x01, vec![NeighAttr::Dst(address)]),
    };
    let mut header = notification_header(origin);
    header.type_ = CSegmentType::DELNEIGH as u16;
    RtnlSegment::DelNeigh(NeighSegment::new(
        header,
        NdMsg {
            family: CSocketAddrFamily::AF_INET as u8,
            _pad1: 0,
            _pad2: 0,
            ifindex: iface.index() as i32,
            state,
            flags: 0,
            type_: 0,
        },
        attrs,
    ))
}
