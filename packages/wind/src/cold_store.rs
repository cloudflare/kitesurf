// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wave-agnostic memory governor shared by cold stores (Wind code and heap, Wave DOM/layout/text).
//! Stores report usage, age on a safepoint and reclaim bytes within a work budget.

use core::sync::atomic::{AtomicBool, Ordering};

/// Watermarks on committed Wasm memory, in bytes.
pub const SOFT_WATERMARK_BYTES: usize = 72 << 20;
pub const HIGH_WATERMARK_BYTES: usize = 88 << 20;
pub const HARD_WATERMARK_BYTES: usize = 100 << 20;

/// Bounds of the work charged against one safepoint, in bytes of processed cold data.
const MIN_WORK_BYTES: usize = 64 << 10;
const MAX_WORK_BYTES: usize = 4 << 20;
/// Freezing pauses when thawed bytes exceed this fraction of frozen bytes.
const THRASH_THAW_NUMERATOR: usize = 1;
const THRASH_THAW_DENOMINATOR: usize = 2;
/// Epochs that freezing stays paused after the thaw ratio trips the guard.
const THRASH_PAUSE_EPOCHS: u32 = 8;

/// Bytes held by one cold store, split by how they can be released.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ColdUsage {
    pub live_bytes: usize,
    pub cold_bytes: usize,
    pub reclaimable_bytes: usize,
}

/// Bytes of cold data a safepoint may process before it has to stop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkBudget {
    pub max_bytes: usize,
    pub spent_bytes: usize,
}

impl WorkBudget {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            spent_bytes: 0,
        }
    }

    pub fn remaining(&self) -> usize {
        self.max_bytes.saturating_sub(self.spent_bytes)
    }

    /// Charges `bytes` and returns whether the budget allowed it.
    pub fn spend(&mut self, bytes: usize) -> bool {
        let Some(total) = self.spent_bytes.checked_add(bytes) else {
            return false;
        };
        if total > self.max_bytes {
            return false;
        }
        self.spent_bytes = total;
        true
    }
}

/// One store of cold data that the governor can age and reclaim from.
pub trait ColdStore {
    fn name(&self) -> &'static str;
    fn usage(&self) -> ColdUsage;
    fn age(&mut self, epoch: u32, budget: &mut WorkBudget);
    fn reclaim(&mut self, want: usize, budget: &mut WorkBudget) -> usize;
}

/// Watermark-driven governor over the cold stores of one isolate.
pub struct MemoryGovernor {
    soft: usize,
    #[cfg(test)]
    high: usize,
    #[cfg(test)]
    hard: usize,
    pressure: AtomicBool,
    epoch: u32,
    pause_until: u32,
    frozen_window: usize,
    thawed_window: usize,
    last_cold: usize,
    reclaimed_total: usize,
}

impl MemoryGovernor {
    pub fn new() -> Self {
        Self {
            soft: SOFT_WATERMARK_BYTES,
            #[cfg(test)]
            high: HIGH_WATERMARK_BYTES,
            #[cfg(test)]
            hard: HARD_WATERMARK_BYTES,
            pressure: AtomicBool::new(false),
            epoch: 0,
            pause_until: 0,
            frozen_window: 0,
            thawed_window: 0,
            last_cold: 0,
            reclaimed_total: 0,
        }
    }

    /// Marks pressure from an allocator hook. The next safepoint drains the flag.
    pub fn note_pressure(&self) {
        self.pressure.store(true, Ordering::Relaxed);
    }

    /// A handle that an allocator hook can hold to mark pressure.
    pub fn pressure_flag(&self) -> &AtomicBool {
        &self.pressure
    }

    pub fn pressure_pending(&self) -> bool {
        self.pressure.load(Ordering::Relaxed)
    }

    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    pub fn reclaimed_total(&self) -> usize {
        self.reclaimed_total
    }

    pub fn freezing_paused(&self) -> bool {
        self.pause_until != 0 && self.epoch < self.pause_until
    }

    /// Ages and reclaims cold stores at a safepoint. Returns the bytes reclaimed.
    pub fn run_safepoint(
        &mut self,
        committed_wasm_bytes: usize,
        stores: &mut [&mut dyn ColdStore],
    ) -> usize {
        let pressured = self.pressure.swap(false, Ordering::AcqRel);
        self.epoch = self.epoch.wrapping_add(1);
        let cold_now = cold_bytes(stores);
        self.observe_thaw(cold_now);
        let over_soft = committed_wasm_bytes >= self.soft;
        if (!pressured && !over_soft) || self.freezing_paused() {
            self.last_cold = cold_now;
            return 0;
        }
        let target = committed_wasm_bytes.saturating_sub(self.soft);
        if target == 0 {
            self.last_cold = cold_now;
            return 0;
        }
        let mut budget = WorkBudget::new(work_budget(committed_wasm_bytes));
        let epoch = self.epoch;
        for store in stores.iter_mut() {
            if budget.remaining() == 0 {
                break;
            }
            store.age(epoch, &mut budget);
        }
        let mut reclaimed = 0usize;
        for store in stores.iter_mut() {
            let want = target.saturating_sub(reclaimed).min(budget.remaining());
            if want == 0 {
                break;
            }
            let freed = store.reclaim(want, &mut budget);
            reclaimed = reclaimed.saturating_add(freed);
        }
        self.frozen_window = self.frozen_window / 2 + reclaimed;
        self.reclaimed_total = self.reclaimed_total.saturating_add(reclaimed);
        self.last_cold = cold_bytes(stores);
        reclaimed
    }

    /// Watches cold bytes that came back to live memory and pauses freezing when they thrash.
    fn observe_thaw(&mut self, cold_now: usize) {
        let thawed = self.last_cold.saturating_sub(cold_now);
        self.frozen_window /= 2;
        self.thawed_window = self.thawed_window / 2 + thawed;
        if self.frozen_window == 0 {
            return;
        }
        let thawed_scaled = self.thawed_window.saturating_mul(THRASH_THAW_DENOMINATOR);
        let frozen_scaled = self.frozen_window.saturating_mul(THRASH_THAW_NUMERATOR);
        if thawed_scaled > frozen_scaled {
            self.pause_until = self.epoch.saturating_add(THRASH_PAUSE_EPOCHS);
            self.frozen_window = 0;
            self.thawed_window = 0;
        }
    }
}

impl Default for MemoryGovernor {
    fn default() -> Self {
        Self::new()
    }
}

fn cold_bytes(stores: &[&mut dyn ColdStore]) -> usize {
    stores.iter().map(|store| store.usage().cold_bytes).sum()
}

fn work_budget(committed_wasm_bytes: usize) -> usize {
    (committed_wasm_bytes / 32).clamp(MIN_WORK_BYTES, MAX_WORK_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watermarks_are_ordered() {
        let governor = MemoryGovernor::new();
        assert!(governor.soft < governor.high);
        assert!(governor.high < governor.hard);
        assert_eq!(governor.soft, 72 << 20);
        assert_eq!(governor.hard, 100 << 20);
    }

    #[test]
    fn work_budget_bounds_spending() {
        let mut budget = WorkBudget::new(100);
        assert!(budget.spend(60));
        assert_eq!(budget.remaining(), 40);
        assert!(!budget.spend(41));
        assert_eq!(budget.spent_bytes, 60);
        assert!(budget.spend(40));
        assert_eq!(budget.remaining(), 0);
        assert!(!budget.spend(1));
    }

    struct FakeStore {
        usage: ColdUsage,
        freed_per_call: usize,
        calls: usize,
    }

    impl ColdStore for FakeStore {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn usage(&self) -> ColdUsage {
            self.usage
        }

        fn age(&mut self, _epoch: u32, _budget: &mut WorkBudget) {}

        fn reclaim(&mut self, want: usize, budget: &mut WorkBudget) -> usize {
            self.calls += 1;
            let freed = want.min(self.freed_per_call);
            budget.spend(freed);
            self.usage.cold_bytes = self.usage.cold_bytes.saturating_sub(freed);
            freed
        }
    }

    #[test]
    fn safepoint_drains_pressure_and_bounds_work() {
        let mut governor = MemoryGovernor::new();
        governor.note_pressure();
        assert!(governor.pressure_pending());
        let mut store = FakeStore {
            usage: ColdUsage {
                live_bytes: 0,
                cold_bytes: 0,
                reclaimable_bytes: 0,
            },
            freed_per_call: 1024,
            calls: 0,
        };
        let mut stores: [&mut dyn ColdStore; 1] = [&mut store];
        assert_eq!(governor.run_safepoint(16 << 20, &mut stores), 0);
        assert!(!governor.pressure_pending());
        assert_eq!(governor.epoch(), 1);
        assert_eq!(store.calls, 0);

        let mut greedy = FakeStore {
            usage: ColdUsage {
                live_bytes: 0,
                cold_bytes: 1 << 20,
                reclaimable_bytes: 1 << 20,
            },
            freed_per_call: 1 << 20,
            calls: 0,
        };
        let mut stores: [&mut dyn ColdStore; 1] = [&mut greedy];
        let freed = governor.run_safepoint(96 << 20, &mut stores);
        assert!(freed > 0);
        assert!(freed <= (96 << 20) >> 5);
        assert_eq!(greedy.calls, 1);
    }

    #[test]
    fn thrash_guard_pauses_freezing() {
        let mut governor = MemoryGovernor::new();
        let mut store = FakeStore {
            usage: ColdUsage {
                live_bytes: 0,
                cold_bytes: 1000,
                reclaimable_bytes: 1000,
            },
            freed_per_call: 500,
            calls: 0,
        };
        let committed = 80 << 20;
        {
            let mut stores: [&mut dyn ColdStore; 1] = [&mut store];
            assert_eq!(governor.run_safepoint(committed, &mut stores), 500);
        }
        assert_eq!(store.usage.cold_bytes, 500);
        // Restoring the frozen bytes makes the thaw ratio trip the guard.
        store.usage.cold_bytes = 0;
        {
            let mut stores: [&mut dyn ColdStore; 1] = [&mut store];
            assert_eq!(governor.run_safepoint(committed, &mut stores), 0);
        }
        assert!(governor.freezing_paused());
        let calls = store.calls;
        while governor.freezing_paused() {
            let mut stores: [&mut dyn ColdStore; 1] = [&mut store];
            let freed = governor.run_safepoint(committed, &mut stores);
            if governor.freezing_paused() {
                assert_eq!(freed, 0);
            }
        }
        assert_eq!(store.calls, calls + 1);
        let mut stores: [&mut dyn ColdStore; 1] = [&mut store];
        assert!(governor.run_safepoint(committed, &mut stores) > 0);
    }
}
