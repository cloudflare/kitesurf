// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs parent constructors in the current interpreter loop. A nested loop for each `super()`
//! costs more than most constructors do, and it uses up the native stack.

use crate::builtins::FLAG_NON_CONSTRUCTIBLE;
use crate::builtins::function::FLAG_BOUND;
use crate::compiler::bytecode::{Entry, ExtOp};
use crate::heap::{FLAG_CTOR, FLAG_DYNAMIC_CTOR, ObjectKind};
use crate::value::{ObjectId, Value};

use super::super::Vm;
use super::super::dispatch_cold::Resume;
use super::super::frame::{
    CallFrameCold, FRAME_HAS_COLD, FRAME_IS_CONSTRUCT, FRAME_IS_SAMPLED, FRAME_IS_SUPER,
    MAX_CALL_DEPTH, NO_RESULT,
};
use super::super::instance_of::{
    cache_field_init_target, cached_field_init_target, constructor_prototype,
};
use super::start::{Place, Target, closure_parts, find, find_plain, push, target_cached};
use super::{CallSite, instance, is_default_derived_ctor};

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

enum PushOutcome {
    Pushed(Resume),
    Fallback,
    OutOfFuel,
}

enum Found {
    Target(Target),
    None,
    OutOfFuel,
}

/// Pushes a constructor frame with a cached target and inline allocation. `None` leaves
/// everything as it was, and otherwise the loop resumes directly in the pushed frame.
#[inline(never)]
pub(crate) fn push_construct_fast(
    vm: &mut Vm,
    callee: ObjectId,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> Option<Resume> {
    let limit = vm.heap.call_limit();
    let caller = vm.frames.last()?;
    if vm.frames.len() >= caller.call_depth(limit) {
        return None;
    }
    let site = CallSite {
        caller_base: caller.reg_base() as usize,
        a,
        argc,
        instr_pc: 0,
        resume_pc,
    };
    push_construct_checked(vm, callee, site)
}

/// Pushes a constructor frame after the slow path checked safe points with `limit`.
/// `None` leaves everything as it was so the general constructor path can run.
#[inline(always)]
pub(super) fn push_construct(
    vm: &mut Vm,
    limit: usize,
    callee: ObjectId,
    site: CallSite,
) -> Option<Resume> {
    if vm.frames.len() >= vm.frames.last()?.call_depth(limit) {
        return None;
    }
    push_construct_checked(vm, callee, site)
}

#[inline(always)]
fn push_construct_checked(vm: &mut Vm, callee: ObjectId, site: CallSite) -> Option<Resume> {
    let (index, chunk, marks) = closure_parts(vm, callee)?;
    if marks & FLAG_NON_CONSTRUCTIBLE != 0 {
        return None;
    }
    let ways = if marks & FLAG_CTOR != 0 {
        Entry::CONSTRUCTS | Entry::CONSTRUCTS_CLASS | Entry::CONSTRUCTS_DERIVED
    } else {
        Entry::CONSTRUCTS
    };
    let target = match target_cached(vm, callee, index, chunk) {
        Some(target) if target.entry.has(ways) => target,
        Some(_) => return None,
        None => find(vm, callee, index, chunk, ways)?,
    };
    let (this, sampled) = if target.entry.has(Entry::CONSTRUCTS_DERIVED) {
        let sampled = match constructor_prototype(vm, callee) {
            Some(Some(proto)) => instance::sampled_flag(vm, proto),
            _ => FRAME_IS_SAMPLED,
        };
        (Value::EMPTY, sampled)
    } else {
        let proto = constructor_prototype(vm, callee)?.or(vm.intrinsics.object_proto);
        instance::create_inline(vm, proto)
    };
    let base = site.window();
    if let Some(register) = vm.regs.get_mut(base) {
        *register = this;
    }
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(site.resume_pc);
    }
    let place = Place {
        ret_dst: u16::from(site.a),
        flags: FRAME_IS_CONSTRUCT | sampled,
        ..Place::new(base, usize::from(site.argc))
    };
    let frame = push(vm, &target, place);
    Some(Resume::at_code(vm, &frame, target.code))
}

/// Reports whether an `Ext` opcode may push a callee frame directly inside `run_u32`.
/// One bitmask test keeps `run_u32` unchanged while routing spread calls out of `exec_ext`.
#[inline(always)]
pub(crate) fn pushes_ext_frame(op: u8) -> bool {
    const MASK: u64 = (1 << ExtOp::SuperConstruct as u32)
        | (1 << ExtOp::InitFields as u32)
        | (1 << ExtOp::CallSpread as u32)
        | (1 << ExtOp::ConstructSpread as u32);
    op < 64 && (MASK >> op) & 1 != 0
}

/// Enters `InitFields` or non-spread `SuperConstruct` in the running interpreter loop.
/// Returning `None` leaves the state untouched so `cold_ops::exec_ext` takes over.
#[inline(never)]
pub(crate) fn push_class_ext_resume(
    vm: &mut Vm,
    op_byte: u8,
    word: u32,
    payload: u32,
    instr_pc: u32,
) -> Option<Resume> {
    if op_byte == ExtOp::CallSpread as u8 || op_byte == ExtOp::ConstructSpread as u8 {
        return super::spread::push_spread_resume(
            vm,
            op_byte == ExtOp::ConstructSpread as u8,
            word,
            payload,
            instr_pc,
        );
    }
    if op_byte == ExtOp::InitFields as u8 {
        return push_field_init_resume(vm, instr_pc);
    }
    if (payload >> 16) as u8 == 1 {
        return None;
    }
    let dest = u16::from((word >> 16) as u8);
    let arg_base = payload as u8;
    let argc = usize::from((payload >> 8) as u8);
    match push_super_inner(vm, dest, arg_base, argc, instr_pc + 2) {
        PushOutcome::Pushed(resume) => Some(resume),
        PushOutcome::Fallback | PushOutcome::OutOfFuel => None,
    }
}

#[inline(always)]
fn push_super_inner(
    vm: &mut Vm,
    dest: u16,
    arg_base: u8,
    argc: usize,
    resume_pc: u32,
) -> PushOutcome {
    let (base, flags, closure, frame_argc, cold_idx) = {
        let Some(frame) = vm.frames.last() else {
            return PushOutcome::Fallback;
        };
        (
            frame.reg_base() as usize,
            frame.flags(),
            frame.closure(),
            frame.argc(),
            frame.cold_idx(),
        )
    };
    let started = vm.regs.get(base).is_none_or(|this| this.is_object());
    if started || flags & FRAME_IS_CONSTRUCT == 0 {
        return PushOutcome::Fallback;
    }
    let new_target = if flags & FRAME_HAS_COLD == 0 {
        Value::from_object(closure)
    } else {
        vm.cold_frames
            .get(cold_idx as usize)
            .map(|cold| cold.new_target)
            .filter(|value| !value.is_undefined())
            .unwrap_or_else(|| Value::from_object(closure))
    };
    let raw = closure.raw() as usize;
    let Some(&[g0, g1]) = vm.heap.cells.get(raw..raw + 2) else {
        return PushOutcome::Fallback;
    };
    let Some(parent) = ObjectId::from_raw((g0[0] >> 32) as u32) else {
        return PushOutcome::Fallback;
    };
    let (first, argc) = if (g1[1] >> 32) as u32 == 1 && argc == 0 {
        (base + 1, usize::from(frame_argc))
    } else {
        (base + usize::from(arg_base), argc)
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

/// Checks whether `new_target`'s prototype still needs constructor samples without bailing
/// out of the fast path if reading `prototype` could be observable.
#[inline(always)]
fn derived_sampled_flag(vm: &mut Vm, new_target: Value) -> u16 {
    let Some(owner) = new_target.as_object() else {
        return FRAME_IS_SAMPLED;
    };
    if !matches!(
        vm.heap.kind_of(owner),
        ObjectKind::Closure | ObjectKind::NativeFn
    ) {
        return FRAME_IS_SAMPLED;
    }
    match constructor_prototype(vm, owner) {
        Some(Some(proto)) => instance::sampled_flag(vm, proto),
        _ => FRAME_IS_SAMPLED,
    }
}

#[inline(always)]
fn push_field_init_resume(vm: &mut Vm, instr_pc: u32) -> Option<Resume> {
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return None;
    }
    let (closure, reg_base, base) = {
        let frame = vm.frames.last()?;
        (
            frame.closure(),
            frame.reg_base() as usize,
            frame.reg_end() as usize,
        )
    };
    let target = match cached_field_init_target(vm, closure) {
        Some(target) => target,
        None => resolve_field_init_target(vm, closure)?,
    };
    let object = *vm.regs.get(reg_base)?;
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc_with_upvals_len(instr_pc + 2, super::super::slot::active_upvals_len());
    }
    let place = Place {
        ret_dst: NO_RESULT,
        ..Place::new(base, 0)
    };
    let frame = push(vm, &target, place);
    vm.regs[base] = object;
    Some(Resume::at_code(vm, &frame, target.code))
}

/// Resolves a class constructor's hidden field initializer and caches its `Target` once the
/// chunk is resident and non-lazy; `find_plain` rejects `Entry::ASYNC_SYNC` and bound/ctors.
#[cold]
#[inline(never)]
fn resolve_field_init_target(vm: &mut Vm, constructor: ObjectId) -> Option<Target> {
    let init = super::super::super_construct::field_init(vm, constructor)?;
    let callee = init.as_object()?;
    let target = find_plain(vm, callee)?;
    if vm
        .chunks
        .get(target.chunk)
        .and_then(|chunk| chunk.as_resident())
        .is_some_and(|body| body.lazy_id().is_none())
    {
        cache_field_init_target(vm, constructor, target);
    }
    Some(target)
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
    match push_constructor(vm, start) {
        PushOutcome::Pushed(_) => SuperPush::Pushed,
        PushOutcome::Fallback => SuperPush::Fallback,
        PushOutcome::OutOfFuel => SuperPush::OutOfFuel,
    }
}

/// Finds the first constructor that does more than pass its arguments on, probing the call
/// cache first to skip repeated header, closure, and chunk-arena lookups.
fn working_constructor(vm: &mut Vm, mut callee: ObjectId) -> Found {
    loop {
        let Some((index, chunk, marks)) = closure_parts(vm, callee) else {
            return Found::None;
        };
        if marks & (FLAG_DYNAMIC_CTOR | FLAG_NON_CONSTRUCTIBLE | FLAG_BOUND) != 0 {
            return Found::None;
        }
        let ways = if marks & FLAG_CTOR != 0 {
            Entry::CONSTRUCTS | Entry::CONSTRUCTS_CLASS | Entry::CONSTRUCTS_DERIVED
        } else {
            Entry::CONSTRUCTS
        };
        match target_cached(vm, callee, index, chunk) {
            Some(target) if target.entry.has(ways) => return Found::Target(target),
            Some(_) => {}
            None => {
                if let Some(target) = find(vm, callee, index, chunk, ways) {
                    return Found::Target(target);
                }
            }
        }
        if marks & FLAG_CTOR == 0 || !is_default_derived_ctor(vm, callee, chunk) {
            return Found::None;
        }
        if vm.fuel != u64::MAX && charge_ctor_hop(vm) {
            return Found::OutOfFuel;
        }
        let Some(parent) = vm.heap.proto_of(callee) else {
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

fn push_constructor(vm: &mut Vm, start: Start) -> PushOutcome {
    let target = match working_constructor(vm, start.parent) {
        Found::Target(target) => target,
        Found::None => return PushOutcome::Fallback,
        Found::OutOfFuel => return PushOutcome::OutOfFuel,
    };
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return PushOutcome::Fallback;
    }
    let callee = target.closure;
    let (this, sampled) = if target.entry.has(Entry::CONSTRUCTS_DERIVED) {
        (Value::EMPTY, derived_sampled_flag(vm, start.new_target))
    } else {
        let Some(owner) = start.new_target.as_object() else {
            return PushOutcome::Fallback;
        };
        if !matches!(
            vm.heap.kind_of(owner),
            ObjectKind::Closure | ObjectKind::NativeFn
        ) {
            return PushOutcome::Fallback;
        }
        let Some(proto) = constructor_prototype(vm, owner).flatten() else {
            return PushOutcome::Fallback;
        };
        instance::create_inline(vm, Some(proto))
    };
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(start.resume_pc);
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
    let frame = push(vm, &target, place);
    vm.regs[base] = this;
    match start.argc {
        0 => {}
        1 => vm.regs[base + 1] = vm.regs[start.first],
        _ => vm
            .regs
            .copy_within(start.first..start.first + start.argc, base + 1),
    }
    PushOutcome::Pushed(Resume::at_code(vm, &frame, target.code))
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

    #[test]
    fn construct_and_super_cached_paths_survive_eviction_and_lazy() {
        let setup = "
            function P(a) { this.a = a }
            class Base { x = 1; constructor(v) { this.v = v } }
            class Sub extends Base { y = this.v + 1 }
            class Mid extends Base { constructor(v) { super(v); this.m = v * 2 } }
            class Hop extends Mid {}
            class Leaf extends Hop { z = 9 }
            class Spread extends Base { y = 4; constructor(a) { super(...a) } }
            function runFast() {
                let s = 0;
                for (let i = 0; i < 10; i++) {
                    const p = new P(i);
                    const b = new Base(i);
                    const u = new Sub(i);
                    const m = new Mid(i);
                    const l = new Leaf(i);
                    s += p.a + b.x + b.v + u.x + u.y + m.m + l.x + l.m + l.z;
                }
                return s;
            }
            function runSpread() {
                let s = 0;
                for (let i = 0; i < 10; i++) {
                    const sp = new Spread([i]);
                    s += sp.x + sp.v + sp.y;
                }
                return s;
            }
        ";
        let mut engine = Engine::new().expect("engine");
        engine.eval_script(setup).expect("setup");
        let before = total(Event::NestedRun);
        assert_eq!(engine.eval_script("runFast()").expect("warm"), "445");
        assert_eq!(total(Event::NestedRun) - before, 1);
        assert_eq!(engine.eval_script("runSpread()").expect("spread"), "95");

        engine.realm_mut().vm.chunks.note_eviction();
        let before = total(Event::NestedRun);
        assert_eq!(
            engine.eval_script("runFast()").expect("after eviction"),
            "445"
        );
        assert_eq!(total(Event::NestedRun) - before, 1);

        let mut lazy = Engine::new().expect("lazy");
        lazy.realm_mut().vm.enable_lazy_compilation_forced();
        lazy.eval_script(setup).expect("lazy setup");
        assert_eq!(lazy.eval_script("runFast()").expect("lazy fast"), "445");
        assert_eq!(lazy.eval_script("runSpread()").expect("lazy spread"), "95");
    }

    #[test]
    fn construct_and_super_bailouts_after_warmup() {
        let actual = crate::eval_fresh(
            "(() => {
                class Base { x = 1; constructor(v) { this.v = v } }
                const errs = [];
                const attempt = (f) => { try { f(); return 'ok' } catch (e) { return e.name } };
                const arrow = () => 1;
                const method = { m() {} }.m;
                async function af() {}
                function* gf() {}
                for (const fn of [arrow, method, af, gf]) errs.push(attempt(() => new fn()));
                function Prim(v) { this.v = v }
                for (let i = 0; i < 3; i++) new Prim(i);
                Prim.prototype = 5;
                const p1 = new Prim(4);
                function Swapped(v) { this.v = v }
                for (let i = 0; i < 3; i++) new Swapped(i);
                Swapped.prototype = { tag: 7 };
                const s1 = new Swapped(3);
                class Bad extends Base { constructor() {} }
                errs.push(attempt(() => new Bad()));
                class Dyn extends Base { constructor(v) { super(v); this.d = 1 } }
                for (let i = 0; i < 3; i++) new Dyn(i);
                Object.setPrototypeOf(Dyn, arrow);
                errs.push(attempt(() => new Dyn(1)));
                Object.setPrototypeOf(Dyn, null);
                errs.push(attempt(() => new Dyn(1)));
                let parentCalls = 0;
                class Count { constructor() { parentCalls++ } }
                class Twice extends Count { constructor() { super(); super() } }
                errs.push(attempt(() => new Twice()));
                return [
                    errs.join(','),
                    s1.tag,
                    s1.v,
                    Object.getPrototypeOf(p1) === Object.prototype,
                    p1.v,
                    parentCalls,
                ].join('|');
            })()",
        )
        .expect("bailouts");
        assert_eq!(
            actual,
            "TypeError,TypeError,TypeError,TypeError,ReferenceError,TypeError,TypeError,ReferenceError|7|3|true|4|2"
        );
    }

    #[test]
    fn super_hop_out_of_fuel_raises_fuel_error_via_fallback() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "class C0 {}
                 let P = C0;
                 for (let i = 0; i < 40; i++) P = class extends P {};
                 class Leaf extends P { constructor() { super(); this.ok = 1 } }",
            )
            .expect("setup");
        assert_eq!(engine.eval_script("new Leaf().ok").expect("unbounded"), "1");
        engine.realm_mut().vm.reset_fuel(1);
        let error = engine.eval_script("new Leaf()").expect_err("out of fuel");
        assert_eq!(error.kind, crate::error::ErrorKind::InternalError);
        assert_eq!(engine.realm().vm.fuel, 0);
        engine.realm_mut().vm.reset_fuel(1);
        let caught = engine
            .eval_script("try { new Leaf(); 'none' } catch (e) { e.name }")
            .expect("caught fuel error");
        assert_eq!(caught, "InternalError");
    }
}
