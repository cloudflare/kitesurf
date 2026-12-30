// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs getters and setters in the current interpreter loop. Most of them only read or write
//! one field, so starting a nested loop for each would take several times as long as its work.

use crate::compiler::bytecode::{IcKind, InlineCache};
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::value::{ChunkId, Value};

use super::super::{OpResult, Vm, exception, property};
use super::super::dispatch_cold::Resume;
use super::super::frame::{MAX_CALL_DEPTH, NO_RESULT};
mod prop_enter;

use super::super::ic::{
    Entered, FastTarget, GETTER_SLOTS, cached_getter, cached_setter, fast_native_index,
    pic_accessor_slot, record_accessor, record_native_getter, record_native_setter, setter_at,
    store_accessor_slot,
};
pub(crate) use prop_enter::{enter_prop_get_fast, enter_prop_set_fast, reflect_get_packed};
use super::start::{Place, Target, find_plain, push};

struct Call {
    function: Value,
    this: Value,
    argument: Option<Value>,
    dest: u16,
    resume_pc: u32,
}

/// Pushes a JS getter frame or calls a stateless built-in getter directly. `Absent` or `Failed`
/// leaves the read to the general miss path.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn enter_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    cache: InlineCache,
    object: Value,
    dest: u16,
    instr_pc: u32,
    chunk: ChunkId,
    ic_index: usize,
) -> Entered {
    let Some((function, cacheable)) = cached_getter(vm, cache, object) else {
        return Entered::Absent;
    };
    let call = Call {
        function,
        this: object,
        argument: None,
        dest,
        resume_pc: instr_pc + 1,
    };
    if let Some(target) = enter(vm, &call) {
        if cacheable {
            cache_entered_accessor(vm, chunk, ic_index, cache, object, target, false);
        }
        return Entered::Entered;
    }
    if cacheable
        && (cache.aux() & 0xFF == IcKind::Accessor as u32
            || cache.aux() == IcKind::Polymorphic as u32)
        && let Some(result) = enter_native_accessor(vm, host, &call, (cache, chunk, ic_index))
    {
        return Entered::Done(result);
    }
    if let Some(result) = super::native::call_getter(vm, host, function, object, instr_pc) {
        return Entered::Done(result);
    }
    Entered::Failed(function)
}

/// Runs a cached getter that neither pushed a frame nor returned directly. Stateless built-ins
/// reached through `get_prop_ic` still skip `call_value`.
pub(crate) fn call_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    getter: Value,
    receiver: Value,
    instr_pc: u32,
) -> OpResult {
    if let Some(result) = super::native::call_getter(vm, host, getter, receiver, instr_pc) {
        return result;
    }
    if !property::is_callable(vm, getter) {
        return OpResult::Value(Value::UNDEFINED);
    }
    match vm.call_value(getter, receiver, &[], host) {
        Ok(value) => OpResult::Value(value),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn enter_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    cache: InlineCache,
    object: Value,
    value: Value,
    instr_pc: u32,
    chunk: ChunkId,
    ic_index: usize,
) -> Entered {
    if object.as_object() == vm.global_object {
        return Entered::Absent;
    }
    if cache.aux() & 0xFF == IcKind::Accessor as u32
        && cache.slot_or_pic() < GETTER_SLOTS
        && let Some(id) = object.as_object()
        && vm.heap.shape_of(id) == cache.shape
        && let Some(entered) =
            fast_setter(vm, host, cache, id, value, instr_pc, cache.slot_or_pic())
    {
        return entered;
    }
    if cache.aux() == IcKind::Polymorphic as u32
        && let Some(id) = object.as_object()
        && let Some(slot) = pic_accessor_slot(vm, cache.slot_or_pic(), vm.heap.shape_of(id))
        && let Some(entered) = fast_setter(vm, host, cache, id, value, instr_pc, slot)
    {
        return entered;
    }
    let Some((function, cacheable)) = cached_setter(vm, cache, object) else {
        return Entered::Absent;
    };
    let call = Call {
        function,
        this: object,
        argument: Some(value),
        dest: NO_RESULT,
        resume_pc: instr_pc + 1,
    };
    if let Some(target) = enter(vm, &call) {
        if cacheable {
            cache_entered_accessor(vm, chunk, ic_index, cache, object, target, true);
        }
        return Entered::Entered;
    }
    if cacheable
        && (cache.aux() & 0xFF == IcKind::Accessor as u32
            || cache.aux() == IcKind::Polymorphic as u32)
        && let Some(result) = enter_native_accessor(vm, host, &call, (cache, chunk, ic_index))
    {
        return Entered::Done(result);
    }
    Entered::Failed(function)
}

/// Records a cacheable prototype native accessor and invokes it once on the miss path.
/// Kept out of line so accessor-miss setup stays compact without duplicating getter/setter code.
#[inline(never)]
fn enter_native_accessor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    call: &Call,
    (cache, ch, ix): (InlineCache, ChunkId, usize),
) -> Option<OpResult> {
    let index = fast_native_index(vm, call.function)?;
    let is_setter = call.argument.is_some();
    if let Some((id, callee)) = call.this.as_object().zip(call.function.as_object())
        && let Some(slot) = if is_setter {
            record_native_setter(vm, id, cache.atom, callee, index)
        } else {
            record_native_getter(vm, id, cache.atom, callee, index)
        }
    {
        let shape = vm.heap.shape_of(id);
        store_accessor_slot(vm, ch, ix, cache, shape, slot, false, is_setter);
    }
    let instr_pc = call.resume_pc - 1;
    Some(match call.argument {
        Some(value) => call_native_accessor(vm, host, index, call.this, &[value], instr_pc, true),
        None => call_native_accessor(vm, host, index, call.this, &[], instr_pc, false),
    })
}

/// Tries a cached fast setter for `cache` at `slot`, or returns `None` to fall back.
/// Reads the slot entry before running either a JS setter frame or a native setter.
fn fast_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    cache: InlineCache,
    id: crate::value::ObjectId,
    value: Value,
    instr_pc: u32,
    slot: u32,
) -> Option<Entered> {
    let header = vm.heap.header(id);
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    if !vm
        .frames
        .last()
        .is_some_and(|caller| depth < caller.call_depth(limit))
    {
        return None;
    }
    let target = setter_at(vm, header, id, cache.atom, slot)?;
    match target {
        FastTarget::Js(target) => {
            let base = vm.register_top();
            let place = Place {
                ret_dst: NO_RESULT,
                ..Place::new(base, 1)
            };
            push(vm, &target, place);
            vm.regs[base] = Value::from_object(id);
            vm.regs[base + 1] = value;
            Some(Entered::Entered)
        }
        FastTarget::Native(index) => {
            let object = Value::from_object(id);
            Some(Entered::Done(call_native_accessor(
                vm,
                host,
                index,
                object,
                &[value],
                instr_pc,
                true,
            )))
        }
    }
}

/// Calls a stateless native accessor with the same safety checks as `vm.call_value`.
/// Enforces fuel/termination, roots receiver and args, and bounds native recursion.
pub(crate) fn call_native_accessor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    index: u32,
    receiver: Value,
    args: &[Value],
    instr_pc: u32,
    is_setter: bool,
) -> OpResult {
    if let Err(error) = vm.check_runnable() {
        return exception::raise_error(vm, instr_pc, error);
    }
    let Some(native) = vm.natives.get(index as usize).copied() else {
        let error = JsError::new(ErrorKind::InternalError, "native function is missing");
        return exception::raise_error(vm, instr_pc, error);
    };
    let base = vm.enter_roots();
    vm.root_temp(receiver);
    for &arg in args {
        vm.root_temp(arg);
    }
    let outcome = {
        let Some(guard) = super::super::stack_guard::NativeCallGuard::enter(vm) else {
            vm.exit_roots(base);
            let error = JsError::new(ErrorKind::RangeError, super::ERR_MAX_STACK);
            return exception::raise_error(vm, instr_pc, error);
        };
        let vm = &mut *guard.vm;
        match native.invoke(vm, host, receiver, args) {
            Ok(value) => Ok(value),
            Err(error) => native.call_host(vm, host, receiver, args, error),
        }
    };
    vm.exit_roots(base);
    match outcome {
        Ok(_) if is_setter => OpResult::Value(Value::TRUE),
        Ok(value) => OpResult::Value(value),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

/// Runs a cached native getter from `packed::read_prop_ic` without re-probing the cache.
/// Pre-call object ids stay dead; `apply_op_result!` reloads `pin` and stores the result.
#[inline(always)]
pub(crate) fn call_native_getter_fast(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    index: u32,
    object: Value,
    instr_pc: u32,
) -> OpResult {
    super::store_pc(vm, instr_pc + 1);
    vm.safe_point(host);
    call_native_accessor(vm, host, index, object, &[], instr_pc, false)
}

/// Runs a cached native setter from `packed::set_prop_ic` without re-probing the cache.
/// Pre-call object ids stay dead; `apply_void_result!` reloads `pin` and handles errors.
#[inline(always)]
pub(crate) fn call_native_setter_fast(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    index: u32,
    object: Value,
    value: Value,
    instr_pc: u32,
) -> OpResult {
    super::store_pc(vm, instr_pc + 1);
    vm.safe_point(host);
    call_native_accessor(vm, host, index, object, &[value], instr_pc, true)
}

/// Does the same for the getter or setter of a private member. The caller has found it in the
/// object itself, because private members are neither inherited nor looked up by name.
pub(crate) fn enter_private(
    vm: &mut Vm,
    function: Value,
    this: Value,
    argument: Option<Value>,
    dest: Option<u8>,
    instr_pc: u32,
) -> bool {
    let call = Call {
        function,
        this,
        argument,
        dest: dest.map_or(NO_RESULT, u16::from),
        resume_pc: instr_pc + 1,
    };
    enter(vm, &call).is_some()
}

/// Starts the function that sets the fields of `object`. It gets registers above all others, so
/// the arguments of the constructor stay where they are, however many there are.
pub(crate) fn enter_field_init(vm: &mut Vm, init: Value, object: Value, instr_pc: u32) -> bool {
    enter_field_init_resume(vm, init, object, vm.register_top(), instr_pc).is_some()
}

#[inline(always)]
pub(crate) fn enter_field_init_resume(
    vm: &mut Vm,
    init: Value,
    object: Value,
    base: usize,
    instr_pc: u32,
) -> Option<Resume> {
    let callee = init.as_object()?;
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return None;
    }
    let target = find_plain(vm, callee)?;
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(instr_pc + 2);
    }
    let place = Place {
        ret_dst: NO_RESULT,
        ..Place::new(base, 0)
    };
    let frame = push(vm, &target, place);
    vm.regs[base] = object;
    Some(Resume::at_code(vm, &frame, target.code))
}

/// Records the accessor that just ran into the shared side table and stores its pair slot in
/// the monomorphic cache or polymorphic table entry for the receiver's shape.
fn cache_entered_accessor(
    vm: &mut Vm,
    chunk: ChunkId,
    ic_index: usize,
    cache: InlineCache,
    object: Value,
    target: Target,
    is_setter: bool,
) {
    if cache.aux() & 0xFF != IcKind::Accessor as u32 && cache.aux() != IcKind::Polymorphic as u32 {
        return;
    }
    let Some(id) = object.as_object() else {
        return;
    };
    let Some((slot, is_trivial)) = record_accessor(vm, id, cache.atom, target, is_setter) else {
        return;
    };
    let shape = vm.heap.shape_of(id);
    store_accessor_slot(
        vm, chunk, ic_index, cache, shape, slot, is_trivial, is_setter,
    );
}

/// `this` is always an object here, so sloppy functions need no conversion. Classes, bound
/// functions, generators and async functions do more than to run a frame, or throw.
fn enter(vm: &mut Vm, call: &Call) -> Option<Target> {
    let callee = call.function.as_object()?;
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return None;
    }
    let target = find_plain(vm, callee)?;
    // A call may reuse the registers after its arguments, but in the middle of an expression
    // any of them can hold a value that is still needed.
    let base = vm.register_top();
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(call.resume_pc);
    }
    let place = Place {
        ret_dst: call.dest,
        ..Place::new(base, usize::from(call.argument.is_some()))
    };
    push(vm, &target, place);
    vm.regs[base] = call.this;
    if let Some(argument) = call.argument {
        vm.regs[base + 1] = argument;
    }
    Some(target)
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::ToString;

    use crate::Engine;
    use crate::counters::{Event, total};

    fn check(source: &str) {
        let source = format!("(() => {{ {source} }})()");
        let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
        assert_eq!(result, "true", "{source}");
    }

    /// The caches fill during `f(3)`. After that, only the script that calls `f(50)` may start
    /// a loop of its own.
    fn check_single_loop(setup: &str, expected: &str) {
        let mut engine = Engine::new().expect("engine");
        engine.eval_script(setup).expect(setup);
        engine.eval_script("f(3)").expect(setup);
        let before = total(Event::NestedRun);
        assert_eq!(engine.eval_script("f(50)").expect(setup), expected);
        assert_eq!(total(Event::NestedRun) - before, 1, "{setup}");
    }

    #[test]
    fn native_getters_run_without_nested_loops() {
        check_single_loop(
            "const dv = new DataView(new ArrayBuffer(16)), ta = new Uint16Array(4);
             const map = new Map([[1, 2], [3, 4]]), set = new Set([1, 2, 3]);
             function f(n) { let s = 0; for (let i = 0; i < n; i++) {
                 s += dv.byteLength + ta.byteLength + map.size + set.size } return s }",
            "1450",
        );
    }

    #[test]
    fn native_getter_errors_and_stacks() {
        let brand = "(() => {
            const seen = [];
            function readDv(o) {
                try { return o.byteLength }
                catch (e) { return e.name + ':' + e.stack.includes('readDv') }
                finally { seen.push('f') }
            }
            function readMap(o) {
                try { return o.size }
                catch (e) { return e.name + ':' + e.stack.includes('readMap') }
                finally { seen.push('m') }
            }
            const dv = new DataView(new ArrayBuffer(8)), map = new Map([[1, 2]]);
            for (let i = 0; i < 4; i++) { readDv(dv); readMap(map) }
            const results = [readDv(Object.create(DataView.prototype)),
                readMap(Object.create(Map.prototype))];
            return results.join() + '|' + seen.join();
        })()";
        assert_eq!(
            crate::eval_fresh(brand).expect("brand"),
            "TypeError:true,TypeError:true|f,m,f,m,f,m,f,m,f,m"
        );
        let detached = "(() => {
            const ab = new ArrayBuffer(16), dv = new DataView(ab);
            function read(o) { return o.byteLength }
            for (let i = 0; i < 4; i++) read(dv);
            ab.transfer();
            try { read(dv); return 'no' }
            catch (e) { return e.name + ':' + e.stack.includes('read') }
        })()";
        assert_eq!(
            crate::eval_fresh(detached).expect("detached"),
            "TypeError:true"
        );
        let reentrant = "(() => {
            const re = /a/;
            let fail = false;
            Object.defineProperty(re, 'global', {
                get() { if (fail) throw 42; return false } });
            const read = (o) => o.flags;
            for (let i = 0; i < 4; i++) read(re);
            fail = true;
            try { read(re); return 'no' }
            catch (e) { return String(e) + ':' + (e === 42) }
        })()";
        assert_eq!(crate::eval_fresh(reentrant).expect("reentrant"), "42:true");
        let elided = "(() => {
            function readStack(o) { return o.stack }
            const warm = {};
            Error.captureStackTrace(warm);
            readStack(warm);
            function outer() {
                function hide() {
                    const target = {};
                    Error.captureStackTrace(target, hide);
                    return readStack(target);
                }
                return hide();
            }
            const text = outer();
            return [text.includes('hide'), text.includes('outer')].join();
        })()";
        assert_eq!(crate::eval_fresh(elided).expect("elided"), "false,true");
    }

    #[test]
    fn native_getters_keep_receiver_proxy_and_primitive_rules() {
        let tag = "(() => {
            const proto = {};
            Object.defineProperty(proto, 'tag', { get: Object.prototype.toString });
            const derived = Object.create(proto), array = [];
            Object.setPrototypeOf(array, proto);
            const read = (o) => o.tag;
            for (let i = 0; i < 4; i++) { read(proto); read(derived); read(array) }
            return [read(proto), read(derived), read(array)].join('|');
        })()";
        assert_eq!(
            crate::eval_fresh(tag).expect("tag"),
            "[object Object]|[object Object]|[object Array]"
        );
        let proxy = "(() => {
            const read = (o) => o.size;
            const map = new Map([[1, 2]]);
            for (let i = 0; i < 4; i++) read(map);
            const trap = new Proxy(map, { get(target, key, receiver) {
                return key === 'size' ? 42 : Reflect.get(target, key, receiver) } });
            const forwarding = new Proxy(map, {});
            let caught;
            try { read(forwarding) } catch (e) { caught = e.name }
            return [read(trap), caught].join('|');
        })()";
        assert_eq!(crate::eval_fresh(proxy).expect("proxy"), "42|TypeError");
        let primitive = "(() => {
            Object.defineProperty(Number.prototype, 'tag', {
                configurable: true, get: Object.prototype.toString });
            Object.defineProperty(String.prototype, 'tag', {
                configurable: true, get: Object.prototype.toString });
            const read = (o) => o.tag;
            const boxedN = new Number(1), boxedS = new String('a');
            for (let i = 0; i < 4; i++) { read(boxedN); read(boxedS) }
            return [read(boxedN), read(1), read(boxedS), read('a')].join('|');
        })()";
        assert_eq!(
            crate::eval_fresh(primitive).expect("primitive"),
            "[object Number]|[object Number]|[object String]|[object String]"
        );
    }

    #[test]
    fn accessors_run_in_the_same_loop() {
        check_single_loop(
            "class A { constructor() { this.v = 0 } get x() { return this.v } set x(v) { this.v = v } }
             class B extends A {} class C extends B {} const all = [new A, new C];
             function f(n) { let s = 0; for (let i = 0; i < n; i++) for (let j = 0; j < 2; j++) {
                 const o = all[j]; o.x = i; o.x += 1; o.x++; s += o.x } return s }",
            "2650",
        );
        check_single_loop(
            "const own = { v: 0, get x() { return this.v }, set x(v) { this.v = v } };
             class S { static get x() { return 2 } } class T extends S {}
             function f(n) { let s = 0; for (let i = 0; i < n; i++) {
                 own.x = i; s += own.x + S.x + T.x } return s }",
            "1425",
        );
        check_single_loop(
            "class P { get id() { return this.own } set id(v) { this.own = v } } const all = [];
             for (let i = 0; i < 12; i++) { const o = new P; for (let j = 0; j < i; j++) o['k' + i + '_' + j] = j;
                 o.own = i; all.push(o) }
             function f(n) { let s = 0; for (let i = 0; i < n; i++) for (let j = 0; j < 12; j++) {
                 const o = all[j]; s += o.id; o.id = j } return s }",
            "3300",
        );
    }

    #[test]
    fn registers_of_the_caller_survive() {
        for source in [
            "class A { constructor(v) { this.v = v } get x() { const a = 1, b = 2, c = 3, d = 4; return this.v + a + b + c + d - 10 } }
                const f = (a, b, c) => [a.x, a.x * b.x + c.x, Math.max(a.x, b.x, c.x), `${a.x}${b.x}`].join('|');
                const t = [new A(2), new A(3), new A(4)]; let r; for (let i = 0; i < 4; i++) r = f(...t); return r === '2|10|4|23'",
            "class N { constructor(n) { this.n = n } get next() { return this.n } } const end = new N(null), start = new N(new N(new N(end)));
                const last = () => { let o = start; o = o.next; o = o.next; o = o.next; return o }; last(); return last() === end && last() === end",
            "class A { set x(v) { this.v = v; return 99 } } const f = (o, v) => { const before = 'kept', r = (o.x = v); return [before, r, o.v].join() };
                const o = new A; let r; for (let i = 0; i < 4; i++) r = f(o, i); return r === 'kept,3,3'",
            "class A { get f() { let v = this.v; const add = () => ++v; add(); return add } } const a = new A; a.v = 1; const read = () => a.f;
                read(); read(); const one = read(), two = read(); return one() === 3 && one() === 4 && two() === 3",
            "const locals = Array.from({ length: 300 }, (_, i) => 'v' + i + ' = ' + i).join();
                const f = eval('(o) => { let ' + locals + '; o.x = v299; const r = o.x + v1; return [r, v0, v255, v299].join() }');
                const o = Object.create({ get x() { return this.v }, set x(v) { this.v = v } }); f(o); f(o); return f(o) === '300,0,255,299'",
            "class A { get count() { return arguments.length } set count(v) { this.seen = [arguments.length, arguments[0], v].join() } }
                const a = new A, f = () => { a.count = 7; return a.count }; f(); f(); return f() === 0 && a.seen === '1,7,7'",
        ] {
            check(source);
        }
    }

    #[test]
    fn accessors_work_in_every_kind_of_caller() {
        for source in [
            "class A { get x() { return this.v } } const a = new A; const g = function* () { for (let i = 0; i < 4; i++) { a.v = i; yield a.x + a.x } };
                return [...g()].join() === '0,2,4,6'",
            "class A { constructor() { this.v = 1 } get x() { return this.v } set x(v) { this.v = v } }
                class B extends A { constructor(o) { const early = o.x; super(); this.x = early + this.x } }
                const a = new A; let b; for (let i = 0; i < 4; i++) b = new B(a); return b.v === 2",
            "class A { get x() { return this.v } } const a = new A; a.v = 2; const read = () => [1, 2, 3].map((n) => n * a.x).join(); read(); return read() === '2,4,6'",
            "class A { get depth() { return this.parent ? this.parent.depth + 1 : 0 } } let a = new A; for (let i = 0; i < 100; i++) { a.depth; const b = new A; b.parent = a; a = b }
                return a.depth === 100 && a.depth === 100",
            "class A { get x() { try { return 1 } finally { this.done = (this.done ?? 0) + 1 } } } const a = new A, read = () => a.x; read(); read();
                return read() === 1 && a.done === 3",
        ] {
            check(source);
        }
    }

    #[test]
    fn errors_reach_the_right_handler() {
        for source in [
            "class A { get x() { if (this.bad) throw this; return 1 } set x(v) { if (v) throw this } } const a = new A, seen = [];
                const read = () => { try { return a.x } catch (e) { return e === a } finally { seen.push('f') } };
                const write = (v) => { try { a.x = v; return 'stored' } catch (e) { return e === a } };
                read(); read(); write(0); write(0); a.bad = true; seen.push(read(), read(), write(1), write(1), write(0)); a.bad = false;
                return seen.join() === 'f,f,f,f,true,true,true,true,stored' && read() === 1",
            "class A { get x() { return this.next ? this.next.x : this.end() } } const a = new A, b = new A; a.next = b; b.end = () => 1;
                const read = () => a.x; read(); read(); b.end = () => { throw new RangeError('deep') };
                try { read() } catch (e) { return e instanceof RangeError && e.message === 'deep' }",
            "class A { get x() { return this.deep-- > 0 ? this.x : 1 } set y(v) { if (this.deep-- > 0) this.y = v } } const a = new A, seen = [];
                const read = () => a.x, write = () => { a.y = 1 }; for (const f of [read, write, read, write]) { a.deep = 3; f() } a.deep = Infinity;
                for (const f of [read, write]) try { f() } catch (e) { seen.push(e.name) } return seen.join() === 'RangeError,RangeError'",
            "'use strict'; class A { get x() { return 1 } set y(v) {} } const a = new A; const f = () => { try { a.x = 1 } catch (e) { return e.name } };
                f(); f(); return f() === 'TypeError' && a.x === 1 && a.y === undefined && a.y === undefined",
            "const a = Object.create({ get x() { return 1 }, set y(v) {} }); const f = () => { a.x = 1; a.y = 2; return [a.x, a.y].join() }; f(); f();
                return f() === '1,' && Object.keys(a).length === 0",
        ] {
            check(source);
        }
    }

    #[test]
    fn unusual_functions_keep_their_own_path() {
        for source in [
            "const with_ = (get) => Object.defineProperty({ v: 5 }, 'x', { get, configurable: true });
                const read = (get) => { const o = Object.create(with_(get)), f = eval('(o) => o.x'); const show = () => { try { return f(o) } catch (e) { return e.name } }; show(); show(); return show() };
                return [read(class {}), read(function () { return this.v }.bind({ v: 6 })), read(function* () { yield this.v }).next().value,
                    read(async function () {}) instanceof Promise, read(() => 7), read(new Proxy(function () { return this.v }, {})), typeof read(Date.now) === 'number',
                    read(undefined)].join() === 'TypeError,6,5,true,7,5,true,'",
            "const write = (set) => { const o = Object.create(Object.defineProperty({}, 'x', { set })), f = eval('(o, v) => { o.x = v }');
                    const show = (v) => { try { f(o, v); return o.v } catch (e) { return e.name } }; show(1); show(2); return show(3) };
                const other = {}; return [write(class {}), write(function (v) { this.v = v }.bind(other)), other.v,
                    write(new Proxy(function (v) { this.v = v }, {}))].join() === 'TypeError,,3,3'",
            "const m = new Map([[1, 2]]), size = () => m.size; size(); size(); m.set(3, 4); const t = new Uint16Array(3), bytes = () => t.byteLength;
                bytes(); bytes(); return size() === 2 && bytes() === 6 && Object.create(Map.prototype) instanceof Map",
            "const o = {}, p = { tag: 1 }, set = (v) => { o.__proto__ = v }; set({}); set({}); set(p); return Object.getPrototypeOf(o) === p && o.tag === 1",
        ] {
            check(source);
        }
    }

    #[test]
    fn primitives_reach_accessors_as_before() {
        check(
            "const kinds = []; for (const C of [String, Number, Boolean, Symbol, BigInt]) {
                 Object.defineProperty(C.prototype, 'strict', { get() { 'use strict'; return typeof this } });
                 Object.defineProperty(C.prototype, 'sloppy', { get() { return typeof this } }) }
             const read = (v) => v.strict + v.sloppy; const all = ['a', 1, true, Symbol(), 1n];
             for (let i = 0; i < 3; i++) kinds.push(all.map(read).join());
             return kinds.every((k) => k === 'stringobject,numberobject,booleanobject,symbolobject,bigintobject')",
        );
    }

    #[test]
    fn methods_and_super_reach_accessors_as_before() {
        for source in [
            "let runs = 0; class A { get m() { runs++; return this.f } } const a = new A; a.f = function (n) { return this === a && n + 1 };
                const call = () => a.m(1); call(); call(); return call() === 2 && runs === 3",
            "class A { get x() { return this.v } set x(v) { this.v = v } } class B extends A { get x() { return super.x + 1 } set x(v) { super.x = v * 2 } }
                const b = new B; const f = (n) => { b.x = n; return b.x }; f(1); f(2); return f(3) === 7 && b.v === 6",
            "let runs = 0; class A { get x() { runs++; return this.v } set x(v) { runs++; this.v = v } } const a = new A;
                const f = () => { a.x = null; a.x ??= 1; a.x &&= a.x + 1; const { x } = a; return a?.x + x + a.x-- }; f(); f(); runs = 0;
                return f() === 6 && a.v === 1 && runs === 10",
        ] {
            check(source);
        }
    }

    #[test]
    fn getter_cache_hits_on_own_and_inherited_getters_and_counts_misses() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "const own = { get a() { return 11 }, set a(v) {} };
                 Object.defineProperty(own, '0', { value: 1, writable: false, configurable: true });
                 class Base { constructor(v) { this.v = v } get x() { return this.v } }
                 class Sub extends Base {}
                 const sub = new Sub(22);
                 const readOwn = (o) => o.a;
                 const readSub = (o) => o.x;
                 readOwn(own); readOwn(own);
                 readSub(sub); readSub(sub);",
            )
            .expect("setup");
        let misses_before = engine.realm().vm.proto_cache.getter_misses();
        let nested_before = total(Event::NestedRun);
        let result = engine
            .eval_script(
                "(() => { let s = 0; for (let i = 0; i < 20; i++) s += readOwn(own) + readSub(sub); return s })()",
            )
            .expect("loop");
        assert_eq!(result, "660");
        let misses = engine.realm().vm.proto_cache.getter_misses();
        if cfg!(feature = "gc_zeal") {
            assert!(
                misses <= misses_before + 2,
                "misses: {misses} before: {misses_before}"
            );
        } else {
            assert_eq!(misses, misses_before);
        }
        assert_eq!(total(Event::NestedRun) - nested_before, 1);
        assert_eq!(
            engine
                .eval_script(
                    "Object.defineProperty(own, 'a', { get() { return 100 } }); readOwn(own)"
                )
                .expect("redefine own"),
            "100"
        );
        assert_eq!(
            engine
                .eval_script(
                    "Object.defineProperty(Base.prototype, 'x', { get() { return this.v + 5 } }); readSub(sub)"
                )
                .expect("redefine base"),
            "27"
        );
        assert_eq!(
            engine
                .eval_script(
                    "Object.defineProperty(Sub.prototype, 'x', { get() { return 300 } }); readSub(sub)"
                )
                .expect("redefine sub"),
            "300"
        );
        assert_eq!(
            engine
                .eval_script("Object.defineProperty(sub, 'x', { value: 400 }); readSub(sub)")
                .expect("shadow own"),
            "400"
        );
        assert!(
            engine.realm().vm.proto_cache.getter_misses() >= misses_before + 3,
            "misses: {} before: {}",
            engine.realm().vm.proto_cache.getter_misses(),
            misses_before
        );
    }

    #[test]
    fn getter_cache_survives_gc_eviction_lazy_stubs_and_dict_inheriting_accessor() {
        let mut engine = Engine::new().expect("engine");
        let result = engine
            .eval_script(
                "const o = { get a() { return 7 } }; const read = (x) => x.a; [read(o), read(o), read(o)].join()",
            )
            .expect("setup");
        assert_eq!(result, "7,7,7");
        let misses = engine.realm().vm.proto_cache.getter_misses();
        engine.realm_mut().vm.chunks.note_eviction();
        assert_eq!(engine.eval_script("read(o)").expect("evict"), "7");
        if !cfg!(feature = "gc_zeal") {
            assert!(engine.realm().vm.proto_cache.getter_misses() > misses);
        }
        engine
            .eval_script("Object.defineProperty(o, 'a', { get() { return 8 } }); ({ tmp: 1 });")
            .expect("redefine");
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        assert_eq!(
            engine.eval_script("[read(o), read(o)].join()").expect("gc"),
            "8,8"
        );

        let mut lazy = Engine::new().expect("engine");
        lazy.realm_mut().vm.enable_lazy_compilation_forced();
        assert_eq!(
            lazy.eval_script(
                "const o = { get a() { return 42 } }; const read = (x) => x.a; [read(o), read(o), read(o)].join()"
            )
            .expect("lazy"),
            "42,42,42"
        );

        let dict = "(() => {
            const p = { get a() { return 1 } };
            const d = Object.create(p);
            Object.defineProperty(d, 'other', { get() { return 0 } });
            const read = (x) => x.a;
            const before = [read(d), read(d), read(d)].join();
            Object.defineProperty(d, 'a', { value: 9 });
            return before + '|' + read(d);
        })()";
        assert_eq!(crate::eval_fresh(dict).expect("dict"), "1,1,1|9");

        let cloned = engine.realm().vm.clone();
        assert_eq!(cloned.proto_cache.getter_misses(), 0);
        assert_eq!(engine.eval_script("read(o)").expect("original"), "8");
    }

    /// Checks cached setter fast paths preserve assignment semantics across own, inherited,
    /// strict, frozen, redefining, super, throwing, and global setter cases.
    #[test]
    fn setter_cache_hits_and_preserves_every_assignment_rule() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "const own = { _a: 0, get a() { return this._a }, set a(v) { this._a = v; return 999 } };
                 class Base {
                     constructor(v) { this._x = v }
                     get x() { return this._x }
                     set x(v) { this._x = v; this.seenThis = this; return 'ignored' }
                 }
                 class Sub extends Base {}
                 const sub = new Sub(10);
                 const setOwn = (o, v) => (o.a = v);
                 const setSub = (o, v) => (o.x = v);
                 const addSub = (o, d) => (o.x += d);
                 setOwn(own, 1); setOwn(own, 2);
                 setSub(sub, 3); setSub(sub, 4);
                 addSub(sub, 1); addSub(sub, 1);",
            )
            .expect("setup");
        let misses = engine.realm().vm.proto_cache.getter_misses();
        let nested = total(Event::NestedRun);
        let result = engine
            .eval_script(
                "(() => {
                     let rOwn = 0, rSub = 0, rAdd = 0;
                     for (let i = 1; i <= 10; i++) {
                         rOwn = setOwn(own, i);
                         rSub = setSub(sub, i * 10);
                         rAdd = addSub(sub, 5);
                     }
                     return [rOwn, own._a, rSub, rAdd, sub._x, sub.seenThis === sub].join();
                 })()",
            )
            .expect("loop");
        assert_eq!(result, "10,10,100,105,105,true");
        // A gc_zeal collection between two calls empties the cache, so only the results are
        // the same in every build; the counts belong to the builds that collect rarely.
        if !cfg!(feature = "gc_zeal") {
            assert_eq!(engine.realm().vm.proto_cache.getter_misses(), misses);
            assert_eq!(total(Event::NestedRun) - nested, 1);
        }
        assert_eq!(
            engine
                .eval_script(
                    "Object.defineProperty(Base.prototype, 'x', { configurable: true, set(v) { this._x = v + 1000 } });
                     setSub(sub, 7); sub._x"
                )
                .expect("redefine setter"),
            "1007"
        );
        assert!(engine.realm().vm.proto_cache.getter_misses() > misses);

        for (source, expected) in [
            (
                "(() => {
                     const o = { get only() { return 1 } };
                     const setStrict = (x, v) => { 'use strict'; return x.only = v };
                     const setSloppy = (x, v) => (x.only = v);
                     const errs = [];
                     for (let i = 0; i < 3; i++) {
                         try { setStrict(o, i) } catch (e) { errs.push(e.name) }
                     }
                     const sloppy = [setSloppy(o, 7), setSloppy(o, 8), setSloppy(o, 9), o.only].join();
                     return errs.join() + '|' + sloppy;
                 })()",
                "TypeError,TypeError,TypeError|7,8,9,1",
            ),
            (
                "(() => {
                     const log = [];
                     const o = {
                         set x(v) {
                             log.push('first:' + v);
                             Object.defineProperty(this, 'x', {
                                 configurable: true,
                                 set(w) { log.push('second:' + w) },
                             });
                         },
                     };
                     const w = (t, v) => (t.x = v);
                     const r1 = w(o, 1), r2 = w(o, 2), r3 = w(o, 3);
                     return [r1, r2, r3, log.join('|')].join(',');
                 })()",
                "1,2,3,first:1|second:2|second:3",
            ),
            (
                "(() => {
                     const log = [];
                     const p = {};
                     Object.defineProperty(p, 'x', {
                         configurable: true,
                         set(v) {
                             log.push('a' + v);
                             if (v === 3) {
                                 Object.defineProperty(p, 'x', { configurable: true, set(w) { log.push('b' + w) } });
                             }
                         },
                     });
                     const o = Object.create(p);
                     const w = (t, v) => (t.x = v);
                     for (let i = 1; i <= 5; i++) w(o, i);
                     return log.join();
                 })()",
                "a1,a2,a3,b4,b5",
            ),
            (
                "(() => {
                     const log = [];
                     const ownFrozen = Object.freeze({ set x(v) { log.push('own:' + v) } });
                     const proto = { set x(v) { log.push('proto:' + v) } };
                     const inhFrozen = Object.freeze(Object.create(proto));
                     const w = (t, v) => { 'use strict'; return t.x = v };
                     const r = [w(ownFrozen, 1), w(ownFrozen, 2), w(ownFrozen, 3),
                                w(inhFrozen, 4), w(inhFrozen, 5), w(inhFrozen, 6)];
                     const noSet = Object.freeze({ a: 1 });
                     let err = 'none';
                     try { (() => { 'use strict'; noSet.a = 2 })() } catch (e) { err = e.name }
                     return r.join() + '|' + log.join() + '|' + err;
                 })()",
                "1,2,3,4,5,6|own:1,own:2,own:3,proto:4,proto:5,proto:6|TypeError",
            ),
            (
                "(() => {
                     const log = [];
                     const p = { set x(v) { log.push('set:' + v) } };
                     const o = Object.create(p);
                     Object.defineProperty(o, 'x', { value: 1, writable: true, configurable: true });
                     const w = (t, v) => (t.x = v);
                     w(o, 10); w(o, 20);
                     const before = o.x;
                     delete o.x;
                     const r1 = w(o, 30), r2 = w(o, 40), r3 = w(o, 50);
                     return [before, r1, r2, r3, log.join('|')].join(',');
                 })()",
                "20,30,40,50,set:30|set:40|set:50",
            ),
            (
                "(() => {
                     const log = [];
                     class Base { set x(v) { log.push('base:' + (this === s) + ':' + v) } }
                     class Sub extends Base {
                         set x(v) { log.push('sub:' + v) }
                         write(v) { return super.x = v }
                     }
                     const s = new Sub();
                     const r = [s.write(1), s.write(2), s.write(3)];
                     return r.join() + '|' + log.join();
                 })()",
                "1,2,3|base:true:1,base:true:2,base:true:3",
            ),
            (
                "(() => {
                     const seen = [];
                     class Box {
                         set x(v) {
                             if (v < 0) throw new RangeError('neg:' + v);
                             this.v = v;
                         }
                     }
                     const b = new Box();
                     const w = (t, v) => {
                         try { return t.x = v }
                         catch (e) { return e.name + ':' + e.message }
                         finally { seen.push(v) }
                     };
                     const r = [w(b, 1), w(b, 2), w(b, 3), w(b, -4), w(b, 5)];
                     return r.join('|') + ';' + b.v + ';' + seen.join();
                 })()",
                "1|2|3|RangeError:neg:-4|5;5;1,2,3,-4,5",
            ),
            (
                "(() => {
                     const log = [];
                     Object.defineProperty(globalThis, 'cachedSetterGlobal', {
                         configurable: true,
                         set(v) { log.push(v) },
                     });
                     const w = (t, v) => (t.cachedSetterGlobal = v);
                     try {
                         const r = [w(globalThis, 1), w(globalThis, 2), w(globalThis, 3)];
                         return r.join() + '|' + log.join();
                     } finally {
                         delete globalThis.cachedSetterGlobal;
                     }
                 })()",
                "1,2,3|1,2,3",
            ),
        ] {
            assert_eq!(
                crate::eval_fresh(source).expect("setter edge case"),
                expected,
                "{source}"
            );
        }
    }

    /// In a function with more than 256 names, an assignment and a literal share one cache. A
    /// class field has its own, but the setter it hides is the one of its parent.
    #[test]
    fn definitions_never_call_a_setter() {
        for source in [
            "let calls = 0; Object.defineProperty(Object.prototype, 'x', { set(v) { calls++ } });
                const names = Array.from({ length: 300 }, (_, i) => 'o.q' + i).join(';');
                const f = eval('(o) => { o.x = 1; ' + names + '; return { x: 2 } }'); f({}); f({}); const made = f({});
                return calls === 3 && made.x === 2 && Object.hasOwn(made, 'x')",
            "let calls = 0; class A { set x(v) { calls++ } } class B extends A { x = 1 } new B; new B; const b = new B; return calls === 0 && b.x === 1",
        ] {
            check(source);
        }
    }
    #[test]
    fn fast_native_getters_hit_ic_and_respect_guards() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "const ab = new ArrayBuffer(16), dv = new DataView(ab, 2, 8);
                 const mp = new Map([[1, 2], [3, 4]]), st = new Set([1, 2, 3]);
                 function spin(n) { let sum = 0; for (let i = 0; i < n; i++)
                     sum += dv.byteLength + ab.byteLength + mp.size + st.size; return sum }
                 spin(3);",
            )
            .expect("setup");
        let misses = total(Event::ReadMiss);
        let calls = total(Event::BuiltinCall);
        assert_eq!(engine.eval_script("spin(20)").expect("spin"), "580");
        if !cfg!(feature = "gc_zeal") {
            assert_eq!(total(Event::ReadMiss) - misses, 0);
            assert_eq!(total(Event::BuiltinCall) - calls, 0);
        }
        let source = r#"(() => {
            const out = [];
            const ab = new ArrayBuffer(16), dv = new DataView(ab, 2, 8);
            const mp = new Map([[1, 2], [3, 4]]), st = new Set([1, 2, 3]);
            const readLen = (o) => o.byteLength, readSize = (o) => o.size;
            const u8 = new Uint8Array(6), plainLen = { byteLength: 99 }, plainSize = { size: 7 };
            for (let i = 0; i < 3; i++) {
                readLen(dv); readLen(ab); readLen(u8); readLen(plainLen);
                readSize(mp); readSize(st); readSize(plainSize);
            }
            out.push([readLen(dv), readLen(ab), readLen(u8), readLen(plainLen)].join(","));
            out.push([readSize(mp), readSize(st), readSize(plainSize)].join(","));
            mp.delete(1); st.add(4);
            out.push([readSize(mp), readSize(st)].join(","));
            const rab = new ArrayBuffer(8, { maxByteLength: 16 });
            const rdv = new DataView(rab, 1);
            rab.resize(10);
            out.push([readLen(rab), readLen(rdv)].join(","));
            const shadow = new DataView(new ArrayBuffer(8));
            out.push(String(readLen(shadow)));
            Object.defineProperty(shadow, "byteLength", { value: 99, configurable: true });
            out.push(String(readLen(shadow)));
            const ab2 = new ArrayBuffer(8), dv2 = new DataView(ab2);
            out.push([readLen(dv2), readLen(ab2)].join(","));
            ab2.transfer();
            let det;
            try { det = String(readLen(dv2)); } catch (e) { det = e.name; }
            out.push([readLen(ab2), det].join(","));
            const dvWrong = new DataView(new ArrayBuffer(8));
            readLen(dvWrong);
            Object.setPrototypeOf(dvWrong, ArrayBuffer.prototype);
            let wrong;
            try { wrong = String(readLen(dvWrong)); } catch (e) { wrong = e.name; }
            out.push(wrong);
            out.push(String(readLen(dv)));
            Object.defineProperty(DataView.prototype, "byteLength", {
                configurable: true, get() { return 777; },
            });
            out.push(String(readLen(dv)));
            return out.join(" | ");
        })()"#;
        assert_eq!(
            crate::eval_fresh(source).expect("guards"),
            "8,16,6,99 | 2,3,7 | 1,4 | 10,9 | 8 | 99 | 8,8 | 0,TypeError | TypeError | 8 | 777"
        );
    }
}
