//! Time and context ids, given to the core rather than read by it.
//!
//! The core never reads the clock or a random source: the shell passes in a
//! [`Clock`], and context ids come from [`ContextIds`], which makes each id
//! from the time it is given and a stream fixed by its seed. The same seed
//! and the same times give the same ids, so a run can be replayed.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::Context;

/// Where time comes from.
pub trait Clock: Send + Sync {
    /// The wall-clock time, for timestamps.
    fn now(&self) -> DateTime<Utc>;
    /// Time since an arbitrary start, never going back, for measuring how
    /// long ago something happened.
    fn monotonic(&self) -> Duration;
}

/// A clock that moves only when told to, for tests and replays.
pub struct ManualClock {
    at: Mutex<(DateTime<Utc>, Duration)>,
}

impl ManualClock {
    pub fn new(start: DateTime<Utc>) -> Self {
        ManualClock { at: Mutex::new((start, Duration::ZERO)) }
    }

    /// Move both readings forward.
    pub fn advance(&self, by: Duration) {
        let mut at = self.at.lock().unwrap();
        at.0 += chrono::Duration::from_std(by).expect("a duration a test can advance by");
        at.1 += by;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        self.at.lock().unwrap().0
    }

    fn monotonic(&self) -> Duration {
        self.at.lock().unwrap().1
    }
}

/// Context ids: ULIDs whose time is the time given and whose 80 random bits
/// come from a stream fixed by the seed. Within one generator no two ids
/// are alike, whatever the times: the stream does not repeat in 2^64 ids.
pub struct ContextIds {
    seed: u64,
    next: AtomicU64,
}

/// SplitMix64's output step: a bijection on u64, so distinct inputs give
/// distinct outputs.
fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

impl ContextIds {
    /// The shell seeds it from its random source.
    pub fn new(seed: u64) -> Self {
        ContextIds { seed, next: AtomicU64::new(0) }
    }

    /// The next 128 bits of the stream, for the other random-looking ids
    /// the oracle makes (run ids, the MQTT client id). The low 64 bits are
    /// a bijection of a counter, so they never repeat; the high 64 vary
    /// with the seed.
    pub fn random(&self) -> u128 {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let low = mix(n.wrapping_add(self.seed));
        let high = mix(self.seed ^ n.rotate_left(32));
        ((high as u128) << 64) | low as u128
    }

    /// A new id, stamped with `now`: its 80 random bits keep the stream's
    /// low 64, so it is distinct from every other id this generator made.
    pub fn id(&self, now: DateTime<Utc>) -> String {
        let random = self.random() & ((1u128 << 80) - 1);
        let ms = u64::try_from(now.timestamp_millis()).unwrap_or(0);
        ulid::Ulid::from_parts(ms, random).to_string()
    }

    /// A context with a new id and no parent.
    pub fn context(&self, now: DateTime<Utc>, user_id: Option<String>) -> Context {
        Context { id: self.id(now), parent_id: None, user_id }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::HashSet;

    fn at(ms: i64) -> DateTime<Utc> {
        DateTime::from_timestamp_millis(ms).unwrap()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(500))]

        /// Ids are distinct whatever the times, carry the time given, and
        /// the same seed and times give the same ids.
        #[test]
        fn context_ids_are_distinct_stamped_and_replayable(
            seed in any::<u64>(),
            times in proptest::collection::vec(0i64..=281_474_976_710_655, 1..200),
        ) {
            let ids = ContextIds::new(seed);
            let again = ContextIds::new(seed);
            let mut seen = HashSet::new();
            for &t in &times {
                let id = ids.id(at(t));
                prop_assert_eq!(&id, &again.id(at(t)));
                let parsed = ulid::Ulid::from_string(&id).unwrap();
                prop_assert_eq!(parsed.timestamp_ms(), t as u64);
                prop_assert!(seen.insert(id));
            }
        }
    }

    #[test]
    fn different_seeds_give_different_ids() {
        let (a, b) = (ContextIds::new(1), ContextIds::new(2));
        assert_ne!(a.id(at(0)), b.id(at(0)));
    }

    #[test]
    fn a_manual_clock_moves_only_when_told() {
        let c = ManualClock::new(at(1_000));
        assert_eq!((c.now(), c.monotonic()), (at(1_000), Duration::ZERO));
        c.advance(Duration::from_millis(1_500));
        assert_eq!((c.now(), c.monotonic()), (at(2_500), Duration::from_millis(1_500)));
    }
}
