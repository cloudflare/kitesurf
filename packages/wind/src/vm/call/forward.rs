// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Calls that go through `call`, `apply` or a bound function. Rearranging the registers into
//! those of a direct call lets the target run in the current loop instead of a nested one.

use smallvec::SmallVec;

use crate::builtins::proxy::copy_elements;
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_CTOR, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ObjectId, UpvalId, Value};

use super::super::call_cold::BOUND_CHUNK_FLAG;
use super::super::dispatch_cold::Pin;
use super::super::frame::CallFrame;
use super::super::property::is_callable;
use super::super::{CallOutcome, Vm, arguments};
use super::{CallSite, body_of, call_ic, current_site, fail_call, push_closure_fast};

type Args = SmallVec<[Value; 8]>;

/// Whether `resolve` has anything to look at. Most calls that get this far are of other
/// built-ins, and reading their arguments twice would be a good part of a short one.
#[inline]
pub(super) fn may_forward(vm: &Vm, callee: ObjectId) -> bool {
    match vm.heap.kind_of(callee) {
        ObjectKind::Closure => true,
        ObjectKind::NativeFn => {
            let forwarding = [vm.intrinsics.function_call, vm.intrinsics.function_apply];
            forwarding.contains(&Some(callee))
        }
        _ => false,
    }
}

/// Returns the function that a call of `callee` ends up calling. `apply` can be given itself
/// and its own arguments, so this stops early and leaves the rest to the native functions.
pub(super) fn resolve(vm: &mut Vm, callee: ObjectId, site: CallSite) -> (ObjectId, CallSite) {
    let mut call = (callee, site);
    for _ in 0..8 {
        match forwarded(vm, call.0, call.1) {
            Some(next) => call = next,
            None => break,
        }
    }
    #[cfg(test)]
    if call.0 == callee && vm.heap.kind_of(callee) == ObjectKind::Closure {
        crate::counters::count(crate::counters::Event::SlowCall);
    }
    call
}

/// Undoes one step. `None` means that `callee` has to be called as it is.
fn forwarded(vm: &mut Vm, callee: ObjectId, site: CallSite) -> Option<(ObjectId, CallSite)> {
    let window = site.caller_base + usize::from(site.a);
    let given = window + 2;
    let argc = usize::from(site.argc);
    let arg = |index| {
        let value = vm.regs.get(given + index).copied().filter(|_| index < argc);
        value.unwrap_or(Value::UNDEFINED)
    };
    let (this, list) = (arg(0), arg(1));
    if Some(callee) == vm.intrinsics.function_call {
        let target = target_of(vm, *vm.regs.get(window + 1)?)?;
        vm.regs[window + 1] = this;
        if argc > 1 {
            vm.regs.copy_within(given + 1..given + argc, given);
        }
        return Some(enter(vm, target, site, argc.saturating_sub(1)));
    }
    if Some(callee) == vm.intrinsics.function_apply {
        let target = target_of(vm, *vm.regs.get(window + 1)?)?;
        let items: Args = if list.is_nullish() {
            Args::new()
        } else {
            copy_elements(vm, list)?
        };
        make_room(vm, site, items.len())?;
        vm.regs[window + 1] = this;
        vm.regs[given..given + items.len()].copy_from_slice(&items);
        return Some(enter(vm, target, site, items.len()));
    }
    let bound = bound_function(vm, callee)?;
    let target = target_of(vm, bound.target)?;
    let count = bound.args.len();
    make_room(vm, site, count + argc)?;
    vm.regs.copy_within(given..given + argc, given + count);
    vm.regs[given..given + count].copy_from_slice(&bound.args);
    vm.regs[window + 1] = bound.this;
    Some(enter(vm, target, site, count + argc))
}

/// Runs `target.apply(this, arguments)` for a function that keeps its arguments in registers.
/// `list` is the register for the `arguments` object, and stays undefined until a call needs it.
pub(crate) fn apply_arguments(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    pin: &mut Pin,
    a: u8,
    list: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> CallOutcome {
    let Some((site, frame)) = current_site(vm, a, 2, instr_pc, resume_pc) else {
        return CallOutcome::Unhandled;
    };
    let base = site.caller_base;
    let list = base + usize::from(list);
    let mut argc = site.argc;
    if let Some((target, site)) = forwarded_registers(vm, frame, site, list) {
        argc = site.argc;
        if push_closure_fast(vm, pin, target, base, a, argc, resume_pc).is_some() {
            return CallOutcome::Pushed;
        }
    } else {
        if vm.regs[list].is_undefined()
            && let Some(outcome) = create_list(vm, host, list, instr_pc)
        {
            return outcome;
        }
        vm.regs[base + usize::from(a) + 3] = vm.regs[list];
    }
    call_ic(vm, host, a, argc, instr_pc, resume_pc)
}

/// Puts the `arguments` object into the register `list`, or says how the loop goes on after an
/// error. The loop contains the caller, and would keep the room for that error in its frame.
#[inline(never)]
fn create_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    list: usize,
    instr_pc: u32,
) -> Option<CallOutcome> {
    let frame = vm.frames.last().copied()?;
    match arguments::create(vm, host, frame.reg_base as usize, frame, 0) {
        Ok(object) => {
            vm.regs[list] = object;
            None
        }
        Err(error) => Some(fail_call(vm, instr_pc, error)),
    }
}

/// Undoes the `apply` like `forwarded`, but without a list to copy from. `None` leaves the
/// registers as they are, so that the call can still be made with an object.
fn forwarded_registers(
    vm: &mut Vm,
    frame: CallFrame,
    site: CallSite,
    list: usize,
) -> Option<(ObjectId, CallSite)> {
    let window = site.caller_base + usize::from(site.a);
    let callee = vm.regs[window].as_object()?;
    if Some(callee) != vm.intrinsics.function_apply || !vm.regs[list].is_undefined() {
        return None;
    }
    let target = target_of(vm, vm.regs[window + 1])?;
    let argc = usize::from(frame.argc);
    make_room(vm, site, argc)?;
    let first = site.caller_base + 1;
    vm.regs[window + 1] = vm.regs[window + 2];
    vm.regs.copy_within(first..first + argc, window + 2);
    Some(enter(vm, target, site, argc))
}

fn enter(vm: &mut Vm, target: ObjectId, site: CallSite, argc: usize) -> (ObjectId, CallSite) {
    let argc = argc as u8;
    vm.regs[site.caller_base + usize::from(site.a)] = Value::from_object(target);
    (target, CallSite { argc, ..site })
}

/// More arguments than this would not fit a call instruction, or would overwrite variables
/// of a caller that keeps some above the registers an instruction can name.
fn make_room(vm: &mut Vm, site: CallSite, argc: usize) -> Option<()> {
    let end = usize::from(site.a) + 2 + argc;
    if end > usize::from(u8::MAX) {
        return None;
    }
    vm.claim_registers(site.caller_base + end);
    Some(())
}

/// Leaves everything that throws to the function it was called through, for its message.
fn target_of(vm: &Vm, value: Value) -> Option<ObjectId> {
    let id = value.as_object()?;
    let (kind, _, flags) = vm.heap.callee_words(id);
    let callable = match kind {
        ObjectKind::Closure => flags & FLAG_CTOR == 0,
        _ => is_callable(vm, value),
    };
    callable.then_some(id)
}

pub(super) struct BoundFunction {
    pub(super) target: Value,
    pub(super) this: Value,
    pub(super) args: Args,
}

/// Calls a bound function from native code. Kept apart from its caller, whose stack frame is
/// repeated for every nested callback and would otherwise have to hold the arguments.
#[inline(never)]
pub(super) fn invoke_bound(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(bound) = bound_function(vm, callee) else {
        return Err(JsError::new(ErrorKind::InternalError, super::ERR_NO_CHUNK));
    };
    let mut all = bound.args;
    all.extend_from_slice(args);
    vm.call_value(bound.target, bound.this, &all, host)
}

/// Reads what `bind` stored in `callee`, or `None` when it is not a bound function.
pub(super) fn bound_function(vm: &mut Vm, callee: ObjectId) -> Option<BoundFunction> {
    let header = vm.heap.header(callee);
    if header.kind != ObjectKind::Closure {
        return None;
    }
    let data = vm.heap.closures.get_raw(header.payload as u32)?;
    if body_of(vm, data.chunk?).ok()?.flags.0 & BOUND_CHUNK_FLAG == 0 {
        return None;
    }
    let cell = |id: &UpvalId| Some(vm.heap.upvalues.get_raw(id.raw())?.value);
    let [target, this, list] = [0, 1, 2].map(|index| data.upvalues.get(index).and_then(cell));
    Some(BoundFunction {
        target: target?,
        this: this?,
        args: copy_elements(vm, list?)?,
    })
}

#[cfg(test)]
mod tests {
    use crate::counters::{Event, total};
    use crate::eval_fresh;

    fn check(cases: &[(&str, &str)]) {
        for (source, expected) in cases {
            let actual = eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
            assert_eq!(actual, *expected, "{source}");
        }
    }

    const SHOW: &str = "
        function sloppy(a, b) {
            const self = this === globalThis ? 'global' : typeof this + ':' + String(this);
            return [self, a, b, ...arguments].join();
        }
        const strict = function (a, b) {
            'use strict'; return [String(this), a, b, arguments.length].join();
        };
    ";

    #[test]
    fn call_and_apply_pass_the_receiver_and_the_arguments() {
        for (call, expected) in [
            ("sloppy.call()", "global,,"),
            ("sloppy.call(null, 1)", "global,1,,1"),
            ("sloppy.call('s', 1, 2, 3)", "object:s,1,2,1,2,3"),
            ("strict.call(5, 1, 2, 3)", "5,1,2,3"),
            ("strict.call()", "undefined,,,0"),
            ("strict.apply()", "undefined,,,0"),
            ("strict.apply(5, null)", "5,,,0"),
            ("strict.apply(5, undefined)", "5,,,0"),
            ("strict.apply(5, [1, 2, 3])", "5,1,2,3"),
            ("strict.apply(5, [1.5, 2.5])", "5,1.5,2.5,2"),
            ("strict.apply(5, [, 2])", "5,,2,2"),
            ("strict.apply(5, { length: 2, 0: 'x' })", "5,x,,2"),
            (
                "(function () { return strict.apply(this, arguments) }).call(5, 1, 2)",
                "5,1,2,2",
            ),
            ("strict.call.call(strict, 5, 1)", "5,1,,1"),
            ("strict.call.apply(strict, [5, 1, 2])", "5,1,2,2"),
            ("strict.apply.call(strict, 5, [1, 2])", "5,1,2,2"),
            ("Function.prototype.call.bind(strict)(5, 1)", "5,1,,1"),
            ("Math.max.apply(null, [3, 9, 4])", "9"),
            ("[].slice.call('abc', 1).join('')", "bc"),
            ("strict.apply(5, Array(300).fill(7))", "5,7,7,300"),
        ] {
            check(&[(&format!("{SHOW}{call}"), expected)]);
        }
    }

    #[test]
    fn bound_functions_put_their_arguments_first() {
        for (call, expected) in [
            ("strict.bind(5)()", "5,,,0"),
            ("strict.bind(5, 1)(2, 3)", "5,1,2,3"),
            ("strict.bind(5, 1).bind(6, 2)(3)", "5,1,2,3"),
            ("strict.bind(5, 1).call(6, 2)", "5,1,2,2"),
            ("strict.bind(5, 1).apply(6, [2, 3])", "5,1,2,3"),
            ("sloppy.bind(undefined, 1)()", "global,1,,1"),
            ("[4, 5].map(strict.bind(9)).join('|')", "9,4,0,3|9,5,1,3"),
            ("Math.max.bind(null, 3)(9, 4)", "9"),
            (
                "strict.bind(5, ...Array(200).fill(7))(...Array(100).fill(8))",
                "5,7,7,300",
            ),
            (
                "typeof new (function F() { this.f = new.target === F }.bind({}))().f",
                "boolean",
            ),
        ] {
            check(&[(&format!("{SHOW}{call}"), expected)]);
        }
    }

    #[test]
    fn built_ins_call_bound_functions() {
        for (call, expected) in [
            ("Reflect.apply(strict.bind(5, 1), 6, [2, 3])", "5,1,2,3"),
            (
                "Reflect.apply(strict.bind(5, 1).bind(6, 2), 7, [3])",
                "5,1,2,3",
            ),
            ("Reflect.apply(sloppy.bind('s', 1), 6, [])", "object:s,1,,1"),
            ("Reflect.apply(sloppy.bind(null), 6, [2])", "global,2,,2"),
            ("String({ toString: strict.bind(5, 1) })", "5,1,,1"),
            (
                "Object.defineProperty({}, 'x', { get: strict.bind(5, 1) }).x",
                "5,1,,1",
            ),
            ("Reflect.apply(Math.max.bind(null, 3), null, [9, 4])", "9"),
            (
                "[...Reflect.apply(function* (a, b) { yield this.v + a + b }.bind({ v: 1 }, 2), null, [3])].join()",
                "6",
            ),
            (
                "Reflect.apply(async function () {}.bind(null), null, []) instanceof Promise",
                "true",
            ),
            (
                "(() => { try { Reflect.apply((class {}).bind(null), null, []) } catch (e) { return e.name } })()",
                "TypeError",
            ),
        ] {
            check(&[(&format!("{SHOW}{call}"), expected)]);
        }
    }

    #[test]
    fn errors_and_unusual_targets_behave_as_before() {
        check(&[
            (
                "class A {}
                 const messages = [];
                 for (const f of [() => A.call({}), () => A.apply({}, []), () => A.bind()(),
                     () => Function.prototype.call.call(1), () => Function.prototype.apply.call({})]) {
                     try { f() } catch (error) { messages.push(error.name) }
                 }
                 messages.join()",
                "TypeError,TypeError,TypeError,TypeError,TypeError",
            ),
            (
                "function deep(n) { return deep.call(this, n + 1) }
                 let name; try { deep(0) } catch (error) { name = error.name }
                 const bound = function (n) { return bound(n + 1) }.bind(1);
                 try { bound(0) } catch (error) { name += error.name }
                 name",
                "RangeErrorRangeError",
            ),
            (
                "const seen = [];
                 function* numbers(n) { yield this.base + n }
                 const proxied = new Proxy(function (a) { return a }, {});
                 seen.push([...numbers.call({ base: 1 }, 2)].join(), proxied.call(null, 'p'));
                 seen.push([...numbers.bind({ base: 5 }, 2)()].join());
                 try { (function () { throw 'thrown' }).call() } catch (error) { seen.push(error) }
                 seen.join()",
                "3,p,7,thrown",
            ),
            (
                "Function.prototype.call = function () { return 'page' };
                 const own = () => 0; own.apply = () => 'own';
                 [own.call(), own.apply()].join()",
                "page,own",
            ),
        ]);
    }

    /// Run natively, each of these would also start another loop for the function it calls,
    /// and `bind` used to register a native function that was never released.
    #[test]
    fn forwarding_starts_no_nested_loop_and_leaves_nothing_behind() {
        let mut engine = crate::Engine::new().expect("engine");
        let natives = engine.realm().vm.natives.len();
        let before = total(Event::NestedRun);
        engine
            .eval_script(
                "function add(a, b) { return a + b }
                 let sum = 0;
                 for (let i = 0; i < 100; i++) {
                     sum += add.call(null, i, 1) + add.apply(null, [i, 1]) + add.bind(null, i)(1);
                 }",
            )
            .expect("script");
        assert_eq!(total(Event::NestedRun) - before, 1);
        assert_eq!(engine.realm().vm.natives.len(), natives);
    }
}
