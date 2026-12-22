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

#[derive(Clone, Copy)]
struct State {
    active: bool,
    base: usize,
    incoming: usize,
    depth: u32,
}

const INACTIVE: State = State {
    active: false,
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
    static STATE: Cell<State> = const { Cell::new(INACTIVE) };
    static ANCHOR: Cell<Anchor> = const { Cell::new(NO_ANCHOR) };
}

#[inline(always)]
fn probe_addr() -> usize {
    let probe = 0u8;
    core::hint::black_box(&probe as *const u8 as usize)
}

/// Restores the previous stage state when the parse or compile returns.
pub(crate) struct StageGuard {
    previous: State,
}

impl Drop for StageGuard {
    fn drop(&mut self) {
        STATE.with(|cell| cell.set(self.previous));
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
    let state = State {
        active: true,
        base: probe,
        incoming: anchor.saturating_sub(probe).saturating_add(weight),
        depth: 0,
    };
    let previous = STATE.with(|cell| cell.replace(state));
    StageGuard { previous }
}

/// Checks one parser depth level without changing the module depth counter.
pub(crate) fn check_level(level: u32) -> bool {
    if level == 0 {
        return true;
    }
    let probe = probe_addr();
    STATE.with(|cell| {
        let state = cell.get();
        if !state.active {
            return true;
        }
        let estimate = state
            .incoming
            .saturating_add(state.base.abs_diff(probe))
            .saturating_add(LEVEL_COST.saturating_mul(level as usize));
        estimate <= STACK_BUDGET
    })
}

fn enter_depth() -> bool {
    let probe = probe_addr();
    STATE.with(|cell| {
        let mut state = cell.get();
        if !state.active {
            return true;
        }
        let depth = state.depth.saturating_add(1);
        let estimate = state
            .incoming
            .saturating_add(state.base.abs_diff(probe))
            .saturating_add(LEVEL_COST.saturating_mul(depth as usize));
        if estimate > STACK_BUDGET {
            return false;
        }
        state.depth = depth;
        cell.set(state);
        true
    })
}

fn leave_depth() {
    STATE.with(|cell| {
        let mut state = cell.get();
        if state.active && state.depth > 0 {
            state.depth -= 1;
            cell.set(state);
        }
    });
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
}
