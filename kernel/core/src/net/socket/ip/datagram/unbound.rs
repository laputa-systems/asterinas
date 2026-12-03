// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::AtomicU32;
use aster_bigtcp::{iface::{BindPortConfig, UdpBindMode}, socket::UdpSocket, wire::{IpEndpoint}};

use super::{bound::BoundDatagram, observer::DatagramObserver};
use crate::{
    events::IoEvents,
    net::{
        iface::{iter_all_ifaces, network_registry},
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
    pub(super) scope: Option<u32>,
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
        let device_index = device.map(|iface| iface.index());
        if options.scope.is_some() && device_index.is_some() && options.scope != device_index {
            return Err(errno!(EINVAL, "scope conflicts with the bound device"));
        }
        let index = options.scope.or(device_index);
        if !endpoint.addr.is_unspecified() {
            let owner = if let Some(index) = options.scope {
                let iface = iter_all_ifaces().find(|iface| iface.index() == index)
                    .ok_or_else(|| Error::from(Errno::ENODEV))?;
                if !matches!(endpoint.addr, aster_bigtcp::wire::IpAddress::Ipv6(address) if iface.ipv6_cidrs().iter().any(|cidr| cidr.address() == address)) {
                    return Err(errno!(EADDRNOTAVAIL, "address is not on the scoped interface"));
                }
                iface.clone()
            } else {
                lookup_local_iface(endpoint.addr)?
            };
            if index.is_some_and(|index| owner.index() != index) {
                return Err(errno!(EADDRNOTAVAIL, "the address does not belong to the selected interface"));
            }
        }
        let config = BindPortConfig::new(*endpoint, options.can_reuse);
        let reservation = network_registry().bind(config, options.mode, index, options.reuse_port, self.owner.clone())?;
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
        self.bind(&endpoint, pollee, BindOptions { mode, scope: None, can_reuse: false, reuse_port: false, device: BoundDevice::NONE })
    }

    fn check_io_events(&self) -> IoEvents {
        IoEvents::OUT
    }
}
