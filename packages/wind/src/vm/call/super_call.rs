// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs parent constructors in the current interpreter loop. A nested loop for each `super()`
//! costs more than most constructors do, and it uses up the native stack.

use crate::compiler::bytecode::Entry;
use crate::heap::{FLAG_DYNAMIC_CTOR, ObjectKind};
use crate::value::{ChunkId, ObjectId, Value};

use super::super::Vm;
use super::super::call_cold::{BOUND_CHUNK_FLAG, closure_is_constructor};
use super::super::frame::{
    CallFrameCold, FRAME_HAS_COLD, FRAME_IS_CONSTRUCT, FRAME_IS_SAMPLED, FRAME_IS_SUPER,
    MAX_CALL_DEPTH,
};
use super::super::instance_of::constructor_prototype;
use super::start::{Place, find, push};
use super::{
    CallSite, body_of, chunk_is_derived_ctor, closure_chunk, instance, is_default_derived_ctor,
};

/// What a constructor starts with. Its arguments are still in the registers of the caller.
struct Start {
    parent: ObjectId,
    new_target: Value,
    first: usize,
    argc: usize,
    dest: u16,
    flags: u16,
    resume_pc: u32,
}

/// Result of attempting to push a parent constructor frame directly. A one-byte enum keeps
/// `JsError` off the shadow stack on every `super()` call.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SuperPush {
    Pushed = 0,
    Fallback = 1,
    OutOfFuel = 2,
}

enum Found {
    Ctor(ObjectId, ChunkId),
    None,
    OutOfFuel,
}

/// Starts the constructor that `super(...)` calls. `Fallback` leaves everything as it was, and
/// the general path takes over. It also raises all the errors.
#[inline(never)]
pub(crate) fn push_super(
    vm: &mut Vm,
    dest: u16,
    first: usize,
    argc: usize,
    resume_pc: u32,
) -> SuperPush {
    let Some(frame) = vm.frames.last().copied() else {
        return SuperPush::Fallback;
    };
    let base = frame.reg_base() as usize;
    let started = vm.regs.get(base).is_none_or(|this| this.is_object());
    if started || !frame.has_flag(FRAME_IS_CONSTRUCT) {
        return SuperPush::Fallback;
    }
    let new_target = vm.new_target_of(frame);
    let header = vm.heap.header(frame.closure);
    let Some(parent) = header.proto else {
        return SuperPush::Fallback;
    };
    let (first, argc) = if header.aux_u32 == 1 && argc == 0 {
        (base + 1, usize::from(frame.argc))
    } else {
        (first, argc)
    };
    let start = Start {
        parent,
        new_target,
        first,
        argc,
        dest,
        flags: FRAME_IS_SUPER,
        resume_pc,
    };
    push_constructor(vm, start)
}

/// Starts `new` on a class without a constructor of its own.
pub(super) fn push_inherited(vm: &mut Vm, callee: ObjectId, site: CallSite) -> SuperPush {
    let Some(parent) = vm.heap.header(callee).proto else {
        return SuperPush::Fallback;
    };
    let start = Start {
        parent,
        new_target: Value::from_object(callee),
        first: site.caller_base + usize::from(site.a) + 1,
        argc: usize::from(site.argc),
        dest: u16::from(site.a),
        flags: 0,
        resume_pc: site.resume_pc,
    };
    push_constructor(vm, start)
}

/// Finds the first constructor that does more than to pass its arguments on.
fn working_constructor(vm: &mut Vm, mut callee: ObjectId) -> Found {
    loop {
        let header = vm.heap.header(callee);
        if header.kind != ObjectKind::Closure
            || header.flags & FLAG_DYNAMIC_CTOR != 0
            || !closure_is_constructor(vm, callee)
        {
            return Found::None;
        }
        let Some(chunk) = closure_chunk(vm, callee) else {
            return Found::None;
        };
        if !is_default_derived_ctor(vm, callee, chunk) {
            let Ok(body) = body_of(vm, chunk) else {
                return Found::None;
            };
            let bound = body.flags.0 & BOUND_CHUNK_FLAG != 0;
            return if bound {
                Found::None
            } else {
                Found::Ctor(callee, chunk)
            };
        }
        if vm.fuel != u64::MAX && charge_ctor_hop(vm) {
            return Found::OutOfFuel;
        }
        let Some(parent) = header.proto else {
            return Found::None;
        };
        callee = parent;
    }
}

/// Charges fuel for default derived constructor hops out of line so `push_constructor`
/// stays small enough to inline instance creation on the hot `super()` path.
#[cold]
#[inline(never)]
fn charge_ctor_hop(vm: &mut Vm) -> bool {
    vm.charge_work(1).is_err()
}

fn push_constructor(vm: &mut Vm, start: Start) -> SuperPush {
    let (callee, chunk) = match working_constructor(vm, start.parent) {
        Found::Ctor(callee, chunk) => (callee, chunk),
        Found::None => return SuperPush::Fallback,
        Found::OutOfFuel => return SuperPush::OutOfFuel,
    };
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return SuperPush::Fallback;
    }
    let index = vm.heap.header(callee).payload as u32;
    let Some(target) = find(vm, callee, index, chunk, Entry::RUNS) else {
        return SuperPush::Fallback;
    };
    let (this, sampled) =
        if target.entry.has(Entry::NEEDS_NEW_TARGET) && chunk_is_derived_ctor(vm, chunk) {
            (Value::EMPTY, FRAME_IS_SAMPLED)
        } else {
            let Some(owner) = start.new_target.as_object() else {
                return SuperPush::Fallback;
            };
            if !matches!(
                vm.heap.kind_of(owner),
                ObjectKind::Closure | ObjectKind::NativeFn
            ) {
                return SuperPush::Fallback;
            }
            let Some(proto) = constructor_prototype(vm, owner).flatten() else {
                return SuperPush::Fallback;
            };
            instance::create_inline(vm, Some(proto))
        };
    if let Some(caller) = vm.frames.last_mut() {
        caller.pc = start.resume_pc;
    }
    let (cold_flag, cold_idx) = if target.entry.has(Entry::NEEDS_NEW_TARGET)
        && start.new_target.as_object() != Some(callee)
    {
        let cold_idx = vm.cold_frames.len() as u16;
        let mut cold = CallFrameCold::new();
        cold.new_target = start.new_target;
        vm.cold_frames.push(cold);
        (FRAME_HAS_COLD, cold_idx)
    } else {
        (0, u16::MAX)
    };
    let base = vm.register_top();
    let place = Place {
        ret_dst: start.dest,
        flags: FRAME_IS_CONSTRUCT | cold_flag | sampled | start.flags,
        cold_idx,
        ..Place::new(base, start.argc)
    };
    push(vm, &target, place);
    vm.regs[base] = this;
    match start.argc {
        0 => {}
        1 => vm.regs[base + 1] = vm.regs[start.first],
        _ => vm
            .regs
            .copy_within(start.first..start.first + start.argc, base + 1),
    }
    SuperPush::Pushed
}

#[cfg(test)]
mod tests {
    use crate::Engine;
    use crate::counters::{Event, total};

    fn check(source: &str) {
        let source = format!("(() => {{ {source} }})()");
        let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
        assert_eq!(result, "true", "{source}");
    }

    #[test]
    fn parents_run_in_the_same_loop() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "class A { constructor(a) { this.a = a } }
                 class B extends A { constructor(a) { super(a); this.b = 1 } }
                 class C extends B {} class D extends C { constructor(...a) { super(a[0]) } }
                 class E extends D {}
                 function f(n) { let s = 0; for (let i = 0; i < n; i++) s += new E(i).a + new C(1).b; return s }",
            )
            .expect("setup");
        let before = total(Event::NestedRun);
        assert_eq!(engine.eval_script("f(50)").expect("run"), "1275");
        assert_eq!(total(Event::NestedRun) - before, 1);
    }

    #[test]
    fn instances_come_out_as_before() {
        for source in [
            "class A { constructor(x) { this.x = x; this.t = new.target } } class B extends A { constructor(x) { const r = super(x + 1); this.same = r === this } }
                class C extends B {} const c = new C(1); return c.x === 2 && c.t === C && c.same && Object.getPrototypeOf(c) === C.prototype",
            "class A { constructor() { this.args = [...arguments].join() } } class B extends A {} class C extends B { constructor(...a) { super(...a, 'end') } }
                return new B(1, 2, 3).args === '1,2,3' && new C(1, 2).args === '1,2,end' && new B().args === ''",
            "class A { constructor(...a) { this.args = a.join() } } class B extends A { x = 1 } class C extends B { y = 2 } const list = [...Array(20).keys()];
                return new B(...list).args === list.join() && new C(...list).args === list.join() && new C(1, 2, 3, 4, 5, 6).args === '1,2,3,4,5,6'",
            "class A { constructor(o) { return o } } class B extends A { constructor(o) { super(o); this.mark = 1 } } const o = {};
                return new B(o) === o && o.mark === 1 && new B(5) instanceof B && new B(5).mark === 1",
            "class A { x = this.name(); name() { return 'A' } } class B extends A { y = this.x + 1; name() { return 'B' } } class C extends B { z = this.y + 1; constructor() { super(); this.w = this.z } }
                const c = new C; return c.w === 'B11' && Object.keys(c).join() === 'x,y,z,w'",
            "function A(x) { this.x = x } A.prototype.get = function () { return this.x }; class B extends A { constructor(x) { super(x) } } return new B(4).get() === 4",
            "class A { constructor() { this.a = 1 } } const B = function () {}; B.prototype = null; class C extends A {} const c = Reflect.construct(C, [], B);
                return c.a === 1 && Object.getPrototypeOf(c) === Object.prototype",
            "class A { constructor(f) { f() } } let early = ''; class B extends A { constructor() { try { super(() => this) } catch (e) { early = e.name } } }
                try { new B } catch (e) { early += e.name } return early === 'ReferenceErrorReferenceError'",
            "class A { constructor(n) { this.n = n } } class B extends A { constructor(n) { const init = () => super(n); init(); this.m = n } } const b = new B(3); return b.n === 3 && b.m === 3",
        ] {
            check(source);
        }
    }

    #[test]
    fn errors_reach_the_right_handler() {
        for source in [
            "class A { constructor() { throw new Error('parent') } } let seen = ''; class B extends A { constructor() { try { super() } catch (e) { seen += e.message; throw e } finally { seen += '!' } } }
                try { new B } catch (e) { seen += e.message } return seen === 'parent!parent'",
            "class A {} class B extends A { constructor() { super(); super() } } class C extends A { constructor() { return 1 } } class D extends A { constructor() {} } class E extends D { constructor() { super() } }
                return [B, C, D, E].map((c) => { try { new c; return 'none' } catch (e) { return e.name } }).join() === 'ReferenceError,TypeError,ReferenceError,ReferenceError'",
            "class A {} class B extends A { constructor() { super() } } Object.setPrototypeOf(B, Math.max); class C extends A {} Object.setPrototypeOf(C, null); class N extends null { constructor() { super() } }
                return [B, C, N].map((c) => { try { new c; return 'none' } catch (e) { return e.name } }).join() === 'TypeError,TypeError,TypeError'",
            "class A { constructor(n) { if (n) new B(n - 1) } } class B extends A { constructor(n) { super(n) } } new B(500);
                let error; class L extends A { constructor() { super(0); new L } } try { new L } catch (e) { error = e.name } return error === 'RangeError'",
        ] {
            check(source);
        }
    }

    #[test]
    fn new_target_and_inheritance_guards() {
        for source in [
            r#"let ok = true;
               class B { constructor() { this.t = new.target } }
               class C extends B {}
               for (let i = 0; i < 12; i++) ok = ok && new B(i).t === B && new C(i).t === C;
               return ok"#,
            r#"let ok = true;
               class B { constructor() { this.t = (() => new.target)() } }
               class C extends B {}
               for (let i = 0; i < 12; i++) ok = ok && new B(i).t === B && new C(i).t === C;
               return ok"#,
            r#"let ok = true;
               class B { constructor() { this.t = (() => () => new.target)()() } }
               class C extends B {}
               for (let i = 0; i < 12; i++) ok = ok && new B(i).t === B && new C(i).t === C;
               return ok"#,
            r#"let ok = true;
               class B { constructor(f = () => new.target) { this.t = f() } }
               class C extends B {}
               for (let i = 0; i < 12; i++) ok = ok && new B().t === B && new C().t === C;
               return ok"#,
            r#"let ok = true;
               class B { constructor() { this.t = eval('new.target') } }
               class C extends B {}
               for (let i = 0; i < 12; i++) ok = ok && new B(i).t === B && new C(i).t === C;
               return ok"#,
            r#"let ok = true;
               class B { constructor() { this.t = (() => eval('new.target'))() } }
               class C extends B {}
               for (let i = 0; i < 12; i++) ok = ok && new B(i).t === B && new C(i).t === C;
               return ok"#,
            r#"let ok = true;
               class A { constructor() { this.t = new.target } }
               class B extends A { y = 1; constructor(i) { super(); this.i = i } }
               function Custom() {}
               for (let i = 0; i < 12; i++) {
                 const r = Reflect.construct(B, [i], Custom);
                 ok = ok && r.t === Custom && r.y === 1 && r.i === i &&
                   Object.getPrototypeOf(r) === Custom.prototype;
               }
               return ok"#,
            r#"let ok = true;
               class A { constructor() { this.t = new.target } }
               class B extends A { y = 1; constructor(i) { super(); this.i = i } }
               function Custom() {}
               Custom.prototype = { tag: 7 };
               for (let i = 0; i < 12; i++) {
                 const r = Reflect.construct(B, [i], Custom);
                 ok = ok && r.t === Custom && r.y === 1 && r.tag === 7 &&
                   Object.getPrototypeOf(r) === Custom.prototype;
               }
               Custom.prototype = { tag: 9 };
               const last = Reflect.construct(B, [1], Custom);
               ok = ok && last.tag === 9 && Object.getPrototypeOf(last) === Custom.prototype;
               return ok"#,
            r#"let ok = true;
               class A { constructor() { this.t = new.target } }
               class B extends A { y = 1; constructor(i) { super(); this.i = i } }
               function Custom() {}
               for (let i = 0; i < 12; i++) {
                 const r = Reflect.construct(B, [i], Custom);
                 ok = ok && r.t === Custom && r.y === 1 &&
                   Object.getPrototypeOf(r) === Custom.prototype;
               }
               Custom.prototype = 5;
               const last = Reflect.construct(B, [1], Custom);
               ok = ok && last.t === Custom && last.y === 1 &&
                 Object.getPrototypeOf(last) === Object.prototype;
               return ok"#,
            r#"let ok = true;
               const p = { tag: 7 };
               let calls = 0;
               class A { constructor() { this.t = new.target } }
               class B extends A { y = 1; constructor(i) { super(); this.i = i } }
               const Custom = (function () {}).bind(null);
               Object.defineProperty(Custom, 'prototype', { get() { calls++; return p } });
               for (let i = 0; i < 12; i++) {
                 const r = Reflect.construct(B, [i], Custom);
                 ok = ok && r.t === Custom && r.y === 1 && Object.getPrototypeOf(r) === p;
               }
               return ok && calls > 0"#,
            r#"let ok = true;
               let gets = 0;
               const target = function Custom() {};
               const Custom = new Proxy(target, {
                 get(t, k, r) { if (k === 'prototype') gets++; return t[k] }
               });
               class A { constructor() { this.t = new.target } }
               class B extends A { y = 1; constructor(i) { super(); this.i = i } }
               for (let i = 0; i < 12; i++) {
                 const r = Reflect.construct(B, [i], Custom);
                 ok = ok && r.t === Custom && r.y === 1 &&
                   Object.getPrototypeOf(r) === target.prototype;
               }
               return ok && gets > 0"#,
            r#"let ok = true;
               class A { constructor(x) { this.x = x; this.t = new.target } }
               const Bound = A.bind(null, 10);
               Bound.prototype = A.prototype;
               class Sub extends Bound { y = 2 }
               for (let i = 0; i < 12; i++) {
                 const a = new Bound(i);
                 ok = ok && a.x === 10 && a.t === A;
                 const s = new Sub(i);
                 ok = ok && s.x === 10 && s.y === 2 && s.t === Sub && s instanceof Sub;
               }
               return ok"#,
            r#"let ok = true;
               class N extends null { constructor() { return {} } }
               class M extends null {}
               for (let i = 0; i < 12; i++) {
                 ok = ok && typeof new N() === 'object';
                 let name = '';
                 try { new M() } catch (e) { name = e.name }
                 ok = ok && name === 'TypeError';
               }
               return ok"#,
            r#"let ok = true;
               class MyArray extends Array { tag = 1 }
               for (let i = 0; i < 12; i++) {
                 const a = new MyArray(i);
                 ok = ok && Array.isArray(a) && a.length === i && a.tag === 1 &&
                   a instanceof MyArray;
               }
               return ok"#,
            r#"let ok = true;
               class MyError extends Error { code = 7 }
               for (let i = 0; i < 12; i++) {
                 const e = new MyError('m' + i);
                 ok = ok && e instanceof Error && e instanceof MyError &&
                   e.message === 'm' + i && e.code === 7;
               }
               return ok"#,
            r#"let ok = true;
               class MyMap extends Map { tag = 3 }
               for (let i = 0; i < 12; i++) {
                 const m = new MyMap([[i, i + 1]]);
                 ok = ok && m instanceof Map && m instanceof MyMap && m.get(i) === i + 1 &&
                   m.tag === 3;
               }
               return ok"#,
            r#"let ok = true;
               let calls = 0;
               class A { constructor(x) { this.x = x } }
               const P = new Proxy(A, {
                 construct(t, a, n) { calls++; return Reflect.construct(t, a, n) }
               });
               class B extends P { y = 2 }
               for (let i = 0; i < 12; i++) {
                 const b = new B(i);
                 ok = ok && b.x === i && b.y === 2 && b instanceof B;
               }
               return ok && calls === 12"#,
            r#"let ok = true;
               let calls = 0;
               class A { constructor() { calls++; this.a = 1 } }
               class Default extends A {}
               class Empty extends A { constructor() {} }
               class Twice extends A { constructor() { super(); super() } }
               class Custom extends A { constructor(o) { super(); return o } }
               class Primitive extends A { constructor() { super(); return 5 } }
               for (let i = 0; i < 12; i++) {
                 ok = ok && new Default().a === 1;
                 let name = '';
                 try { new Empty() } catch (e) { name = e.name }
                 ok = ok && name === 'ReferenceError';
                 const before = calls;
                 name = '';
                 try { new Twice() } catch (e) { name = e.name }
                 ok = ok && name === 'ReferenceError' && calls === before + 2;
                 const o = {};
                 ok = ok && new Custom(o) === o;
                 name = '';
                 try { new Primitive() } catch (e) { name = e.name }
                 ok = ok && name === 'TypeError';
               }
               return ok"#,
            r#"let ok = true;
               class A { constructor() { return { a: 1 } } }
               class B extends A { y = 2 }
               for (let i = 0; i < 12; i++) {
                 const b = new B();
                 ok = ok && b.a === 1 && b.y === 2;
               }
               return ok"#,
        ] {
            check(source);
        }
    }

    #[test]
    fn lazy_parents_first_called_through_super_keep_new_target() {
        for (source, expected) in [
            (
                "function P(...a) { this.a = a.join(''); this.t = new.target }
                 class B extends P { constructor(a, b) { super(a, b, 3, 4, 5, 6) } }
                 const b = new B(1, 2); b.a === '123456' && b.t === B",
                "true",
            ),
            (
                "function P(...a) { this.a = a.join(''); this.t = (() => new.target)() }
                 class B extends P { constructor(a, b) { super(a, b, 3, 4, 5, 6) } }
                 const b = new B(1, 2); b.a === '123456' && b.t === B",
                "true",
            ),
            (
                "function P(a) { this.a = a; this.t = new.target }
                 class B extends P { constructor(a) { super(a) } }
                 const b = new B(1); b.a === 1 && b.t === B",
                "true",
            ),
            (
                "function P(a) { this.a = a; this.t = (() => new.target)() }
                 class B extends P { constructor(a) { super(a) } }
                 const b = new B(1); b.a === 1 && b.t === B",
                "true",
            ),
            (
                "class P { constructor(a) { this.a = a; this.t = new.target } }
                 class B extends P { constructor(a) { super(a) } }
                 const b = new B(1); b.a === 1 && b.t === B",
                "true",
            ),
            (
                "class P { constructor(a) { this.a = a; this.t = (() => new.target)() } }
                 class B extends P { constructor(a) { super(a) } }
                 const b = new B(1); b.a === 1 && b.t === B",
                "true",
            ),
        ] {
            let mut engine = Engine::new().expect("engine");
            engine.realm_mut().vm.enable_lazy_compilation_forced();
            let actual = engine
                .eval_script(source)
                .unwrap_or_else(|error| error.to_string());
            assert_eq!(actual, expected, "{source}");
        }
    }

    #[test]
    fn native_and_unusual_parents_keep_their_own_path() {
        for source in [
            "class L extends Array { constructor(...a) { super(...a); this.tag = 1 } } class M extends Map { constructor(e) { super(e) } } const l = new L(1, 2, 3), m = new M([[1, 2]]);
                return l.length === 3 && l.tag === 1 && l instanceof L && m.get(1) === 2 && m instanceof M",
            "class A { constructor(x) { this.x = x } } const Bound = A.bind(null, 7); Bound.prototype = A.prototype; class B extends Bound { constructor() { super() } }
                class C extends Bound {} return new C().x === 7 && new B().x === 7",
            "const log = []; class A { constructor(x) { this.x = x } } const P = new Proxy(A, { construct(t, a, n) { log.push(a.length); return Reflect.construct(t, a, n) } });
                class B extends P { constructor(x) { super(x) } } class C extends P {} return new B(1).x === 1 && new C(2, 3).x === 2 && log.join() === '1,2'",
            "class E extends Error { constructor(m) { super(m); this.code = 1 } } const e = new E('text'); return e.message === 'text' && e.code === 1 && e instanceof E && e.stack.includes('text')",
        ] {
            check(source);
        }
    }
}
