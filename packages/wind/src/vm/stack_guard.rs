// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Limits how deep native calls and calls into the host can nest. Each one charges the stack bytes
//! used so far plus a fixed estimate for the native stack, which cannot be measured.

use super::Vm;

/// Maximum nested native or Rust-entry calls before `RangeError`.
const MAX_NATIVE_DEPTH: u32 = 512;

/// RAII guard counting one nested native or Rust-entry call on a VM.
pub(crate) struct NativeCallGuard<'a> {
    pub(crate) vm: &'a mut Vm,
    weight: u32,
}

impl Vm {
    /// Reserves `weight` units of stack budget until the matching
    /// `leave_stack_guard` call. Returns false when the budget is exhausted.
    pub fn enter_stack_guard(&mut self, weight: u32) -> bool {
        self.enter_stack_guard_reserved(weight, 0)
    }

    /// Reserves `weight` units while keeping `reserve` units free for the callback that follows.
    pub fn enter_stack_guard_reserved(&mut self, weight: u32, reserve: u32) -> bool {
        if self.native_depth >= MAX_NATIVE_DEPTH {
            return false;
        }
        let probe = 0u8;
        let addr = core::hint::black_box(&probe as *const u8 as usize);
        let (anchor_base, incoming_bytes) = crate::nesting::active_anchor(addr);
        let needed_bytes = 512usize.saturating_mul(weight.saturating_add(reserve) as usize);
        if self.native_depth == 0 {
            if incoming_bytes > 0 {
                let total = anchor_base
                    .abs_diff(addr)
                    .saturating_add(incoming_bytes)
                    .saturating_add(needed_bytes);
                if total > crate::nesting::STACK_BUDGET {
                    return false;
                }
            }
            self.stack_base = addr;
        } else {
            let needed = self
                .stack_weight
                .saturating_add(weight)
                .saturating_add(reserve);
            let self_estimate = self
                .stack_base
                .abs_diff(addr)
                .saturating_add(512usize.saturating_mul(needed as usize));
            let total_estimate = anchor_base
                .abs_diff(addr)
                .saturating_add(incoming_bytes)
                .saturating_add(512usize.saturating_mul(weight.saturating_add(reserve) as usize));
            if self_estimate.max(total_estimate) > crate::nesting::STACK_BUDGET {
                return false;
            }
        }
        self.native_depth = self.native_depth.saturating_add(1);
        self.stack_weight = self.stack_weight.saturating_add(weight);
        crate::nesting::push_anchor(self.stack_base, weight);
        true
    }

    /// Reserves `weight` units without refusing, for host calls that cannot report an error.
    pub fn enter_stack_guard_unchecked(&mut self, weight: u32) {
        if self.native_depth == 0 {
            let probe = 0u8;
            self.stack_base = core::hint::black_box(&probe as *const u8 as usize);
        }
        self.native_depth = self.native_depth.saturating_add(1);
        self.stack_weight = self.stack_weight.saturating_add(weight);
        crate::nesting::push_anchor(self.stack_base, weight);
    }

    /// Whether no JS frame and no native call is active, so no Rust local holds an atom.
    #[inline]
    pub(crate) fn no_call_active(&self) -> bool {
        self.frames.is_empty() && self.native_depth == 0
    }

    /// Releases one stack guard previously accepted by `enter_stack_guard`.
    pub fn leave_stack_guard(&mut self, weight: u32) {
        if self.native_depth == 0 {
            return;
        }
        let released = if self.native_depth == 1 {
            self.stack_weight
        } else {
            weight.min(self.stack_weight)
        };
        self.native_depth -= 1;
        self.stack_weight -= released;
        if self.native_depth == 0 {
            self.stack_base = 0;
        }
        crate::nesting::pop_anchor(released);
    }
}

/// RAII guard adding `weight` units to a VM's stack budget for a region that runs page code.
/// The frames charged inside that region keep their own price; this only pays for the fixed
/// native frames the region itself adds, with no extra `MAX_NATIVE_DEPTH` level.
pub(crate) struct StackWeightGuard<'a> {
    pub(crate) vm: &'a mut Vm,
    weight: u32,
}

impl<'a> StackWeightGuard<'a> {
    pub(crate) fn enter(vm: &'a mut Vm, weight: u32) -> Self {
        vm.stack_weight = vm.stack_weight.saturating_add(weight);
        crate::nesting::add_anchor_weight(weight);
        Self { vm, weight }
    }
}

impl Drop for StackWeightGuard<'_> {
    fn drop(&mut self) {
        let weight = self.weight.min(self.vm.stack_weight);
        self.vm.stack_weight -= weight;
        crate::nesting::remove_anchor_weight(weight);
    }
}

impl<'a> NativeCallGuard<'a> {
    pub(crate) fn enter(vm: &'a mut Vm) -> Option<Self> {
        Self::enter_weighted(vm, 1)
    }

    pub(crate) fn enter_weighted(vm: &'a mut Vm, weight: u32) -> Option<Self> {
        if !vm.enter_stack_guard(weight) {
            return None;
        }
        Some(Self { vm, weight })
    }
}

impl Drop for NativeCallGuard<'_> {
    fn drop(&mut self) {
        self.vm.leave_stack_guard(self.weight);
    }
}
