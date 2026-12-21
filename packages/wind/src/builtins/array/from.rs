// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Array.from` and `Array.of` constructors over iterables and array-likes.

use super::*;
use crate::vm::construct_value_inner;

pub(super) fn array_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    with_roots(vm, |vm| {
        root_args(vm, args);
        let len = args.len() as u64;
        let target = if is_constructor(vm, this) {
            construct_value_inner(vm, host, this, &[Value::from_number(len as f64)])?
        } else {
            array_with_len(
                vm,
                u32::try_from(len)
                    .map_err(|_| err(ErrorKind::RangeError, "invalid array length"))?,
            )?
        };
        vm.root_temp(target);
        for (index, &item) in args.iter().enumerate() {
            create_data_property_or_throw(vm, host, target, index as u64, item)?;
        }
        let length_atom = vm.atoms.intern("length");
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
            "Array.from mapfn is not callable",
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
            let iterator = vm.call_value(method, items, &[], host)?;
            vm.root_temp(iterator);
            let target = if is_constructor(vm, this) {
                construct_value_inner(vm, host, this, &[])?
            } else {
                array_with_len(vm, 0)?
            };
            vm.root_temp(target);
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
    let return_atom = vm.atoms.intern("return");
    if let Ok(method) = get_property(vm, host, iterator, return_atom)
        && is_callable(vm, method)
    {
        let _ = vm.call_value(method, iterator, &[], host);
    }
    if let Some(value) = thrown {
        vm.record_thrown_value(error.clone(), value);
    }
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
    let next_atom = vm.atoms.intern("next");
    let next = get_property(vm, host, iterator, next_atom)?;
    if !is_callable(vm, next) {
        return Err(err(ErrorKind::TypeError, "iterator next is not callable"));
    }
    vm.root_temp(next);
    let done_atom = vm.atoms.intern("done");
    let value_atom = vm.atoms.intern("value");
    let mut index = 0u64;
    loop {
        let base = vm.enter_roots();
        let step_result = (|| -> R<bool> {
            let step = vm.call_value(next, iterator, &[], host)?;
            if !step.is_object() {
                return Err(err(
                    ErrorKind::TypeError,
                    "iterator result is not an object",
                ));
            }
            vm.root_temp(step);
            let done = get_property(vm, host, step, done_atom)?;
            if to_bool(vm, done) {
                let length_atom = vm.atoms.intern("length");
                if !set_property(
                    vm,
                    host,
                    target,
                    length_atom,
                    Value::from_number(index as f64),
                    true,
                )? {
                    return Err(err(ErrorKind::TypeError, "cannot set array length"));
                }
                return Ok(true);
            }
            let value = get_property(vm, host, step, value_atom)?;
            vm.root_temp(value);
            let mapped = match map_argument(vm, host, mapfn, this_arg, value, index) {
                Ok(value) => value,
                Err(error) => {
                    close_iterator(vm, host, iterator, &error);
                    return Err(error);
                }
            };
            vm.root_temp(mapped);
            if let Err(error) = create_data_property_or_throw(vm, host, target, index, mapped) {
                close_iterator(vm, host, iterator, &error);
                return Err(error);
            }
            Ok(false)
        })();
        vm.exit_roots(base);
        if step_result? {
            return Ok(());
        }
        index = index
            .checked_add(1)
            .ok_or_else(|| err(ErrorKind::RangeError, "invalid array length"))?;
    }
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
        return Err(err(ErrorKind::RangeError, "invalid array length"));
    }
    let target = if is_constructor(vm, this) {
        construct_value_inner(vm, host, this, &[Value::from_number(len as f64)])?
    } else {
        array_with_len(
            vm,
            u32::try_from(len).map_err(|_| err(ErrorKind::RangeError, "invalid array length"))?,
        )?
    };
    vm.root_temp(target);
    for index in 0..len {
        let base = vm.enter_roots();
        let outcome = (|| -> R<()> {
            let value = get_at(vm, host, items, index)?;
            vm.root_temp(value);
            let mapped = map_argument(vm, host, mapfn, this_arg, value, index)?;
            vm.root_temp(mapped);
            create_data_property_or_throw(vm, host, target, index, mapped)
        })();
        vm.exit_roots(base);
        outcome?;
    }
    let length_atom = vm.atoms.intern("length");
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
}

fn map_argument(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    mapfn: Value,
    this_arg: Value,
    value: Value,
    index: u64,
) -> R<Value> {
    if mapfn.is_undefined() {
        return Ok(value);
    }
    let key = index_key(index);
    let this_arg = coerce_callback_this(vm, host, mapfn, this_arg)?;
    vm.call_value(mapfn, this_arg, &[value, key], host)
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
    fn change_by_copy_rejects_huge_array_like_length() {
        let error = crate::eval_fresh("Array.prototype.toReversed.call({ length: 4294967295 })")
            .expect_err("huge length");
        assert_eq!(error.kind, ErrorKind::RangeError);
    }
}
