// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use wasm_bindgen::prelude::wasm_bindgen;

pub use hotpath_macros::measure;

const INITIAL_CAPACITY: usize = 4096;
const CAPACITY: usize = 65_536;

/// Allocator totals since startup: requests, requested bytes and bytes live now.
pub type AllocCounters = fn() -> [u64; 3];

/// What one function cost over all its calls. `total` counts only the outermost of nested calls
/// to the same function, so recursion is not counted twice. `own` excludes measured callees.
#[derive(Clone, Copy, Default)]
struct Totals {
    calls: u64,
    total_ns: u64,
    own_ns: u64,
    own_allocs: u64,
    own_bytes: u64,
    total_bytes: u64,
    /// Bytes still live when the outermost call returned.
    retained: i64,
}

#[derive(Default)]
struct Profile {
    counters: Option<AllocCounters>,
    /// Time, allocations and bytes of the measured callees of each open call.
    open: Vec<(&'static str, [u64; 3])>,
    totals: BTreeMap<&'static str, Totals>,
}

thread_local! {
    static SAMPLES: RefCell<Vec<(&'static str, u64)>> =
        RefCell::new(Vec::with_capacity(INITIAL_CAPACITY));
    static DROPPED: Cell<u64> = const { Cell::new(0) };
    static PROFILE: RefCell<Profile> = RefCell::default();
}

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = performance, js_name = now)]
    fn performance_now() -> f64;
}

pub struct Location {
    pub file: &'static str,
    pub line: u32,
    pub column: u32,
}

pub fn register_location(_name: &'static str, _location: &'static Location) {}

pub fn drain() -> String {
    SAMPLES.with_borrow_mut(|samples| {
        let json = serde_json::json!({ "samples": samples, "dropped": DROPPED.replace(0) });
        samples.clear();
        json.to_string()
    })
}

/// Start aggregating every measured call, with allocations read from `counters`.
pub fn start_totals(counters: AllocCounters) {
    PROFILE.with_borrow_mut(|profile| {
        *profile = Profile {
            counters: Some(counters),
            ..Profile::default()
        };
    });
}

/// The totals per function since `start_totals`, which also ends the aggregation.
pub fn take_totals() -> String {
    let rows = PROFILE.take().totals.into_iter().map(|(name, t)| {
        serde_json::json!({
            "name": name, "calls": t.calls, "totalNs": t.total_ns, "ownNs": t.own_ns,
            "ownAllocs": t.own_allocs, "ownBytes": t.own_bytes, "totalBytes": t.total_bytes,
            "retained": t.retained,
        })
    });
    serde_json::Value::from_iter(rows).to_string()
}

/// Open a call and return the allocator totals at its start.
fn enter(name: &'static str) -> Option<[u64; 3]> {
    PROFILE.with_borrow_mut(|profile| {
        let counters = profile.counters?;
        profile.open.push((name, [0; 3]));
        Some(counters())
    })
}

fn leave(name: &'static str, elapsed_ns: u64, start: [u64; 3]) {
    PROFILE.with_borrow_mut(|profile| {
        let (Some(counters), Some((_, inner))) = (profile.counters, profile.open.pop()) else {
            return;
        };
        let end = counters();
        let spent = [elapsed_ns, end[0] - start[0], end[1] - start[1]];
        if let Some((_, callees)) = profile.open.last_mut() {
            for (sum, value) in callees.iter_mut().zip(spent) {
                *sum += value;
            }
        }
        let outermost = !profile.open.iter().any(|(open, _)| *open == name);
        let totals = profile.totals.entry(name).or_default();
        totals.calls += 1;
        totals.own_ns += spent[0].saturating_sub(inner[0]);
        totals.own_allocs += spent[1].saturating_sub(inner[1]);
        totals.own_bytes += spent[2].saturating_sub(inner[2]);
        if outermost {
            totals.total_ns += spent[0];
            totals.total_bytes += spent[2];
            totals.retained += end[2] as i64 - start[2] as i64;
        }
    });
}

fn record(name: &'static str, elapsed_ns: u64) {
    SAMPLES.with_borrow_mut(|samples| {
        if samples.len() < CAPACITY {
            samples.push((name, elapsed_ns));
        } else {
            DROPPED.set(DROPPED.get() + 1);
        }
    });
}

// The paths hotpath-macros 0.34 expands a sync `#[measure]` to; async fns and
// `log`/`future` expand to items this crate lacks, so they fail to compile.
pub mod functions {
    pub struct MeasurementGuardSync {
        name: &'static str,
        start: f64,
        allocs: Option<[u64; 3]>,
    }

    impl Drop for MeasurementGuardSync {
        fn drop(&mut self) {
            let elapsed_ms = super::performance_now() - self.start;
            let elapsed_ns = (elapsed_ms * 1e6) as u64;
            match self.allocs {
                Some(start) => super::leave(self.name, elapsed_ns, start),
                None => super::record(self.name, elapsed_ns),
            }
        }
    }

    pub fn build_measurement_guard_sync(
        name: &'static str,
        _wrapper: bool,
    ) -> MeasurementGuardSync {
        MeasurementGuardSync {
            name,
            allocs: super::enter(name),
            start: super::performance_now(),
        }
    }

    pub fn function_name(site_type_name: &'static str, _is_async: bool) -> &'static str {
        site_type_name
            .strip_suffix("::__hotpath_site")
            .unwrap_or(site_type_name)
    }

    pub fn register_function_label(_label: &'static str, _symbol: Option<&'static str>) {}
}
