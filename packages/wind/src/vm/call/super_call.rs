// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs parent constructors in the current interpreter loop. A nested loop for each `super()`
//! costs more than most constructors do, and it uses up the native stack.

use crate::heap::{FLAG_DYNAMIC_CTOR, ObjHeader, ObjectKind};
use crate::value::{ChunkId, ObjectId, ShapeId, Value};

use super::super::Vm;
use super::super::call_cold::{BOUND_CHUNK_FLAG, closure_is_constructor};
use super::super::frame::{
    CallFrame, CallFrameCold, FRAME_HAS_COLD, FRAME_IS_CONSTRUCT, FRAME_IS_STRICT, FRAME_IS_SUPER,
    MAX_CALL_DEPTH,
};
use super::{
    instance, CallSite, body_of, caller_top, chunk_layout, closure_chunk, fast_prototype,
    is_default_derived_ctor, pin_chunk,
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

/// Starts the constructor that `super(...)` calls. `false` leaves everything as it was, and the
/// general path takes over. It also raises all the errors.
pub(crate) fn push_super(
    vm: &mut Vm,
    dest: u16,
    first: usize,
    argc: usize,
    resume_pc: u32,
) -> bool {
    let Some(frame) = vm.frames.last().copied() else {
        return false;
    };
    let base = frame.reg_base as usize;
    let started = vm.regs.get(base).is_none_or(|this| this.is_object());
    if started || !frame.has_flag(FRAME_IS_CONSTRUCT) || !frame.has_cold() {
        return false;
    }
    let cold = vm.cold_frames.get(frame.cold_idx as usize);
    let Some(new_target) = cold.map(|cold| cold.new_target).filter(|v| v.is_object()) else {
        return false;
    };
    let header = vm.heap.header(frame.closure);
    let Some(parent) = header.proto else {
        return false;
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
pub(super) fn push_inherited(vm: &mut Vm, callee: ObjectId, site: CallSite) -> bool {
    let Some(parent) = vm.heap.header(callee).proto else {
        return false;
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
fn working_constructor(vm: &Vm, mut callee: ObjectId) -> Option<(ObjectId, ChunkId)> {
    loop {
        let header = vm.heap.header(callee);
        if header.kind != ObjectKind::Closure
            || header.flags & FLAG_DYNAMIC_CTOR != 0
            || !closure_is_constructor(vm, callee)
        {
            return None;
        }
        let chunk = closure_chunk(vm, callee)?;
        if !is_default_derived_ctor(vm, callee, chunk) {
            let bound = body_of(vm, chunk).ok()?.flags.0 & BOUND_CHUNK_FLAG != 0;
            return (!bound).then_some((callee, chunk));
        }
        callee = header.proto?;
    }
}

fn push_constructor(vm: &mut Vm, start: Start) -> bool {
    let Some(caller) = vm.frames.last().copied() else {
        return false;
    };
    let Some((callee, chunk)) = working_constructor(vm, start.parent) else {
        return false;
    };
    let Ok((max_regs, strict, _, _, _, derived)) = chunk_layout(vm, chunk) else {
        return false;
    };
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return false;
    }
    let instance = if derived {
        Value::EMPTY
    } else {
        let owner = start.new_target.as_object();
        let own = owner.and_then(|id| fast_prototype(vm, id, vm.atom_prototype));
        let Some(proto) = own.flatten() else {
            return false;
        };
        let mut header = ObjHeader::new(ObjectKind::Ordinary);
        header.shape = ShapeId::EMPTY;
        header.proto = Some(proto);
        let class = instance::class_for(vm, Some(proto));
        Value::from_object(vm.rooted_alloc_object(class, header))
    };
    let base = caller_top(vm, caller);
    let end = base + max_regs.max(start.argc + 1);
    if vm.regs.len() < end {
        vm.regs.resize(end, Value::UNDEFINED);
    }
    // An implicit constructor can have more arguments than registers, and they then reach into
    // the new frame. So they move before the rest of it is cleared.
    vm.regs
        .copy_within(start.first..start.first + start.argc, base + 1);
    vm.regs[base] = instance;
    vm.regs[base + 1 + start.argc..end].fill(Value::UNDEFINED);
    if let Some(caller) = vm.frames.last_mut() {
        caller.pc = start.resume_pc;
    }
    let cold_idx = vm.cold_frames.len() as u16;
    let mut cold = CallFrameCold::new();
    cold.new_target = start.new_target;
    vm.cold_frames.push(cold);
    pin_chunk(vm, chunk);
    if derived {
        vm.open_upvals_top = vm.open_upvals_top.max(base as u32 + 1);
    }
    let strict = if strict { FRAME_IS_STRICT } else { 0 };
    vm.frames.push(CallFrame {
        chunk,
        closure: callee,
        pc: 0,
        reg_base: base as u32,
        ret_dst: start.dest,
        argc: start.argc as u16,
        flags: FRAME_IS_CONSTRUCT | FRAME_HAS_COLD | strict | start.flags,
        cold_idx,
    });
    vm.active_frames = vm.active_frames.saturating_add(1);
    true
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
