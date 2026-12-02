// SPDX-License-Identifier: MPL-2.0

use core::ops::Range;

use crate::prelude::*;

#[derive(Default)]
pub(super) struct LockedRanges {
    ranges: Vec<Range<Vaddr>>,
}

impl LockedRanges {
    pub(super) const fn new() -> Self {
        Self { ranges: Vec::new() }
    }

    pub(super) fn bytes(&self) -> usize {
        self.ranges.iter().map(Range::len).sum()
    }

    pub(super) fn intersection_bytes(&self, range: &Range<Vaddr>) -> usize {
        self.ranges
            .iter()
            .map(|locked| locked.end.min(range.end).saturating_sub(locked.start.max(range.start)))
            .sum()
    }

    pub(super) fn contains(&self, addr: Vaddr) -> bool {
        self.ranges.iter().any(|range| range.contains(&addr))
    }

    pub(super) fn insert(&mut self, mut range: Range<Vaddr>) {
        if range.is_empty() {
            return;
        }
        let mut index = 0;
        while index < self.ranges.len() {
            let old = &self.ranges[index];
            if old.end < range.start {
                index += 1;
            } else if old.start > range.end {
                break;
            } else {
                let old = self.ranges.remove(index);
                range.start = range.start.min(old.start);
                range.end = range.end.max(old.end);
            }
        }
        self.ranges.insert(index, range);
    }

    pub(super) fn remove(&mut self, range: &Range<Vaddr>) {
        let mut result = Vec::new();
        for old in self.ranges.drain(..) {
            if old.end <= range.start || old.start >= range.end {
                result.push(old);
                continue;
            }
            if old.start < range.start {
                result.push(old.start..range.start);
            }
            if old.end > range.end {
                result.push(range.end..old.end);
            }
        }
        self.ranges = result;
    }

    pub(super) fn intersections(&self, range: &Range<Vaddr>) -> Vec<Range<Vaddr>> {
        self.ranges
            .iter()
            .filter_map(|old| {
                let overlap = old.start.max(range.start)..old.end.min(range.end);
                (!overlap.is_empty()).then_some(overlap)
            })
            .collect()
    }

    pub(super) fn clear(&mut self) {
        self.ranges.clear();
    }
}

#[cfg(ktest)]
mod test {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn locked_ranges_merge_split_and_account() {
        let mut ranges = LockedRanges::default();
        ranges.insert(10..30);
        ranges.insert(20..40);
        ranges.insert(40..50);
        assert_eq!(ranges.bytes(), 40);
        assert_eq!(ranges.intersection_bytes(&(25..60)), 25);
        ranges.remove(&(20..35));
        assert_eq!(ranges.bytes(), 25);
        assert_eq!(ranges.intersections(&(15..45)), vec![15..20, 35..45]);
        assert!(!ranges.contains(25));
        assert!(ranges.contains(35));
        ranges.clear();
        assert_eq!(ranges.bytes(), 0);
    }
}
