// SPDX-License-Identifier: MPL-2.0

use alloc::{collections::VecDeque, sync::Arc, vec, vec::Vec};

use aster_softirq::BottomHalfDisabled;
use ostd::{
    mm::{Infallible, VmReader, VmWriter},
    sync::SpinLock,
};
use smoltcp::{
    iface::{Config, Context},
    wire::{
        self, ArpOperation, ArpRepr, EthernetAddress, EthernetProtocol, EthernetRepr,
        IPV4_HEADER_LEN, IPV4_MIN_MTU, IpAddress, Ipv4Address, Ipv4AddressExt, Ipv4Cidr,
        Ipv6Address, Ipv6Cidr,
    },
};

use crate::{
    device::{AnyNetworkDevice, WithDevice, new_interface},
    errors::LinkSendError,
    ext::Ext,
    iface::{
        Iface, InterfaceFlags, InterfaceName, LinkTap, NetworkRegistry,
        common::{
            IfaceCommon, InterfaceType, PhyProcessResult, PollPhy, TxPacketWithDst,
            link_packet_from_bytes,
        },
        iface::internal::IfaceInternal,
        phy::{ndp, neighbors::{Due, Neighbors, Queued}},
        time::get_network_timestamp,
        wire::{arp, ether, icmp},
    },
    packet::{FreshTxPacket, LinkLayer, RxPacket, TransportLayer, TxPacket},
    socket::IpNextHop,
};

pub struct EtherIface<D, E: Ext> {
    driver: D,
    common: IfaceCommon<E>,
    ether_addr: EthernetAddress,
    neighbors: SpinLock<Neighbors<TxPacketWithDst>, BottomHalfDisabled>,
    ipv6_neighbors: SpinLock<Neighbors<TxPacketWithDst, Ipv6Address>, BottomHalfDisabled>,
    released: SpinLock<VecDeque<TxPacket<LinkLayer>>, BottomHalfDisabled>,
}

impl<D: WithDevice, E: Ext> EtherIface<D, E> {
    pub fn new(
        driver: D,
        ether_addr: EthernetAddress,
        name: InterfaceName,
        sched_poll: E::ScheduleNextPoll,
        flags: InterfaceFlags,
        network: Arc<NetworkRegistry<E>>,
    ) -> Arc<Self> {
        let interface = driver.with(|device| {
            let config = Config::new(wire::HardwareAddress::Ethernet(ether_addr));
            let now = get_network_timestamp();

            new_interface(config, device.capabilities(), now)
        });

        let common = IfaceCommon::new(
            name,
            InterfaceType::ETHER,
            flags,
            interface,
            sched_poll,
            network,
        );

        Arc::new(Self {
            driver,
            common,
            ether_addr,
            neighbors: SpinLock::new(Neighbors::new()),
            ipv6_neighbors: SpinLock::new(Neighbors::new()),
            released: SpinLock::new(VecDeque::new()),
        })
    }
}

impl<D, E: Ext> IfaceInternal<E> for EtherIface<D, E> {
    fn common(&self) -> &IfaceCommon<E> {
        &self.common
    }
}

impl<D: WithDevice + 'static, E: Ext> Iface<E> for EtherIface<D, E> {
    fn ethernet_addr(&self) -> Option<EthernetAddress> {
        Some(self.ether_addr)
    }

    fn poll(&self) {
        self.common.poll(&self.driver, self);
    }

    fn mtu(&self) -> usize {
        self.common.ip_mtu()
    }

    fn flush_neighbors(&self) {
        self.neighbors.lock().clear();
        self.ipv6_neighbors.lock().clear();
        self.released.lock().clear();
    }

    fn add_ipv4_neighbor(
        &self,
        address: Ipv4Address,
        ether: EthernetAddress,
        mode: crate::iface::Ipv4NeighborAddMode,
    ) -> Result<crate::iface::Ipv4NeighborAddOutcome, crate::iface::Ipv4NeighborAddError> {
        if !ether.is_unicast() {
            return Err(crate::iface::Ipv4NeighborAddError::InvalidLinkAddress);
        }
        let (outcome, waiting) = self
            .neighbors
            .lock()
            .add_permanent(address, ether, mode)?;
        let mut released = self.released.lock();
        for packet in waiting {
            released.push_back(ether::emit(
                packet.packet,
                &EthernetRepr {
                    src_addr: self.ether_addr,
                    dst_addr: ether,
                    ethertype: EthernetProtocol::Ipv4,
                },
            ));
        }
        Ok(outcome)
    }

    fn remove_ipv4_neighbor(
        &self,
        address: Ipv4Address,
    ) -> Option<crate::iface::Ipv4NeighborRemoval> {
        self.neighbors.lock().remove(address)
    }

    fn ipv4_neighbors(
        &self,
    ) -> Vec<(
        Ipv4Address,
        EthernetAddress,
        crate::iface::Ipv4NeighborState,
    )> {
        self.neighbors
            .lock()
            .entries()
            .into_iter()
            .map(|(address, ether, permanent)| {
                (
                    address,
                    ether,
                    if permanent {
                        crate::iface::Ipv4NeighborState::Permanent
                    } else {
                        crate::iface::Ipv4NeighborState::Reachable
                    },
                )
            })
            .collect()
    }

    fn send_link_frame(
        &self,
        frame: &[u8],
        origin: Option<&Arc<dyn LinkTap>>,
    ) -> Result<(), LinkSendError> {
        const HEADER_LEN: usize = 14;

        self.common.ensure_up()?;
        if frame.len() < HEADER_LEN {
            return Err(LinkSendError::TooShort);
        }
        if frame.len() > self.common.ip_mtu() + HEADER_LEN {
            return Err(LinkSendError::TooLong);
        }

        let packet = link_packet_from_bytes::<D::Device>(frame)?;
        self.driver.with(|device| {
            if !device.can_send() {
                return Err(LinkSendError::Busy);
            }
            self.common.tap_outgoing(self, origin, &packet);
            let len = packet.len();
            device.send(packet).map_err(|_| LinkSendError::Busy)?;
            device.notify_poll_end();
            self.common.record_tx_frame(self, len);
            Ok(())
        })
    }
}

impl<D: WithDevice + 'static, E: Ext> PollPhy for EtherIface<D, E> {
    fn mtu(&self, _device: &dyn AnyNetworkDevice) -> usize {
        self.common.ip_mtu()
    }

    fn process(
        &self,
        packet: RxPacket<LinkLayer>,
        iface_cx: &mut Context,
        ipv4_cidrs: &[Ipv4Cidr],
        ipv6_cidrs: &[Ipv6Cidr],
    ) -> Option<PhyProcessResult> {
        // Parse the Ethernet header. Ignore the packet if the header is ill-formed.
        let (packet, repr) = ether::parse(packet)?;

        // Neighbor discovery uses IPv6 multicast; other multicast is not accepted here.
        let ipv6_multicast = repr.ethertype == EthernetProtocol::Ipv6
            && repr.dst_addr.0[..2] == [0x33, 0x33];
        if !repr.dst_addr.is_broadcast() && repr.dst_addr != self.ether_addr && !ipv6_multicast {
            return None;
        }

        // Ignore the Ethernet frame if the protocol is not supported.
        match repr.ethertype {
            EthernetProtocol::Ipv4 => Some(PhyProcessResult::Ipv4(packet)),
            EthernetProtocol::Ipv6 => {
                let mut header = [0; 41];
                if packet.len() >= header.len() {
                    packet.reader().read(&mut VmWriter::from(&mut header[..]));
                }
                if header[6] == 58 && matches!(header[40], 135 | 136) {
                    let mut bytes = vec![0; packet.len()];
                    packet.reader().read(&mut VmWriter::from(bytes.as_mut_slice()));
                    return self.process_ndp(&bytes, repr.src_addr, ipv6_cidrs)
                        .map(PhyProcessResult::Tx);
                }
                (!ipv6_multicast).then_some(PhyProcessResult::Ipv6(packet))
            },
            EthernetProtocol::Arp => {
                let (_, arp_repr) = arp::parse(packet)?;
                let reply = self.process_arp(&arp_repr, iface_cx, ipv4_cidrs)?;
                match self.alloc_tx_buffer(0) {
                    Ok(buffer) => Self::emit_arp(&reply, buffer).map(PhyProcessResult::Tx),
                    Err(err) => {
                        ostd::error!("failed to allocate a network packet: {:?}", err);
                        None
                    }
                }
            }
            _ => None,
        }
    }

    fn dispatch(
        &self,
        packet: TxPacketWithDst,
        iface_cx: &mut Context,
        ipv4_cidrs: &[Ipv4Cidr],
        ipv6_cidrs: &[Ipv6Cidr],
    ) -> Option<TxPacket<LinkLayer>> {
        let route = match packet.next_hop {
            IpNextHop::Routed => iface_cx.route(&packet.dst_addr, iface_cx.now()),
            IpNextHop::Direct => Some(packet.dst_addr),
            IpNextHop::Gateway(gateway) => Some(IpAddress::Ipv4(gateway)),
            IpNextHop::Ipv6Gateway(gateway) => Some(IpAddress::Ipv6(gateway)),
        };
        let next_hop_ip = match route {
            Some(IpAddress::Ipv4(next_hop_ip)) => next_hop_ip,
            Some(IpAddress::Ipv6(next_hop_ip)) => {
                return self.dispatch_ipv6(packet, next_hop_ip, iface_cx, ipv6_cidrs);
            },
            None => return None,
        };

        let next_hop_ether = if next_hop_ip.is_broadcast() {
            EthernetAddress::BROADCAST
        } else if let Some(next_hop_ether) = self.neighbors.lock().resolved(next_hop_ip) {
            next_hop_ether
        } else {
            let len = packet.packet.len();
            let now_ms = iface_cx.now().total_millis();
            let queued = self
                .neighbors
                .lock()
                .queue(next_hop_ip, packet, len, now_ms);
            return match queued {
                Queued::ProbeNow => self.arp_request(next_hop_ip, ipv4_cidrs),
                Queued::Waiting | Queued::Dropped => None,
            };
        };

        Some(ether::emit(
            packet.packet,
            &EthernetRepr {
                src_addr: self.ether_addr,
                dst_addr: next_hop_ether,
                ethertype: EthernetProtocol::Ipv4,
            },
        ))
    }

    fn take_neighbor_frame(
        &self,
        iface_cx: &mut Context,
        ipv4_cidrs: &[Ipv4Cidr],
        ipv6_cidrs: &[Ipv6Cidr],
    ) -> Option<TxPacket<LinkLayer>> {
        if let Some(frame) = self.released.lock().pop_front() {
            return Some(frame);
        }

        let now_ms = iface_cx.now().total_millis();
        loop {
            let Some(due) = self.neighbors.lock().due(now_ms) else { break };
            match due {
                Due::Probe(address) => {
                    if let Some(frame) = self.arp_request(address, ipv4_cidrs) {
                        return Some(frame);
                    }
                }
                Due::Failed(address, packets) => {
                    for packet in &packets {
                        if let Some((reporter, destination)) = &packet.failure {
                            let mut bytes = vec![0; packet.packet.len()];
                            packet
                                .packet
                                .reader()
                                .read(&mut VmWriter::from(bytes.as_mut_slice()));
                            if let Some((offender, payload)) = queued_udp_payload(&bytes) {
                                reporter.report(
                                    *destination,
                                    offender.into(),
                                    payload.to_vec(),
                                    icmp::reply_tos(bytes[1]),
                                );
                            }
                        }
                    }
                    ostd::debug!(
                        "{} packets for the unreachable neighbor {} were dropped",
                        packets.len(),
                        address
                    );
                }
            }
        }
        loop {
            let Some(due) = self.ipv6_neighbors.lock().due(now_ms) else { break };
            match due {
                Due::Probe(address) => {
                    if let Some(source) = ipv6_neighbor_source(ipv6_cidrs, address)
                        && let Some(frame) = self.ipv6_solicitation(source, address)
                    {
                        return Some(frame);
                    }
                },
                Due::Failed(address, packets) => {
                    ostd::debug!(
                        "{} packets for the unreachable IPv6 neighbor {} were dropped",
                        packets.len(), address
                    );
                },
            }
        }
        None
    }

    fn next_neighbor_poll_ms(&self) -> Option<u64> {
        let ipv4 = self.neighbors.lock().next_deadline_ms();
        let ipv6 = self.ipv6_neighbors.lock().next_deadline_ms();
        let deadline = ipv4.into_iter().chain(ipv6).min()?;
        Some(deadline.max(0) as u64)
    }

    fn alloc_tx_buffer(&self, payload_len: usize) -> Result<FreshTxPacket, ostd::Error> {
        D::Device::alloc_tx_buffer(payload_len)
    }

    fn hardware_addr(&self) -> [u8; 6] {
        self.ether_addr.0
    }

    fn peek_ethertype(&self, frame: VmReader<'_, Infallible>) -> Option<u16> {
        ether::peek_ethertype(frame)
    }

    fn copy_ethernet_frame(&self, mut frame: VmReader<'_, Infallible>) -> Vec<u8> {
        let mut bytes = vec![0u8; frame.remain()];
        frame.read(&mut VmWriter::from(bytes.as_mut_slice()));
        bytes
    }

    fn take_looped_frame(&self) -> Option<RxPacket<LinkLayer>> {
        None
    }
}

impl<D: WithDevice + 'static, E: Ext> EtherIface<D, E> {
    fn dispatch_ipv6(
        &self,
        packet: TxPacketWithDst,
        next_hop: Ipv6Address,
        iface_cx: &Context,
        ipv6_cidrs: &[Ipv6Cidr],
    ) -> Option<TxPacket<LinkLayer>> {
        let resolved = { self.ipv6_neighbors.lock().resolved(next_hop) };
        let ethernet = if next_hop.is_multicast() {
            let bytes = next_hop.octets();
            EthernetAddress([0x33, 0x33, bytes[12], bytes[13], bytes[14], bytes[15]])
        } else if let Some(ethernet) = resolved {
            ethernet
        } else {
            let source = ipv6_neighbor_source(ipv6_cidrs, next_hop)?;
            let length = packet.packet.len();
            let queued = self.ipv6_neighbors.lock().queue(
                next_hop,
                packet,
                length,
                iface_cx.now().total_millis(),
            );
            return match queued {
                Queued::ProbeNow => self.ipv6_solicitation(source, next_hop),
                Queued::Waiting | Queued::Dropped => None,
            };
        };
        Some(ether::emit(packet.packet, &EthernetRepr {
            src_addr: self.ether_addr,
            dst_addr: ethernet,
            ethertype: EthernetProtocol::Ipv6,
        }))
    }

    fn ipv6_solicitation(
        &self,
        source: Ipv6Address,
        target: Ipv6Address,
    ) -> Option<TxPacket<LinkLayer>> {
        link_packet_from_bytes::<D::Device>(&ndp::solicitation(source, target, self.ether_addr)).ok()
    }

    fn process_ndp(
        &self,
        packet: &[u8],
        source_mac: EthernetAddress,
        addresses: &[Ipv6Cidr],
    ) -> Option<TxPacket<LinkLayer>> {
        match ndp::parse(packet)? {
            ndp::NeighborMessage::Advertisement { target, target_ether } => {
                self.learn_ipv6_neighbor(target, target_ether);
                None
            },
            ndp::NeighborMessage::Solicitation { source, target, source_ether } => {
                if !source_mac.is_unicast() || source_mac.0 == [0; 6] {
                    return None;
                }
                if !addresses.iter().any(|address| address.address() == target) {
                    return None;
                }
                if let Some(ethernet) = source_ether {
                    self.learn_ipv6_neighbor(source, ethernet);
                }
                let unspecified = source.is_unspecified();
                let destination = if unspecified {
                    Ipv6Address::new(0xff02, 0, 0, 0, 0, 0, 0, 1)
                } else {
                    source
                };
                let destination_mac = if unspecified {
                    EthernetAddress([0x33, 0x33, 0, 0, 0, 1])
                } else {
                    source_mac
                };
                let frame = ndp::advertisement(
                    target, destination, self.ether_addr, destination_mac, !unspecified,
                );
                link_packet_from_bytes::<D::Device>(&frame).ok()
            },
        }
    }

    fn learn_ipv6_neighbor(&self, address: Ipv6Address, ethernet: EthernetAddress) {
        let waiting = {
            let mut neighbors = self.ipv6_neighbors.lock();
            if !neighbors.awaiting(address) {
                return;
            }
            neighbors.learn(address, ethernet)
        };
        let mut released = self.released.lock();
        for packet in waiting {
            released.push_back(ether::emit(packet.packet, &EthernetRepr {
                src_addr: self.ether_addr,
                dst_addr: ethernet,
                ethertype: EthernetProtocol::Ipv6,
            }));
        }
    }

    fn arp_request(
        &self,
        target: Ipv4Address,
        ipv4_cidrs: &[Ipv4Cidr],
    ) -> Option<TxPacket<LinkLayer>> {
        let buffer = match self.alloc_tx_buffer(0) {
            Ok(buffer) => buffer,
            Err(err) => {
                ostd::error!("failed to allocate a network packet: {:?}", err);
                return None;
            }
        };
        Self::emit_arp(
            &ArpRepr::EthernetIpv4 {
                operation: ArpOperation::Request,
                source_hardware_addr: self.ether_addr,
                source_protocol_addr: arp_source_address(ipv4_cidrs, target),
                target_hardware_addr: EthernetAddress::BROADCAST,
                target_protocol_addr: target,
            },
            buffer,
        )
    }
}

fn ipv6_neighbor_source(addresses: &[Ipv6Cidr], destination: Ipv6Address) -> Option<Ipv6Address> {
    addresses.iter()
        .map(|cidr| cidr.address())
        .filter(|address| !address.is_unspecified()
            && address.is_unicast_link_local() == destination.is_unicast_link_local())
        .max_by_key(|address| (address.to_bits() ^ destination.to_bits()).leading_zeros())
}

/// Picks the address that asks for `target`: the one on the same network, else the first one.
fn arp_source_address(ipv4_cidrs: &[Ipv4Cidr], target: Ipv4Address) -> Ipv4Address {
    ipv4_cidrs
        .iter()
        .find(|cidr| cidr.contains_addr(&target))
        .or(ipv4_cidrs.first())
        .map_or(Ipv4Address::UNSPECIFIED, |cidr| cidr.address())
}

impl<D, E: Ext> EtherIface<D, E> {
    fn process_arp(
        &self,
        arp_repr: &ArpRepr,
        iface_cx: &mut Context,
        ipv4_cidrs: &[Ipv4Cidr],
    ) -> Option<ArpRepr> {
        match arp_repr {
            ArpRepr::EthernetIpv4 {
                operation: ArpOperation::Reply,
                source_hardware_addr,
                source_protocol_addr,
                ..
            } => {
                // Ignore the ARP packet if the source addresses are not unicast or not local.
                if !source_hardware_addr.is_unicast()
                    || !iface_cx.in_same_network(&IpAddress::Ipv4(*source_protocol_addr))
                {
                    return None;
                }

                // Insert the mapping between the Ethernet address and the IP address, and send the
                // packets that waited for it.
                //
                // TODO: Remove the mapping if it expires.
                let waiting = self
                    .neighbors
                    .lock()
                    .learn(*source_protocol_addr, *source_hardware_addr);
                let mut released = self.released.lock();
                for packet in waiting {
                    released.push_back(ether::emit(
                        packet.packet,
                        &EthernetRepr {
                            src_addr: self.ether_addr,
                            dst_addr: *source_hardware_addr,
                            ethertype: EthernetProtocol::Ipv4,
                        },
                    ));
                }

                None
            }
            ArpRepr::EthernetIpv4 {
                operation: ArpOperation::Request,
                source_hardware_addr,
                source_protocol_addr,
                target_protocol_addr,
                ..
            } => {
                // Ignore the ARP packet if the source addresses are not unicast.
                if !source_hardware_addr.is_unicast() || !source_protocol_addr.x_is_unicast() {
                    return None;
                }

                // Ignore the ARP packet if we do not own the target address.
                if !ipv4_cidrs
                    .iter()
                    .any(|cidr| cidr.address() == *target_protocol_addr)
                {
                    return None;
                }

                Some(ArpRepr::EthernetIpv4 {
                    operation: ArpOperation::Reply,
                    source_hardware_addr: self.ether_addr,
                    source_protocol_addr: *target_protocol_addr,
                    target_hardware_addr: *source_hardware_addr,
                    target_protocol_addr: *source_protocol_addr,
                })
            }
            _ => None,
        }
    }

    fn emit_arp(arp_repr: &ArpRepr, packet: FreshTxPacket) -> Option<TxPacket<LinkLayer>> {
        let ether_repr = match arp_repr {
            ArpRepr::EthernetIpv4 {
                source_hardware_addr,
                target_hardware_addr,
                ..
            } => EthernetRepr {
                src_addr: *source_hardware_addr,
                dst_addr: *target_hardware_addr,
                ethertype: EthernetProtocol::Arp,
            },
            _ => return None,
        };

        let packet = packet.to_builder_at_layer::<TransportLayer>().build();
        let packet = arp::emit(packet, arp_repr);
        Some(ether::emit(packet, &ether_repr))
    }
}

fn queued_udp_payload(packet: &[u8]) -> Option<(Ipv4Address, &[u8])> {
    if packet.len() < 28 || packet[0] >> 4 != 4 || packet[9] != 17 {
        return None;
    }
    let header_len = usize::from(packet[0] & 15) * 4;
    if header_len < 20 || packet.len() < header_len + 8 {
        return None;
    }
    let fragment = u16::from_be_bytes([packet[6], packet[7]]);
    if fragment & 0x1fff != 0 {
        return None;
    }
    let udp = &packet[header_len..];
    let len = usize::from(u16::from_be_bytes([udp[4], udp[5]]));
    if len < 8 || len > udp.len() && fragment & 0x2000 == 0 {
        return None;
    }
    let quote_len = IPV4_MIN_MTU - IPV4_HEADER_LEN - icmp::HEADER_LEN - header_len;
    let end = len.min(udp.len()).min(quote_len);
    Some((
        Ipv4Address::new(packet[12], packet[13], packet[14], packet[15]),
        &udp[8..end],
    ))
}
