// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Spread and holder-array calls.

use super::super::call::{call_ic, construct_ic};
use super::super::{ExtOutcome, iter};
use super::{ExtArgs, error_outcome, holder_array_values, read_reg, set_dest};
use crate::compiler::bytecode::SPREAD_REST_MODE;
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
    if args.b2() == SPREAD_REST_MODE {
        return call_spread_rest(vm, host, base, args, construct, instr_pc);
    }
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
    if let Some(outcome) = call_in_window(vm, host, base, args, construct, &flattened, instr_pc) {
        return outcome;
    }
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

fn call_spread_rest(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    construct: bool,
    instr_pc: u32,
) -> ExtOutcome {
    let Some(frame) = vm.frames.last().copied() else {
        return ExtOutcome::Unhandled;
    };
    let rest_obj = read_reg(vm, base, (args.arg0 >> 8) as u8);
    if rest_obj.is_undefined() && iter::arrays_are_intact(vm) {
        let leading = usize::from(args.b3());
        let rest_count = usize::from(frame.argc).saturating_sub(leading);
        let prefix = usize::from(args.b1());
        let first = usize::from(args.b0());
        let total = prefix + rest_count;
        let end = first + total;
        if end <= usize::from(u8::MAX) {
            vm.claim_registers(base + end);
            copy_rest_regs(vm, base + 1 + leading, base + first + prefix, rest_count);
            let resume_pc = instr_pc + 2;
            let ran = if construct {
                construct_ic(vm, host, args.reg0(), total as u8, instr_pc, resume_pc)
            } else {
                call_ic(vm, host, args.reg0(), total as u8, instr_pc, resume_pc)
            };
            return ran.into();
        }
    }
    call_spread_rest_slow(vm, host, base, frame, args, construct, instr_pc)
}

#[inline(always)]
fn copy_rest_regs(vm: &mut Vm, src: usize, dst: usize, count: usize) {
    match count {
        0 => {}
        1 => vm.regs[dst] = vm.regs[src],
        2 => {
            let a0 = vm.regs[src];
            let a1 = vm.regs[src + 1];
            vm.regs[dst] = a0;
            vm.regs[dst + 1] = a1;
        }
        _ => vm.regs.copy_within(src..src + count, dst),
    }
}

#[inline(never)]
fn call_spread_rest_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    frame: crate::vm::frame::CallFrame,
    args: ExtArgs,
    construct: bool,
    instr_pc: u32,
) -> ExtOutcome {
    let rest_obj_reg = (args.arg0 >> 8) as u8;
    let mut rest_obj = read_reg(vm, base, rest_obj_reg);
    if rest_obj.is_undefined() {
        let end = base + 1 + usize::from(frame.argc);
        let start = (base + 1 + usize::from(args.b3())).min(end);
        rest_obj = iter::array_from_registers(vm, start..end);
        set_dest(vm, base + usize::from(rest_obj_reg), rest_obj);
    }
    let spread = match iter::spread_value(vm, host, rest_obj) {
        Ok(values) => values,
        Err(error) => return error_outcome(vm, instr_pc, error),
    };
    let first = usize::from(args.b0());
    let prefix = usize::from(args.b1());
    let mut flattened = Vec::with_capacity(prefix + spread.len());
    if let Some(slice) = vm.regs.get(base + first..base + first + prefix) {
        flattened.extend_from_slice(slice);
    }
    flattened.extend_from_slice(&spread);
    if let Some(outcome) = call_in_window(vm, host, base, args, construct, &flattened, instr_pc) {
        return outcome;
    }
    let callee = read_reg(vm, base, args.reg0());
    let receiver = if construct {
        Value::UNDEFINED
    } else {
        read_reg(vm, base, args.reg0().saturating_add(1))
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

/// Puts the arguments where a call without spread has them. The callee then runs in the current
/// loop, not in a nested one. Returns `None` when an instruction cannot count that many.
fn call_in_window(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    construct: bool,
    values: &[Value],
    instr_pc: u32,
) -> Option<ExtOutcome> {
    let callee = args.reg0();
    let first = usize::from(callee) + if construct { 1 } else { 2 };
    let end = first + values.len();
    if end > usize::from(u8::MAX) {
        return None;
    }
    vm.claim_registers(base + end);
    vm.regs[base + first..base + end].copy_from_slice(values);
    let argc = values.len() as u8;
    let resume_pc = instr_pc + 2;
    let ran = if construct {
        construct_ic(vm, host, callee, argc, instr_pc, resume_pc)
    } else {
        call_ic(vm, host, callee, argc, instr_pc, resume_pc)
    };
    Some(ran.into())
}

#[cfg(test)]
mod tests {
    use crate::counters::{Event, total};
    use crate::error::JsError;
    use crate::heap::SlabClass;
    use crate::host::HostHooks;
    use crate::value::{ShapeId, Value};
    use crate::vm::Vm;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn spread_arguments_reach_every_kind_of_callee() {
        for (source, expected) in [
            (
                "((a, ...rest) => [a, rest.length, rest])(...[1, 2, 3])",
                "1,2,2,3",
            ),
            ("((...rest) => rest.length)(...[], ...[])", "0"),
            (
                "((...rest) => rest)(0, ...[1.5, 2], 'x', ...'yz', ...new Set([3]))",
                "0,1.5,2,x,y,z,3",
            ),
            (
                "((a, b = 7, ...rest) => [a, b, rest.length])(...[, undefined])",
                ",7,0",
            ),
            (
                "(function () { return arguments.length })(...Array(300))",
                "300",
            ),
            (
                "((...rest) => rest.length + rest[299])(...Array(300).fill(1))",
                "301",
            ),
            ("Math.max(...[1, 9, 3])", "9"),
            (
                "({ x: 5, m(...a) { return this.x + a.length } }).m(...[1, 2])",
                "7",
            ),
            (
                "(function (a, b) { return this.x + a + b }).bind({ x: 1 }, 2)(...[3])",
                "6",
            ),
            ("(function (a) { return this + a }).call(...[1, 2])", "3"),
            ("new Proxy((a, b) => a * b, {})(...[3, 4])", "12"),
            (
                "[...(function* (a, b) { yield a; yield b })(...[1, 2])]",
                "1,2",
            ),
            ("new Date(...[2020, 1, 3]).getDate()", "3"),
            (
                "new (class { constructor(...a) { this.n = a.length } })(...[1, 2, 3]).n",
                "3",
            ),
            (
                "(() => { class A { constructor(...a) { this.a = a } } \
                 class B extends A { constructor(...a) { super(...a, 9) } } \
                 class C extends B {} return new C(...[1, 2]).a })()",
                "1,2,9",
            ),
            (
                "new (function F(a) { this.a = a }.bind(null, 4))(...[5]).a",
                "4",
            ),
            ("Reflect.ownKeys(new Array(...[3])).join()", "length"),
        ] {
            assert_eq!(eval(&format!("String({source})")), expected, "{source}");
        }
    }

    #[test]
    fn errors_and_changed_iterators_behave_as_before() {
        for (source, expected) in [
            (
                "const f = (...a) => { throw a.length }; let seen; \
                 try { f(...[1, 2]) } catch (e) { seen = e } finally { seen += '!' } seen",
                "2!",
            ),
            (
                "const names = []; for (const f of [() => (void 0)(...[1]), () => ({}).m(...[1]), \
                     () => (class {})(...[]), () => new (() => {})(...[]), () => ((a) => a)(...5), \
                     () => ((a) => a)(...null)]) try { f() } catch (e) { names.push(e.name) } \
                     names.join()",
                "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError",
            ),
            (
                "const deep = (...a) => deep(...a, 1); let name; try { deep() } catch (e) { name \
                     = e.name } name",
                "RangeError",
            ),
            (
                "const list = [1, 2], values = Array.prototype[Symbol.iterator]; \
                 Array.prototype[Symbol.iterator] = function* () { yield 'patched' }; \
                 const seen = [((...a) => a.length)(...list), [...list].length]; \
                 Array.prototype[Symbol.iterator] = values; seen.join()",
                "1,1",
            ),
            (
                "const proto = Object.getPrototypeOf([][Symbol.iterator]()), next = proto.next; \
                     let calls = 0; \
                 proto.next = function () { calls++; return next.call(this) }; \
                 const sum = ((a, b) => a + b)(...[1, 2]); proto.next = next; [sum, calls].join()",
                "3,3",
            ),
            (
                "const list = [1, 2, 3]; const more = { *[Symbol.iterator]() { list.length = 0; \
                     yield {} } }; \
                 [((...a) => a.length)(...list, ...more), list.length].join()",
                "4,0",
            ),
            (
                "const a = [1, , 3]; const copy = [...a]; [copy.length, 1 in copy, [...copy, \
                     ...a, 4].length].join()",
                "3,true,7",
            ),
            (
                "const a = [1, 2], b = [...a], c = [...a, , 'x'], d = [...'hi', ...a]; \
                     b.push(0.5); a[0] = 9; \
                 [b, c.length, 2 in c, d].join(';')",
                "1,2,0.5;4;false;h,i,1,2",
            ),
            (
                "let closed = 0; const it = { [Symbol.iterator]: () => it, \
                     next: () => { throw 'stop' }, return: () => { closed++ } }; let seen; \
                 try { ((...a) => a)(...it) } catch (e) { seen = e } [seen, closed].join()",
                "stop,0",
            ),
        ] {
            assert_eq!(eval(source), expected, "{source}");
        }
    }

    fn collect_and_pick(
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        _this: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        vm.collect_garbage(host);
        for size in [SlabClass::Class0, SlabClass::Class1, SlabClass::Class2].repeat(60) {
            vm.alloc_plain_object(size, ShapeId::EMPTY);
        }
        Ok(args[20])
    }

    /// There are more arguments than registers, and nothing but the call refers to them.
    #[test]
    fn arguments_survive_a_collection_in_a_native_function() {
        let mut engine = crate::Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        let atom = vm.intern("pick");
        let pick = vm.register_native(atom, collect_and_pick);
        vm.declare_global(atom, pick, true);
        let source = "function* fresh() { for (let i = 0; i < 40; i++) yield { v: i } }
             const f = () => pick(...fresh()).v; [f(), f(), f()].join()";
        assert_eq!(engine.eval_script(source).expect("calls"), "20,20,20");
    }

    #[test]
    fn spread_calls_start_no_nested_loop() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "const list = [1, 2, 3]; const f = (a, ...rest) => a + rest.length; \
                 class P { constructor(a, b) { this.b = b } } \
                 function run(n) { let sum = 0; \
                     for (let i = 0; i < n; i++) sum += f(...list) + f(i, ...list) + new \
                     P(...list).b; \
                     return sum }",
            )
            .expect("setup");
        let before = total(Event::NestedRun);
        assert_eq!(engine.eval_script("run(10)").expect("run"), "125");
        assert_eq!(total(Event::NestedRun) - before, 1);
    }
}
