// SPDX-License-Identifier: MPL-2.0

use super::legacy::CRtGenMsg;
use crate::{
    net::socket::netlink::{
        message::{SegmentBody, SegmentCommon},
        route::message::attr::neigh::NeighAttr,
    },
    prelude::*,
};

pub(crate) type NeighSegment = SegmentCommon<NdMsg, NeighAttr>;

impl SegmentBody for NdMsg {
    type CLegacyType = CRtGenMsg;
}

impl From<CRtGenMsg> for NdMsg {
    fn from(value: CRtGenMsg) -> Self {
        Self {
            family: value.family,
            _pad1: 0,
            _pad2: 0,
            ifindex: 0,
            state: 0,
            flags: 0,
            type_: 0,
        }
    }
}

/// `ndmsg` in Linux.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(crate) struct NdMsg {
    pub family: u8,
    pub _pad1: u8,
    pub _pad2: u16,
    pub ifindex: i32,
    pub state: u16,
    pub flags: u8,
    pub type_: u8,
}
