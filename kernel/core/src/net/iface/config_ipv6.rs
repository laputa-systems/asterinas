// SPDX-License-Identifier: MPL-2.0

use core::time::Duration;

use aster_bigtcp::errors::SetIpv6CidrsError;
use aster_bigtcp::wire::{Ipv6Address, Ipv6Cidr};
use spin::Once;

use super::{Iface, config::with_configuration_lock, iter_all_ifaces};
use crate::{
    net::{
        route::{self, IfaceRouteChanges},
        socket::netlink::{NetworkEvent, RequestOrigin, enqueue_network_events},
    },
    prelude::*,
    thread::work_queue::{WorkPriority, submit_work_item, work_item::WorkItem},
    time::{clocks::MonotonicClock, timer::{Timeout, Timer, TimerGuard}},
};

static ADDRESSES: Once<Mutex<Vec<InterfaceIpv6Address>>> = Once::new();

#[derive(Clone)]
pub(in crate::net) struct InterfaceIpv6Address {
    iface: Arc<Iface>,
    cidr: Ipv6Cidr,
    created_at: Duration,
    updated_at: Duration,
    preferred: u32,
    valid: u32,
    deprecated: bool,
    no_dad: bool,
    state: AddressState,
    dad_owner: Option<Arc<()>>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum AddressState {
    Tentative,
    Assigned,
    DadFailed,
}

impl InterfaceIpv6Address {
    pub(in crate::net) fn iface(&self) -> &Arc<Iface> {
        &self.iface
    }

    pub(in crate::net) fn cidr(&self) -> Ipv6Cidr {
        self.cidr
    }

    pub(in crate::net) fn deprecated(&self) -> bool {
        self.deprecated
    }

    pub(in crate::net) fn tentative(&self) -> bool {
        self.state != AddressState::Assigned
    }

    pub(in crate::net) fn dad_failed(&self) -> bool {
        self.state == AddressState::DadFailed
    }

    pub(in crate::net) fn no_dad(&self) -> bool {
        self.no_dad
    }

    pub(in crate::net) fn preferred_lifetime(&self) -> u32 {
        self.remaining(self.preferred)
    }

    pub(in crate::net) fn valid_lifetime(&self) -> u32 {
        self.remaining(self.valid)
    }

    pub(in crate::net) fn created_centiseconds(&self) -> u32 {
        (self.created_at.as_millis() / 10) as u32
    }

    pub(in crate::net) fn updated_centiseconds(&self) -> u32 {
        (self.updated_at.as_millis() / 10) as u32
    }

    fn remaining(&self, lifetime: u32) -> u32 {
        if lifetime == u32::MAX {
            return u32::MAX;
        }
        let elapsed = aster_time::read_monotonic_time()
            .saturating_sub(self.created_at)
            .as_secs();
        lifetime.saturating_sub(u32::try_from(elapsed).unwrap_or(u32::MAX))
    }

    fn deadline(&self, lifetime: u32) -> Option<Duration> {
        (lifetime != u32::MAX).then(|| self.created_at + Duration::from_secs(u64::from(lifetime)))
    }
}

pub(super) fn init() {
    let addresses = iter_all_ifaces()
        .flat_map(|iface| {
            iface.ipv6_cidrs().into_iter().map(|cidr| InterfaceIpv6Address {
                iface: iface.clone(),
                cidr,
                created_at: Duration::ZERO,
                updated_at: Duration::ZERO,
                preferred: u32::MAX,
                valid: u32::MAX,
                deprecated: false,
                no_dad: false,
                state: AddressState::Assigned,
                dad_owner: None,
            })
        })
        .collect();
    ADDRESSES.call_once(|| Mutex::new(addresses));
}

pub(in crate::net) fn addresses(iface: &Arc<Iface>) -> Vec<InterfaceIpv6Address> {
    ADDRESSES
        .get()
        .unwrap()
        .lock()
        .iter()
        .filter(|address| Arc::ptr_eq(&address.iface, iface))
        .cloned()
        .collect()
}

fn commit(
    iface: &Arc<Iface>,
    addresses: &mut Vec<InterfaceIpv6Address>,
    updated: Vec<InterfaceIpv6Address>,
) -> Result<IfaceRouteChanges> {
    let cidrs: Vec<Ipv6Cidr> = updated
        .iter()
        .filter(|address| Arc::ptr_eq(&address.iface, iface) && !address.tentative())
        .map(|address| address.cidr)
        .collect();
    iface.set_ipv6_cidrs(&cidrs).map_err(|error| match error {
        SetIpv6CidrsError::TableFull => errno!(ENOBUFS, "the interface cannot hold more addresses"),
        SetIpv6CidrsError::MulticastAddress => errno!(EINVAL, "the interface address is multicast"),
        _ => errno!(EINVAL, "the interface rejected the requested addresses"),
    })?;
    *addresses = updated;
    Ok(route::sync_ipv6_iface_routes(iface))
}

// The caller holds the interface configuration lock throughout DAD state changes.
pub(super) fn begin_dad(
    iface: &Arc<Iface>,
    cidr: Ipv6Cidr,
    owner: &Arc<()>,
) -> Result<Vec<NetworkEvent>> {
    let mut addresses = ADDRESSES.get().unwrap().lock();
    if addresses.iter().any(|address| {
        Arc::ptr_eq(&address.iface, iface) && address.cidr.address() == cidr.address()
    }) {
        return Err(errno!(EEXIST, "the interface already has the address"));
    }
    let now = aster_time::read_monotonic_time();
    let address = InterfaceIpv6Address {
        iface: iface.clone(),
        cidr,
        created_at: now,
        updated_at: now,
        preferred: u32::MAX,
        valid: u32::MAX,
        deprecated: false,
        no_dad: false,
        state: AddressState::Tentative,
        dad_owner: Some(owner.clone()),
    };
    addresses.push(address.clone());
    Ok(vec![NetworkEvent::Ipv6AddressAdded { address }])
}

pub(super) fn finish_dad(
    iface: &Arc<Iface>,
    cidr: Ipv6Cidr,
    owner: &Arc<()>,
    duplicate: bool,
) -> Result<Vec<NetworkEvent>> {
    let mut addresses = ADDRESSES.get().unwrap().lock();
    let Some(index) = addresses.iter().position(|address| {
        Arc::ptr_eq(&address.iface, iface)
            && address.cidr == cidr
            && address.state == AddressState::Tentative
            && address.dad_owner.as_ref().is_some_and(|existing| Arc::ptr_eq(existing, owner))
    }) else {
        return Err(errno!(EADDRNOTAVAIL, "the tentative address no longer exists"));
    };
    if duplicate {
        let mut failed = addresses.remove(index);
        failed.state = AddressState::DadFailed;
        return Ok(vec![NetworkEvent::Ipv6AddressRemoved { address: failed }]);
    }
    let mut updated = addresses.clone();
    updated[index].state = AddressState::Assigned;
    updated[index].updated_at = aster_time::read_monotonic_time();
    let address = updated[index].clone();
    let changes = commit(iface, &mut addresses, updated)?;
    let mut events = vec![NetworkEvent::Ipv6AddressAdded { address }];
    events.extend(changes.added.into_iter().map(|route| NetworkEvent::RouteAdded {
        route,
        origin: RequestOrigin::KERNEL,
    }));
    Ok(events)
}

pub(super) fn remove_dad_address(iface: &Arc<Iface>, owner: &Arc<()>) -> Result<Vec<NetworkEvent>> {
    let mut addresses = ADDRESSES.get().unwrap().lock();
    let Some(address) = addresses.iter().find(|address| {
        Arc::ptr_eq(&address.iface, iface)
            && address.dad_owner.as_ref().is_some_and(|existing| Arc::ptr_eq(existing, owner))
    }).cloned() else {
        return Ok(Vec::new());
    };
    remove_locked(&mut addresses, address)
}

pub(super) fn dad_address_is_assigned(iface: &Arc<Iface>, owner: &Arc<()>) -> bool {
    ADDRESSES.get().unwrap().lock().iter().any(|address| {
        Arc::ptr_eq(&address.iface, iface)
            && address.state == AddressState::Assigned
            && address.dad_owner.as_ref().is_some_and(|existing| Arc::ptr_eq(existing, owner))
    })
}

pub(in crate::net) fn add(
    iface: &Arc<Iface>,
    cidr: Ipv6Cidr,
    preferred: u32,
    valid: u32,
    no_dad: bool,
) -> Result<()> {
    if valid == 0 || preferred > valid {
        return Err(errno!(EINVAL, "the address lifetimes are invalid"));
    }
    let wake = with_configuration_lock(|| -> Result<_> {
        let mut addresses = ADDRESSES.get().unwrap().lock();
        if addresses.iter().any(|address| {
            Arc::ptr_eq(&address.iface, iface) && address.cidr.address() == cidr.address()
        }) {
            return Err(errno!(EEXIST, "the interface already has the address"));
        }
        let now = aster_time::read_monotonic_time();
        let address = InterfaceIpv6Address {
            iface: iface.clone(),
            cidr,
            created_at: now,
            updated_at: now,
            preferred,
            valid,
            deprecated: preferred == 0,
            no_dad,
            state: AddressState::Assigned,
            dad_owner: None,
        };
        let mut updated = addresses.clone();
        updated.push(address.clone());
        let changes = commit(iface, &mut addresses, updated)?;
        let mut events = vec![NetworkEvent::Ipv6AddressAdded { address }];
        events.extend(changes.added.into_iter().map(|route| NetworkEvent::RouteAdded {
            route,
            origin: RequestOrigin::KERNEL,
        }));
        schedule_expiry(&addresses);
        Ok(enqueue_network_events(events))
    })?;
    wake();
    Ok(())
}

pub(in crate::net) fn remove(iface: &Arc<Iface>, address: Ipv6Address, prefix: u8) -> Result<()> {
    let wake = with_configuration_lock(|| -> Result<_> {
        let mut addresses = ADDRESSES.get().unwrap().lock();
        let existing = addresses
            .iter()
            .find(|entry| {
                Arc::ptr_eq(&entry.iface, iface)
                    && entry.cidr.address() == address
                    && entry.cidr.prefix_len() == prefix
            })
            .cloned()
            .ok_or_else(|| errno!(EADDRNOTAVAIL, "the interface does not have the address"))?;
        let events = remove_locked(&mut addresses, existing)?;
        schedule_expiry(&addresses);
        Ok(enqueue_network_events(events))
    })?;
    wake();
    Ok(())
}

fn remove_locked(
    addresses: &mut Vec<InterfaceIpv6Address>,
    address: InterfaceIpv6Address,
) -> Result<Vec<NetworkEvent>> {
    let updated = addresses
        .iter()
        .filter(|entry| {
            !(Arc::ptr_eq(&entry.iface, &address.iface)
                && entry.cidr.address() == address.cidr.address())
        })
        .cloned()
        .collect();
    let changes = commit(&address.iface, addresses, updated)?;
    let mut events = vec![NetworkEvent::Ipv6AddressRemoved { address }];
    events.extend(changes.removed.into_iter().map(|route| NetworkEvent::RouteRemoved {
        route,
        origin: RequestOrigin::KERNEL,
    }));
    Ok(events)
}

struct Expiry {
    timer: Arc<Timer>,
    work: Arc<WorkItem>,
}

static EXPIRY: Once<Expiry> = Once::new();

fn schedule_expiry(addresses: &[InterfaceIpv6Address]) {
    let deadline = addresses
        .iter()
        .flat_map(|address| {
            [
                address.deadline(address.valid),
                (!address.deprecated)
                    .then(|| address.deadline(address.preferred))
                    .flatten(),
            ]
            .into_iter()
            .flatten()
        })
        .min();
    let Some(deadline) = deadline else {
        if let Some(expiry) = EXPIRY.get() {
            expiry.timer.lock().cancel();
        }
        return;
    };
    let expiry = EXPIRY.call_once(|| Expiry {
        timer: MonotonicClock::timer_manager().create_timer(|_: TimerGuard<'_>| {
            submit_work_item(EXPIRY.get().unwrap().work.clone(), WorkPriority::Normal);
        }),
        work: WorkItem::new(Box::new(expire)),
    });
    let mut timer = expiry.timer.lock();
    let armed = timer.expired_time();
    if armed <= aster_time::read_monotonic_time() || deadline < armed {
        timer.set_timeout(Timeout::When(deadline));
    }
}

fn expire() {
    let wake = with_configuration_lock(|| {
        let mut addresses = ADDRESSES.get().unwrap().lock();
        let now = aster_time::read_monotonic_time();
        let expired: Vec<_> = addresses
            .iter()
            .filter(|address| address.deadline(address.valid).is_some_and(|deadline| deadline <= now))
            .cloned()
            .collect();
        let mut events = Vec::new();
        for address in expired {
            events.extend(
                remove_locked(&mut addresses, address)
                    .expect("removing an assigned address preserves a valid address list"),
            );
        }
        for address in addresses.iter_mut() {
            if !address.deprecated
                && address.deadline(address.preferred).is_some_and(|deadline| deadline <= now)
            {
                address.deprecated = true;
                address.updated_at = now;
                events.push(NetworkEvent::Ipv6AddressAdded {
                    address: address.clone(),
                });
            }
        }
        schedule_expiry(&addresses);
        enqueue_network_events(events)
    });
    wake();
}
