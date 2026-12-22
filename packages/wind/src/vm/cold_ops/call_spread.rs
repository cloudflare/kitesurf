// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Spread and holder-array calls.

use super::super::{ExtOutcome, iter};
use super::{ExtArgs, error_outcome, holder_array_values, read_reg, set_dest};
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;

pub(super) fn call_spread(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    construct: bool,
    instr_pc: u32,
) -> ExtOutcome {
    let callee = read_reg(vm, base, args.reg0());
    let receiver = if construct {
        Value::UNDEFINED
    } else {
        read_reg(vm, base, args.reg0().saturating_add(1))
    };
    let flattened = if args.b2() == 1 {
        let holder = read_reg(vm, base, args.b0());
        holder_array_values(vm, holder)
    } else {
        match iter::spread_arguments(vm, host, base, args.b0(), args.b1()) {
            Ok(values) => values,
            Err(error) => return error_outcome(vm, instr_pc, error),
        }
    };
    let result = if construct {
        super::super::call::construct_value(vm, host, callee, &flattened)
    } else {
        vm.call_value(callee, receiver, &flattened, host)
    };
    match result {
        Ok(value) => {
            set_dest(vm, base + usize::from(args.reg0()), value);
            ExtOutcome::Continue
        }
        Err(error) => error_outcome(vm, instr_pc, error),
    }
}
