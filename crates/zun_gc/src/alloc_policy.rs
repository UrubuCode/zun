//! When a safepoint collects, and what it collects: the one collection policy
//! both execution tiers consult.
//!
//! It used to be two. The interpreter kept its own count-based budget
//! (`zun_interp::gc_policy`) and ran a full collection every eighth
//! collection, while the JIT allocation path used the nursery byte budget and
//! the compaction trigger in `lib.rs`. The same program therefore had
//! different pause behaviour depending on which tier allocated, and under
//! `ZUN_GC_STRESS` the two tiers did not even stress the same decisions, which
//! is an equivalence hazard: Tier 0 is the always-correct reference, so its
//! collection points must be the ones Tier 1 also takes.
//!
//! The policy decides *when*, never *what*: every arm of
//! [`SafepointCollection`] is an existing collection with unchanged semantics.

use super::Heap;
use std::sync::OnceLock;

/// Allocations a safepoint lets pass before collecting, before any adaptation.
///
/// `ZUN_GC_INTERVAL` overrides it, which is how the value is chosen rather
/// than guessed: a productive collection resets the budget to this number, so
/// in a workload whose objects all die it is the cadence, permanently.
fn gc_interval() -> u32 {
    static INTERVAL: OnceLock<u32> = OnceLock::new();
    *INTERVAL.get_or_init(|| {
        std::env::var("ZUN_GC_INTERVAL")
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(GC_INTERVAL)
    })
}

/// The default [`gc_interval`], chosen by sweeping it rather than by guessing.
///
/// It was 256, from before a dead young object was free to collect. Measured
/// across 256, 512, 1024, 2048, 4096, 16384 and 65536 (`bench/README.md`),
/// the allocation rows improve until about 1024 and then flatten, because the
/// nursery's *byte* budget takes over as the binding trigger -- peak RSS is
/// the same at 256 and at 65536. Past 1024 the only row that still moves is
/// `dynprops`, and it moves the wrong way: +15% at 2048.
const GC_INTERVAL: u32 = 1024;
/// The ceiling the interval doubles towards.
const MAX_GC_INTERVAL: u32 = 16 * 1024;
/// The allocation budget never drops below `live objects / LIVE_BUDGET_DIVISOR`.
const LIVE_BUDGET_DIVISOR: usize = 2;

/// Parses `ZUN_GC_STRESS`. Anything that is not a positive integer means "not
/// set": a typo must not turn into a budget of 0, which would collect on every
/// poll without the user having asked for it.
fn parse_stress(value: Option<&str>) -> Option<u32> {
    value?.trim().parse::<u32>().ok().filter(|&n| n > 0)
}

/// Read once per process: the budget is read on every allocation and loop
/// backedge.
fn stress() -> Option<u32> {
    static STRESS: OnceLock<Option<u32>> = OnceLock::new();
    *STRESS.get_or_init(|| parse_stress(std::env::var("ZUN_GC_STRESS").ok().as_deref()))
}

/// The budget a fresh heap starts with.
pub(crate) fn initial_gc_interval() -> u32 {
    initial_interval_with(stress())
}

fn initial_interval_with(stress: Option<u32>) -> u32 {
    stress.unwrap_or_else(gc_interval)
}

fn next_interval_with(
    stress: Option<u32>,
    current: u32,
    reclaimed: usize,
    young_before: usize,
    live_objects: usize,
) -> u32 {
    // A pinned budget must survive every collection: without this, one
    // unproductive collection doubles it and the mode stops stressing.
    if let Some(pinned) = stress {
        return pinned;
    }
    // Treat a collection that recovers less than a quarter of the nursery as
    // high-survival. This follows the generational budget rule: a nursery
    // whose survivors dominate should be given more allocation budget before
    // the next minor collection.
    let high_survival = young_before > 0 && reclaimed.saturating_mul(4) < young_before;
    let base = if reclaimed == 0 || high_survival {
        current.saturating_mul(2).min(MAX_GC_INTERVAL)
    } else {
        gc_interval()
    };
    // A collection marks the whole live heap, so its cost grows with the live
    // object count. Collecting every 256 allocations while tens of thousands of
    // objects are live made a program that merely holds data and allocates
    // temporaries spend nearly all its time in the collector. Scale the budget
    // with the live heap so the collector's work stays proportional to the
    // allocation it is paying for (the usual heap-growth factor).
    let live_budget = u32::try_from(live_objects / LIVE_BUDGET_DIVISOR).unwrap_or(u32::MAX);
    base.max(live_budget)
}

impl Heap {
    /// The allocations this safepoint lets pass before it collects.
    pub fn allocation_budget(&self) -> u32 {
        if self.gc_interval == 0 {
            // `Heap::default()` cannot run the environment lookup.
            return initial_gc_interval();
        }
        self.gc_interval
    }

    /// Whether a safepoint should collect now: either budget is spent, the
    /// count one or the nursery's byte one.
    ///
    /// Both tiers ask this. The count is the coarse fallback that catches an
    /// object whose nursery footprint understates its true cost (a large side
    /// table), and the nursery budget is the generational trigger.
    pub fn collection_due(&self) -> bool {
        self.allocations_since_collection() >= self.allocation_budget() as usize
            || self.nursery_collection_due()
    }

    /// Fold the outcome of a collection into the count budget: `reclaimed`
    /// objects were recovered from the `young_before` young objects the heap
    /// held when [`Heap::next_collection`] chose to collect.
    pub fn note_collection_outcome(&mut self, reclaimed: usize) {
        let (young, old) = self.generation_counts();
        self.gc_interval = next_interval_with(
            stress(),
            self.allocation_budget(),
            reclaimed,
            self.young_before_collection,
            young + old,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{initial_interval_with, next_interval_with, parse_stress};

    fn next_gc_interval(
        current: u32,
        reclaimed: usize,
        young_before: usize,
        live_objects: usize,
    ) -> u32 {
        next_interval_with(None, current, reclaimed, young_before, live_objects)
    }

    #[test]
    fn increases_budget_when_the_nursery_has_high_survival() {
        assert_eq!(next_gc_interval(256, 1, 16, 0), 512);
        assert_eq!(next_gc_interval(16 * 1024, 1, 16, 0), 16 * 1024);
    }

    #[test]
    fn resets_budget_when_collection_is_productive() {
        // The default, not a literal: this test is about the reset, and the
        // value it resets to is chosen by measurement elsewhere.
        assert_eq!(next_gc_interval(2048, 8, 16, 0), super::GC_INTERVAL);
    }

    #[test]
    fn scales_the_budget_with_the_live_heap() {
        assert_eq!(next_gc_interval(256, 8, 16, 100_000), 50_000);
    }

    #[test]
    fn stress_budget_does_not_grow_or_reset() {
        // Unproductive, high-survival and productive collections alike.
        assert_eq!(next_interval_with(Some(4), 4, 0, 16, 1_000_000), 4);
        assert_eq!(next_interval_with(Some(4), 4, 1, 16, 1_000_000), 4);
        assert_eq!(next_interval_with(Some(4), 4, 8, 16, 1_000_000), 4);
        assert_eq!(next_interval_with(Some(1), 1, 0, 0, 0), 1);
        let mut budget = 1;
        for _ in 0..32 {
            budget = next_interval_with(Some(1), budget, 0, 16, 0);
        }
        assert_eq!(budget, 1);
    }

    #[test]
    fn initial_budget_follows_the_stress_setting() {
        assert_eq!(initial_interval_with(None), super::GC_INTERVAL);
        assert_eq!(initial_interval_with(Some(1)), 1);
        assert_eq!(initial_interval_with(Some(16)), 16);
    }

    #[test]
    fn parses_only_positive_integers() {
        assert_eq!(parse_stress(Some("4")), Some(4));
        assert_eq!(parse_stress(Some(" 8 ")), Some(8));
        assert_eq!(parse_stress(Some("0")), None);
        assert_eq!(parse_stress(Some("abc")), None);
        assert_eq!(parse_stress(Some("-1")), None);
        assert_eq!(parse_stress(Some("")), None);
        assert_eq!(parse_stress(None), None);
    }

    #[test]
    fn a_fresh_heap_starts_at_the_configured_budget() {
        let heap = super::Heap::new();
        assert_eq!(heap.allocation_budget(), super::initial_gc_interval());
    }
}
