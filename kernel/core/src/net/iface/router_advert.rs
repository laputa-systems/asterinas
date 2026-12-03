// SPDX-License-Identifier: MPL-2.0

use alloc::collections::VecDeque;
use core::time::Duration;

use aster_bigtcp::wire::Ipv6Address;
use aster_softirq::BottomHalfDisabled;
use spin::Once;

use super::{Iface, config, config_ipv6, iter_all_ifaces, router_solicit};
use crate::{
    net::{
        route,
        socket::netlink::{NetworkEvent, RequestOrigin, enqueue_network_events},
    },
    prelude::*,
    thread::work_queue::{WorkPriority, submit_work_item, work_item::WorkItem},
    time::{clocks::MonotonicClock, timer::{Timeout, Timer, TimerGuard}},
};

const MAX_PENDING_ADVERTISEMENTS: usize = 32;
const MAX_ROUTERS: usize = 32;

struct QueuedAdvertisement {
    ifindex: u32,
    generation: Arc<()>,
    advert: RouterAdvertisement,
}

struct Router {
    iface: Arc<Iface>,
    generation: Arc<()>,
    gateway: Ipv6Address,
    deadline: Duration,
}

struct DiscoveryState {
    pending: SpinLock<VecDeque<QueuedAdvertisement>, BottomHalfDisabled>,
    routers: Mutex<Vec<Router>>,
    worker_lock: Mutex<()>,
    timer: Arc<Timer>,
    work: Arc<WorkItem>,
}

static STATE: Once<DiscoveryState> = Once::new();

pub(super) fn init() {
    STATE.call_once(|| DiscoveryState {
        pending: SpinLock::new(VecDeque::with_capacity(MAX_PENDING_ADVERTISEMENTS)),
        routers: Mutex::new(Vec::new()),
        worker_lock: Mutex::new(()),
        timer: MonotonicClock::timer_manager().create_timer(|_: TimerGuard<'_>| {
            submit_work_item(STATE.get().unwrap().work.clone(), WorkPriority::Normal);
        }),
        work: WorkItem::new(Box::new(process)),
    });
}

/// Called from the link tap. It does not call the interface or wait for a lock.
pub(super) fn receive(ifindex: u32, generation: Arc<()>, packet: &[u8]) {
    let Some(advert) = parse(packet) else { return };
    let state = STATE.get().unwrap();
    let mut pending = state.pending.lock();
    if pending.len() == MAX_PENDING_ADVERTISEMENTS {
        return;
    }
    pending.push_back(QueuedAdvertisement { ifindex, generation, advert });
    drop(pending);
    submit_work_item(state.work.clone(), WorkPriority::Normal);
}

/// Removes the routes belonging to the retired activation while configuration is locked.
pub(super) fn link_down(iface: &Arc<Iface>, generation: &Arc<()>) -> Vec<NetworkEvent> {
    let state = STATE.get().unwrap();
    let mut routers = state.routers.lock();
    let mut events = Vec::new();
    routers.retain(|router| {
        if !Arc::ptr_eq(&router.iface, iface) || !Arc::ptr_eq(&router.generation, generation) {
            return true;
        }
        if let Some(route) = route::remove_advertised_router(iface, router.gateway) {
            events.push(NetworkEvent::RouteRemoved { route, origin: RequestOrigin::KERNEL });
        }
        false
    });
    schedule(state, &routers);
    events
}

fn schedule(state: &DiscoveryState, routers: &[Router]) {
    let mut timer = state.timer.lock();
    if let Some(deadline) = routers.iter().map(|router| router.deadline).min() {
        timer.set_timeout(Timeout::When(deadline));
    } else {
        timer.cancel();
    }
}

fn process() {
    let state = STATE.get().unwrap();
    let _worker = state.worker_lock.lock();
    loop {
        let next = state.pending.lock().pop_front();
        let Some(next) = next else { break };
        let Some(iface) = iter_all_ifaces().find(|iface| iface.index() == next.ifindex) else { continue };
        let wake = config::with_configuration_lock(|| {
            if !router_solicit::generation_active(&next.generation) {
                return enqueue_network_events(Vec::new());
            }
            let destination = Ipv6Address::from_bits(u128::from_be_bytes(next.advert.destination));
            if !destination.is_multicast()
                && !config_ipv6::addresses(iface).iter().any(|address| {
                    !address.tentative() && address.cidr().address() == destination
                })
            {
                return enqueue_network_events(Vec::new());
            }
            router_solicit::router_seen(&next.generation);
            let gateway = Ipv6Address::from_bits(u128::from_be_bytes(next.advert.router));
            let now = aster_time::read_monotonic_time();
            let mut routers = state.routers.lock();
            let index = routers.iter().position(|router| {
                Arc::ptr_eq(&router.iface, iface)
                    && Arc::ptr_eq(&router.generation, &next.generation)
                    && router.gateway == gateway
            });
            let mut events = Vec::new();
            if next.advert.router_lifetime == 0 {
                if let Some(index) = index {
                    routers.remove(index);
                    if let Some(route) = route::remove_advertised_router(iface, gateway) {
                        events.push(NetworkEvent::RouteRemoved { route, origin: RequestOrigin::KERNEL });
                    }
                }
            } else if let Some(index) = index {
                routers[index].deadline = now + Duration::from_secs(u64::from(next.advert.router_lifetime));
            } else if routers.len() < MAX_ROUTERS {
                match route::add_advertised_router(iface, gateway) {
                    Ok(Some(route)) => {
                        routers.push(Router {
                            iface: iface.clone(),
                            generation: next.generation,
                            gateway,
                            deadline: now + Duration::from_secs(u64::from(next.advert.router_lifetime)),
                        });
                        events.push(NetworkEvent::RouteAdded { route, origin: RequestOrigin::KERNEL });
                    },
                    Ok(None) => {},
                    Err(error) => ostd::warn!("failed to install advertised router: {:?}", error),
                }
            }
            schedule(state, &routers);
            enqueue_network_events(events)
        });
        wake();
    }
    let wake = config::with_configuration_lock(|| {
        let now = aster_time::read_monotonic_time();
        let mut routers = state.routers.lock();
        let mut events = Vec::new();
        routers.retain(|router| {
            if router.deadline > now {
                return true;
            }
            if let Some(route) = route::remove_advertised_router(&router.iface, router.gateway) {
                events.push(NetworkEvent::RouteRemoved { route, origin: RequestOrigin::KERNEL });
            }
            false
        });
        schedule(state, &routers);
        enqueue_network_events(events)
    });
    wake();
}

const IPV6_HEADER_LEN: usize = 40;
const ROUTER_ADVERTISEMENT_LEN: usize = 16;
const PREFIX_OPTION_LEN: usize = 32;
const MAX_PREFIXES: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct AdvertisedPrefix {
    pub address: [u8; 16],
    pub length: u8,
    pub on_link: bool,
    pub autonomous: bool,
    pub valid_lifetime: u32,
    pub preferred_lifetime: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RouterAdvertisement {
    pub router: [u8; 16],
    pub destination: [u8; 16],
    pub router_lifetime: u16,
    pub prefixes: [Option<AdvertisedPrefix>; MAX_PREFIXES],
}

pub(super) fn parse(packet: &[u8]) -> Option<RouterAdvertisement> {
    let header = packet.get(..IPV6_HEADER_LEN)?;
    if header[0] >> 4 != 6 || header[6] != 58 || header[7] != 255 {
        return None;
    }
    let payload_len = usize::from(u16::from_be_bytes([header[4], header[5]]));
    let payload = packet.get(IPV6_HEADER_LEN..IPV6_HEADER_LEN.checked_add(payload_len)?)?;
    if payload.len() < ROUTER_ADVERTISEMENT_LEN || payload[0] != 134 || payload[1] != 0 {
        return None;
    }
    let router: [u8; 16] = header[8..24].try_into().ok()?;
    let destination: [u8; 16] = header[24..40].try_into().ok()?;
    if destination[0] == 0xff
        && destination != [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]
    {
        return None;
    }
    if router[0] != 0xfe || router[1] & 0xc0 != 0x80 || !checksum_valid(&router, &destination, payload) {
        return None;
    }
    let mut advert = RouterAdvertisement {
        router,
        destination,
        router_lifetime: u16::from_be_bytes([payload[6], payload[7]]),
        prefixes: [None; MAX_PREFIXES],
    };
    let mut options = &payload[ROUTER_ADVERTISEMENT_LEN..];
    let mut prefix_count = 0;
    while !options.is_empty() {
        let option_header = options.get(..2)?;
        let len = usize::from(option_header[1]).checked_mul(8)?;
        if len == 0 {
            return None;
        }
        let option = options.get(..len)?;
        if option[0] == 3 {
            if len != PREFIX_OPTION_LEN || prefix_count == MAX_PREFIXES {
                return None;
            }
            advert.prefixes[prefix_count] = Some(AdvertisedPrefix {
                address: option[16..32].try_into().ok()?,
                length: option[2],
                on_link: option[3] & 0x80 != 0,
                autonomous: option[3] & 0x40 != 0,
                valid_lifetime: u32::from_be_bytes(option[4..8].try_into().ok()?),
                preferred_lifetime: u32::from_be_bytes(option[8..12].try_into().ok()?),
            });
            prefix_count += 1;
        }
        options = &options[len..];
    }
    Some(advert)
}

fn checksum_valid(source: &[u8; 16], destination: &[u8; 16], payload: &[u8]) -> bool {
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
    sum = add(sum, &(payload.len() as u32).to_be_bytes());
    sum = add(sum, &[0, 0, 0, 58]);
    sum = add(sum, payload);
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    sum == 0xffff
}

#[cfg(ktest)]
mod tests {
    use alloc::vec::Vec;

    use ostd::prelude::ktest;

    use super::parse;

    fn fixture() -> Vec<u8> {
        let hex = "6000000000503afffe800000000000000000000000000002ff0200000000000000000000000000018600adec4000070800000000000000000101525600000002030440c0000151800000384000000000fec000000000000000000000000000001903000000124f80fec00000000000000000000000000003";
        hex.as_bytes().chunks_exact(2).map(|pair| {
            let digit = |byte: u8| match byte { b'0'..=b'9' => byte - b'0', _ => byte - b'a' + 10 };
            digit(pair[0]) << 4 | digit(pair[1])
        }).collect()
    }

    #[ktest]
    fn parses_router_and_prefix_lifetimes() {
        let advert = parse(&fixture()).unwrap();
        assert_eq!(advert.router_lifetime, 1800);
        let prefix = advert.prefixes[0].unwrap();
        assert_eq!(prefix.length, 64);
        assert!(prefix.on_link && prefix.autonomous);
        assert_eq!(prefix.valid_lifetime, 86400);
        assert_eq!(prefix.preferred_lifetime, 14400);
        assert_eq!(prefix.address[..2], [0xfe, 0xc0]);
    }

    fn recompute_checksum(packet: &mut [u8]) {
        packet[42] = 0;
        packet[43] = 0;
        let payload_len = packet.len() - 40;
        let mut sum = 0u32;
        for part in [&packet[8..24], &packet[24..40], &(payload_len as u32).to_be_bytes(), &[0, 0, 0, 58], &packet[40..]] {
            let mut chunks = part.chunks_exact(2);
            for chunk in &mut chunks {
                sum += u32::from(u16::from_be_bytes([chunk[0], chunk[1]]));
            }
            if let Some(byte) = chunks.remainder().first() { sum += u32::from(*byte) << 8; }
        }
        while sum >> 16 != 0 { sum = (sum & 0xffff) + (sum >> 16); }
        packet[42..44].copy_from_slice(&(!(sum as u16)).to_be_bytes());
    }

    #[ktest]
    fn rejects_zero_length_option_and_non_link_local_router() {
        let mut packet = fixture();
        packet[57] = 0;
        recompute_checksum(&mut packet);
        assert!(parse(&packet).is_none());
        let mut packet = fixture();
        packet[8] = 0x20;
        recompute_checksum(&mut packet);
        assert!(parse(&packet).is_none());
    }

    #[ktest]
    fn rejects_bad_checksum_and_hop_limit() {
        let mut packet = fixture();
        packet[42] ^= 1;
        assert!(parse(&packet).is_none());
        let mut packet = fixture();
        packet[7] = 64;
        assert!(parse(&packet).is_none());
    }

    #[ktest]
    fn rejects_truncated_packet() {
        let mut packet = fixture();
        packet.pop();
        assert!(parse(&packet).is_none());
    }
}
