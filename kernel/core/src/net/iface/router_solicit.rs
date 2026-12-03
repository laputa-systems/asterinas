// SPDX-License-Identifier: MPL-2.0

use core::time::Duration;

use aster_bigtcp::iface::{InterfaceFlags, InterfaceType};
use ostd::sync::WaitQueue;
use spin::Once;

use super::{Iface, iter_all_ifaces};
use crate::{
    prelude::*,
    thread::work_queue::{WorkPriority, submit_work_item, work_item::WorkItem},
    time::{clocks::MonotonicClock, timer::{Timeout, Timer, TimerGuard}},
};

const SOLICITATION_COUNT: u8 = 3;
const SOLICITATION_INTERVAL: Duration = Duration::from_secs(4);

struct PendingSolicitation {
    ifindex: u32,
    remaining: u8,
    next: Duration,
    generation: Arc<()>,
    in_flight: bool,
}

struct SolicitationState {
    pending: Mutex<Vec<PendingSolicitation>>,
    waiters: WaitQueue,
    timer: Arc<Timer>,
    work: Arc<WorkItem>,
}

static STATE: Once<SolicitationState> = Once::new();

pub(super) fn init() {
    STATE.call_once(|| SolicitationState {
        pending: Mutex::new(Vec::new()),
        waiters: WaitQueue::new(),
        timer: MonotonicClock::timer_manager().create_timer(|_: TimerGuard<'_>| {
            submit_work_item(STATE.get().unwrap().work.clone(), WorkPriority::Normal);
        }),
        work: WorkItem::new(Box::new(send_due)),
    });
}

pub(super) fn has_in_flight(iface: &Arc<Iface>) -> bool {
    if iface.type_() != InterfaceType::ETHER {
        return false;
    }
    STATE.get().unwrap().pending.lock().iter()
        .any(|entry| entry.ifindex == iface.index() && entry.in_flight)
}

pub(super) fn wait_quiescent(iface: &Arc<Iface>) {
    if iface.type_() != InterfaceType::ETHER {
        return;
    }
    STATE.get().unwrap().waiters.wait_until(|| (!has_in_flight(iface)).then_some(()));
}

pub(super) fn link_changed(iface: &Arc<Iface>, up: bool) {
    if iface.type_() != InterfaceType::ETHER {
        return;
    }
    let state = STATE.get().unwrap();
    let mut pending = state.pending.lock();
    for entry in pending.iter_mut().filter(|entry| entry.ifindex == iface.index()) {
        entry.remaining = 0;
    }
    pending.retain(|entry| entry.remaining != 0 || entry.in_flight);
    if up {
        debug_assert!(!pending.iter().any(|entry| entry.ifindex == iface.index()));
        pending.push(PendingSolicitation {
            ifindex: iface.index(),
            remaining: SOLICITATION_COUNT,
            next: aster_time::read_monotonic_time(),
            generation: Arc::new(()),
            in_flight: false,
        });
    }
    schedule(state, &pending);
}

fn schedule(state: &SolicitationState, pending: &[PendingSolicitation]) {
    let deadline = pending.iter().filter(|entry| !entry.in_flight).map(|entry| entry.next).min();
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
        let mut due = Vec::new();
        for entry in pending.iter_mut().filter(|entry| !entry.in_flight && entry.next <= now) {
            due.push((entry.ifindex, entry.generation.clone()));
            entry.remaining -= 1;
            entry.in_flight = true;
        }
        schedule(state, &pending);
        due
    };
    for (ifindex, generation) in due {
        send_one(ifindex);
        let mut pending = state.pending.lock();
        if let Some(entry) = pending.iter_mut().find(|entry| Arc::ptr_eq(&entry.generation, &generation)) {
            entry.in_flight = false;
            entry.next = aster_time::read_monotonic_time() + SOLICITATION_INTERVAL;
        }
        pending.retain(|entry| entry.remaining != 0 || entry.in_flight);
        schedule(state, &pending);
        drop(pending);
        state.waiters.wake_all();
    }
}

fn send_one(ifindex: u32) {
    let Some(iface) = iter_all_ifaces().find(|iface| iface.index() == ifindex) else {
        return;
    };
    if !iface.flags().contains(InterfaceFlags::UP) {
        return;
    }
    let Some(mac) = iface.ethernet_addr() else {
        return;
    };
    if let Err(error) = iface.send_link_frame(&solicitation_frame(mac.0), None) {
        ostd::warn!("failed to send IPv6 router solicitation: {:?}", error);
    }
}

fn solicitation_frame(mac: [u8; 6]) -> [u8; 62] {
    const ETHERNET_HEADER_LEN: usize = 14;
    const IPV6_HEADER_LEN: usize = 40;
    const ICMPV6: u8 = 58;
    const ROUTER_SOLICITATION: u8 = 133;
    const ALL_ROUTERS: [u8; 16] = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
    let mut frame = [0; 62];
    frame[..6].copy_from_slice(&[0x33, 0x33, 0, 0, 0, 2]);
    frame[6..12].copy_from_slice(&mac);
    frame[12..14].copy_from_slice(&[0x86, 0xdd]);
    let ip = &mut frame[ETHERNET_HEADER_LEN..];
    ip[0] = 0x60;
    ip[4..6].copy_from_slice(&8u16.to_be_bytes());
    ip[6] = ICMPV6;
    ip[7] = u8::MAX;
    ip[24..40].copy_from_slice(&ALL_ROUTERS);
    ip[IPV6_HEADER_LEN] = ROUTER_SOLICITATION;
    let checksum = solicitation_checksum(&frame);
    let offset = ETHERNET_HEADER_LEN + IPV6_HEADER_LEN + 2;
    frame[offset..offset + 2].copy_from_slice(&checksum.to_be_bytes());
    frame
}

fn solicitation_checksum(frame: &[u8; 62]) -> u16 {
    const ICMPV6_PAYLOAD_LEN: u32 = 8;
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
