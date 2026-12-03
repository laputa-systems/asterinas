// SPDX-License-Identifier: MPL-2.0

//! This module defines the kernel socket,
//! which is responsible for handling requests from user space.

use core::marker::PhantomData;

use super::message::{RtnlMessage, RtnlSegment};
use crate::{
    net::socket::netlink::{
        addr::PortNum,
        message::{CMsgSegHdr, ErrorSegment, ProtocolSegment, SegHdrCommonFlags},
        table::{NetlinkRouteProtocol, SupportedNetlinkProtocol},
    },
    prelude::*,
};

mod addr;
mod link;
mod neigh;
pub(in crate::net) mod notify;
mod route;
mod rule;
mod util;

pub(super) struct NetlinkRouteKernelSocket {
    _private: PhantomData<()>,
}

impl NetlinkRouteKernelSocket {
    const fn new() -> Self {
        Self {
            _private: PhantomData,
        }
    }

    pub(super) fn handle_request(
        &self,
        request: &RtnlSegment,
        dst_port: PortNum,
        strict_check: bool,
    ) {
        debug!("netlink route request: {:?}", request);

        let request_header = request.header();

        let response_segments = match request {
            RtnlSegment::NewNeigh(request_segment) => {
                neigh::do_new_neigh(request_segment).map(|()| acknowledgement(request_header))
            }
            RtnlSegment::DelNeigh(request_segment) => {
                neigh::do_del_neigh(request_segment).map(|()| acknowledgement(request_header))
            }
            RtnlSegment::GetNeigh(request_segment) => neigh::do_get_neigh(request_segment),
            RtnlSegment::NewLink(request_segment) => {
                link::do_new_link(request_segment).map(|()| acknowledgement(request_header))
            }
            RtnlSegment::GetLink(request_segment) => {
                link::do_get_link(request_segment, strict_check)
            }
            RtnlSegment::GetAddr(request_segment) => {
                addr::do_get_addr(request_segment, strict_check)
            }
            RtnlSegment::NewAddr(request_segment) => {
                addr::do_new_addr(request_segment).map(|()| acknowledgement(request_header))
            }
            RtnlSegment::DelAddr(request_segment) => {
                addr::do_del_addr(request_segment).map(|()| acknowledgement(request_header))
            }
            RtnlSegment::GetRoute(request_segment) => route::do_get_route(request_segment),
            RtnlSegment::NewRoute(request_segment) => {
                route::do_new_route(request_segment).map(|()| acknowledgement(request_header))
            }
            RtnlSegment::DelRoute(request_segment) => {
                route::do_del_route(request_segment).map(|()| acknowledgement(request_header))
            }
            RtnlSegment::GetRule(request_segment) => rule::do_get_rule(request_segment),
            RtnlSegment::NewRule(request_segment) => {
                rule::do_new_rule(request_segment).map(|()| acknowledgement(request_header))
            }
            RtnlSegment::DelRule(request_segment) => {
                rule::do_del_rule(request_segment).map(|()| acknowledgement(request_header))
            }
            _ => Err(errno!(
                EOPNOTSUPP,
                "the netlink route request is not supported",
            )),
        };

        let mut response_segments = match response_segments {
            Ok(segments) => segments,
            Err(error) => {
                // TODO: Deal with the `NetlinkMessageCommonFlags::ACK` flag.
                // Should we return `ErrorSegment` if ACK flag does not exist?
                // Reference: <https://docs.kernel.org/userspace-api/netlink/intro.html#netlink-message-types>.
                let err_segment = ErrorSegment::new_from_request(request_header, Some(error));
                self.report_error(err_segment, dst_port);
                return;
            }
        };

        // Modern Linux may place the `NLMSG_DONE` segment
        // in the same message as the preceding segments,
        // depending on the message type.
        // Legacy Linux generally delivered the `NLMSG_DONE` segment
        // in a separate message.
        // We follow the legacy Linux behavior here because it is simpler.
        // Reference: <https://elixir.bootlin.com/linux/v7.1/source/net/core/rtnetlink.c#L6870>.
        let done_segments = if matches!(response_segments.last(), Some(RtnlSegment::Done(_))) {
            response_segments.split_off(response_segments.len() - 1)
        } else {
            Vec::new()
        };

        let ack_segments = if matches!(request, RtnlSegment::GetLink(_)) && done_segments.is_empty()
        {
            acknowledgement(request_header)
        } else {
            Vec::new()
        };

        for segments in [response_segments, done_segments, ack_segments] {
            if segments.is_empty() {
                continue;
            }

            let response = RtnlMessage::new(segments);
            debug!("netlink route response: {:?}", response);

            NetlinkRouteProtocol::unicast(dst_port, response).unwrap();
        }
    }

    // FIXME: This method only accepts `ErrorSegment`,
    // but some errors should be reported using `DoneSegment` with a negative errno.
    // For example, Linux reports validation failures in strict dump requests this way.
    // Adjust this API and its callers to support both response types.
    pub(super) fn report_error(&self, err_segment: ErrorSegment, dst_port: PortNum) {
        let response = RtnlMessage::new(vec![RtnlSegment::Error(err_segment)]);

        debug!("netlink route error: {:?}", response);

        NetlinkRouteProtocol::unicast(dst_port, response).unwrap();
    }
}

/// The reply to a request that succeeded: Linux acknowledges it only if the request asked for it.
fn acknowledgement(request_header: &CMsgSegHdr) -> Vec<RtnlSegment> {
    if SegHdrCommonFlags::from_bits_truncate(request_header.flags).contains(SegHdrCommonFlags::ACK)
    {
        vec![RtnlSegment::Error(ErrorSegment::new_from_request(
            request_header,
            None,
        ))]
    } else {
        Vec::new()
    }
}

/// FIXME: NETLINK_ROUTE_KERNEL should be a per-network namespace socket
static NETLINK_ROUTE_KERNEL: NetlinkRouteKernelSocket = NetlinkRouteKernelSocket::new();

pub(super) fn get_netlink_route_kernel() -> &'static NetlinkRouteKernelSocket {
    &NETLINK_ROUTE_KERNEL
}
