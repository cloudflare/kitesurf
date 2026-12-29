// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared stack budget for recursive parser and compiler walks. The wasm shadow stack and V8's
//! native stack are both about 1 MiB, so the budget stops well below them. Each stage charges its
//! shadow bytes since entry plus a fixed estimate for the unreadable native stack at every level.

use std::cell::Cell;

use crate::error::{ErrorKind, JsError};

/// Estimated bytes of shadow plus native stack available to one parse or compile. Both Worker
/// stacks are about 1 MiB, native threads have 2 MiB, and Miri's addresses tell no depth at all.
pub(crate) const STACK_BUDGET: usize = if cfg!(miri) {
    usize::MAX / 2
} else if cfg!(target_arch = "wasm32") {
    660 * 1024
} else {
    1536 * 1024
};

/// Estimated native-stack bytes added for each recursive nesting level.
const LEVEL_COST: usize = 256;

/// Upper bound on shadow plus native bytes one unprobed nesting level can consume
/// (`compile_block_body` uses 4.72 KiB and nested function compilation ~6.13 KiB on wasm32).
const UNPROBED_LEVEL_BYTES: usize = 8 * 1024;

/// Maximum levels skipped between real stack probes while well below the stack budget.
/// Near the limit `safe_depth` tapers the interval down to 0 so every level probes.
const PROBE_INTERVAL: u32 = 8;

/// Budget compared against on a real probe, keeping one worst-case frame below `STACK_BUDGET`
/// so the prologue that runs before the next probe cannot cross the stack budget.
const BUDGET: usize = STACK_BUDGET - UNPROBED_LEVEL_BYTES;

#[derive(Clone, Copy)]
struct Stage {
    base: usize,
    incoming: usize,
    initial_safe: u32,
}

const NO_STAGE: Stage = Stage {
    base: 0,
    incoming: 0,
    initial_safe: u32::MAX,
};

#[derive(Clone, Copy)]
struct Anchor {
    addr: usize,
    weight: usize,
    depth: u32,
}

const NO_ANCHOR: Anchor = Anchor {
    addr: 0,
    weight: 0,
    depth: 0,
};

// Keeps hot depth and floor counters in standalone cells so `guard()` avoids
// copying the full `Stage` struct on every recursive entry and exit.
thread_local! {
    /// Highest depth known to be inside the budget; `u32::MAX` when no stage is active.
    static SAFE: Cell<u32> = const { Cell::new(u32::MAX) };
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    static FLOOR: Cell<u32> = const { Cell::new(u32::MAX) };
    static STAGE: Cell<Stage> = const { Cell::new(NO_STAGE) };
    static ANCHOR: Cell<Anchor> = const { Cell::new(NO_ANCHOR) };
}
#[inline(always)]
fn probe_addr() -> usize {
    let probe = 0u8;
    core::hint::black_box(&probe as *const u8 as usize)
}

fn safe_depth(estimate: usize, level: u32) -> u32 {
    if estimate > BUDGET {
        return level;
    }
    // Each skipped level plus the next probing frame may consume up to UNPROBED_LEVEL_BYTES,
    // so dividing (BUDGET - estimate) guarantees estimate + (room + 1) * 8 KiB <= STACK_BUDGET.
    let room = (BUDGET - estimate) / UNPROBED_LEVEL_BYTES;
    level.saturating_add(room.min(PROBE_INTERVAL as usize) as u32)
}

fn stage_floor(incoming: usize) -> u32 {
    if incoming > BUDGET {
        return 0;
    }
    ((BUDGET - incoming) / UNPROBED_LEVEL_BYTES) as u32
}

/// Restores the previous stage state when the parse or compile returns.
pub(crate) struct StageGuard {
    previous_safe: u32,
    previous_depth: u32,
    previous_floor: u32,
    previous_stage: Stage,
}

impl Drop for StageGuard {
    fn drop(&mut self) {
        SAFE.set(self.previous_safe);
        DEPTH.set(self.previous_depth);
        FLOOR.set(self.previous_floor);
        STAGE.set(self.previous_stage);
    }
}

// Checks the thread-wide stack budget and pushes one anchor entry in a single
// thread-local read-modify-write so guarded native entries avoid double lookups.
pub(crate) fn try_push_anchor(
    addr: usize,
    stack_base: usize,
    native_depth: u32,
    stack_weight: u32,
    weight: u32,
    reserve: u32,
) -> Option<usize> {
    let current = ANCHOR.get();
    let (anchor_base, incoming_bytes) = if current.depth == 0 {
        (addr, 0)
    } else {
        let base = if current.addr == 0 {
            addr
        } else {
            current.addr
        };
        (base, current.weight)
    };
    let needed_bytes = 512usize.saturating_mul(weight.saturating_add(reserve) as usize);
    let next_base = if native_depth == 0 {
        if incoming_bytes > 0 {
            let total = anchor_base
                .abs_diff(addr)
                .saturating_add(incoming_bytes)
                .saturating_add(needed_bytes);
            if total > STACK_BUDGET {
                return None;
            }
        }
        addr
    } else {
        let needed = stack_weight.saturating_add(weight).saturating_add(reserve);
        let self_estimate = stack_base
            .abs_diff(addr)
            .saturating_add(512usize.saturating_mul(needed as usize));
        let total_estimate = anchor_base
            .abs_diff(addr)
            .saturating_add(incoming_bytes)
            .saturating_add(needed_bytes);
        if self_estimate.max(total_estimate) > STACK_BUDGET {
            return None;
        }
        stack_base
    };
    let delta = 512usize.saturating_mul(weight as usize);
    let next_addr = if current.depth == 0 || current.addr == 0 || next_base > current.addr {
        next_base
    } else {
        current.addr
    };
    ANCHOR.set(Anchor {
        addr: next_addr,
        weight: current.weight.saturating_add(delta),
        depth: current.depth.saturating_add(1),
    });
    Some(next_base)
}

/// Pushes one guarded stack entry onto the thread-wide anchor, accumulating weight across realms.
pub(crate) fn push_anchor(addr: usize, weight_delta: u32) {
    let delta = 512usize.saturating_mul(weight_delta as usize);
    ANCHOR.with(|cell| {
        let current = cell.get();
        let next_addr = if current.depth == 0 || current.addr == 0 || addr > current.addr {
            addr
        } else {
            current.addr
        };
        cell.set(Anchor {
            addr: next_addr,
            weight: current.weight.saturating_add(delta),
            depth: current.depth.saturating_add(1),
        });
    });
}

/// Pops one guarded stack entry from the thread-wide anchor without clobbering outer realms.
pub(crate) fn pop_anchor(weight_delta: u32) {
    let delta = 512usize.saturating_mul(weight_delta as usize);
    ANCHOR.with(|cell| {
        let current = cell.get();
        let depth = current.depth.saturating_sub(1);
        if depth == 0 {
            cell.set(NO_ANCHOR);
        } else {
            cell.set(Anchor {
                addr: current.addr,
                weight: current.weight.saturating_sub(delta),
                depth,
            });
        }
    });
}

/// Adds `weight_delta` units to the active thread-wide anchor without changing its depth.
pub(crate) fn add_anchor_weight(weight_delta: u32) {
    let delta = 512usize.saturating_mul(weight_delta as usize);
    ANCHOR.with(|cell| {
        let current = cell.get();
        if current.depth == 0 {
            return;
        }
        cell.set(Anchor {
            weight: current.weight.saturating_add(delta),
            ..current
        });
    });
}

/// Removes `weight_delta` units added by `add_anchor_weight`.
pub(crate) fn remove_anchor_weight(weight_delta: u32) {
    let delta = 512usize.saturating_mul(weight_delta as usize);
    ANCHOR.with(|cell| {
        let current = cell.get();
        if current.depth == 0 {
            return;
        }
        cell.set(Anchor {
            weight: current.weight.saturating_sub(delta),
            ..current
        });
    });
}

/// Returns `(base_addr, cumulative_weight_bytes)` for the active thread-wide stack anchor.
#[cfg(test)]
pub(crate) fn active_anchor(fallback_addr: usize) -> (usize, usize) {
    ANCHOR.with(|cell| {
        let current = cell.get();
        if current.depth == 0 {
            (fallback_addr, 0)
        } else {
            let addr = if current.addr == 0 {
                fallback_addr
            } else {
                current.addr
            };
            (addr, current.weight)
        }
    })
}

/// Starts a stack budget for one parse or compile stage.
pub(crate) fn start() -> StageGuard {
    let probe = probe_addr();
    let (anchor, weight) = ANCHOR.with(|cell| {
        let current = cell.get();
        if current.addr == 0 || probe > current.addr {
            cell.set(Anchor {
                addr: probe,
                weight: current.weight,
                depth: current.depth,
            });
            (probe, current.weight)
        } else {
            (current.addr, current.weight)
        }
    });
    let incoming = anchor.saturating_sub(probe).saturating_add(weight);
    let floor = stage_floor(incoming);
    let initial_safe = floor.min(PROBE_INTERVAL);
    let stage = Stage {
        base: probe,
        incoming,
        initial_safe,
    };
    let previous_safe = SAFE.replace(floor);
    let previous_depth = DEPTH.replace(0);
    let previous_floor = FLOOR.replace(floor);
    let previous_stage = STAGE.replace(stage);
    StageGuard {
        previous_safe,
        previous_depth,
        previous_floor,
        previous_stage,
    }
}

#[inline]
pub(crate) fn safe_limit() -> u32 {
    SAFE.get()
}

#[inline]
pub(crate) fn stage_floor_limit() -> u32 {
    FLOOR.get()
}

#[inline]
pub(crate) fn stage_initial_safe() -> u32 {
    STAGE.get().initial_safe
}

/// Lowers the cached safe depth so unwinding from a light path cannot skip probes on a heavy one.
/// Up to `floor` levels fit at 8 KiB each inside `BUDGET`; above it at most 8 stay unprobed.
#[inline]
pub(crate) fn clamp_safe(limit: u32) {
    if SAFE.get() > limit {
        SAFE.set(limit);
    }
}

/// Checks one parser depth level without changing the module depth counter.
#[inline]
pub(crate) fn check_level(level: u32) -> bool {
    if level == 0 || level <= SAFE.get() {
        return true;
    }
    check_level_slow(level)
}

#[cold]
#[inline(never)]
pub(crate) fn check_level_slow(level: u32) -> bool {
    let probe = probe_addr();
    let stage = STAGE.get();
    let estimate = stage
        .incoming
        .saturating_add(stage.base.abs_diff(probe))
        .saturating_add(LEVEL_COST.saturating_mul(level as usize));
    if estimate > BUDGET {
        return false;
    }
    SAFE.set(safe_depth(estimate, level));
    true
}

#[inline(always)]
fn enter_depth() -> bool {
    let depth = DEPTH.get().saturating_add(1);
    if depth <= SAFE.get() {
        DEPTH.set(depth);
        return true;
    }
    enter_depth_slow(depth)
}

#[cold]
#[inline(never)]
fn enter_depth_slow(depth: u32) -> bool {
    let probe = probe_addr();
    let stage = STAGE.get();
    let estimate = stage
        .incoming
        .saturating_add(stage.base.abs_diff(probe))
        .saturating_add(LEVEL_COST.saturating_mul(depth as usize));
    if estimate > BUDGET {
        return false;
    }
    DEPTH.set(depth);
    SAFE.set(safe_depth(estimate, depth));
    true
}

#[cold]
#[inline(never)]
fn clamp_leave_safe(depth: u32, floor: u32) {
    let cap = floor.max(depth.saturating_add(STAGE.get().initial_safe));
    if SAFE.get() > cap {
        SAFE.set(cap);
    }
}

#[inline(always)]
fn leave_depth() {
    let depth = DEPTH.get();
    if depth > 0 {
        let next = depth - 1;
        DEPTH.set(next);
        let floor = FLOOR.get();
        if SAFE.get() > floor {
            clamp_leave_safe(next, floor);
        }
    }
}

/// Holds one recursive nesting level until dropped.
pub(crate) struct NestingGuard;

impl Drop for NestingGuard {
    #[inline(always)]
    fn drop(&mut self) {
        leave_depth();
    }
}

/// Enters one recursive level, returning `Err` when the stack budget is exhausted.
#[inline]
pub(crate) fn guard() -> Result<NestingGuard, JsError> {
    if enter_depth() {
        Ok(NestingGuard)
    } else {
        Err(limit_error())
    }
}

/// The error kind reported when a recursive walk reaches the stack budget.
pub(crate) fn limit_error_kind() -> ErrorKind {
    if ANCHOR.get().weight > 0 {
        ErrorKind::RangeError
    } else {
        ErrorKind::SyntaxError
    }
}

/// The error reported when a recursive walk reaches the stack budget.
#[cold]
#[inline(never)]
pub(crate) fn limit_error() -> JsError {
    JsError::new(limit_error_kind(), "Maximum parser nesting depth exceeded")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_stops_recursive_walk_and_resets() {
        let _stage = start();
        let mut guards = Vec::new();
        loop {
            match guard() {
                Ok(guard) => guards.push(guard),
                Err(error) => {
                    assert_eq!(error.message, "Maximum parser nesting depth exceeded");
                    break;
                }
            }
        }
        assert!(!guards.is_empty());
        guards.clear();
        assert!(guard().is_ok());
    }

    #[test]
    fn probed_limit_stays_within_the_old_budget() {
        let stage = start();
        let mut guards = Vec::new();
        while let Ok(guard) = guard() {
            guards.push(guard);
        }
        let depth = guards.len();
        assert!(depth > 0);
        // Each level charges at least LEVEL_COST, so probing cannot exceed the old budget.
        assert!(depth <= STACK_BUDGET / LEVEL_COST);
        drop(guards);
        drop(stage);
    }

    #[test]
    fn safe_depth_caps_unprobed_steps_at_worst_case_frame_size() {
        assert_eq!(safe_depth(0, 0), PROBE_INTERVAL);
        let normal = BUDGET - (PROBE_INTERVAL as usize) * UNPROBED_LEVEL_BYTES;
        assert_eq!(safe_depth(normal, 10), 10 + PROBE_INTERVAL);
        assert_eq!(safe_depth(BUDGET - 4 * 1024, 100), 100);
        assert_eq!(safe_depth(BUDGET + 1, 100), 100);
        let estimates = (0..=BUDGET).step_by(1024).chain(std::iter::once(BUDGET));
        for estimate in estimates {
            let granted = (safe_depth(estimate, 100) - 100) as usize;
            let total = estimate + (granted + 1) * UNPROBED_LEVEL_BYTES;
            assert!(total <= STACK_BUDGET, "estimate {estimate}: {total}");
        }
    }

    #[test]
    fn high_incoming_stack_tapers_initial_safe_depth() {
        let previous = ANCHOR.with(Cell::get);
        let anchor = Anchor {
            addr: probe_addr(),
            weight: BUDGET - 12 * 1024,
            depth: 1,
        };
        ANCHOR.with(|cell| cell.set(anchor));
        let stage = start();
        let safe = SAFE.get();
        drop(stage);
        ANCHOR.with(|cell| cell.set(previous));
        assert!(safe <= 1);
    }

    #[test]
    fn nested_anchor_pop_preserves_outer_realm_weight() {
        let previous = ANCHOR.with(Cell::get);
        ANCHOR.with(|cell| cell.set(NO_ANCHOR));
        let outer_addr = probe_addr().saturating_add(4096);
        let inner_addr = probe_addr();
        push_anchor(outer_addr, 500);
        push_anchor(inner_addr, 1);
        assert_eq!(active_anchor(0), (outer_addr, 501 * 512));
        pop_anchor(1);
        assert_eq!(active_anchor(0), (outer_addr, 500 * 512));
        assert_eq!(limit_error_kind(), ErrorKind::RangeError);
        pop_anchor(500);
        assert_eq!(active_anchor(0), (0, 0));
        assert_eq!(limit_error_kind(), ErrorKind::SyntaxError);
        ANCHOR.with(|cell| cell.set(previous));
    }

    #[test]
    fn leave_depth_clamps_safe_after_unwinding() {
        let _stage = start();
        let base_safe = safe_limit();
        let mut guards = Vec::new();
        for _ in 0..base_safe as usize + 32 {
            guards.push(guard().expect("within budget"));
        }
        assert!(safe_limit() > base_safe);
        drop(guards);
        assert_eq!(safe_limit(), base_safe);
    }

    #[test]
    fn stage_floor_stays_within_stack_budget() {
        let incomings = (0..=BUDGET).step_by(1024).chain(std::iter::once(BUDGET));
        for incoming in incomings {
            let floor = stage_floor(incoming) as usize;
            let total = incoming + (floor + 1) * UNPROBED_LEVEL_BYTES;
            assert!(total <= STACK_BUDGET, "incoming {incoming}: {total}");
        }
        let over = (BUDGET + 1..=STACK_BUDGET)
            .step_by(1024)
            .chain(std::iter::once(STACK_BUDGET));
        for incoming in over {
            assert_eq!(stage_floor(incoming), 0, "incoming {incoming}");
        }
        assert_eq!(stage_floor(STACK_BUDGET + 1), 0);
    }

    #[test]
    fn nested_stage_restores_outer_safe_depth() {
        let outer = start();
        let outer_safe = SAFE.get();
        let nested = start();
        assert!(SAFE.get() <= outer_safe);
        let mut inner = Vec::new();
        while let Ok(guard) = guard() {
            inner.push(guard);
        }
        assert!(SAFE.get() != u32::MAX);
        drop(inner);
        drop(nested);
        assert_eq!(SAFE.get(), outer_safe);
        assert_eq!(DEPTH.get(), 0);
        drop(outer);
        assert_eq!(SAFE.get(), u32::MAX);
    }
}
