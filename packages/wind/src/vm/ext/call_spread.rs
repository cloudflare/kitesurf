// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Spread and holder-array calls.

use super::super::call::{call_ic, construct_ic, copy_elements_to_regs};
use super::{ExtArgs, Step, holder_array_values, read_reg, set_dest};
use crate::host::HostHooks;
use crate::vm::Vm;

pub(super) fn call_spread(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    construct: bool,
    instr_pc: u32,
) -> Step {
    let flattened = if args.b2() == 1 {
        let holder = read_reg(vm, base, args.b0());
        holder_array_values(vm, holder)
    } else {
        iter::spread_arguments(vm, host, base, args.b0(), args.b1())?
    };
    call_flattened(vm, host, base, args, construct, &flattened, instr_pc)
            if len > 0
                && let Some(elements) = elements
            {
#[optimize(size)]
fn dense_len(kind: &ElementsKind) -> Option<u32> {
    let dense = match kind {
        ElementsKind::Sparse(_) => false,
        ElementsKind::PackedValues(data) => !data.iter().any(|item| item.is_empty()),
        _ => true,
    };
    dense.then(|| kind.len())
}

    Some((Some(elements), dense_len(kind)?))
    let flattened = flatten_window(vm, base, first, prefix, &spread);
    call_flattened(vm, host, base, args, construct, &flattened, instr_pc)
    let flattened = flatten_window(vm, base, first, prefix, &spread);
    call_flattened(vm, host, base, args, construct, &flattened, instr_pc)
}

/// Puts the arguments where a call without spread has them. The callee then runs in the current
/// loop, not in a nested one. Returns `None` when an instruction cannot count that many.
#[optimize(size)]
fn flatten_window(
    vm: &Vm,
    base: usize,
    first: usize,
    prefix: usize,
    spread: &[Value],
) -> Vec<Value> {
    flattened.extend_from_slice(spread);
    flattened
}

#[optimize(size)]
fn call_flattened(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    construct: bool,
    flattened: &[Value],
    instr_pc: u32,
) -> Step {
    if let Some(outcome) = call_in_window(vm, host, base, args, construct, flattened, instr_pc) {
        super::super::call::construct_value(vm, host, callee, flattened)
        vm.call_value(callee, receiver, flattened, host)
    Ok(ExtOutcome::Continue)
}
        let Some(len) = dense_len(kind) else {
        };
            if let Some(elements) = elements {
                copy_elements_to_regs(vm, elements, base + cursor, len as usize);
            }

    #[test]
    fn calls_past_the_u16_argument_limit_throw_on_slow_paths() {
        let rejected = "var big = Array(65536).fill(1), out = []; \
            function grab(f) { try { f(); out.push('none') } catch (e) { \
            out.push(e.name + '|' + e.message) } } \
            grab(function () { ((...a) => a.length)(...big) }); \
            grab(function () { (function () {}).apply(null, big) }); \
            grab(function () { Reflect.apply(function () {}, null, big) }); \
            grab(function () { new (function () {})(...big) }); \
            grab(function () { class A {} class B extends A { \
            constructor() { super(...big) } } new B() }); \
            grab(function () { (function () {}).bind(null, ...big)() }); \
            grab(function () { (function* () {})(...big) }); \
            grab(function () { (async function () {})(...big) }); \
            out.join('|')";
        let expected = ["RangeError|Maximum call stack size exceeded"; 8].join("|");
        assert_eq!(eval(rejected), expected);
        let accepted = "var ok = Array(65535).fill(1), out = []; \
            out.push(((...a) => a.length)(...ok)); \
            out.push((function () { return arguments.length }).apply(null, ok)); \
            out.push(Reflect.apply(function () { return arguments.length }, null, ok)); \
            out.push(new (function () { this.n = arguments.length })(...ok).n); \
            out.push((() => { class A { constructor() { this.n = arguments.length } } \
            class B extends A { constructor() { super(...ok) } } return new B().n })()); \
            out.push((function () { return arguments.length }).bind(null, ...ok)()); \
            out.push((function* () { return arguments.length })(...ok).next().value); \
            try { (async function () {})(...ok); out.push('ok') } catch (e) { out.push(e.name) } \
            out.push(Math.max(...Array(65536).fill(1))); out.join('|')";
        assert_eq!(
            eval(accepted),
            "65535|65535|65535|65535|65535|65535|65535|ok|1"
        );
    }
