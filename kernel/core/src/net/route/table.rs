// SPDX-License-Identifier: MPL-2.0

use super::{RouteAddressFamily, RouteEntry, RouteLookupKey, RouteMetric};
use crate::prelude::*;

/// A table manages multiple routes.
///
/// Routes should be organized in a prefix tree and selected by longest-prefix match.
//
// FIXME: The Rust ecosystem currently lacks a suitable trie-tree implementation,
// so entries are stored in a `BTreeMap`.
// Its key is used only for deduplication.
// Replace it with a trie tree when a suitable implementation becomes available.
#[derive(Clone)]
pub(super) struct RouteTable<A: RouteAddressFamily> {
    entries: BTreeMap<(A::Cidr, RouteMetric, u32, Option<A>), RouteEntry<A>>,
}

impl<A: RouteAddressFamily> RouteTable<A> {
    pub(super) const fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    pub(super) fn insert(&mut self, entry: RouteEntry<A>) {
        self.entries.insert(Self::key(&entry), entry);
    }

    fn key(entry: &RouteEntry<A>) -> (A::Cidr, RouteMetric, u32, Option<A>) {
        let (iface, gateway) = if A::DISTINGUISH_GATEWAYS {
            (entry.output_iface().map_or(0, |iface| iface.index()), entry.gateway())
        } else {
            (0, None)
        };
        (*entry.dst(), entry.metric(), iface, gateway)
    }

    pub(super) fn get_exact(&self, entry: &RouteEntry<A>) -> Option<&RouteEntry<A>> {
        self.entries.get(&Self::key(entry))
    }

    pub(super) fn remove_exact(&mut self, entry: &RouteEntry<A>) {
        self.entries.remove(&Self::key(entry));
    }

    pub(super) fn get(&self, destination: &A::Cidr, metric: RouteMetric) -> Option<&RouteEntry<A>> {
        self.entries
            .range((*destination, metric, 0, None)..)
            .next()
            .filter(|((cidr, route_metric, _, _), _)| cidr == destination && *route_metric == metric)
            .map(|(_, entry)| entry)
    }

    /// Returns the routes to `destination` by increasing metric.
    pub(super) fn routes_to<'a>(
        &'a self,
        destination: &'a A::Cidr,
    ) -> impl Iterator<Item = &'a RouteEntry<A>> {
        self.entries
            .range((*destination, RouteMetric::MIN, 0, None)..)
            .take_while(move |((cidr, _, _, _), _)| cidr == destination)
            .map(|(_, entry)| entry)
    }

    pub(super) fn remove(&mut self, destination: &A::Cidr, metric: RouteMetric) {
        let key = self.entries.range((*destination, metric, 0, None)..)
            .next()
            .map(|(key, _)| *key)
            .filter(|(cidr, route_metric, _, _)| cidr == destination && *route_metric == metric);
        if let Some(key) = key {
            self.entries.remove(&key);
        }
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(&RouteEntry<A>) -> bool) {
        self.entries.retain(|_, entry| keep(entry));
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = &RouteEntry<A>> {
        self.entries.values()
    }

    pub(super) fn lookup(&self, key: &RouteLookupKey<A>) -> Option<RouteEntry<A>> {
        let mut best: Option<&RouteEntry<A>> = None;

        for entry in self
            .entries
            .values()
            .filter(|entry| entry.matches_lookup(key))
        {
            let is_better = best.is_none_or(|best_entry| {
                let prefix_len = A::prefix_len(entry.dst());
                let best_prefix_len = A::prefix_len(best_entry.dst());
                prefix_len > best_prefix_len
                    || (prefix_len == best_prefix_len && entry.metric() < best_entry.metric())
            });

            if is_better {
                best = Some(entry);
            }
        }

        best.cloned()
    }
}
