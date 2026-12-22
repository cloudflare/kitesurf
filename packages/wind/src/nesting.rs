// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared stack budget for recursive parser and compiler walks. The wasm shadow stack and V8's
//! native stack are both about 1 MiB, so the budget stops well below them. Each stage charges its
//! shadow bytes since entry plus a fixed estimate for the unreadable native stack at every level.

use std::cell::Cell;

use crate::error::{ErrorKind, JsError};

/// Estimated bytes of shadow plus native stack available to one parse or compile. Both Worker
/// stacks are about 1 MiB; native debug frames are larger and native threads have at least 2 MiB.
pub(crate) const STACK_BUDGET: usize = if cfg!(target_arch = "wasm32") {
    660 * 1024
} else {
    1536 * 1024
};

/// Estimated native-stack bytes added for each recursive nesting level.
const LEVEL_COST: usize = 256;

/// Levels entered between two real stack probes. A level may use more than `LEVEL_COST`, so the
/// effective budget reserves 1 KiB for each of the levels that can pass unprobed.
const PROBE_INTERVAL: u32 = 8;

/// Budget actually compared against, after reserving room for one probe interval.
const BUDGET: usize = STACK_BUDGET - (PROBE_INTERVAL as usize) * 1024;

#[derive(Clone, Copy)]
struct Stage {
    base: usize,
    incoming: usize,
    depth: u32,
}

const NO_STAGE: Stage = Stage {
    base: 0,
    incoming: 0,
    depth: 0,
};

#[derive(Clone, Copy)]
struct Anchor {
    addr: usize,
    weight: usize,
}

const NO_ANCHOR: Anchor = Anchor { addr: 0, weight: 0 };

thread_local! {
    /// Highest depth known to be inside the budget; `u32::MAX` when no stage is active.
    static SAFE: Cell<u32> = const { Cell::new(u32::MAX) };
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
    let room = (BUDGET - estimate) / LEVEL_COST;
    level.saturating_add(room.min(PROBE_INTERVAL as usize) as u32)
}

/// Restores the previous stage state when the parse or compile returns.
pub(crate) struct StageGuard {
    previous_safe: u32,
    previous_stage: Stage,
}

impl Drop for StageGuard {
    fn drop(&mut self) {
        SAFE.with(|cell| cell.set(self.previous_safe));
        STAGE.with(|cell| cell.set(self.previous_stage));
    }
}

/// Raises the stack anchor to an outer entry's base address and records the guarded stack weight.
pub(crate) fn set_anchor(addr: usize, weight: u32) {
    let weight = 512 * weight as usize;
    ANCHOR.with(|cell| {
        let current = cell.get();
        let addr = if current.addr == 0 || addr > current.addr {
            addr
        } else {
            current.addr
        };
        cell.set(Anchor { addr, weight });
    });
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
            });
            (probe, current.weight)
        } else {
            (current.addr, current.weight)
        }
    });
    let incoming = anchor.saturating_sub(probe).saturating_add(weight);
    let stage = Stage {
        base: probe,
        incoming,
        depth: 0,
    };
    let previous_safe = SAFE.with(|cell| cell.replace(safe_depth(incoming, 0)));
    let previous_stage = STAGE.with(|cell| cell.replace(stage));
    StageGuard {
        previous_safe,
        previous_stage,
    }
}

/// Checks one parser depth level without changing the module depth counter.
pub(crate) fn check_level(level: u32) -> bool {
    if level == 0 {
        return true;
    }
    if level <= SAFE.get() {
        return true;
    }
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

fn enter_depth() -> bool {
    let stage = STAGE.get();
    let depth = stage.depth.saturating_add(1);
    if depth <= SAFE.get() {
        STAGE.set(Stage { depth, ..stage });
        return true;
    }
    let probe = probe_addr();
    let estimate = stage
        .incoming
        .saturating_add(stage.base.abs_diff(probe))
        .saturating_add(LEVEL_COST.saturating_mul(depth as usize));
    if estimate > BUDGET {
        return false;
    }
    STAGE.set(Stage { depth, ..stage });
    SAFE.set(safe_depth(estimate, depth));
    true
}

fn leave_depth() {
    let stage = STAGE.get();
    if stage.depth > 0 {
        STAGE.set(Stage {
            depth: stage.depth - 1,
            ..stage
        });
    }
}

/// Holds one recursive nesting level until dropped.
pub(crate) struct NestingGuard;

impl Drop for NestingGuard {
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
    if ANCHOR.with(|cell| cell.get().weight) > 0 {
        ErrorKind::RangeError
    } else {
        ErrorKind::SyntaxError
    }
}

/// The error reported when a recursive walk reaches the stack budget.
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
        // Each level charges at least LEVEL_COST, so probing cannot accept more than the old budget.
        assert!(depth <= STACK_BUDGET / LEVEL_COST);
        drop(guards);
        drop(stage);
    }

    #[test]
    fn nested_stage_restores_outer_safe_depth() {
        let outer = start();
        let outer_safe = SAFE.get();
        let nested = start();
        assert_eq!(SAFE.get(), outer_safe);
        let mut inner = Vec::new();
        while let Ok(guard) = guard() {
            inner.push(guard);
        }
        assert!(SAFE.get() != u32::MAX);
        drop(inner);
        drop(nested);
        assert_eq!(SAFE.get(), outer_safe);
        assert_eq!(STAGE.get().depth, 0);
        drop(outer);
        assert_eq!(SAFE.get(), u32::MAX);
    }
}
