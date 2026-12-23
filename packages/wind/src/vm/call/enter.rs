// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Calls that stay in the interpreter loop. Each looks the callee up once and hands the loop
//! what it found, because a short function costs less than finding its parts again.

use crate::builtins::FLAG_NON_CONSTRUCTIBLE;
use crate::builtins::function::{BOUND_CELLS, FLAG_BOUND};
use crate::compiler::bytecode::Entry;
use crate::heap::FLAG_CTOR;
use crate::value::{ChunkId, ObjectId, Value};

use super::super::Vm;
use super::super::dispatch_cold::Resume;
use super::super::frame::{CallFrame, FRAME_IS_ASYNC, FRAME_IS_CONSTRUCT, FRAME_IS_SAMPLED};
use super::super::instance_of::constructor_prototype;
use super::start::{Place, Target, closure_parts, find, push, target_cached};
use super::{CallSite, instance};

/// Pushes a plain JS closure frame when the callee needs no cold state, and tells the loop where
/// to continue. `None` leaves everything as it was.
#[inline(always)]
pub(crate) fn push_closure_fast<const METHOD: bool>(
    vm: &mut Vm,
    callee: ObjectId,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> Option<Resume> {
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let caller = vm.frames.last()?;
    if depth >= caller.call_depth(limit) {
        return None;
    }
    let caller_base = caller.reg_base as usize;
    let window = caller_base + usize::from(a);
    let is_call = METHOD && Some(callee) == vm.intrinsics.function_call && argc <= 2;
    let (callee, new_argc) = if is_call {
        (
            vm.regs.get(window + 1)?.as_object()?,
            argc.saturating_sub(1),
        )
    } else {
        (callee, argc)
    };
    let (index, chunk, marks) = closure_parts(vm, callee)?;
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        if METHOD || marks & FLAG_CTOR != 0 {
            return None;
        }
        let code = push_bound_fast(vm, index, caller_base, a, argc, resume_pc);
        if code == 0 {
            return None;
        }
        let frame = *vm.frames.last()?;
        return Some(Resume::at_code(vm, &frame, code));
    }
    let target = target_cached(vm, callee, index, chunk)?;
    if is_call {
        let this = if argc == 0 {
            Value::UNDEFINED
        } else {
            *vm.regs.get(window + 2)?
        };
        if target.entry.has(Entry::CONVERTS_THIS) && !this.is_nullish() && !this.is_object() {
            return None;
        }
        if argc == 2 {
            let arg0 = *vm.regs.get(window + 3)?;
            vm.regs[window + 2] = arg0;
        }
        vm.regs[window + 1] = this;
    }
    let site = CallSite {
        caller_base,
        a,
        argc: new_argc,
        instr_pc: 0,
        resume_pc,
    };
    let frame = push_target(vm, &target, site)?;
    Some(Resume::at_code(vm, &frame, target.code))
}

/// Enters a bound plain closure with no bound arguments without leaving `run_u32`.
/// Returns the target code address, or `0` when the call must take the slow path.
#[inline(never)]
fn push_bound_fast(
    vm: &mut Vm,
    index: u32,
    caller_base: usize,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> usize {
    push_bound_inner(vm, index, caller_base, a, argc, resume_pc).unwrap_or(0)
}

#[inline(always)]
fn push_bound_inner(
    vm: &mut Vm,
    index: u32,
    caller_base: usize,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> Option<usize> {
    let data = vm.heap.closures.get_raw(index)?;
    if data.upvalues.len() != BOUND_CELLS {
        return None;
    }
    let target_id = data.env?;
    let this = match data.home {
        Some(object) => Value::from_object(object),
        None => vm.heap.upvalues.get_raw(data.upvalues.get(1)?.raw())?.value,
    };
    let (target_index, chunk, marks) = closure_parts(vm, target_id)?;
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        return None;
    }
    let target = target_cached(vm, target_id, target_index, chunk)?;
    if target.entry.has(Entry::ASYNC_SYNC) {
        return None;
    }
    let this = bound_this(vm, target.entry, this)?;
    let base = caller_base + usize::from(a) + 1;
    *vm.regs.get_mut(base)? = this;
    if let Some(caller) = vm.frames.last_mut() {
        caller.pc = resume_pc;
    }
    let place = Place {
        ret_dst: u16::from(a),
        ..Place::new(base, usize::from(argc))
    };
    push(vm, &target, place);
    Some(target.code)
}

#[inline(always)]
fn bound_this(vm: &Vm, entry: Entry, this: Value) -> Option<Value> {
    if !entry.has(Entry::CONVERTS_THIS) || this.is_object() {
        return Some(this);
    }
    if this.is_nullish() {
        vm.global_object.map(Value::from_object)
    } else {
        None
    }
}

/// The same for callers outside the loop. `limit` is `Heap::call_limit` in the loop, and the real
/// maximum after a safe point, which the loop may have left the call to.
#[inline(always)]
pub(super) fn push_call(
    vm: &mut Vm,
    limit: usize,
    callee: ObjectId,
    site: CallSite,
) -> Option<CallFrame> {
    if vm.frames.len() >= vm.top_frame()?.call_depth(limit) {
        return None;
    }
    let (index, chunk, marks) = closure_parts(vm, callee)?;
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        return None;
    }
    let target = target_cached(vm, callee, index, chunk)
        .or_else(|| find(vm, callee, index, chunk, Entry::CALLS | Entry::ASYNC_SYNC))?;
    push_target(vm, &target, site)
}

#[inline(always)]
fn push_target(vm: &mut Vm, target: &Target, site: CallSite) -> Option<CallFrame> {
    let base = site.caller_base + usize::from(site.a) + 1;
    if target.entry.has(Entry::CONVERTS_THIS) {
        let this = vm.regs.get_mut(base)?;
        if this.is_nullish() {
            *this = Value::from_object(vm.global_object?);
        } else if !this.is_object() {
            return None;
        }
    }
    if let Some(caller) = vm.frames.last_mut() {
        caller.pc = site.resume_pc;
    }
    const ASYNC_SHIFT: u32 = Entry::ASYNC_SYNC.trailing_zeros() - FRAME_IS_ASYNC.trailing_zeros();
    let flags = ((target.entry.raw() >> ASYNC_SHIFT) as u16) & FRAME_IS_ASYNC;
    let place = Place {
        ret_dst: u16::from(site.a),
        flags,
        ..Place::new(base, usize::from(site.argc))
    };
    Some(push(vm, target, place))
}

#[inline(always)]
pub(super) fn push_known(
    vm: &mut Vm,
    limit: usize,
    callee: ObjectId,
    index: u32,
    chunk: ChunkId,
    site: CallSite,
) -> Option<CallFrame> {
    if vm.frames.len() >= vm.top_frame()?.call_depth(limit) {
        return None;
    }
    let target = target_cached(vm, callee, index, chunk)
        .or_else(|| find(vm, callee, index, chunk, Entry::CALLS | Entry::ASYNC_SYNC))?;
    push_target(vm, &target, site)
}

/// Pushes a constructor frame with a fast prototype lookup and allocation. `false` leaves
/// everything as it was, and otherwise the loop finds the frame on top.
#[inline(never)]
pub(crate) fn push_construct_fast(
    vm: &mut Vm,
    callee: ObjectId,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> bool {
    let site = CallSite {
        caller_base: vm.top_reg_base(),
        a,
        argc,
        instr_pc: 0,
        resume_pc,
    };
    let limit = vm.heap.call_limit();
    push_construct(vm, limit, callee, site).is_some()
}

/// Does for `new` what `push_call` does for a call.
#[inline(always)]
pub(super) fn push_construct(
    vm: &mut Vm,
    limit: usize,
    callee: ObjectId,
    site: CallSite,
) -> Option<CallFrame> {
    if vm.frames.len() >= vm.top_frame()?.call_depth(limit) {
        return None;
    }
    let (index, chunk, marks) = closure_parts(vm, callee)?;
    if marks & FLAG_NON_CONSTRUCTIBLE != 0 {
        return None;
    }
    let ways = if marks & FLAG_CTOR != 0 {
        Entry::CONSTRUCTS | Entry::CONSTRUCTS_CLASS | Entry::CONSTRUCTS_DERIVED
    } else {
        Entry::CONSTRUCTS
    };
    let target = find(vm, callee, index, chunk, ways)?;
    let (this, sampled) = if target.entry.has(Entry::CONSTRUCTS_DERIVED) {
        (Value::EMPTY, FRAME_IS_SAMPLED)
    } else {
        let proto = constructor_prototype(vm, callee)?.or(vm.intrinsics.object_proto);
        instance::create(vm, proto)
    };
    let base = site.window();
    if let Some(register) = vm.regs.get_mut(base) {
        *register = this;
    }
    if let Some(caller) = vm.frames.last_mut() {
        caller.pc = site.resume_pc;
    }
    let place = Place {
        ret_dst: u16::from(site.a),
        flags: FRAME_IS_CONSTRUCT | sampled,
        ..Place::new(base, usize::from(site.argc))
    };
    Some(push(vm, &target, place))
}

#[cfg(test)]
mod tests {
    use crate::eval_fresh;

    fn check(cases: &[(&str, &str)]) {
        for (source, expected) in cases {
            let actual = eval_fresh(source).unwrap_or_else(|error| error.to_string());
            assert_eq!(actual, *expected, "{source}");
        }
    }

    #[test]
    fn a_call_without_a_receiver_passes_undefined() {
        check(&[(
            "const strict = function () { 'use strict'; return String(this) };
             function sloppy() { return this === globalThis }
             function* gen() { 'use strict'; yield String(this) }
             const bound = strict.bind('b');
             const proxy = new Proxy(strict, { apply: (f, self) => 'proxy' + self });
             const names = [];
             for (const f of [class {}, 5, undefined]) try { f() } catch (e) { names.push(e.name) }
             const seen = [];
             for (let i = 0; i < 3; i++) seen.push([strict(), strict(strict(1, 2), 3), sloppy(), gen().next().value, bound(), proxy()].join());
             seen[2] + names.join('+')",
            "undefined,undefined,true,undefined,b,proxyundefinedTypeError+TypeError+TypeError",
        )]);
    }

    #[test]
    fn a_primitive_receiver_is_wrapped_for_sloppy_functions_only() {
        check(&[(
            "Object.defineProperty(String.prototype, 'sloppy', { value() { return typeof this } });
             Object.defineProperty(String.prototype, 'strict', { value() { 'use strict'; return typeof this } });
             let r; for (let i = 0; i < 3; i++) r = ['a'.sloppy(), 'a'.strict()].join(); r",
            "object,string",
        )]);
    }

    /// What `new` reads from a function is remembered for all functions with the same
    /// properties, which says nothing about the value of `prototype`.
    #[test]
    fn instances_follow_the_current_prototype() {
        check(&[(
            "function A() {} function B() {} const make = (F) => new F;
             for (let i = 0; i < 3; i++) { make(A); make(B) }
             const own = [make(A) instanceof A, make(B) instanceof B, make(A) instanceof B];
             const old = make(A); A.prototype = { tag: 1 }; B.prototype = 5;
             const plain = Object.getPrototypeOf(make(B)) === Object.prototype;
             class C { constructor() { this.c = 1 } } const arrow = () => 0; let error;
             for (const f of [arrow, arrow, Math.max, { m() {} }.m]) try { make(f); error = 'none' } catch (e) { error = e.name }
             [...own, make(A).tag, old.tag, plain, make(C).c, make(C) instanceof C, error].map(String).join()",
            "true,true,false,1,undefined,true,1,true,TypeError",
        )]);
    }

    /// Wrapping a receiver and creating an instance both allocate. The arguments must be
    /// somewhere the collector looks at that time, although they are about to move.
    #[test]
    fn functions_with_many_locals_keep_their_arguments_alive() {
        let list: Vec<String> = (0..300).map(|n| format!("v{n} = {n}")).collect();
        let source = format!(
            "String.prototype.both = function (a, b) {{ return typeof this + this + a.v + b.v }};
             function P(a, b) {{ this.sum = a.v + b.v }}
             function wide() {{ let {}; const text = 'x'.both({{ v: 1 }}, {{ v: 2 }});
                 return text + new P({{ v: 3 }}, {{ v: 4 }}).sum + new P(...[{{ v: v298 }}, {{ v: 1 }}]).sum + v299 }}
             let r; for (let i = 0; i < 3; i++) r = wide(); r",
            list.join(", ")
        );
        check(&[(&source, "objectx127299299")]);
    }

    #[test]
    fn functions_with_many_locals_can_call_and_be_called() {
        let names: Vec<String> = (0..300).map(|n| format!("v{n}")).collect();
        let list = names.join(",");
        let source = format!(
            "function id(a, b) {{ let c; return [a, b, c].map(String).join('') }}
             function wide(x) {{ let {list}; {} = x; const r = id(x); return r + id(1, v299) + v299 + String(v7) }}
             let r; for (let i = 0; i < 3; i++) r = wide(i); r",
            names[299]
        );
        check(&[(&source, "2undefinedundefined12undefined2undefined")]);
    }

    #[test]
    fn bound_fast_path_and_bailouts() {
        check(&[(
            "(() => {
                const box = { v: 10 };
                function sloppy(a, b) {
                    const self = this === globalThis ? 'g' : this === box ? 'box'
                        : typeof this + ':' + this;
                    return [self, a, b].map(String).join();
                }
                const strict = function (a, b) {
                    'use strict';
                    return [this === box ? 'box' : String(this), a, b].map(String).join();
                };
                const arrow = (function () { return (a) => this.v + a }).call(box);
                let cap = 7;
                const withCap = (function (a) { return this.v + cap + a }).bind(box);
                const fObj = sloppy.bind(box);
                const fNull = sloppy.bind(null);
                const fUndef = sloppy.bind(undefined);
                const fPrim = sloppy.bind('s');
                const fWrap = (function () { return this }).bind('x');
                const sObj = strict.bind(box);
                const sNull = strict.bind(null);
                const sPrim = strict.bind(5);
                const aBound = arrow.bind({ v: 99 });
                const withArg = sloppy.bind(box, 1);
                const chained = strict.bind('first').bind('second');
                const holder = { v: 99, m: fObj };
                const detachedCall = Function.prototype.call;
                function Ctor(x) { this.x = x }
                const BoundCtor = Ctor.bind({ x: 99 });
                class K {}
                const boundK = K.bind({});
                const boundGen = (function* (a) { yield this.v + a }).bind(box);
                const boundAsync = (async function (a) { return a }).bind(box);
                const boundMax = Math.max.bind(null);
                const boundProxy = new Proxy(strict, {}).bind('p');
                const rec = function (n) { return rec(n + 1) }.bind({});
                let out;
                for (let i = 0; i < 3; i++) {
                    let kErr = 'none';
                    try { boundK() } catch (e) { kErr = e.name }
                    let dErr = 'none';
                    try { detachedCall(strict, 'd', 7) } catch (e) { dErr = e.name }
                    const inst = new BoundCtor(8);
                    out = [
                        fObj(),
                        fObj(2, 3),
                        fNull(1),
                        fUndef(1),
                        fPrim(1),
                        String(fWrap() !== fWrap()),
                        sObj(4),
                        sNull(4),
                        sPrim(4),
                        String(aBound(5)),
                        String(withCap(3)),
                        withArg(2),
                        chained(4),
                        fObj.call({ v: 99 }, 5),
                        holder.m(6),
                        dErr,
                        String(inst instanceof Ctor) + ':' + inst.x,
                        kErr,
                        String(boundGen(2).next().value),
                        typeof boundAsync(1).then,
                        String(boundMax(3, 9, 4)),
                        boundProxy(1),
                    ].join('|');
                }
                let rErr = 'none';
                try { rec(0) } catch (e) { rErr = e.name }
                return out + '|' + rErr;
            })()",
            "box,undefined,undefined|box,2,3|g,1,undefined|g,1,undefined|object:s,1,undefined\
            |true|box,4,undefined|null,4,undefined|5,4,undefined|15|20|box,1,2\
            |first,4,undefined|box,5,undefined|box,6,undefined|TypeError|true:8\
            |TypeError|12|function|9|p,1,undefined|RangeError",
        )]);
    }

    #[test]
    fn bound_fast_path_wide_caller_lazy_and_eviction() {
        let list: Vec<String> = (0..300).map(|n| format!("v{n} = {n}")).collect();
        let wide = format!(
            "(() => {{
                const f = (function (a) {{ return this.base + a }}).bind({{ base: 10 }});
                function wide() {{
                    let {};
                    let r = 0;
                    for (let i = 0; i < 3; i++) r = f(v299);
                    return [r, v298, v299].join();
                }}
                return wide();
            }})()",
            list.join(", ")
        );
        check(&[(&wide, "309,298,299")]);

        let mut lazy = crate::Engine::new().expect("lazy");
        lazy.realm_mut().vm.enable_lazy_compilation_forced();
        assert_eq!(
            lazy.eval_script(
                "function add(a) { return this.base + a }
                 const f = add.bind({ base: 4 });
                 f(1) + f(2)",
            )
            .expect("lazy bound"),
            "11"
        );

        let mut engine = crate::Engine::new().expect("engine");
        let before_runs = crate::counters::total(crate::counters::Event::NestedRun);
        let before_slow = crate::counters::total(crate::counters::Event::SlowCall);
        let sum = engine
            .eval_script(
                "function inc(a) { return this.base + a }
                 var f = inc.bind({ base: 1 });
                 let s = 0;
                 for (let i = 0; i < 40; i++) s += f(i);
                 s",
            )
            .expect("bound loop");
        assert_eq!(sum, "820");
        assert_eq!(
            crate::counters::total(crate::counters::Event::NestedRun) - before_runs,
            1
        );
        assert_eq!(
            crate::counters::total(crate::counters::Event::SlowCall) - before_slow,
            0
        );
        engine.realm_mut().vm.chunks.note_eviction();
        assert_eq!(engine.eval_script("f(5)").expect("after eviction"), "6");
    }
}
