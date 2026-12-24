// SPDX-License-Identifier: MPL-2.0

use aster_bigtcp::{
    errors::BindError,
    iface::BindPortConfig,
    wire::{IpAddress, IpEndpoint, Ipv4Address, Ipv6Address},
};

use crate::{
    net::{
        iface::{Iface, config, config_ipv6, iter_all_ifaces},
        route,
        socket::util::check_port_privilege,
    },
    prelude::*,
};

pub(super) fn resolve_bind_iface_and_config(
    endpoint: &IpEndpoint,
    can_reuse: bool,
) -> Result<(Arc<Iface>, BindPortConfig)> {
    check_port_privilege(endpoint.port)?;

    if endpoint.addr.is_unspecified()
        && endpoint.port != 0
        && iter_all_ifaces().any(|iface| {
            iface.common().tcp_wildcard_conflict(
                endpoint.port,
                matches!(endpoint.addr, IpAddress::Ipv6(_)),
                can_reuse,
            )
        })
    {
        return Err(errno!(EADDRINUSE, "the port is already bound"));
    }

    let iface = route::lookup_local_iface(endpoint.addr)?;

    let bind_port_config = BindPortConfig::new(*endpoint, can_reuse);

    Ok((iface, bind_port_config))
}

impl From<BindError> for Error {
    #[track_caller]
    fn from(value: BindError) -> Self {
        match value {
            BindError::Exhausted => {
                errno!(EAGAIN, "no ephemeral port is available")
            }
            BindError::InUse => {
                errno!(EADDRINUSE, "the address is already in use")
            }
        }
    }
}

/// Returns the endpoint with an ephemeral port that sends to `remote_endpoint` through `iface`.
pub(super) fn get_ephemeral_endpoint_on(
    iface: &Arc<Iface>,
    remote_endpoint: &IpEndpoint,
) -> Result<IpEndpoint> {
    let route_dst = remote_endpoint.addr;

    let source = match route_dst {
        IpAddress::Ipv4(_) => config::primary_ipv4_address(iface)
            .map(IpAddress::Ipv4)
            .ok_or_else(|| {
                errno!(
                    EADDRNOTAVAIL,
                    "the route output iface has no IPv4 address",
                )
            })?,
        IpAddress::Ipv6(destination) => {
            let addresses = config_ipv6::addresses(iface);
            let eligible = |address: &&config_ipv6::InterfaceIpv6Address| {
                let local = address.cidr().address();
                !address.tentative()
                    && local.is_unicast_link_local() == destination.is_unicast_link_local()
                    && local.is_loopback() == destination.is_loopback()
            };
            addresses.iter().filter(eligible).max_by_key(|address| {
                let local = address.cidr().address();
                ipv6_source_rank(local, address.deprecated(), destination)
            })
                .map(|address| IpAddress::Ipv6(address.cidr().address()))
                .ok_or_else(|| errno!(EADDRNOTAVAIL, "the route output iface has no IPv6 address"))?
        },
    };

    Ok(IpEndpoint::new(source, 0))
}

fn ipv6_source_rank(local: Ipv6Address, deprecated: bool, destination: Ipv6Address) -> (bool, bool, u32) {
    (local == destination, !deprecated, (local.to_bits() ^ destination.to_bits()).leading_zeros())
}

#[cfg(ktest)]
mod tests {
    use aster_bigtcp::wire::Ipv6Address;
    use ostd::prelude::ktest;

    use super::ipv6_source_rank;

    #[ktest]
    fn ipv6_source_prefers_exact_and_non_deprecated_addresses() {
        let destination = Ipv6Address::new(0xfd37, 0, 0, 0, 0, 0, 0, 4);
        let nearby = Ipv6Address::new(0xfd37, 0, 0, 0, 0, 0, 0, 5);
        let distant = Ipv6Address::new(0xfd38, 0, 0, 0, 0, 0, 0, 1);
        assert!(ipv6_source_rank(destination, true, destination) > ipv6_source_rank(nearby, false, destination));
        assert!(ipv6_source_rank(distant, false, destination) > ipv6_source_rank(nearby, true, destination));
        assert!(ipv6_source_rank(nearby, false, destination) > ipv6_source_rank(distant, false, destination));
    }
}

/// Maps an unspecified `connect` destination to the loopback address.
///
/// Linux treats `connect` to an unspecified address as connecting to localhost.
///
/// Reference: <https://elixir.bootlin.com/linux/v7.0/source/net/ipv4/route.c#L2803-L2812>.
/// Reference: <https://elixir.bootlin.com/linux/v7.0/source/net/ipv6/tcp_ipv6.c#L171-L181>.
pub(super) fn map_unspecified_to_localhost(mut endpoint: IpEndpoint) -> IpEndpoint {
    endpoint.addr = match endpoint.addr {
        IpAddress::Ipv4(address) if address.is_unspecified() => Ipv4Address::LOCALHOST.into(),
        IpAddress::Ipv6(address) if address.is_unspecified() => Ipv6Address::LOCALHOST.into(),
        address => address,
    };
    endpoint
}

pub(super) fn icmp_error_errno(type_: u8, code: u8) -> Errno {
    match type_ {
        3 => match code {
            0 | 6 | 9 | 11 => Errno::ENETUNREACH,
            1 | 10 | 12 | 13 | 14 | 15 => Errno::EHOSTUNREACH,
            2 => Errno::ENOPROTOOPT,
            3 => Errno::ECONNREFUSED,
            4 => Errno::EMSGSIZE,
            5 => Errno::EOPNOTSUPP,
            7 => Errno::EHOSTDOWN,
            8 => Errno::ENONET,
            _ => Errno::EHOSTUNREACH,
        },
        12 => Errno::EPROTO,
        _ => Errno::EHOSTUNREACH,
    }
}
