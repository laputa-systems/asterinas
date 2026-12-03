// SPDX-License-Identifier: MPL-2.0

use core::time::Duration;

use aster_bigtcp::iface::{InterfaceFlags, InterfaceType};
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
}

struct SolicitationState {
    pending: Mutex<Vec<PendingSolicitation>>,
    timer: Arc<Timer>,
    work: Arc<WorkItem>,
}

static STATE: Once<SolicitationState> = Once::new();

pub(super) fn init() {
    STATE.call_once(|| SolicitationState {
        pending: Mutex::new(Vec::new()),
        timer: MonotonicClock::timer_manager().create_timer(|_: TimerGuard<'_>| {
            submit_work_item(STATE.get().unwrap().work.clone(), WorkPriority::Normal);
        }),
        work: WorkItem::new(Box::new(send_due)),
    });
}

pub(super) fn link_changed(iface: &Arc<Iface>, up: bool) {
    if iface.type_() != InterfaceType::ETHER {
        return;
    }
    let state = STATE.get().unwrap();
    let mut pending = state.pending.lock();
    pending.retain(|entry| entry.ifindex != iface.index());
    if up {
        pending.push(PendingSolicitation {
            ifindex: iface.index(),
            remaining: SOLICITATION_COUNT,
            next: aster_time::read_monotonic_time(),
        });
    }
    schedule(state, &pending);
}

fn schedule(state: &SolicitationState, pending: &[PendingSolicitation]) {
    let deadline = pending.iter().map(|entry| entry.next).min();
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
        for entry in pending.iter_mut().filter(|entry| entry.next <= now) {
            due.push(entry.ifindex);
            entry.remaining -= 1;
            entry.next = now + SOLICITATION_INTERVAL;
        }
        pending.retain(|entry| entry.remaining != 0);
        schedule(state, &pending);
        due
    };
    for ifindex in due {
        let Some(iface) = iter_all_ifaces().find(|iface| iface.index() == ifindex) else {
            continue;
        };
        if !iface.flags().contains(InterfaceFlags::UP) {
            continue;
        }
        let Some(mac) = iface.ethernet_addr() else {
            continue;
        };
        if let Err(error) = iface.send_link_frame(&solicitation_frame(mac.0), None) {
            ostd::warn!("failed to send IPv6 router solicitation: {:?}", error);
        }
    }
}

fn solicitation_frame(mac: [u8; 6]) -> [u8; 62] {
    let mut frame = [0; 62];
    frame[..6].copy_from_slice(&[0x33, 0x33, 0, 0, 0, 2]);
    frame[6..12].copy_from_slice(&mac);
    frame[12..14].copy_from_slice(&[0x86, 0xdd]);
    frame[14] = 0x60;
    frame[18..20].copy_from_slice(&8u16.to_be_bytes());
    frame[20] = 58;
    frame[21] = 255;
    frame[38] = 0xff;
    frame[39] = 0x02;
    frame[53] = 2;
    frame[54] = 133;
    let checksum = solicitation_checksum(&frame);
    frame[56..58].copy_from_slice(&checksum.to_be_bytes());
    frame
}

fn solicitation_checksum(frame: &[u8; 62]) -> u16 {
    let mut sum = 8u32 + 58;
    for bytes in frame[22..54].chunks_exact(2).chain(frame[54..].chunks_exact(2)) {
        sum += u32::from(u16::from_be_bytes([bytes[0], bytes[1]]));
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}
