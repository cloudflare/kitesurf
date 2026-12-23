// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Calls that go through `call`, `apply` or a bound function. Rearranging the registers into
//! those of a direct call lets the target run in the current loop instead of a nested one.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::builtins::function::BOUND_CELLS;
use crate::builtins::proxy::stored_length;
use crate::compiler::bytecode::Entry;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, FLAG_CTOR, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ObjectId, UpvalId, Value};

use super::super::frame::CallFrame;
use super::super::iter::array_from_registers;
use super::super::property::is_callable;
use super::super::indexed_ops::Ran;
use super::super::{Vm, arguments, plain_object};
use super::enter::push_call;
use super::start::closure_parts;
use super::{CallSite, call_known, current_site, fail_call, settle};

pub(crate) type Args = SmallVec<[Value; 8]>;

fn argument(vm: &Vm, site: CallSite, index: u8) -> Value {
    let register = site.window() + 2 + usize::from(index);
    let value = vm.regs.get(register).filter(|_| index < site.argc);
    value.copied().unwrap_or_default()
}

/// Undoes one step of a call that goes through another function. `None` means that `callee` has to
/// be called as it is. `call` is by far the most frequent, so the others stay out of its way.
#[inline(always)]
pub(super) fn forwarded(
    vm: &mut Vm,
    callee: ObjectId,
    site: CallSite,
) -> Option<(ObjectId, CallSite)> {
    if Some(callee) != vm.intrinsics.function_call {
        return forwarded_otherwise(vm, callee, site);
    }
    let this = argument(vm, site, 0);
    let receiver = site.window() + 1;
    let target = target_of(vm, *vm.regs.get(receiver)?)?;
    vm.regs[receiver] = this;
    let given = receiver + 1;
    let argc = usize::from(site.argc);
    // Most calls pass one argument, and a bulk copy in Wasm leaves the compiled code even for a
    // single value.
    match argc {
        0 | 1 => {}
        2 => vm.regs[given] = vm.regs[given + 1],
        _ => vm.regs.copy_within(given + 1..given + argc, given),
    }
    Some(enter(vm, target, site, argc.saturating_sub(1)))
}

#[inline(never)]
fn forwarded_otherwise(
    vm: &mut Vm,
    callee: ObjectId,
    site: CallSite,
) -> Option<(ObjectId, CallSite)> {
    let window = site.window();
    if Some(callee) == vm.intrinsics.function_apply {
        let (this, list) = (argument(vm, site, 0), argument(vm, site, 1));
        let target = target_of(vm, *vm.regs.get(window + 1)?)?;
        let count = if list.is_nullish() {
            0
        } else {
            spread_list(vm, list, site)?
        };
        vm.regs[window + 1] = this;
        return Some(enter(vm, target, site, count));
    }
    if vm.heap.kind_of(callee) == ObjectKind::Proxy {
        return through_proxy(vm, callee, site);
    }
    forward_bound(vm, callee, site)
}

/// Copies the elements of `list` into the registers of the arguments and returns their number.
/// `None` leaves the registers as they are, because an index could be missing and inherited.
#[inline(never)]
fn spread_list(vm: &mut Vm, list: Value, site: CallSite) -> Option<usize> {
    let id = list.as_object()?;
    let header = vm.heap.header(id);
    let length = stored_length(vm, id, header)?;
    if length == 0 {
        return Some(0);
    }
    make_room(vm, site, length)?;
    let first = site.window() + 2;
    let slots = vm.regs.get_mut(first..first + length)?;
    match vm.heap.elements.get(header.elements?)? {
        ElementsKind::PackedValues(items) => {
            let items = items.get(..length)?;
            // Looking for holes while copying also keeps the compiler from making this a bulk
            // copy, which costs a call out of the compiled code even for a single value.
            let given = [slots[0], list];
            for (at, &item) in items.iter().enumerate() {
                if item.is_empty() {
                    slots
                        .iter_mut()
                        .zip(given)
                        .for_each(|(slot, value)| *slot = value);
                    return None;
                }
                slots[at] = item;
            }
        }
        ElementsKind::PackedI32(items) => {
            let items = items.get(..length)?;
            slots
                .iter_mut()
                .zip(items)
                .for_each(|(slot, &item)| *slot = Value::from_i32(item));
        }
        ElementsKind::PackedF64(items) => {
            let items = items.get(..length)?;
            slots
                .iter_mut()
                .zip(items)
                .for_each(|(slot, &item)| *slot = Value::from_f64(item));
        }
        ElementsKind::Empty | ElementsKind::Sparse(_) => return None,
    }
    Some(length)
}

/// Most bound functions have a receiver and no arguments, so only two registers change.
fn forward_bound(vm: &mut Vm, callee: ObjectId, site: CallSite) -> Option<(ObjectId, CallSite)> {
    let (index, chunk, _) = closure_parts(vm, callee)?;
    vm.chunks.get_mut(chunk)?.enter(Entry::BINDS)?;
    let cells = &vm.heap.closures.get_raw(index)?.upvalues;
    let read = |at: usize| Some(vm.heap.upvalues.get_raw(cells.get(at)?.raw())?.value);
    let (target, this) = (read(0)?, read(1)?);
    let own = cells.len().checked_sub(BOUND_CELLS)?;
    let target = target_of(vm, target)?;
    if own > 0 {
        insert_arguments(vm, index, site, own)?;
    }
    vm.regs[site.window() + 1] = this;
    Some(enter(vm, target, site, own + usize::from(site.argc)))
}

/// Puts the arguments that `bind` was given in front of those of the call.
fn insert_arguments(vm: &mut Vm, index: u32, site: CallSite, own: usize) -> Option<()> {
    let given = site.window() + 2;
    let argc = usize::from(site.argc);
    make_room(vm, site, own + argc)?;
    match argc {
        0 => {}
        1 => vm.regs[given + own] = vm.regs[given],
        _ => vm.regs.copy_within(given..given + argc, given + own),
    }
    let cells = &vm.heap.closures.get_raw(index)?.upvalues;
    for (at, cell) in cells.iter().skip(BOUND_CELLS).enumerate() {
        vm.regs[given + at] = vm.heap.upvalues.get_raw(cell.raw())?.value;
    }
    Some(())
}

/// Undoes a call of a proxy. An `apply` trap gets the arguments in an array, and its result needs
/// no check. Without the trap the call goes to the target as it is.
#[inline(never)]
fn through_proxy(vm: &mut Vm, callee: ObjectId, site: CallSite) -> Option<(ObjectId, CallSite)> {
    let raw = vm.heap.header(callee).payload as u32;
    let data = *vm.heap.proxies.get_raw(raw).filter(|data| !data.revoked)?;
    let target = target_of(vm, data.target)?;
    let trap = plain_object::read(vm, data.handler.as_object()?, Atom::APPLY)?;
    let argc = usize::from(site.argc);
    let Some(trap) = trap.filter(|trap| !trap.is_nullish()) else {
        return Some(enter(vm, target, site, argc));
    };
    let trap = target_of(vm, trap)?;
    make_room(vm, site, 3)?;
    let this = site.caller_base + usize::from(site.a) + 1;
    let given = this + 1;
    let list = array_from_registers(vm, given..given + argc);
    let args = [data.target, vm.regs[this], list];
    vm.regs[this] = data.handler;
    vm.regs[given..given + args.len()].copy_from_slice(&args);
    Some(enter(vm, trap, site, args.len()))
}

/// Runs `target.apply(this, arguments)` for a function that keeps its arguments in registers.
/// `list` is the register for the `arguments` object, and stays undefined until a call needs it.
#[inline(never)]
pub(crate) fn apply_arguments(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: u8,
    list: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> Ran {
    let Some((site, frame)) = current_site(vm, a, 2, instr_pc, resume_pc) else {
        return Ran::Unhandled;
    };
    let base = site.caller_base;
    let list = base + usize::from(list);
    let mut argc = site.argc;
    if let Some((target, site)) = forwarded_registers(vm, frame, site, list) {
        argc = site.argc;
        let limit = vm.heap.call_limit();
        if push_call(vm, limit, target, site).is_some() {
            return Ran::Caught;
        }
    } else {
        if vm.regs[list].is_undefined() {
            vm.regs[list] = match arguments::create(vm, host, base, frame, 0) {
                Ok(object) => object,
                Err(error) => {
                    let outcome = fail_call(vm, instr_pc, error);
                    return settle(vm, base + usize::from(a), outcome);
                }
            };
        }
        vm.regs[base + usize::from(a) + 3] = vm.regs[list];
    }
    let callee = vm.regs[base + usize::from(a)];
    call_known(vm, host, callee, a, argc, instr_pc, resume_pc)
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
        ObjectKind::NativeFn => true,
        _ => is_callable(vm, value),
    };
    callable.then_some(id)
}

pub(crate) struct BoundFunction {
    pub(crate) target: Value,
    pub(crate) this: Value,
    pub(crate) args: Args,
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
        return Err(crate::error::error(
            ErrorKind::InternalError,
            super::ERR_NO_CHUNK,
        ));
    };
    let mut all = bound.args;
    all.extend_from_slice(args);
    vm.call_value(bound.target, bound.this, &all, host)
}

/// Reads what `bind` stored in `callee`, or `None` when it is not a bound function.
pub(crate) fn bound_function(vm: &mut Vm, callee: ObjectId) -> Option<BoundFunction> {
    let (index, chunk, _) = closure_parts(vm, callee)?;
    vm.chunks.get_mut(chunk)?.enter(Entry::BINDS)?;
    let cells = &vm.heap.closures.get_raw(index)?.upvalues;
    let read = |cell: &UpvalId| Some(vm.heap.upvalues.get_raw(cell.raw())?.value);
    Some(BoundFunction {
        target: read(cells.first()?)?,
        this: read(cells.get(1)?)?,
        args: cells
            .iter()
            .skip(BOUND_CELLS)
            .map(read)
            .collect::<Option<_>>()?,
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
            ("strict.apply(5, ['x', , 2])", "5,x,,3"),
            ("strict.apply(5, ['x', {}, 'z'])", "5,x,[object Object],3"),
            ("strict.apply(5, { length: 2, 0: 'x' })", "5,x,,2"),
            (
                "(function () { return strict.apply(this, arguments) }).call(5, 1, 2)",
                "5,1,2,2",
            ),
            ("strict.call.call(strict, 5, 1)", "5,1,,1"),
            ("strict.call.call.call(strict.call, strict, 5, 1)", "5,1,,1"),
            (
                "strict.call.call(...Array(12).fill(strict.call), strict, 5, 1)",
                "5,1,,1",
            ),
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
