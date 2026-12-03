// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::AtomicU32;
use aster_bigtcp::{iface::{BindPortConfig, UdpBindMode}, socket::UdpSocket, wire::{IpEndpoint}};

use super::{bound::BoundDatagram, observer::DatagramObserver};
use crate::{
    events::IoEvents,
    net::{
        iface::network_registry,
        route::lookup_local_iface,
        socket::{
            util::{BoundDevice, check_port_privilege, datagram_common},
        },
    },
    prelude::*,
    process::signal::Pollee,
};

pub(super) struct UnboundDatagram {
    owner: Arc<AtomicU32>,
    inode: u64,
}

impl UnboundDatagram {
    pub(super) fn new(owner: Arc<AtomicU32>, inode: u64) -> Self {
        Self { owner, inode }
    }
}

pub(super) struct BindOptions {
    pub(super) mode: UdpBindMode,
    pub(super) can_reuse: bool,
    pub(super) reuse_port: bool,
    pub(super) device: BoundDevice,
}

impl datagram_common::Unbound for UnboundDatagram {
    type Endpoint = IpEndpoint;
    type BindOptions = BindOptions;

    type Bound = BoundDatagram;

    fn bind(
        &mut self,
        endpoint: &Self::Endpoint,
        pollee: &Pollee,
        options: BindOptions,
    ) -> Result<Self::Bound> {
        check_port_privilege(endpoint.port)?;
        let device = options.device.iface()?;
        if !endpoint.addr.is_unspecified() {
            let owner = lookup_local_iface(endpoint.addr)?;
            if device.is_some_and(|device| !Arc::ptr_eq(device, &owner)) {
                return Err(errno!(EADDRNOTAVAIL, "the address does not belong to the selected interface"));
            }
        }
        let config = BindPortConfig::new(*endpoint, options.can_reuse);
        let reservation = network_registry().bind(config, options.mode, device.map(|iface| iface.index()), options.reuse_port, self.owner.clone())?;
        let bound_socket = UdpSocket::new_bind(reservation, DatagramObserver::new(pollee.clone()));
        bound_socket.set_inode(self.inode);

        Ok(BoundDatagram::new(bound_socket))
    }

    fn bind_ephemeral(
        &mut self,
        remote_endpoint: &Self::Endpoint,
        pollee: &Pollee,
    ) -> Result<Self::Bound> {
        let endpoint = IpEndpoint::new(match remote_endpoint.addr {
            aster_bigtcp::wire::IpAddress::Ipv4(_) => aster_bigtcp::wire::Ipv4Address::UNSPECIFIED.into(),
            aster_bigtcp::wire::IpAddress::Ipv6(_) => aster_bigtcp::wire::Ipv6Address::UNSPECIFIED.into(),
        }, 0);
        let mode = match endpoint.addr {
            aster_bigtcp::wire::IpAddress::Ipv4(_) => UdpBindMode::Ipv4,
            aster_bigtcp::wire::IpAddress::Ipv6(_) => UdpBindMode::Ipv6Only,
        };
        self.bind(&endpoint, pollee, BindOptions { mode, can_reuse: false, reuse_port: false, device: BoundDevice::NONE })
    }

    fn check_io_events(&self) -> IoEvents {
        IoEvents::OUT
    }
}
