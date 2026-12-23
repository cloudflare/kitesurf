// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Array.from` and `Array.of` constructors over iterables and array-likes.

use super::*;
use crate::builtins::array_with_len;
use crate::vm::{NATIVE_WORK_PER_STEP, advance_builtin, construct_value_inner, value_is_constructor};

pub(super) fn array_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    with_roots(vm, |vm| {
        root_args(vm, args);
        let len = args.len() as u64;
        let target = if value_is_constructor(vm, this) {
            construct_value_inner(vm, host, this, &[Value::from_number(len as f64)])?
        } else {
            array_with_len(
                vm,
                u32::try_from(len)
                    .map_err(|_| err(ErrorKind::RangeError, "Invalid array length"))?,
            )?
        };
        vm.root_temp(target);
        for (index, &item) in args.iter().enumerate() {
            create_data_property_or_throw(vm, host, target, index as u64, item)?;
        }
        let length_atom = Atom::LENGTH;
        if !set_property(
            vm,
            host,
            target,
            length_atom,
            Value::from_number(len as f64),
            true,
        )? {
            return Err(err(ErrorKind::TypeError, "cannot set array length"));
        }
        Ok(target)
    })
}

pub(super) fn array_from(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let items = arg(args, 0);
    if items.is_nullish() {
        return Err(err(
            ErrorKind::TypeError,
            "Array.from requires an array-like or iterable object",
        ));
    }
    let mapfn = arg(args, 1);
    if !mapfn.is_undefined() && !is_callable(vm, mapfn) {
        return Err(err(
            ErrorKind::TypeError,
            &format!(
                "{} is not a function",
                crate::builtins::describe::call_site_text(vm, mapfn)
            ),
        ));
    }
    let this_arg = arg(args, 2);
    with_roots(vm, |vm| {
        vm.root_temp(items);
        vm.root_temp(mapfn);
        vm.root_temp(this_arg);
        vm.root_temp(this);
        let iterator_atom = symbol_property_atom(vm, host, "iterator", SYMBOL_ITERATOR.0);
        let method = get_property(vm, host, items, iterator_atom)?;
        if !method.is_nullish() && !is_callable(vm, method) {
            return Err(err(
                ErrorKind::TypeError,
                "iterator method is not a function",
            ));
        }
        if !method.is_nullish() {
            vm.root_temp(method);
            let target = if value_is_constructor(vm, this) {
                construct_value_inner(vm, host, this, &[])?
            } else {
                array_with_len(vm, 0)?
            };
            vm.root_temp(target);
            let iterator = vm.call_value(method, items, &[], host)?;
            vm.root_temp(iterator);
            from_iterable(vm, host, iterator, mapfn, this_arg, target)?;
            return Ok(target);
        }
        from_array_like(vm, host, items, mapfn, this_arg, this)
    })
}

fn close_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    error: &crate::error::JsError,
) {
    let thrown = vm.take_thrown_value(error);
    vm.root_temp(thrown.unwrap_or(Value::UNDEFINED));
    let return_atom = Atom::RETURN;
    if let Ok(method) = get_property(vm, host, iterator, return_atom)
        && is_callable(vm, method)
    {
        let _ = vm.call_value(method, iterator, &[], host);
    }
    if let Some(value) = thrown {
        vm.record_thrown_value(error.clone(), value);
    }
}

fn next_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    next: Value,
) -> R<Option<Value>> {
    if let Some(item) = advance_builtin(vm, host, iterator, next)? {
        return Ok(item);
    }
    let step = vm.call_value(next, iterator, &[], host)?;
    if !step.is_object() {
        return Err(err(
            ErrorKind::TypeError,
            "iterator result is not an object",
        ));
    }
    vm.root_temp(step);
    let done = get_property(vm, host, step, Atom::DONE)?;
    if to_bool(vm, done) {
        return Ok(None);
    }
    get_property(vm, host, step, Atom::VALUE).map(Some)
}

fn set_length(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value, length: u64) -> R<()> {
    let length = Value::from_number(length as f64);
    if set_property(vm, host, target, Atom::LENGTH, length, true)? {
        return Ok(());
    }
    Err(err(ErrorKind::TypeError, "cannot set array length"))
}

fn from_iterable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    mapfn: Value,
    this_arg: Value,
    target: Value,
) -> R<()> {
    if !iterator.is_object() {
        return Err(err(ErrorKind::TypeError, "iterator is not an object"));
    }
    let next = get_property(vm, host, iterator, Atom::NEXT)?;
    if !is_callable(vm, next) {
        return Err(err(ErrorKind::TypeError, "iterator next is not callable"));
    }
    vm.root_temp(next);
    with_callback(vm, host, mapfn, this_arg, |vm, host, mapper| {
        let mapper = (!mapfn.is_undefined()).then_some(mapper);
        let mut index = 0u64;
        loop {
            let roots = vm.heap.roots.len();
            vm.charge_work(NATIVE_WORK_PER_STEP)?;
            let Some(value) = next_item(vm, host, iterator, next)? else {
                return set_length(vm, host, target, index);
            };
            if let Err(error) = store_mapped(vm, host, mapper, target, index, value) {
                close_iterator(vm, host, iterator, &error);
                return Err(error);
            }
            vm.heap.roots.truncate(roots);
            index = index
                .checked_add(1)
                .ok_or_else(|| err(ErrorKind::RangeError, "Invalid array length"))?;
        }
    })
}

fn from_array_like(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    items: Value,
    mapfn: Value,
    this_arg: Value,
    this: Value,
) -> R<Value> {
    let len = length_of(vm, host, items)?;
    if len > MAX_ARRAY_MATERIALIZE_LEN {
        return Err(err(ErrorKind::RangeError, "Invalid array length"));
    }
    let target = if value_is_constructor(vm, this) {
        construct_value_inner(vm, host, this, &[Value::from_number(len as f64)])?
    } else {
        array_with_len(
            vm,
            u32::try_from(len).map_err(|_| err(ErrorKind::RangeError, "Invalid array length"))?,
        )?
    };
    vm.root_temp(target);
    with_callback(vm, host, mapfn, this_arg, |vm, host, mapper| {
        let mapper = (!mapfn.is_undefined()).then_some(mapper);
        for index in 0..len {
            let roots = vm.heap.roots.len();
            let value = value_at(vm, host, items, index)?;
            store_mapped(vm, host, mapper, target, index, value)?;
            vm.heap.roots.truncate(roots);
        }
        Ok(())
    })?;
    set_length(vm, host, target, len)?;
    Ok(target)
}

/// Stores what the function makes of `value`, or `value` itself without one. The result stays
/// rooted for the caller, because defining it can run code of the page.
#[inline]
fn store_mapped(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    mapper: Option<&Callback>,
    target: Value,
    index: u64,
    value: Value,
) -> R<()> {
    let mapped = match mapper {
        Some(mapper) => mapper.call(vm, host, [value, index_key(index)])?,
        None => value,
    };
    vm.root_temp(mapped);
    create_data_property_or_throw(vm, host, target, index, mapped)
}

#[cfg(test)]
mod tests {
    use crate::error::ErrorKind;

    #[test]
    fn huge_array_lengths_and_indices_avoid_dense_allocation() {
        assert_eq!(
            crate::eval_fresh("new Array(4294967295).length").expect("length"),
            "4294967295"
        );
        assert_eq!(
            crate::eval_fresh("let a = []; a[4294967294] = 1; a[4294967294]").expect("index"),
            "1"
        );
        assert_eq!(
            crate::eval_fresh("let a = []; a[4294967294] = 1; a.length").expect("length"),
            "4294967295"
        );
        assert_eq!(
            crate::eval_fresh("Object.defineProperty([], 'length', { value: 4294967295 }).length")
                .expect("define length"),
            "4294967295"
        );
    }

    #[test]
    fn from_array_like_sets_result_length() {
        let rows: &[(&str, &str)] = &[
            (
                "function C(arg){ this.args = arguments } C.from = Array.from; var c = C.from({length: 1, 0: \"zero\"}); c.args[0] + \":\" + c.length + \":\" + c[0]",
                "1:1:zero",
            ),
            (
                "var o = Array.from.call(Object, {length: 0}); Object.getOwnPropertyNames(o).join(\",\") + \":\" + o.length",
                "length:0",
            ),
            (
                "var d = Array.from.call(Date, [\"A\", \"B\"]); [d.length, d[0], d[1]].join(\",\")",
                "2,A,B",
            ),
            (
                "function C(){ Object.preventExtensions(this) } C.from = Array.from; try { C.from({length: 1, 0: 1}); \"no\" } catch (e) { e.constructor.name }",
                "TypeError",
            ),
            (
                "var a = Array.from({length: 2, 0: 10, 1: 20}); a.join(\",\") + \":\" + a.length",
                "10,20:2",
            ),
            (
                "var o = Array.from({length: 1, 0: \"x\"}); Object.getOwnPropertyDescriptor(o, \"length\").writable",
                "true",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(
                crate::eval_fresh(source).expect("eval"),
                *expected,
                "{source}"
            );
        }
    }

    #[test]
    fn create_data_property_or_throw_overwrites_own_indices() {
        let rows: &[(&str, &str)] = &[
            (
                "function C(){ this[0] = 0; this[1] = 0 } C.from = Array.from; var c = C.from([10, 20]); [c[0], c[1], c.length].join(\",\")",
                "10,20,2",
            ),
            (
                "function C(){ this[0] = 0; this[1] = 0 } C.from = Array.from; var c = C.from({length: 2, 0: 10, 1: 20}); [c[0], c[1], c.length].join(\",\")",
                "10,20,2",
            ),
            (
                "var obj; function C2(){ obj = this; this[0]=this[1]=this[2]=this[3]=0; Object.preventExtensions(this) } C2.from = Array.from; try { C2.from([0,10,20,30]); \"no\" } catch (e) { [0,1,2,3].map(function(i){ return obj[i] }).join(\",\") + \" \" + e.constructor.name }",
                "0,10,20,30 TypeError",
            ),
            (
                "function C(){} C.from = Array.from; var c = C.from([1,2]); [c[0], c[1], c.length].join(\",\")",
                "1,2,2",
            ),
            (
                "function C(){ Object.defineProperty(this, \"0\", {value: 0, writable: false}) } C.from = Array.from; try { C.from([1]); \"no\" } catch (e) { e.constructor.name }",
                "TypeError",
            ),
            (
                "[1, , 3].map(function(x){ return x * 2 }).join(\",\")",
                "2,,6",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(
                crate::eval_fresh(source).expect("eval"),
                *expected,
                "{source}"
            );
        }
    }

    #[test]
    fn a_built_in_that_is_no_constructor_gives_an_array() {
        for receiver in [
            "Object.getPrototypeOf",
            "Iterator.prototype.map",
            "Math.max",
            "() => 1",
        ] {
            let source = format!(
                "Array.isArray(Array.from.call({receiver}, [1])) + '|' + Array.isArray(Array.of.call({receiver}, 1))"
            );
            assert_eq!(
                crate::eval_fresh(&source).as_deref(),
                Ok("true|true"),
                "{receiver}"
            );
        }
    }

    #[test]
    fn change_by_copy_rejects_huge_array_like_length() {
        let error = crate::eval_fresh("Array.prototype.toReversed.call({ length: 4294967295 })")
            .expect_err("huge length");
        assert_eq!(error.kind, ErrorKind::RangeError);
    }

    #[test]
    fn infinite_iterator_hits_the_runtime_limit() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1_000);
        let error = engine
            .eval_script(
                "var it={ [Symbol.iterator](){ return { next(){ return { value:{}, done:false }; } }; } }; \
                 Array.from(it);",
            )
            .expect_err("infinite iterator");
        assert_eq!(error.kind, ErrorKind::InternalError);
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    }
}
