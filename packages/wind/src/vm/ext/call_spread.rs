// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Spread and holder-array calls.

use alloc::vec::Vec;

use super::super::call::{call_ic, construct_ic, copy_elements_to_regs};
use super::super::{ExtOutcome, iter};
use super::{ExtArgs, Step, holder_array_values, holder_window_values, read_reg, set_dest};
use crate::compiler::bytecode::{SPREAD_REST_MODE, SPREAD_TAIL_MODE};
use crate::heap::{ElementsKind, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ElementsId, ShapeId, Value};
use crate::vm::Vm;

pub(super) fn call_spread(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    construct: bool,
    instr_pc: u32,
) -> Step {
    if args.b2() == SPREAD_REST_MODE {
        return call_spread_rest(vm, host, base, args, construct, instr_pc);
    }
    if args.b2() == SPREAD_TAIL_MODE {
        return call_spread_tail(vm, host, base, args, construct, instr_pc);
    }
    if args.b2() == 0
        && let Some(outcome) = try_spread_plain(vm, host, base, args, construct, instr_pc)?
    {
        return Ok(outcome);
    }
    let flattened = if args.b2() == 1 {
        let holder = read_reg(vm, base, args.b0());
        holder_array_values(vm, holder)
    } else {
        holder_window_values(vm, base, args.b0(), args.b1())?
    };
    call_flattened(vm, host, base, args, construct, &flattened, instr_pc)
}

fn call_spread_tail(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    construct: bool,
    instr_pc: u32,
) -> Step {
    let first = usize::from(args.b0());
    let prefix = usize::from(args.b1());
    let tail = read_reg(vm, base, (first + prefix) as u8);
    if iter::arrays_are_intact(vm)
        && let Some((elements, len)) = plain_dense_array(vm, tail)
    {
        let total = prefix + len as usize;
        if first + total <= usize::from(u8::MAX) {
            iter::charge_dense_spread(vm, total)?;
            vm.claim_registers(base + first + total);
            if len > 0
                && let Some(elements) = elements
            {
                copy_elements_to_regs(vm, elements, base + first + prefix, len as usize);
            }
            return Ok(dispatch_window(
                vm,
                host,
                base,
                args.reg0(),
                total as u8,
                construct,
                instr_pc,
            ));
        }
    }
    call_spread_tail_slow(vm, host, base, args, construct, instr_pc)
}

#[optimize(size)]
fn dense_len(kind: &ElementsKind) -> Option<u32> {
    let dense = match kind {
        ElementsKind::Sparse(_) => false,
        ElementsKind::PackedValues(data) => !data.iter().any(|item| item.is_empty()),
        _ => true,
    };
    dense.then(|| kind.len())
}

fn plain_dense_array(vm: &Vm, value: Value) -> Option<(Option<ElementsId>, u32)> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || header.proto != vm.intrinsics.array_proto
    {
        return None;
    }
    let Some(elements) = header.elements else {
        return Some((None, 0));
    };
    let kind = vm.heap.elements.get(elements)?;
    Some((Some(elements), dense_len(kind)?))
}

#[inline(never)]
fn call_spread_tail_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    construct: bool,
    instr_pc: u32,
) -> Step {
    let first = usize::from(args.b0());
    let prefix = usize::from(args.b1());
    let tail = read_reg(vm, base, (first + prefix) as u8);
    let spread = iter::spread_value(vm, host, tail)?;
    let flattened = flatten_window(vm, base, first, prefix, &spread);
    call_flattened(vm, host, base, args, construct, &flattened, instr_pc)
}

fn call_spread_rest(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    construct: bool,
    instr_pc: u32,
) -> Step {
    let Some(frame) = vm.frames.last().copied() else {
        return Ok(ExtOutcome::Unhandled);
    };
    let rest_obj = read_reg(vm, base, (args.arg0 >> 8) as u8);
    if rest_obj.is_undefined() && iter::arrays_are_intact(vm) {
        let leading = usize::from(args.b3());
        let rest_count = usize::from(frame.argc()).saturating_sub(leading);
        let prefix = usize::from(args.b1());
        let first = usize::from(args.b0());
        let total = prefix + rest_count;
        let end = first + total;
        if end <= usize::from(u8::MAX) {
            vm.claim_registers(base + end);
            copy_rest_regs(vm, base + 1 + leading, base + first + prefix, rest_count);
            return Ok(dispatch_window(
                vm,
                host,
                base,
                args.reg0(),
                total as u8,
                construct,
                instr_pc,
            ));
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
) -> Step {
    let rest_obj_reg = (args.arg0 >> 8) as u8;
    let mut rest_obj = read_reg(vm, base, rest_obj_reg);
    if rest_obj.is_undefined() {
        let end = base + 1 + usize::from(frame.argc());
        let start = (base + 1 + usize::from(args.b3())).min(end);
        rest_obj = iter::array_from_registers(vm, start..end);
        set_dest(vm, base + usize::from(rest_obj_reg), rest_obj);
    }
    let spread = iter::spread_value(vm, host, rest_obj)?;
    let first = usize::from(args.b0());
    let prefix = usize::from(args.b1());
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
    let mut flattened = Vec::with_capacity(prefix + spread.len());
    if let Some(slice) = vm.regs.get(base + first..base + first + prefix) {
        flattened.extend_from_slice(slice);
    }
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
        return Ok(outcome);
    }
    let callee = read_reg(vm, base, args.reg0());
    let receiver = if construct {
        Value::UNDEFINED
    } else {
        read_reg(vm, base, args.reg0().saturating_add(1))
    };
    let result = if construct {
        super::super::call::construct_value(vm, host, callee, flattened)
    } else {
        vm.call_value(callee, receiver, flattened, host)
    };
    set_dest(vm, base + usize::from(args.reg0()), result?);
    Ok(ExtOutcome::Continue)
}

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
    Some(dispatch_window(
        vm, host, base, callee, argc, construct, instr_pc,
    ))
}

pub(in crate::vm) fn dispatch_window(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    callee_reg: u8,
    argc: u8,
    construct: bool,
    instr_pc: u32,
) -> ExtOutcome {
    let resume_pc = instr_pc + 2;
    if !construct && let Some(callee_id) = read_reg(vm, base, callee_reg).as_object() {
        let site = super::super::call::CallSite {
            caller_base: base,
            a: callee_reg,
            argc,
            instr_pc,
            resume_pc,
        };
        let limit = vm.heap.call_limit();
        if super::super::call::push_call(vm, limit, callee_id, site).is_some() {
            return ExtOutcome::Pushed;
        }
    }
    let ran = if construct {
        construct_ic(vm, host, callee_reg, argc, instr_pc, resume_pc)
    } else {
        call_ic(vm, host, callee_reg, argc, instr_pc, resume_pc)
    };
    ran.into()
}

fn try_spread_plain(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    construct: bool,
    instr_pc: u32,
) -> Result<Option<ExtOutcome>, crate::error::JsError> {
    let Some(frame) = vm.frames.last().copied() else {
        return Ok(None);
    };
    if vm.frames.len() >= frame.call_depth(vm.heap.call_limit()) {
        return Ok(None);
    }
    let array_proto = vm.intrinsics.array_proto;
    let count = usize::from(args.b1());
    let first = usize::from(args.reg0()) + if construct { 1 } else { 2 };
    if count > 8 {
        return Ok(None);
    }
    let mut parts: [(Option<ElementsId>, u32); 8] = [(None, 0); 8];
    let mut total = 0usize;
    for (i, part) in parts.iter_mut().enumerate().take(count) {
        let value = read_reg(vm, base, args.b0() + i as u8);
        let Some(id) = value.as_object() else {
            return Ok(None);
        };
        let header = vm.heap.header(id);
        if header.kind != ObjectKind::Array
            || header.shape != ShapeId::DENSE_ARRAY
            || header.proto != array_proto
        {
            return Ok(None);
        }
        let Some(elements) = header.elements else {
            *part = (None, 0);
            continue;
        };
        let Some(kind) = vm.heap.elements.get(elements) else {
            return Ok(None);
        };
        let Some(len) = dense_len(kind) else {
            return Ok(None);
        };
        total += len as usize;
        if first + total > usize::from(u8::MAX) {
            return Ok(None);
        }
        *part = (header.elements, len);
    }
    iter::charge_dense_spread(vm, total)?;
    vm.claim_registers(base + first + total);
    let mut cursor = first;
    for (elements, len) in parts.into_iter().take(count) {
        if len > 0 {
            if let Some(elements) = elements {
                copy_elements_to_regs(vm, elements, base + cursor, len as usize);
            }
            cursor += len as usize;
        }
    }
    Ok(Some(dispatch_window(
        vm,
        host,
        base,
        args.reg0(),
        total as u8,
        construct,
        instr_pc,
    )))
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::String;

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
    fn plain_spread_handles_empty_packed_holes_mutated_iterator_and_non_js_callees() {
        let source = "(() => {
            const add = (a, b, c) => a + b + c;
            const f = (a, ...r) => [a, r.length, r.join(':')].join('/');
            class P { constructor(a, b) { this.s = a + b } }
            Object.defineProperty(Array.prototype, 0, { get() { return 40 }, configurable: true });
            const holeSum = ((a, b) => a + b)(...[, 2]);
            delete Array.prototype[0];
            const orig = Array.prototype[Symbol.iterator];
            Array.prototype[Symbol.iterator] = function* () { yield 7; yield 8 };
            const iterSum = ((a, b) => a + b)(...[1, 2]);
            Array.prototype[Symbol.iterator] = orig;
            const shaped = [2, 3];
            shaped.extra = 1;
            const shapedSum = ((a, b) => a + b)(...shaped);
            return [
                add(...[1, 2, 3]),
                f('x', ...[]),
                f('x', ...[1.5, 2.5]),
                Math.max(...[3, 9, 4]),
                new P(...[4, 5]).s,
                holeSum,
                iterSum,
                shapedSum,
            ].join('|');
        })()";
        assert_eq!(eval(source), "6|x/0/|x/2/1.5:2.5|9|9|42|15|5");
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

    #[test]
    fn spread_call_arguments_iterate_in_left_to_right_source_order() {
        for (source, expected) in [
            (
                "(() => { const a = [1]; const f = (...x) => x.join(','); \
                 const r = f(...a, a.push(9)); return r + '|' + a; })()",
                "1,2|1,9",
            ),
            (
                "(() => { const a = [1]; const o = { m(...x) { return x.join(',') } }; \
                 const r = o.m(...a, a.push(9)); return r + '|' + a; })()",
                "1,2|1,9",
            ),
            (
                "(() => { const a = [1]; const log = []; \
                 const o = { m(...x) { log.push(x.join(',')) } }; \
                 o.m(...a, a.push(9)); return log + '|' + a; })()",
                "1,2|1,9",
            ),
            (
                "(() => { const log = []; \
                 const o = { m1(...x) { log.push('m1:' + x); }, \
                 m2(...x) { log.push('m2:' + x); } }; \
                 const it = { [Symbol.iterator]() { log.push('iter'); o.m1 = o.m2; \
                 let done = false; return { next() { if (done) return { done: true }; \
                 done = true; return { done: false, value: 1 }; } }; } }; \
                 o.m1(...it, (log.push('arg'), 2)); return log.join('|'); })()",
                "iter|arg|m1:1,2",
            ),
            (
                "(() => { const log = []; \
                 const o = { m1(...x) { log.push('m:' + x); } }; \
                 const it = { [Symbol.iterator]() { log.push('iter'); let done = false; \
                 return { next() { if (done) return { done: true }; done = true; \
                 return { done: false, value: 1 }; } }; } }; \
                 o[(log.push('key'), 'm1')](...it, (log.push('arg'), 2)); \
                 return log.join('|'); })()",
                "key|iter|arg|m:1,2",
            ),
            (
                "(() => { class C { #m(...x) { return x.join(','); } \
                 run() { const a = [1]; const r = this.#m(...a, a.push(9)); \
                 return r + '|' + a; } } return new C().run(); })()",
                "1,2|1,9",
            ),
            (
                "(() => { const a = [1]; \
                 class C { constructor(...x) { this.x = x.join(','); } } \
                 const c = new C(...a, a.push(9)); return c.x + '|' + a; })()",
                "1,2|1,9",
            ),
            (
                "(() => { const order = []; let seen = ''; \
                 let C = class { constructor(...x) { seen = x.join(','); } }; \
                 const it = { [Symbol.iterator]() { order.push('iter'); \
                 C = class { constructor() { order.push('wrong'); } }; let done = false; \
                 return { next() { if (done) return { done: true }; done = true; \
                 return { done: false, value: 1 }; } }; } }; \
                 new C(...it, (order.push('arg'), 2)); \
                 return order.join(',') + '|' + seen; })()",
                "iter,arg|1,2",
            ),
            (
                "(() => { const order = []; \
                 class A { m(...x) { return x.join(','); } } \
                 class B extends A { run() { const it = { [Symbol.iterator]() { \
                 order.push('iter'); let done = false; return { next() { \
                 if (done) return { done: true }; done = true; \
                 return { done: false, value: 1 }; } }; } }; \
                 return super.m(...it, (order.push('arg'), 2)); } } \
                 const r = new B().run(); \
                 return order.join(',') + '|' + r; })()",
                "iter,arg|1,2",
            ),
            (
                "(() => { const order = []; \
                 class A { m(...x) { return x.join(','); } } \
                 class B extends A { run() { const it = { [Symbol.iterator]() { \
                 order.push('iter'); let done = false; return { next() { \
                 if (done) return { done: true }; done = true; \
                 return { done: false, value: 1 }; } }; } }; \
                 return super['m'](...it, (order.push('arg'), 2)); } } \
                 const r = new B().run(); \
                 return order.join(',') + '|' + r; })()",
                "iter,arg|1,2",
            ),
            (
                "(() => { const log = []; const it = { [Symbol.iterator]() { \
                 log.push('iter'); let done = false; return { next() { \
                 if (done) return { done: true }; done = true; \
                 return { done: false, value: 'log.push(\"ev\")' }; } }; } }; \
                 eval(...it, log.push('arg')); return log.join(','); })()",
                "iter,arg,ev",
            ),
            (
                "(() => { const eval = (...x) => x.join(','); const a = [1]; \
                 const r = eval(...a, a.push(9)); return r + '|' + a; })()",
                "1,2|1,9",
            ),
            (
                "(() => { const log = []; const i2 = [2, 0]; \
                 const i1 = { [Symbol.iterator]() { log.push('i1a'); i2[1] = 99; \
                 let done = false; return { next() { if (done) return { done: true }; \
                 done = true; log.push('i1b'); return { done: false, value: 1 }; } }; } }; \
                 const f = (...x) => x.join(','); \
                 const r = f((log.push('a0'), 0), ...i1, \
                 (log.push('a1'), i2.push(88), 3), ...i2, (log.push('a2'), 4)); \
                 return log.join(',') + '|' + r; })()",
                "a0,i1a,i1b,a1,a2|0,1,3,2,99,88,4",
            ),
            (
                "(() => { const order = []; const it = { [Symbol.iterator]() { \
                 order.push('iter'); let done = false; return { next() { \
                 if (done) return { done: true }; done = true; \
                 return { done: false, value: 1 }; } }; } }; \
                 class A { constructor(...x) { this.x = x; } } \
                 class B extends A { constructor() { \
                 super(...it, (order.push('arg'), 2)); } } \
                 const b = new B(); return order.join(',') + '|' + b.x; })()",
                "iter,arg|1,2",
            ),
            (
                "(() => { const a = [1]; const o = { m(...x) { return x.join(',') } }; \
                 const r = o.m?.(...a, a.push(9)); return r + '|' + a; })()",
                "1,2|1,9",
            ),
            (
                "(() => { const a = [1]; const r = [...a, a.push(9)]; \
                 return r + '|' + a; })()",
                "1,2|1,9",
            ),
            (
                "(() => { const a = [1]; const f = (...x) => x.join(','); \
                 return f(...a, 1, 2, 3, 4, 5, 6, 7, 8, a.push(9)); })()",
                "1,1,2,3,4,5,6,7,8,2",
            ),
        ] {
            assert_eq!(eval(source), expected, "{source}");
        }
    }

    #[test]
    fn spread_call_errors_and_iterator_hooks_match_source_order() {
        for (source, expected) in [
            (
                "(() => { const log = []; const f = () => {}; const o = { m() {} }; \
                 class C { m() {} } class B extends C { run() { \
                 super.m(...null, log.push('arg')); } } \
                 const cases = [() => f(...null, log.push('arg')), \
                 () => o.m(...null, log.push('arg')), \
                 () => new C(...null, log.push('arg')), () => new B().run(), \
                 () => eval(...null, log.push('arg')), \
                 () => (123)(...null, log.push('arg'))]; \
                 const names = []; for (const fn of cases) { \
                 try { fn(); names.push('ok'); } catch (e) { names.push(e.name); } } \
                 return names.join(',') + '|' + log.join(','); })()",
                "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError|",
            ),
            (
                "(() => { const log = []; const f = () => {}; \
                 const i1 = { [Symbol.iterator]() { log.push('i1'); \
                 throw new RangeError('boom'); } }; \
                 try { f((log.push('a0'), 1), ...i1, (log.push('a1'), 2)); } \
                 catch (e) { return log.join('|') + '|' + e.name + ':' + e.message; } \
                 return 'no throw'; })()",
                "a0|i1|RangeError:boom",
            ),
            (
                "(() => { const orig = Array.prototype[Symbol.iterator]; let calls = 0; \
                 Array.prototype[Symbol.iterator] = function* () { calls++; yield 10; }; \
                 try { return ((...x) => x.join(','))(...[1], 2) + '|' + calls; } \
                 finally { Array.prototype[Symbol.iterator] = orig; } })()",
                "10,2|1",
            ),
            (
                "(() => { const orig = Array.prototype[Symbol.iterator]; let calls = 0; \
                 Array.prototype[Symbol.iterator] = function* () { calls++; yield 30; }; \
                 try { return eval(...['1+2'], 99) + '|' + calls; } \
                 finally { Array.prototype[Symbol.iterator] = orig; } })()",
                "30|1",
            ),
            (
                "(() => { const orig = Array.prototype[Symbol.iterator]; let calls = 0; \
                 const eval = (...x) => x.join(','); \
                 Array.prototype[Symbol.iterator] = function* () { calls++; yield 10; }; \
                 try { return eval(...[1], 2) + '|' + calls; } \
                 finally { Array.prototype[Symbol.iterator] = orig; } })()",
                "10,2|1",
            ),
            (
                "(() => { const orig = Array.prototype[Symbol.iterator]; let calls = 0; \
                 Array.prototype[Symbol.iterator] = function* () { calls++; yield 10; }; \
                 try { return ((...x) => x.join(','))(...[1], 2, 3, 4, 5, 6, 7, 8, 9) \
                 + '|' + calls; } \
                 finally { Array.prototype[Symbol.iterator] = orig; } })()",
                "10,2,3,4,5,6,7,8,9|1",
            ),
            (
                "(() => { const orig = Array.prototype[Symbol.iterator]; const log = []; \
                 Array.prototype[Symbol.iterator] = function* () { log.push('first'); yield 1; }; \
                 try { const r = ((...x) => x.join(','))(...[0], \
                 (Array.prototype[Symbol.iterator] = function* () { \
                 log.push('second'); yield 2; }, 2)); \
                 return r + '|' + log.join(','); } \
                 finally { Array.prototype[Symbol.iterator] = orig; } })()",
                "1,2|first",
            ),
            (
                "(() => { const desc = Object.getOwnPropertyDescriptor(Array.prototype, 0); \
                 Object.defineProperty(Array.prototype, 0, \
                 { set() { throw new Error('setter'); }, configurable: true }); \
                 try { return ((...x) => x)(...[1], 2).join(','); } \
                 finally { if (desc) Object.defineProperty(Array.prototype, 0, desc); \
                 else delete Array.prototype[0]; } })()",
                "1,2",
            ),
            (
                "(() => { let s = ''; let x = 0; \
                 const desc = Object.getOwnPropertyDescriptor(Array.prototype, 1); \
                 Object.defineProperty(Array.prototype, 1, \
                 { get() { s += 'get1,'; x = 7; return 10; }, configurable: true }); \
                 try { const r = ((...a) => a)(...[1, , 3], (s += 'arg:' + x, x)); \
                 return s + '|' + r.join(','); } \
                 finally { if (desc) Object.defineProperty(Array.prototype, 1, desc); \
                 else delete Array.prototype[1]; } })()",
                "get1,arg:7|1,10,3,7",
            ),
        ] {
            assert_eq!(eval(source), expected, "{source}");
        }
    }
}
