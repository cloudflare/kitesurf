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
        if self.native_depth == 0 {
            self.stack_base = addr;
        } else {
            let needed = self
                .stack_weight
                .saturating_add(weight)
                .saturating_add(reserve);
            let estimate = self.stack_base.abs_diff(addr) + 512usize * (needed as usize);
            if estimate > crate::nesting::STACK_BUDGET {
                return false;
            }
        }
        self.native_depth = self.native_depth.saturating_add(1);
        self.stack_weight = self.stack_weight.saturating_add(weight);
        crate::nesting::set_anchor(self.stack_base, self.stack_weight);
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
        crate::nesting::set_anchor(self.stack_base, self.stack_weight);
    }

    /// Releases one stack guard previously accepted by `enter_stack_guard`.
    pub fn leave_stack_guard(&mut self, weight: u32) {
        self.native_depth = self.native_depth.saturating_sub(1);
        self.stack_weight = self.stack_weight.saturating_sub(weight);
        if self.native_depth == 0 {
            self.stack_base = 0;
            self.stack_weight = 0;
        }
        crate::nesting::set_anchor(self.stack_base, self.stack_weight);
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
