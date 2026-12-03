// SPDX-License-Identifier: MPL-2.0

use core::time::Duration;

use aster_bigtcp::iface::{FrameDirection, FrameKind, InterfaceFlags, InterfaceType, LinkFrame, LinkTap};
use aster_bigtcp::wire::{Ipv6Address, Ipv6Cidr};
use aster_softirq::BottomHalfDisabled;
use ostd::sync::WaitQueue;
use spin::Once;

use super::{Iface, config, config_ipv6, iter_all_ifaces, neighbor_discovery, router_advert};
use crate::{
    prelude::*,
    thread::work_queue::{WorkPriority, submit_work_item, work_item::WorkItem},
    net::socket::netlink::enqueue_network_events,
    time::{clocks::MonotonicClock, timer::{Timeout, Timer, TimerGuard}},
};

const SOLICITATION_COUNT: u8 = 3;
const SOLICITATION_INTERVAL: Duration = Duration::from_secs(4);

struct PendingSolicitation {
    ifindex: u32,
    phase: Phase,
    active: bool,
    next: Duration,
    generation: Arc<()>,
    in_flight: bool,
    router_seen: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Probe,
    WaitForDad,
    Solicit(u8),
    Finished,
}

struct SolicitationQueue {
    entries: Vec<PendingSolicitation>,
}

impl SolicitationQueue {
    fn new() -> Self {
        Self { entries: Vec::new() }
    }

    fn has_in_flight(&self, ifindex: u32) -> bool {
        self.entries.iter().any(|entry| entry.ifindex == ifindex && entry.in_flight)
    }

    fn in_flight_generation(&self, ifindex: u32) -> Option<Arc<()>> {
        self.entries.iter().find(|entry| entry.ifindex == ifindex && entry.in_flight)
            .map(|entry| entry.generation.clone())
    }

    fn active_generation(&self, ifindex: u32) -> Option<Arc<()>> {
        self.entries.iter().find(|entry| entry.ifindex == ifindex && entry.active)
            .map(|entry| entry.generation.clone())
    }

    fn is_active(&self, generation: &Arc<()>) -> bool {
        self.entries.iter().any(|entry| entry.active && Arc::ptr_eq(&entry.generation, generation))
    }

    fn contains_in_flight(&self, generation: &Arc<()>) -> bool {
        self.entries.iter().any(|entry| entry.in_flight && Arc::ptr_eq(&entry.generation, generation))
    }

    fn link_changed(&mut self, ifindex: u32, up: bool, now: Duration) -> bool {
        if up && self.has_in_flight(ifindex) {
            return false;
        }
        for entry in self.entries.iter_mut().filter(|entry| entry.ifindex == ifindex) {
            entry.active = false;
        }
        self.entries.retain(|entry| entry.active || entry.in_flight);
        if up {
            self.entries.push(PendingSolicitation {
                ifindex,
                phase: Phase::Probe,
                active: true,
                next: now,
                generation: Arc::new(()),
                in_flight: false,
                router_seen: false,
            });
        }
        true
    }

    fn take_due(&mut self, now: Duration) -> Vec<(u32, Arc<()>, Phase)> {
        let mut due = Vec::new();
        for entry in self.entries.iter_mut().filter(|entry| entry.active && !entry.in_flight && entry.phase != Phase::Finished && entry.next <= now) {
            due.push((entry.ifindex, entry.generation.clone(), entry.phase));
            entry.in_flight = true;
        }
        due
    }

    fn complete(&mut self, generation: &Arc<()>, phase: Phase, next: Duration) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| Arc::ptr_eq(&entry.generation, generation)) {
            entry.in_flight = false;
            entry.phase = if entry.router_seen && matches!(phase, Phase::Solicit(_)) {
                Phase::Finished
            } else {
                phase
            };
            entry.next = next;
        }
        self.entries.retain(|entry| entry.active || entry.in_flight);
    }

    fn deadline(&self) -> Option<Duration> {
        self.entries.iter().filter(|entry| entry.active && !entry.in_flight && entry.phase != Phase::Finished).map(|entry| entry.next).min()
    }

    fn router_seen(&mut self, generation: &Arc<()>) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| {
            entry.active && Arc::ptr_eq(&entry.generation, generation)
        }) {
            entry.router_seen = true;
            if !entry.in_flight && matches!(entry.phase, Phase::Solicit(_)) {
                entry.phase = Phase::Finished;
            }
        }
    }
}

struct SolicitationState {
    pending: Mutex<SolicitationQueue>,
    waiters: WaitQueue,
    timer: Arc<Timer>,
    work: Arc<WorkItem>,
    taps: Vec<(u32, Arc<DadTap>)>,
}

struct DadProbe {
    generation: Arc<()>,
    target: [u8; 16],
    duplicate: bool,
}

struct DadTap {
    probe: SpinLock<Option<DadProbe>, BottomHalfDisabled>,
    activation: SpinLock<Option<Arc<()>>, BottomHalfDisabled>,
}

impl LinkTap for DadTap {
    fn accepts(&self, direction: FrameDirection, ethertype: u16) -> bool {
        direction == FrameDirection::Incoming && ethertype == 0x86dd
    }

    fn deliver(&self, frame: &LinkFrame<'_>) {
        if frame.kind == FrameKind::OtherHost {
            return;
        }
        if frame.bytes.len() >= 55 && frame.bytes[20] == 58 && frame.bytes[54] == 134 {
            let generation = self.activation.lock().clone();
            if let Some(generation) = generation {
                router_advert::receive(frame.iface_index, generation, &frame.bytes[14..]);
            }
            return;
        }
        let mut probe = self.probe.lock();
        if let Some(probe) = probe.as_mut() {
            if neighbor_discovery::is_dad_conflict(frame.bytes, &probe.target) {
                probe.duplicate = true;
            }
        }
    }

    fn link_changed(&self, _iface_index: u32, _up: bool) {}
}

static STATE: Once<SolicitationState> = Once::new();

pub(super) fn init() {
    STATE.call_once(|| SolicitationState {
        pending: Mutex::new(SolicitationQueue::new()),
        waiters: WaitQueue::new(),
        timer: MonotonicClock::timer_manager().create_timer(|_: TimerGuard<'_>| {
            submit_work_item(STATE.get().unwrap().work.clone(), WorkPriority::Normal);
        }),
        work: WorkItem::new(Box::new(send_due)),
        taps: iter_all_ifaces()
            .filter(|iface| iface.type_() == InterfaceType::ETHER)
            .map(|iface| {
                let tap = Arc::new(DadTap {
                    probe: SpinLock::new(None),
                    activation: SpinLock::new(None),
                });
                iface.add_link_tap(tap.clone());
                (iface.index(), tap)
            })
            .collect(),
    });
}

pub(super) fn has_in_flight(iface: &Arc<Iface>) -> bool {
    if iface.type_() != InterfaceType::ETHER {
        return false;
    }
    STATE.get().unwrap().pending.lock().has_in_flight(iface.index())
}

pub(super) fn wait_quiescent(iface: &Arc<Iface>) {
    if iface.type_() != InterfaceType::ETHER {
        return;
    }
    STATE.get().unwrap().waiters.wait_until(|| (!has_in_flight(iface)).then_some(()));
}

pub(super) fn in_flight_generation(iface: &Arc<Iface>) -> Option<Arc<()>> {
    if iface.type_() != InterfaceType::ETHER {
        return None;
    }
    STATE.get().unwrap().pending.lock().in_flight_generation(iface.index())
}

pub(super) fn generation_active(generation: &Arc<()>) -> bool {
    STATE.get().unwrap().pending.lock().is_active(generation)
}

pub(super) fn router_seen(generation: &Arc<()>) {
    let state = STATE.get().unwrap();
    let mut pending = state.pending.lock();
    pending.router_seen(generation);
    schedule(state, &pending);
}

pub(super) fn wait_generation(generation: &Arc<()>) {
    let state = STATE.get().unwrap();
    state.waiters.wait_until(|| {
        (!state.pending.lock().contains_in_flight(generation)).then_some(())
    });
}

pub(super) fn link_changed(
    iface: &Arc<Iface>,
    up: bool,
) -> (Option<Arc<()>>, Vec<crate::net::socket::netlink::NetworkEvent>) {
    if iface.type_() != InterfaceType::ETHER {
        return (None, Vec::new());
    }
    let state = STATE.get().unwrap();
    let mut pending = state.pending.lock();
    let in_flight = pending.in_flight_generation(iface.index());
    let old_generation = pending.active_generation(iface.index());
    let changed = pending.link_changed(iface.index(), up, aster_time::read_monotonic_time());
    debug_assert!(changed);
    let new_generation = pending.active_generation(iface.index());
    schedule(state, &pending);
    drop(pending);
    let mut events = Vec::new();
    if let Some((_, tap)) = state.taps.iter().find(|(index, _)| *index == iface.index()) {
        *tap.activation.lock() = new_generation;
    }
    if let Some(generation) = old_generation {
        if let Some((_, tap)) = state.taps.iter().find(|(index, _)| *index == iface.index()) {
            *tap.probe.lock() = None;
        }
        events.extend(router_advert::link_down(iface, &generation));
        match config_ipv6::remove_dad_address(iface, &generation) {
            Ok(removed) => events.extend(removed),
            Err(error) => ostd::warn!("failed to remove the DAD address: {:?}", error),
        }
    }
    (in_flight, events)
}

fn schedule(state: &SolicitationState, pending: &SolicitationQueue) {
    let deadline = pending.deadline();
    let mut timer = state.timer.lock();
    if let Some(deadline) = deadline {
        timer.set_timeout(Timeout::When(deadline));
    } else {
        timer.cancel();
    }
}

fn send_due() {
    let state = STATE.get().unwrap();
    let now = aster_time::read_monotonic_time();
    let due = {
        let mut pending = state.pending.lock();
        let due = pending.take_due(now);
        schedule(state, &pending);
        due
    };
    for (ifindex, generation, phase) in due {
        let next_phase = match phase {
            Phase::Probe => {
                if begin_probe(ifindex, &generation) {
                    Phase::WaitForDad
                } else {
                    Phase::Finished
                }
            },
            Phase::WaitForDad => {
                if finish_probe(ifindex, &generation) {
                    Phase::Solicit(SOLICITATION_COUNT)
                } else {
                    Phase::Finished
                }
            },
            Phase::Solicit(remaining) => {
                send_one(ifindex, &generation);
                if remaining > 1 {
                    Phase::Solicit(remaining - 1)
                } else {
                    Phase::Finished
                }
            },
            Phase::Finished => Phase::Finished,
        };
        let now = aster_time::read_monotonic_time();
        let delay = match next_phase {
            Phase::WaitForDad => Duration::from_secs(1),
            Phase::Solicit(_) if phase != Phase::WaitForDad => SOLICITATION_INTERVAL,
            _ => Duration::ZERO,
        };
        let mut pending = state.pending.lock();
        pending.complete(&generation, next_phase, now + delay);
        schedule(state, &pending);
        drop(pending);
        state.waiters.wake_all();
    }
}

fn dad_target(iface: &Arc<Iface>) -> Option<([u8; 6], [u8; 16], Ipv6Cidr)> {
    let mac = iface.ethernet_addr()?.0;
    let target = neighbor_discovery::link_local_address(mac);
    let address = Ipv6Address::from_bits(u128::from_be_bytes(target));
    Some((mac, target, Ipv6Cidr::new(address, 64)))
}

fn begin_probe(ifindex: u32, generation: &Arc<()>) -> bool {
    let state = STATE.get().unwrap();
    let Some(iface) = iter_all_ifaces().find(|iface| iface.index() == ifindex) else {
        return false;
    };
    let Some((mac, target, cidr)) = dad_target(iface) else {
        return false;
    };
    let Some((_, tap)) = state.taps.iter().find(|(index, _)| *index == ifindex) else {
        return false;
    };
    let result = config::with_configuration_lock(|| {
        if !state.pending.lock().is_active(generation) {
            return None;
        }
        match config_ipv6::begin_dad(iface, cidr, generation) {
            Ok(events) => {
                *tap.probe.lock() = Some(DadProbe {
                    generation: generation.clone(),
                    target,
                    duplicate: false,
                });
                Some(enqueue_network_events(events))
            },
            Err(error) => {
                ostd::warn!("failed to start IPv6 duplicate-address detection: {:?}", error);
                None
            },
        }
    });
    let Some(wake) = result else {
        return false;
    };
    wake();
    if let Err(error) = iface.send_link_frame(&neighbor_discovery::dad_solicitation(mac, target), None) {
        ostd::warn!("failed to send IPv6 duplicate-address probe: {:?}", error);
        let wake = config::with_configuration_lock(|| {
            *tap.probe.lock() = None;
            let events = match config_ipv6::remove_dad_address(iface, generation) {
                Ok(events) => events,
                Err(error) => {
                    ostd::warn!("failed to remove the tentative address: {:?}", error);
                    Vec::new()
                },
            };
            enqueue_network_events(events)
        });
        wake();
        return false;
    }
    true
}

fn finish_probe(ifindex: u32, generation: &Arc<()>) -> bool {
    let state = STATE.get().unwrap();
    let Some(iface) = iter_all_ifaces().find(|iface| iface.index() == ifindex) else {
        return false;
    };
    let Some((_, _, cidr)) = dad_target(iface) else {
        return false;
    };
    let Some((_, tap)) = state.taps.iter().find(|(index, _)| *index == ifindex) else {
        return false;
    };
    let result = config::with_configuration_lock(|| {
        if !state.pending.lock().is_active(generation) {
            return None;
        }
        let mut probe = tap.probe.lock();
        let Some(current) = probe.as_ref() else {
            return None;
        };
        if !Arc::ptr_eq(&current.generation, generation) {
            return None;
        }
        let duplicate = current.duplicate;
        *probe = None;
        drop(probe);
        match config_ipv6::finish_dad(iface, cidr, generation, duplicate) {
            Ok(events) => Some((!duplicate, enqueue_network_events(events))),
            Err(error) => {
                ostd::warn!("failed to finish IPv6 duplicate-address detection: {:?}", error);
                let events = match config_ipv6::remove_dad_address(iface, generation) {
                    Ok(events) => events,
                    Err(cleanup_error) => {
                        ostd::warn!("failed to remove the tentative address: {:?}", cleanup_error);
                        Vec::new()
                    },
                };
                Some((false, enqueue_network_events(events)))
            },
        }
    });
    let Some((success, wake)) = result else {
        return false;
    };
    wake();
    success
}

fn send_one(ifindex: u32, generation: &Arc<()>) {
    let Some(iface) = iter_all_ifaces().find(|iface| iface.index() == ifindex) else {
        return;
    };
    if !iface.flags().contains(InterfaceFlags::UP)
        || !config_ipv6::dad_address_is_assigned(iface, generation)
    {
        return;
    }
    let Some((mac, source, _)) = dad_target(iface) else {
        return;
    };
    if let Err(error) = iface.send_link_frame(&solicitation_frame(mac, source), None) {
        ostd::warn!("failed to send IPv6 router solicitation: {:?}", error);
    }
}

fn solicitation_frame(mac: [u8; 6], source: [u8; 16]) -> [u8; 70] {
    const ALL_ROUTERS: [u8; 16] = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
    let mut frame = [0; 70];
    frame[..6].copy_from_slice(&[0x33, 0x33, 0, 0, 0, 2]);
    frame[6..12].copy_from_slice(&mac);
    frame[12..14].copy_from_slice(&[0x86, 0xdd]);
    frame[14] = 0x60;
    frame[18..20].copy_from_slice(&16u16.to_be_bytes());
    frame[20] = 58;
    frame[21] = 255;
    frame[22..38].copy_from_slice(&source);
    frame[38..54].copy_from_slice(&ALL_ROUTERS);
    frame[54] = 133;
    frame[62] = 1;
    frame[63] = 1;
    frame[64..70].copy_from_slice(&mac);
    let checksum = solicitation_checksum(&frame);
    frame[56..58].copy_from_slice(&checksum.to_be_bytes());
    frame
}

fn solicitation_checksum(frame: &[u8; 70]) -> u16 {
    const ICMPV6_PAYLOAD_LEN: u32 = 16;
    const ICMPV6_PROTOCOL: u32 = 58;
    let mut sum = ICMPV6_PAYLOAD_LEN + ICMPV6_PROTOCOL;
    for bytes in frame[22..54].chunks_exact(2).chain(frame[54..].chunks_exact(2)) {
        sum += u32::from(u16::from_be_bytes([bytes[0], bytes[1]]));
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

#[cfg(ktest)]
mod tests {
    use alloc::sync::Arc;
    use core::time::Duration;

    use ostd::prelude::ktest;

    use super::{Phase, SOLICITATION_INTERVAL, SolicitationQueue};

    #[ktest]
    fn down_up_waits_for_checked_out_send_and_rearms_after_completion() {
        let mut pending = SolicitationQueue::new();
        let start = Duration::from_secs(10);
        assert!(pending.link_changed(7, true, start));
        let due = pending.take_due(start);
        assert_eq!(due.len(), 1);
        let old_generation = due[0].1.clone();
        assert!(pending.has_in_flight(7));
        assert!(pending.contains_in_flight(&old_generation));
        assert_eq!(pending.deadline(), None);
        assert!(pending.take_due(start + SOLICITATION_INTERVAL).is_empty());

        let down_generation = pending.in_flight_generation(7).unwrap();
        assert!(pending.link_changed(7, false, start));
        assert!(pending.has_in_flight(7));
        assert!(pending.contains_in_flight(&down_generation));
        assert!(!pending.link_changed(7, true, start));
        pending.complete(&due[0].1, Phase::WaitForDad, start + Duration::from_secs(9));
        assert!(!pending.has_in_flight(7));
        assert!(!pending.contains_in_flight(&old_generation));
        assert_eq!(pending.deadline(), None);

        let next = start + Duration::from_secs(10);
        assert!(pending.link_changed(7, true, next));
        pending.complete(&old_generation, Phase::Finished, next);
        assert_eq!(pending.deadline(), Some(next));
        let due = pending.take_due(next);
        assert_eq!(due.len(), 1);
        assert!(!pending.contains_in_flight(&down_generation));
        assert!(pending.contains_in_flight(&due[0].1));
        pending.complete(&old_generation, Phase::Finished, next);
        assert!(pending.contains_in_flight(&due[0].1));
        let finished = next + Duration::from_secs(3);
        pending.complete(&due[0].1, Phase::Solicit(2), finished + SOLICITATION_INTERVAL);
        assert_eq!(pending.deadline(), Some(finished + SOLICITATION_INTERVAL));
        assert!(pending.take_due(finished + SOLICITATION_INTERVAL - Duration::from_millis(1)).is_empty());
        assert_eq!(pending.take_due(finished + SOLICITATION_INTERVAL).len(), 1);
    }

    #[ktest]
    fn cancelled_dad_cannot_rearm_or_publish_for_the_next_activation() {
        let mut pending = SolicitationQueue::new();
        let start = Duration::from_secs(1);
        assert!(pending.link_changed(7, true, start));
        let probe = pending.take_due(start);
        assert_eq!(probe[0].2, Phase::Probe);
        pending.complete(&probe[0].1, Phase::WaitForDad, start + Duration::from_secs(1));
        let dad = pending.take_due(start + Duration::from_secs(1));
        assert_eq!(dad[0].2, Phase::WaitForDad);
        assert!(pending.link_changed(7, false, start + Duration::from_secs(1)));
        assert!(!pending.is_active(&dad[0].1));
        assert!(!pending.link_changed(7, true, start + Duration::from_secs(1)));
        pending.complete(&dad[0].1, Phase::Solicit(3), start + Duration::from_secs(1));
        assert_eq!(pending.deadline(), None);
        assert!(pending.link_changed(7, true, start + Duration::from_secs(2)));
        let next = pending.take_due(start + Duration::from_secs(2));
        assert_eq!(next[0].2, Phase::Probe);
        assert!(!Arc::ptr_eq(&dad[0].1, &next[0].1));
    }
}
