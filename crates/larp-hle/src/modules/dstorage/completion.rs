//! Running-read and status-error bookkeeping. Running order is numeric
//! submission order, even when workers finish out of order.
//! Adapted from larpcity/larp PR #759 (`a04913a3`, GPL-3.0-or-later).
use std::collections::{BTreeMap, VecDeque};

type Address = Option<(usize, usize)>;

/// A lane's running reads. Starts normally append in order, and completion
/// can remove any sequence. Keeps a small `VecDeque` warm across empty
/// intervals instead of allocating and freeing `BTreeMap` nodes on every burst.
#[derive(Default)]
pub(super) struct RunningReads {
    entries: VecDeque<(u64, Address)>,
}

impl RunningReads {
    /// Record the destination of a started request, preserving numeric order.
    #[inline]
    pub fn start(&mut self, seq: u64, dest: Address) {
        if self.entries.back().is_none_or(|&(last, _)| last < seq) {
            self.entries.push_back((seq, dest));
        } else {
            match self.entries.binary_search_by_key(&seq, |&(s, _)| s) {
                Ok(at) => self.entries[at].1 = dest,
                Err(at) => self.entries.insert(at, (seq, dest)),
            }
        }
    }

    /// Remove only the exact running sequence, returning its original range.
    #[inline]
    pub fn finish(&mut self, seq: u64) -> Option<Address> {
        if self.entries.front().is_some_and(|&(first, _)| first == seq) {
            return self.entries.pop_front().map(|(_, dest)| dest);
        }
        if self.entries.back().is_some_and(|&(last, _)| last == seq) {
            return self.entries.pop_back().map(|(_, dest)| dest);
        }
        let at = self.entries.binary_search_by_key(&seq, |&(s, _)| s).ok()?;
        self.entries.remove(at).map(|(_, dest)| dest)
    }

    /// Earliest sequence still running, for status completion and close.
    #[inline]
    pub fn first(&self) -> Option<u64> {
        self.entries.front().map(|&(seq, _)| seq)
    }

    /// Number of running reads.
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there is no running read to wait for.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterate destination ranges of running reads (for `in_flight` checks).
    #[inline]
    pub fn values(&self) -> impl Iterator<Item = &Address> {
        self.entries.iter().map(|(_, dest)| dest)
    }

    /// Whether `seq` is currently running.
    #[cfg(test)]
    #[inline]
    pub fn contains_key(&self, seq: &u64) -> bool {
        self.entries.binary_search_by_key(seq, |&(s, _)| s).is_ok()
    }
}

/// Consume failures strictly before `status_seq`, returning the earliest failure.
/// The common empty / no-earlier case avoids splitting the `BTreeMap`.
#[inline]
pub(super) fn take_first_failure_before<T>(
    failures: &mut BTreeMap<u64, T>,
    status_seq: u64,
) -> Option<T> {
    if failures
        .first_key_value()
        .is_none_or(|(&seq, _)| seq >= status_seq)
    {
        return None;
    }
    let later = failures.split_off(&status_seq);
    std::mem::replace(failures, later).into_values().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(seq: u64) -> Address {
        if seq % 3 == 0 {
            None
        } else {
            Some(((seq & 0x7fff) as usize * 16, 16))
        }
    }

    #[test]
    fn exact_numeric_order_duplicate_and_wrap_match_map() {
        let mut running = RunningReads::default();
        let mut old = BTreeMap::new();
        for (seq, dest) in [
            (u64::MAX - 1, Some((8, 16))),
            (u64::MAX, None),
            (0, Some((32, 16))),
            (1, Some((64, 16))),
            (u64::MAX, Some((96, 16))),
            (0, None),
        ] {
            running.start(seq, dest);
            old.insert(seq, dest);
            assert_eq!(running.len(), old.len());
            assert_eq!(running.first(), old.first_key_value().map(|(&s, _)| s));
        }
        for seq in [3, u64::MAX, 1, 0, u64::MAX - 1, 0] {
            assert_eq!(running.finish(seq), old.remove(&seq));
            assert_eq!(running.first(), old.first_key_value().map(|(&s, _)| s));
            assert_eq!(running.len(), old.len());
        }
        assert!(running.is_empty());
    }

    #[test]
    fn out_of_order_completions_keep_exact_address_and_first_sequence() {
        let mut running = RunningReads::default();
        let mut old = BTreeMap::new();
        let mut serial = 0u64;
        for width in [1usize, 2, 4, 8, 16, 32, 64] {
            for _ in 0..8 {
                let base = serial;
                for i in 0..width {
                    let seq = base + i as u64;
                    running.start(seq, range(seq));
                    old.insert(seq, range(seq));
                }
                serial += width as u64;
                for i in 0..width {
                    let seq = base + ((i * 5 + 3) % width) as u64;
                    assert_eq!(running.finish(seq), old.remove(&seq));
                    assert_eq!(running.first(), old.first_key_value().map(|(&s, _)| s));
                    assert_eq!(running.len(), old.len());
                }
                assert!(running.is_empty());
                assert!(old.is_empty());
            }
        }
    }

    #[test]
    fn idle_bursts_retain_allocation_without_retaining_entries() {
        let mut running = RunningReads::default();
        for i in 0..64 {
            running.start(i, range(i));
        }
        let capacity = running.entries.capacity();
        for i in 0..64 {
            assert_eq!(running.finish(i), Some(range(i)));
        }
        assert_eq!(running.entries.capacity(), capacity);
        for i in 64..128 {
            running.start(i, range(i));
        }
        assert_eq!(running.entries.capacity(), capacity);
        for i in 64..128 {
            assert_eq!(running.finish(i), Some(range(i)));
        }
        assert!(running.is_empty());
        assert_eq!(running.first(), None);
        assert!(running.finish(127).is_none());
    }

    #[test]
    fn status_error_drain_matches_split_off_and_keeps_later_failures() {
        let mut old = BTreeMap::from([(0, -8), (1, -3), (5, -1), (7, -4), (u64::MAX, -2)]);
        let mut next = old.clone();
        for seq in [0, 2, 2, 6, 6, 8, u64::MAX] {
            let later = old.split_off(&seq);
            let want = std::mem::replace(&mut old, later).into_values().next();
            assert_eq!(take_first_failure_before(&mut next, seq), want);
            assert_eq!(next, old);
        }
        assert_eq!(next, BTreeMap::from([(u64::MAX, -2)]));
    }
}
