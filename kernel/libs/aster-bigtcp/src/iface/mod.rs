// SPDX-License-Identifier: MPL-2.0

mod common;
#[expect(clippy::module_inception)]
mod iface;
mod ip_tap;
mod link_state;
mod network_registry;
mod packet_slice;
mod phy;
mod poll;
mod poll_iface;
mod port;
mod sched;
mod tap;
mod time;
mod wire;

const IFNAMESIZE: usize = 16;
pub type InterfaceName = aster_util::fixed_str::FixedCStr<IFNAMESIZE>;

pub(crate) use common::UdpFailure;
pub use common::{BoundPort, BoundTcpPort, IfaceCommon, InterfaceFlags, InterfaceType};
#[doc(inline)]
pub use iface::{
    Iface, Ipv4NeighborAddError, Ipv4NeighborAddMode, Ipv4NeighborAddOutcome, Ipv4NeighborRemoval,
    Ipv4NeighborState, PathMtu, PathMtuRoute,
};
pub use ip_tap::IpTap;
pub use link_state::{Carrier, LinkCounters};
pub use network_registry::{NetworkRegistry, UdpBindMode, UdpReservation, UdpSnapshotCursor};
pub(crate) use packet_slice::PacketSlice;
pub use phy::{EtherIface, IpIface};
pub(crate) use poll_iface::{PollKey, PollableIfaceMut};
pub use port::BindPortConfig;
pub use sched::ScheduleNextPoll;
pub use tap::{FrameDirection, FrameKind, LinkFrame, LinkTap};
