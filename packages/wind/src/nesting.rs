// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared stack budget for recursive parser and compiler walks. The wasm shadow stack and V8's
//! native stack are both about 1 MiB, so the budget stops well below them. Each stage charges its
//! shadow bytes since entry plus a fixed estimate for the unreadable native stack at every level.


use crate::error::{ErrorKind, JsError};

/// Estimated bytes of shadow plus native stack available to one parse or compile. Both Worker

/// Estimated native-stack bytes added for each recursive nesting level.
const LEVEL_COST: usize = 256;

const PROBE_INTERVAL: u32 = 8;


#[derive(Clone, Copy)]
struct Stage {
    base: usize,
    incoming: usize,
}

const NO_STAGE: Stage = Stage {
    base: 0,
    incoming: 0,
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
    level.saturating_add(room.min(PROBE_INTERVAL as usize) as u32)
}

/// Restores the previous stage state when the parse or compile returns.
pub(crate) struct StageGuard {
    previous_safe: u32,
    previous_stage: Stage,
}

impl Drop for StageGuard {
    fn drop(&mut self) {
    }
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
    let stage = Stage {
        base: probe,
        incoming,
    };
    StageGuard {
        previous_safe,
        previous_stage,
    }
}

/// Checks one parser depth level without changing the module depth counter.
pub(crate) fn check_level(level: u32) -> bool {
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
    if depth <= SAFE.get() {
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
    SAFE.set(safe_depth(estimate, depth));
    true
}

fn leave_depth() {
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
        // Each level charges at least LEVEL_COST, so probing cannot exceed the old budget.
        assert!(depth <= STACK_BUDGET / LEVEL_COST);
        drop(guards);
        drop(stage);
    }

            depth: 1,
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
    fn nested_stage_restores_outer_safe_depth() {
        let outer = start();
        let outer_safe = SAFE.get();
        let nested = start();
        let mut inner = Vec::new();
        while let Ok(guard) = guard() {
            inner.push(guard);
        }
        assert!(SAFE.get() != u32::MAX);
        drop(inner);
        drop(nested);
        assert_eq!(SAFE.get(), outer_safe);
        drop(outer);
        assert_eq!(SAFE.get(), u32::MAX);
    }
}
