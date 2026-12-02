// SPDX-License-Identifier: MPL-2.0

pub(crate) struct SubmissionContexts<T, const N: usize>([Option<T>; N]);

impl<T, const N: usize> Default for SubmissionContexts<T, N> {
    fn default() -> Self {
        Self(core::array::from_fn(|_| None))
    }
}

impl<T, const N: usize> SubmissionContexts<T, N> {
    pub(crate) fn free_slots(&self, head: u16, tail: u16) -> usize {
        let used = if tail >= head {
            (tail - head) as usize
        } else {
            N - (head - tail) as usize
        };
        (N - 1 - used).min(self.0.iter().filter(|item| item.is_none()).count())
    }

    pub(crate) fn next_cid(&self, tail: u16) -> Option<u16> {
        let tail = tail as usize;
        (tail..N).chain(0..tail).find(|&cid| self.0[cid].is_none()).map(|cid| cid as u16)
    }

    pub(crate) fn insert(&mut self, cid: u16, value: T) {
        debug_assert!(self.0[cid as usize].is_none());
        self.0[cid as usize] = Some(value);
    }

    pub(crate) fn take(&mut self, cid: u16) -> Option<T> {
        self.0.get_mut(cid as usize)?.take()
    }
}

#[cfg(any(test, ktest))]
mod tests {
    #[cfg(ktest)]
    use ostd::prelude::ktest;

    use super::SubmissionContexts;

    #[cfg_attr(test, test)]
    #[cfg_attr(ktest, ktest)]
    fn reused_ring_slots_do_not_reuse_outstanding_cids() {
        let mut contexts = SubmissionContexts::<u8, 4>::default();
        for (tail, value) in [(0, 10), (1, 11), (2, 12)] {
            let cid = contexts.next_cid(tail).unwrap();
            contexts.insert(cid, value);
        }
        assert_eq!(contexts.take(1), Some(11));
        assert_eq!(contexts.free_slots(3, 3), 2);
        let cid = contexts.next_cid(3).unwrap();
        assert_eq!(cid, 3);
        contexts.insert(cid, 13);
        let cid = contexts.next_cid(0).unwrap();
        assert_eq!(cid, 1);
        contexts.insert(cid, 14);
        assert_eq!(contexts.free_slots(0, 0), 0);
        assert_eq!(contexts.next_cid(0), None);
        assert_eq!(contexts.take(0), Some(10));
        assert_eq!(contexts.free_slots(0, 0), 1);
        assert_eq!(contexts.free_slots(1, 0), 0);
        assert_eq!(contexts.take(1), Some(14));
        assert_eq!(contexts.take(2), Some(12));
        assert_eq!(contexts.take(3), Some(13));
    }
}
