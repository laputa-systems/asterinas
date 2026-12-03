// SPDX-License-Identifier: MPL-2.0

//! Handle IPv4 neighbor table requests.

use core::net::Ipv4Addr;

use aster_bigtcp::{
    iface::{
        Ipv4NeighborAddError, Ipv4NeighborAddMode, Ipv4NeighborAddOutcome, Ipv4NeighborState,
    },
    wire::EthernetAddress,
};

use super::util::{ResponseMode, finish_response};
use crate::{
    net::{
        iface::{Iface, config::with_configuration_lock, iter_all_ifaces},
        socket::netlink::{
            NetworkEvent, RequestOrigin,
            message::{CMsgSegHdr, CSegmentType, GetRequestFlags, NewRequestFlags},
            enqueue_network_events,
            route::message::{NdMsg, NeighAttr, NeighSegment, RtnlSegment},
        },
    },
    prelude::*,
    util::net::CSocketAddrFamily,
};

const NUD_PERMANENT: u16 = 0x80;

pub(super) fn do_new_neigh(request: &NeighSegment) -> Result<()> {
    crate::net::socket::util::options::check_current_privileged()?;
    let body = request.body();
    if body.family != CSocketAddrFamily::AF_INET as u8 {
        return Err(errno!(EAFNOSUPPORT, "only IPv4 neighbors are supported"));
    }
    let flags = NewRequestFlags::from_bits_truncate(request.header().flags);
    if flags.contains(NewRequestFlags::APPEND)
        || flags.contains(NewRequestFlags::EXCL) && flags.contains(NewRequestFlags::REPLACE)
        || flags.contains(NewRequestFlags::EXCL) && !flags.contains(NewRequestFlags::CREATE)
    {
        return Err(errno!(EINVAL, "the neighbor request flags are invalid"));
    }
    let mode = if flags.contains(NewRequestFlags::EXCL) {
        Ipv4NeighborAddMode::Exclusive
    } else if flags.contains(NewRequestFlags::REPLACE) && flags.contains(NewRequestFlags::CREATE) {
        Ipv4NeighborAddMode::CreateOrReplace
    } else if flags.contains(NewRequestFlags::CREATE) {
        Ipv4NeighborAddMode::CreateIfAbsent
    } else {
        Ipv4NeighborAddMode::ChangeExisting
    };
    if body.state != NUD_PERMANENT || body.flags != 0 || body.type_ != 0 {
        return Err(errno!(EOPNOTSUPP, "only permanent neighbors are supported"));
    }
    let mut dst = None;
    let mut lladdr = None;
    for attr in request.attrs() {
        match attr {
            NeighAttr::Dst(addr) => dst = Some(*addr),
            NeighAttr::Lladdr(mac) => lladdr = Some(*mac),
        }
    }
    let address = dst.ok_or_else(|| errno!(EINVAL, "the neighbor destination is missing"))?;
    let mac = lladdr.ok_or_else(|| errno!(EINVAL, "the neighbor link-layer address is missing"))?;
    let iface = iface_by_index(body.ifindex)?;
    let ether = EthernetAddress(mac);
    if !ether.is_unicast() {
        return Err(errno!(EINVAL, "the neighbor link-layer address is invalid"));
    }
    let wake = with_configuration_lock(|| -> Result<_> {
        let outcome = iface
            .add_ipv4_neighbor(address, ether, mode)
            .map_err(|error| match error {
                Ipv4NeighborAddError::AlreadyExists => {
                    errno!(EEXIST, "the neighbor already exists")
                }
                Ipv4NeighborAddError::NotFound => errno!(ENOENT, "the neighbor does not exist"),
                Ipv4NeighborAddError::InvalidLinkAddress => {
                    errno!(EINVAL, "the neighbor link-layer address is invalid")
                }
                Ipv4NeighborAddError::UnsupportedInterface => {
                    errno!(EOPNOTSUPP, "the interface does not support Ethernet neighbors")
                }
                _ => errno!(EOPNOTSUPP, "the neighbor operation is unsupported"),
            })?;
        let events = if outcome == Ipv4NeighborAddOutcome::Changed {
            vec![NetworkEvent::NeighborAdded {
                iface: iface.clone(),
                address,
                mac: ether,
                flags: flags.bits(),
                origin: RequestOrigin::request(request.header()),
            }]
        } else {
            Vec::new()
        };
        Ok(enqueue_network_events(events))
    })?;
    wake();
    Ok(())
}

pub(super) fn do_del_neigh(request: &NeighSegment) -> Result<()> {
    crate::net::socket::util::options::check_current_privileged()?;
    let body = request.body();
    if body.family != CSocketAddrFamily::AF_INET as u8 {
        return Err(errno!(EAFNOSUPPORT, "only IPv4 neighbors are supported"));
    }
    let address = request
        .attrs()
        .iter()
        .find_map(|attr| match attr {
            NeighAttr::Dst(addr) => Some(*addr),
            _ => None,
        })
        .ok_or_else(|| errno!(EINVAL, "the neighbor destination is missing"))?;
    let iface = iface_by_index(body.ifindex)?;
    let wake = with_configuration_lock(|| -> Result<_> {
        let Some(removal) = iface.remove_ipv4_neighbor(address) else {
            return Err(errno!(ENOENT, "the neighbor does not exist"));
        };
        Ok(enqueue_network_events(vec![NetworkEvent::NeighborRemoved {
            iface: iface.clone(),
            address,
            removal,
            origin: RequestOrigin::request(request.header()),
        }]))
    })?;
    wake();
    Ok(())
}

pub(super) fn do_get_neigh(request: &NeighSegment) -> Result<Vec<RtnlSegment>> {
    if !GetRequestFlags::from_bits_truncate(request.header().flags).contains(GetRequestFlags::DUMP)
    {
        return Err(errno!(EOPNOTSUPP, "GETNEIGH only supports dump requests"));
    }
    let body = request.body();
    if body.family != CSocketAddrFamily::AF_INET as u8 && body.family != 0 {
        return Err(errno!(
            EAFNOSUPPORT,
            "only IPv4 neighbor dumps are supported"
        ));
    }
    let mut segments = Vec::new();
    for iface in
        iter_all_ifaces().filter(|iface| body.ifindex <= 0 || iface.index() == body.ifindex as u32)
    {
        for (address, mac, state) in iface.ipv4_neighbors() {
            segments.push(RtnlSegment::NewNeigh(NeighSegment::new(
                CMsgSegHdr {
                    len: 0,
                    type_: CSegmentType::NEWNEIGH as _,
                    flags: 0,
                    seq: request.header().seq,
                    pid: request.header().pid,
                },
                NdMsg {
                    family: CSocketAddrFamily::AF_INET as u8,
                    _pad1: 0,
                    _pad2: 0,
                    ifindex: iface.index() as i32,
                    state: match state {
                        Ipv4NeighborState::Permanent => NUD_PERMANENT,
                        Ipv4NeighborState::Reachable => 0x02,
                        _ => 0x02,
                    },
                    flags: 0,
                    type_: 0,
                },
                vec![
                    NeighAttr::Dst(Ipv4Addr::from(address)),
                    NeighAttr::Lladdr(mac.0),
                ],
            )));
        }
    }
    finish_response(request.header(), ResponseMode::Dump, &mut segments);
    Ok(segments)
}

fn iface_by_index(index: i32) -> Result<Arc<Iface>> {
    if index <= 0 {
        return Err(errno!(EINVAL, "the interface index is invalid"));
    }
    iter_all_ifaces()
        .find(|iface| iface.index() == index as u32)
        .cloned()
        .ok_or_else(|| errno!(ENODEV, "the interface does not exist"))
}
