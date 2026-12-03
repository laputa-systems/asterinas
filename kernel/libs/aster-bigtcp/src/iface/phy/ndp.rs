// SPDX-License-Identifier: MPL-2.0

//! Neighbor solicitation and advertisement frames for Ethernet IPv6.

use smoltcp::wire::{EthernetAddress, Ipv6Address};

const ICMPV6: u8 = 58;
const NS: u8 = 135;
const NA: u8 = 136;
const HEADER: usize = 40;
const MESSAGE: usize = 24;

pub(super) enum NeighborMessage {
    Solicitation {
        source: Ipv6Address,
        target: Ipv6Address,
        source_ether: Option<EthernetAddress>,
    },
    Advertisement {
        target: Ipv6Address,
        target_ether: EthernetAddress,
    },
}

/// Validates an IPv6 neighbor message, including the ICMPv6 checksum and options.
pub(super) fn parse(packet: &[u8]) -> Option<NeighborMessage> {
    let header = packet.get(..HEADER)?;
    if header[0] >> 4 != 6 || header[6] != ICMPV6 || header[7] != 255 {
        return None;
    }
    let length = usize::from(u16::from_be_bytes([header[4], header[5]]));
    let message = packet.get(HEADER..HEADER.checked_add(length)?)?;
    if message.len() < MESSAGE || message[1] != 0 || !matches!(message[0], NS | NA) {
        return None;
    }
    let source: [u8; 16] = header[8..24].try_into().ok()?;
    let destination: [u8; 16] = header[24..40].try_into().ok()?;
    let target: [u8; 16] = message[8..24].try_into().ok()?;
    if target[0] == 0xff || source[0] == 0xff || checksum(&source, &destination, message) != 0 {
        return None;
    }
    let mut source_ether = None;
    let mut target_ether = None;
    let mut options = &message[MESSAGE..];
    while !options.is_empty() {
        let option_header = options.get(..2)?;
        let length = usize::from(option_header[1]) * 8;
        if length == 0 || length > options.len() {
            return None;
        }
        let option = &options[..length];
        if matches!(option[0], 1 | 2) {
            if length != 8 {
                return None;
            }
            let address = EthernetAddress(option[2..8].try_into().ok()?);
            if !address.is_unicast() || address.0 == [0; 6] {
                return None;
            }
            match option[0] {
                1 if source_ether.replace(address).is_some() => return None,
                2 if target_ether.replace(address).is_some() => return None,
                _ => {},
            }
        }
        options = &options[length..];
    }
    let source_address = Ipv6Address::from_bits(u128::from_be_bytes(source));
    let target_address = Ipv6Address::from_bits(u128::from_be_bytes(target));
    match message[0] {
        NS => {
            if source == [0; 16]
                && (destination != solicited_node(&target) || source_ether.is_some())
            {
                return None;
            }
            Some(NeighborMessage::Solicitation {
                source: source_address,
                target: target_address,
                source_ether,
            })
        },
        NA => {
            if source == [0; 16] || destination[0] == 0xff && message[4] & 0x40 != 0 {
                return None;
            }
            Some(NeighborMessage::Advertisement { target: target_address, target_ether: target_ether? })
        },
        _ => None,
    }
}

fn solicited_node(target: &[u8; 16]) -> [u8; 16] {
    let mut destination = [0; 16];
    destination[0] = 0xff;
    destination[1] = 2;
    destination[11] = 1;
    destination[12] = 0xff;
    destination[13..].copy_from_slice(&target[13..]);
    destination
}

pub(super) fn solicitation(
    source: Ipv6Address,
    target: Ipv6Address,
    mac: EthernetAddress,
) -> [u8; 86] {
    let target = target.octets();
    let destination = solicited_node(&target);
    let destination_mac = [0x33, 0x33, 0xff, target[13], target[14], target[15]];
    frame(source.octets(), destination, target, mac.0, destination_mac, NS, 0)
}

pub(super) fn advertisement(
    target: Ipv6Address,
    destination: Ipv6Address,
    mac: EthernetAddress,
    destination_mac: EthernetAddress,
    solicited: bool,
) -> [u8; 86] {
    let target = target.octets();
    let flags = if solicited { 0x60 } else { 0x20 };
    frame(target, destination.octets(), target, mac.0, destination_mac.0, NA, flags)
}

fn frame(
    source: [u8; 16],
    destination: [u8; 16],
    target: [u8; 16],
    mac: [u8; 6],
    destination_mac: [u8; 6],
    type_: u8,
    flags: u8,
) -> [u8; 86] {
    let mut frame = [0; 86];
    frame[..6].copy_from_slice(&destination_mac);
    frame[6..12].copy_from_slice(&mac);
    frame[12..14].copy_from_slice(&[0x86, 0xdd]);
    frame[14] = 0x60;
    frame[18..20].copy_from_slice(&32u16.to_be_bytes());
    frame[20] = ICMPV6;
    frame[21] = 255;
    frame[22..38].copy_from_slice(&source);
    frame[38..54].copy_from_slice(&destination);
    frame[54] = type_;
    frame[58] = flags;
    frame[62..78].copy_from_slice(&target);
    frame[78] = if type_ == NS { 1 } else { 2 };
    frame[79] = 1;
    frame[80..86].copy_from_slice(&mac);
    let checksum = checksum(&source, &destination, &frame[54..]);
    frame[56..58].copy_from_slice(&checksum.to_be_bytes());
    frame
}

fn checksum(source: &[u8; 16], destination: &[u8; 16], message: &[u8]) -> u16 {
    fn add(mut sum: u32, bytes: &[u8]) -> u32 {
        let mut chunks = bytes.chunks_exact(2);
        for chunk in &mut chunks {
            sum += u32::from(u16::from_be_bytes([chunk[0], chunk[1]]));
        }
        if let Some(byte) = chunks.remainder().first() {
            sum += u32::from(*byte) << 8;
        }
        sum
    }
    let mut sum = add(0, source);
    sum = add(sum, destination);
    sum = add(sum, &(message.len() as u32).to_be_bytes());
    sum = add(sum, &[0, 0, 0, ICMPV6]);
    sum = add(sum, message);
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;
    use smoltcp::wire::{EthernetAddress, Ipv6Address};

    use super::{NeighborMessage, advertisement, parse, solicitation};

    #[ktest]
    fn neighbor_messages_validate_addresses_options_and_checksum() {
        let source = Ipv6Address::new(0xfe80, 0, 0, 0, 0, 0, 0, 1);
        let target = Ipv6Address::new(0xfe80, 0, 0, 0, 0, 0, 0, 2);
        let mac = EthernetAddress([2, 0, 0, 0, 0, 1]);
        let peer = EthernetAddress([2, 0, 0, 0, 0, 2]);
        let mut ns = solicitation(source, target, mac);
        assert!(matches!(parse(&ns[14..]), Some(NeighborMessage::Solicitation {
            source: found_source, target: found_target, source_ether: Some(found_mac),
        }) if found_source == source && found_target == target && found_mac == mac));
        ns[21] = 64;
        assert!(parse(&ns[14..]).is_none());
        ns[21] = 255;
        ns[56] ^= 1;
        assert!(parse(&ns[14..]).is_none());
        assert!(parse(&ns[14..60]).is_none());

        let na = advertisement(target, source, peer, mac, true);
        assert!(matches!(parse(&na[14..]), Some(NeighborMessage::Advertisement {
            target: found_target, target_ether: found_mac,
        }) if found_target == target && found_mac == peer));
    }
}
