// SPDX-License-Identifier: MPL-2.0

//! Ethernet frames used for IPv6 duplicate-address detection.

const ICMPV6: u8 = 58;
const NS: u8 = 135;
const NA: u8 = 136;
const ETHERNET_HEADER: usize = 14;
const IPV6_HEADER: usize = 40;
const NEIGHBOR_MESSAGE: usize = 24;

pub(super) fn link_local_address(mac: [u8; 6]) -> [u8; 16] {
    [
        0xfe, 0x80, 0, 0, 0, 0, 0, 0,
        mac[0] ^ 2, mac[1], mac[2], 0xff, 0xfe, mac[3], mac[4], mac[5],
    ]
}

fn solicited_node(target: &[u8; 16]) -> [u8; 16] {
    let mut address = [0; 16];
    address[0] = 0xff;
    address[1] = 2;
    address[11] = 1;
    address[12] = 0xff;
    address[13..].copy_from_slice(&target[13..]);
    address
}

pub(super) fn dad_solicitation(mac: [u8; 6], target: [u8; 16]) -> [u8; 78] {
    let mut frame = [0; 78];
    frame[..6].copy_from_slice(&[0x33, 0x33, 0xff, target[13], target[14], target[15]]);
    frame[6..12].copy_from_slice(&mac);
    frame[12..14].copy_from_slice(&[0x86, 0xdd]);
    let ip = &mut frame[ETHERNET_HEADER..];
    ip[0] = 0x60;
    ip[4..6].copy_from_slice(&(NEIGHBOR_MESSAGE as u16).to_be_bytes());
    ip[6] = ICMPV6;
    ip[7] = 255;
    let destination = solicited_node(&target);
    ip[24..40].copy_from_slice(&destination);
    ip[40] = NS;
    ip[48..64].copy_from_slice(&target);
    let checksum = checksum(&[0; 16], &destination, &ip[IPV6_HEADER..]);
    ip[42..44].copy_from_slice(&checksum.to_be_bytes());
    frame
}

/// Checks only incoming DAD conflicts, with all RFC 4861 validity checks needed here.
pub(super) fn is_dad_conflict(frame: &[u8], target: &[u8; 16]) -> bool {
    let Some(ip) = frame.get(ETHERNET_HEADER..) else { return false };
    let Some(header) = ip.get(..IPV6_HEADER) else { return false };
    if header[0] >> 4 != 6 || header[6] != ICMPV6 || header[7] != 255 {
        return false;
    }
    let length = usize::from(u16::from_be_bytes([header[4], header[5]]));
    let Some(message) = ip.get(IPV6_HEADER..IPV6_HEADER + length) else { return false };
    if message.len() < NEIGHBOR_MESSAGE || message[1] != 0 || &message[8..24] != target {
        return false;
    }
    let Ok(source) = <&[u8; 16]>::try_from(&header[8..24]) else { return false };
    let Ok(destination) = <&[u8; 16]>::try_from(&header[24..40]) else { return false };
    if checksum(source, destination, message) != 0 {
        return false;
    }
    let mut options = &message[NEIGHBOR_MESSAGE..];
    let mut has_source_link_address = false;
    while !options.is_empty() {
        let Some(option_header) = options.get(..2) else { return false };
        let length = usize::from(option_header[1]) * 8;
        if length == 0 || length > options.len() { return false; }
        has_source_link_address |= option_header[0] == 1;
        options = &options[length..];
    }
    match message[0] {
        NS => source[0] != 0xff && (*source != [0; 16]
            || (*destination == solicited_node(target) && !has_source_link_address)),
        NA => *source != [0; 16] && source[0] != 0xff
            && !(destination[0] == 0xff && message[4] & 0x40 != 0),
        _ => false,
    }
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

    use super::{checksum, dad_solicitation, is_dad_conflict, link_local_address};

    #[ktest]
    fn dad_probe_detects_matching_valid_solicitation() {
        let mac = [0x52, 0x54, 0, 0x6c, 6, 1];
        let target = link_local_address(mac);
        assert_eq!(target, [0xfe, 0x80, 0, 0, 0, 0, 0, 0,
            0x50, 0x54, 0, 0xff, 0xfe, 0x6c, 6, 1]);
        let mut frame = dad_solicitation(mac, target);
        assert!(is_dad_conflict(&frame, &target));
        frame[21] = 64;
        assert!(!is_dad_conflict(&frame, &target));
        frame[21] = 255;
        frame[56] ^= 1;
        assert!(!is_dad_conflict(&frame, &target));
        assert!(!is_dad_conflict(&frame[..60], &target));
    }

    #[ktest]
    fn dad_rejects_invalid_advertisement_and_accepts_duplicate() {
        let mac = [0x52, 0x54, 0, 0x6c, 6, 1];
        let target = link_local_address(mac);
        let destination = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
        let mut frame = dad_solicitation(mac, target);
        frame[22..38].copy_from_slice(&target);
        frame[38..54].copy_from_slice(&destination);
        frame[54] = 136;
        frame[56..58].fill(0);
        frame[58] = 0x20;
        let value = checksum(&target, &destination, &frame[54..]);
        frame[56..58].copy_from_slice(&value.to_be_bytes());
        assert!(is_dad_conflict(&frame, &target));
        frame[58] |= 0x40;
        frame[56..58].fill(0);
        let value = checksum(&target, &destination, &frame[54..]);
        frame[56..58].copy_from_slice(&value.to_be_bytes());
        assert!(!is_dad_conflict(&frame, &target));
    }
}
