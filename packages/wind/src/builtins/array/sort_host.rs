// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Array-facing glue for V8-parity PowerSort: element collection, writeback, and comparison.

use core::cmp::Ordering;
use alloc::vec::Vec;

use super::*;
use crate::builtins::convert::to_string_value;
use crate::builtins::sort::{OrderStep, power_sort_values};
use crate::heap::DenseView;
use crate::value::StringId;

pub(super) fn sort_generic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    comparator: Value,
    len: u64,
) -> R<()> {
    with_roots(vm, |vm| {
        vm.root_temp(target);
        let (mut values, undefined_count) = match collect_dense(vm, target, len)? {
            Some(collected) => collected,
            None => collect_generic(vm, host, target, len)?,
        };
        sort_defined_values(vm, host, &mut values, comparator)?;
        write_sorted_values(vm, host, target, len, values, undefined_count)?;
        Ok(())
    })
}

fn collect_generic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    len: u64,
) -> R<(Vec<Value>, u64)> {
    let mut values: Vec<Value> = Vec::new();
    let mut undefined_count: u64 = 0;
    for index in 0..len {
        match present_at(vm, host, target, index)? {
            None => {}
            Some(value) if value.is_undefined() => undefined_count += 1,
            Some(value) => {
                vm.root_temp(value);
                values.push(value);
            }
        }
    }
    Ok((values, undefined_count))
}

fn collect_dense(vm: &mut Vm, target: Value, len: u64) -> R<Option<(Vec<Value>, u64)>> {
    let Some(id) = target.as_object() else {
        return Ok(None);
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape == ShapeId::DICT {
        return Ok(None);
    }
    if header.kind == ObjectKind::Array && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
        return Ok(None);
    }
    let Some(elements) = header.elements else {
        return Ok((len == 0).then(|| (Vec::new(), 0)));
    };
    let Some(dense) = vm.heap.elements.get_dense(elements) else {
        return Ok(None);
    };
    if dense.len() as u64 != len {
        return Ok(None);
    }
    let (values, undefined_count, root) = match dense {
        DenseView::Empty => (Vec::new(), 0, false),
        DenseView::I32(data) => {
            let mut values = Vec::with_capacity(data.len());
            values.extend(data.iter().map(|&value| Value::from_i32(value)));
            (values, 0, false)
        }
        DenseView::F64(data) => {
            let mut values = Vec::with_capacity(data.len());
            values.extend(data.iter().map(|&value| Value::from_f64(value)));
            (values, 0, false)
        }
        DenseView::Values(data) => {
            if data.iter().any(|value| value.is_empty()) {
                return Ok(None);
            }
            let mut values = Vec::with_capacity(data.len());
            let mut undefined_count = 0u64;
            for &value in data {
                if value.is_undefined() {
                    undefined_count += 1;
                } else {
                    values.push(value);
                }
            }
            (values, undefined_count, true)
        }
    };
    if vm.fuel != u64::MAX && len > 0 {
        vm.charge_work(len.saturating_mul(2 * ELEMENT_ACCESS_WORK))?;
    }
    if root {
        for &value in &values {
            if value.is_gc_managed() {
                vm.root_temp(value);
            }
        }
    }
    Ok(Some((values, undefined_count)))
}

/// Collects rooted defined values plus the count of `undefined` entries.
pub(super) fn collect_sortable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    len: u64,
    skip_holes: bool,
) -> R<(Vec<Value>, u64)> {
    let mut values: Vec<Value> = Vec::with_capacity(len.min(4096) as usize);
    let mut undefined_count: u64 = 0;
    for index in 0..len {
        let found = if skip_holes {
            present_at(vm, host, source, index)?
        } else {
            Some(get_at(vm, host, source, index)?)
        };
        let Some(value) = found else {
            continue;
        };
        if value.is_undefined() {
            undefined_count += 1;
        } else {
            vm.root_temp(value);
            values.push(value);
        }
    }
    Ok((values, undefined_count))
}

/// Sorts rooted values, none of them undefined, in the order in which V8 compares them.
/// Plain JS comparators stay inside `run_u32` via `sort_in_loop` for both `sort` and `toSorted`.
pub(super) fn sort_defined_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: &mut Vec<Value>,
    comparator: Value,
) -> R<()> {
    if values.len() < 2 {
        return Ok(());
    }
    if !comparator.is_undefined() {
        if crate::vm::sort_in_loop(vm, host, values, comparator)? {
            return Ok(());
        }
        return sort_with_callback_slow(vm, host, values, comparator);
    }
    if values
        .iter()
        .any(|value| value.is_object() || value.is_symbol())
    {
        return power_sort_values(values, |left, right| {
            compare_default_sort(vm, host, left, right)
        });
    }
    sort_primitives_by_text(vm, host, values)
}

#[cold]
#[inline(never)]
fn sort_with_callback_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: &mut Vec<Value>,
    comparator: Value,
) -> R<()> {
    let this = Value::UNDEFINED;
    with_callback_dyn(vm, host, comparator, this, &mut |vm, host, comparator| {
        let mut error = None;
        power_sort_values(values, |left, right| {
            match comparator.order_step(vm, host, left, right, &mut error) {
                OrderStep::Less => Ok(Ordering::Less),
                OrderStep::NotLess => Ok(Ordering::Greater),
                OrderStep::Error => Err(error
                    .take()
                    .unwrap_or_else(|| err(ErrorKind::InternalError, "sort comparator failed"))),
            }
        })
    })
}

/// Converting a primitive runs no page code, so each value is converted once.
fn sort_primitives_by_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: &mut [Value],
) -> R<()> {
    if values.len() < 2 {
        return Ok(());
    }
    let mut entries = Vec::with_capacity(values.len());
    for &value in values.iter() {
        entries.push((sort_text(vm, host, value)?, value));
    }
    let strings = &vm.heap.strings;
    let order = array_ops::sort_indices_stable(entries.len(), |left, right| {
        array_ops::str_cmp(strings, entries[left].0, entries[right].0)
    });
    for (slot, &index) in values.iter_mut().zip(&order) {
        *slot = entries[index].1;
    }
    Ok(())
}

/// The flattened and rooted text of a value.
fn sort_text(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<StringId> {
    let text = to_string_value(vm, host, value)?;
    vm.root_temp(text);
    let id = text
        .as_string()
        .ok_or_else(|| err(ErrorKind::TypeError, "string conversion failed"))?;
    vm.heap.strings.flatten(id);
    Ok(id)
}

fn compare_default_sort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    left: Value,
    right: Value,
) -> R<Ordering> {
    with_roots(vm, |vm| {
        let left = sort_text(vm, host, left)?;
        let right = sort_text(vm, host, right)?;
        Ok(array_ops::str_cmp(&vm.heap.strings, left, right))
    })
}

fn write_dense_in_place(vm: &mut Vm, id: ObjectId, values: &[Value], undefined_count: u64) -> bool {
    if undefined_count != 0 {
        return false;
    }
    let Some(elements) = vm.heap.elements_of(id) else {
        return false;
    };
    let Some(mut kind) = vm.heap.elements.get_mut_same_bytes(elements) else {
        return false;
    };
    match &mut *kind {
        ElementsKind::PackedI32(data)
            if data.len() == values.len() && values.iter().all(|value| value.is_i32()) =>
        {
            for (slot, &value) in data.iter_mut().zip(values) {
                *slot = value.as_i32_unchecked();
            }
            true
        }
        ElementsKind::PackedF64(data)
            if data.len() == values.len() && values.iter().all(|value| value.is_number()) =>
        {
            for (slot, &value) in data.iter_mut().zip(values) {
                *slot = value.as_f64().unwrap_or(f64::NAN);
            }
            true
        }
        _ => false,
    }
}

fn write_sorted_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    len: u64,
    mut values: Vec<Value>,
    undefined_count: u64,
) -> R<()> {
    let undefined_end = values.len() as u64 + undefined_count;
    if let Some(id) = target.as_object().filter(|&id| {
        dense_mutable(vm, id)
            && !super::generic::elements_have_holes(vm, id)
            && u64::from(array_len(vm, id)) == len
    }) && let Ok(len32) = u32::try_from(len)
        && undefined_end == len
    {
        if write_dense_in_place(vm, id, &values, undefined_count) {
            return Ok(());
        }
        values.resize(len32 as usize, Value::UNDEFINED);
        if let Some(elements) = vm.heap.elements_of(id)
            && let Some(mut kind) = vm.heap.elements.get_mut(elements)
        {
            *kind = crate::builtins::elements_from_owned(values);
        }
        return Ok(());
    }
    for (index, &value) in values.iter().enumerate() {
        put_at(vm, host, target, index as u64, value)?;
    }
    for index in values.len() as u64..undefined_end {
        put_at(vm, host, target, index, Value::UNDEFINED)?;
    }
    for index in undefined_end..len {
        delete_at(vm, host, target, index)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::ToString;

    use crate::compiler::lazy_store::LazyPolicy;
    use crate::realm::RealmOptions;
    use crate::vm::FUEL_EXHAUSTED_MESSAGE;
    use crate::{ElementsKind, Engine, eval_fresh};

    #[test]
    fn dense_sort_preserves_representations_and_accounting() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "var ints = [5, 3, 1, 4, 2]; \
                 var flts = [2.5, -0, 1.5, 0.5]; \
                 var undefs = [3, undefined, 1, undefined, 2]; \
                 var big = []; for (let i = 0; i < 64; i++) big.push((i * 37) % 64); 0",
            )
            .expect("setup");
        let ints_id = engine
            .eval_value("ints")
            .expect("ints")
            .as_object()
            .expect("array");
        let ints_elem_before = engine.realm().vm.heap.elements_of(ints_id);
        assert_eq!(
            engine
                .eval_script("ints.sort((a, b) => a - b).join()")
                .expect("ints sort"),
            "1,2,3,4,5"
        );
        let ints_elem_after = engine.realm().vm.heap.elements_of(ints_id);
        assert_eq!(ints_elem_before, ints_elem_after);
        let ints_kind = engine
            .realm()
            .vm
            .heap
            .elements
            .get(ints_elem_after.expect("elements"))
            .expect("kind");
        assert!(matches!(ints_kind, ElementsKind::PackedI32(data) if data == &[1, 2, 3, 4, 5]));

        assert_eq!(
            engine
                .eval_script(
                    "flts.sort((a, b) => a - b); \
                     [Object.is(flts[0], -0), flts[1], flts[2], flts[3]].join()"
                )
                .expect("flts sort"),
            "true,0.5,1.5,2.5"
        );
        let flts_id = engine
            .eval_value("flts")
            .expect("flts")
            .as_object()
            .expect("array");
        let flts_kind = engine
            .realm()
            .vm
            .heap
            .elements
            .get(
                engine
                    .realm()
                    .vm
                    .heap
                    .elements_of(flts_id)
                    .expect("elements"),
            )
            .expect("kind");
        assert!(matches!(flts_kind, ElementsKind::PackedF64(data) if data.len() == 4));

        assert_eq!(
            engine
                .eval_script(
                    "undefs.sort((a, b) => a - b); \
                     [undefs.length, undefs.join(), undefs[3] === undefined, undefs[4] === undefined].join('|')"
                )
                .expect("undefs sort"),
            "5|1,2,3,,|true|true"
        );
        assert_eq!(
            engine
                .eval_script(
                    "big.sort((a, b) => a - b); \
                     [big.length, big[0], big[63], big.every((v, i) => v === i)].join()"
                )
                .expect("big sort"),
            "64,0,63,true"
        );
        assert_eq!(engine.realm().vm.heap.miscounted(), []);
    }

    #[test]
    fn sort_order_step_handles_lazy_extra_params_tier_up_and_fuel() {
        let lazy_source = "(() => {
            const a = []; for (let i = 0; i < 30; i++) a.push((i * 17) % 30);
            let bad = 0;
            a.sort((x, y, extra) => {
                if (extra !== undefined) bad++;
                extra = 99;
                return x - y;
            });
            return [bad, a.every((v, i) => v === i)].join();
        })()";
        let options = RealmOptions {
            lazy: LazyPolicy {
                min_bytes: 0,
                force: true,
            },
            ..RealmOptions::default()
        };
        let actual = crate::eval_fresh_with_options(lazy_source, options)
            .unwrap_or_else(|error| error.to_string());
        assert_eq!(actual, "0,true");

        let tier_up = "(() => {
            const a = [4, 2, 5, 1, 3];
            a.sort((x, y) => {
                let s = 0;
                for (let i = 0; i < 5000; i++) s += i & 1;
                return (x - y) + (s - 2500);
            });
            return a.join();
        })()";
        assert_eq!(eval_fresh(tier_up).expect("tier_up"), "1,2,3,4,5");

        let mutated = "(() => {
            const a = [3, 1, 2];
            a.sort((x, y) => { a[0] = 'str'; return x - y });
            return a.join();
        })()";
        assert_eq!(eval_fresh(mutated).expect("mutated"), "1,2,3");

        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(100);
        assert_eq!(
            engine
                .eval_script("var out = [5, 3, 1, 4, 2].sort((a, b) => (a - b) * 1); out[0]")
                .expect("fuel 100"),
            "1"
        );
        assert_eq!(engine.realm().vm.fuel, 96);
        engine.realm_mut().vm.reset_fuel(u64::MAX);
        assert_eq!(
            engine.eval_script("out.join()").expect("sorted 100"),
            "1,2,3,4,5"
        );

        engine.realm_mut().vm.reset_fuel(5);
        assert_eq!(
            engine
                .eval_script("out = [5, 3, 1, 4, 2].sort((a, b) => (a - b) * 1); out[4]")
                .expect("fuel 5"),
            "5"
        );
        assert_eq!(engine.realm().vm.fuel, 1);
        engine.realm_mut().vm.reset_fuel(u64::MAX);
        assert_eq!(
            engine.eval_script("out.join()").expect("sorted 5"),
            "1,2,3,4,5"
        );

        engine.realm_mut().vm.reset_fuel(4);
        let error = engine
            .eval_script("[5, 3, 1, 4, 2].sort((a, b) => (a - b) * 1)")
            .expect_err("fuel 4");
        assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE);
        assert_eq!(engine.realm().vm.fuel, 0);
    }

    #[test]
    fn in_loop_sort_and_to_sorted_cover_fast_and_slow_exits() {
        let cases: &[(&str, &str)] = &[
            (
                "(() => {
                    const src = [];
                    for (let i = 0; i < 200; i++) src.push((i * 73) % 200);
                    const ts = src.toSorted((a, b) => a - b);
                    const s1 = src.slice().sort((a, b) => a - b);
                    return [
                        src[0], src[1],
                        ts.every((v, i) => v === i),
                        s1.every((v, i) => v === i),
                    ].join(',');
                })()",
                "0,73,true,true",
            ),
            (
                "(() => [
                    [3, 1, 2].sort((a, b) => (a - b) * 0.5).join(''),
                    [3, 1, 2].sort(() => -0.0).join(''),
                    [3, 1, 2].sort(() => NaN).join(''),
                    [3, 1, 2].sort((a, b) => (a < b ? -Infinity : Infinity)).join(''),
                ].join('|'))()",
                "123|312|312|123",
            ),
            (
                "(() => [
                    [3, 1, 2].sort((a, b) => String(a - b)).join(''),
                    [3, 1, 2].sort((a, b) => ({ valueOf() { return a - b } })).join(''),
                    (() => { try { [2, 1].sort(() => Symbol()); return 'ok' } catch (e) { return e.name } })(),
                    (() => { try { [2, 1].sort(() => 1n); return 'ok' } catch (e) { return e.name } })(),
                ].join('|'))()",
                "123|123|TypeError|TypeError",
            ),
            (
                "(() => {
                    let badDef = 0;
                    const a4 = [5, 2, 4, 1, 3];
                    a4.sort((x, y, d = 7) => { if (d !== 7) badDef++; d = 99; return x - y });
                    let sloppyOk = 0, strictOk = 0;
                    [3, 1, 2].sort(function (a, b) { if (this === globalThis) sloppyOk++; return a - b });
                    [3, 1, 2].sort(function (a, b) { 'use strict'; if (this === undefined) strictOk++; return a - b });
                    return [badDef, a4.join(''), sloppyOk > 0, strictOk > 0].join(',');
                })()",
                "0,12345,true,true",
            ),
            (
                "(() => {
                    const a5 = [4, 1, 3, 2];
                    a5.sort(function () { return arguments[0] - arguments[1] });
                    const b5 = [4, 1, 3, 2];
                    b5.sort(function (a, b) { try { return 0 } finally { return a - b } });
                    const caps = [];
                    const c5 = [4, 1, 3, 2];
                    c5.sort((a, b) => { caps.push(() => a); return a - b });
                    return [a5.join(''), b5.join(''), c5.join(''), caps.map((f) => f()).join(',')].join('|');
                })()",
                "1234|1234|1234|1,3,3,2,2",
            ),
            (
                "(() => {
                    const outer = [5, 2, 4, 1, 3];
                    let innerSum = 0;
                    outer.sort((a, b) => {
                        const t = [3, 1, 2].sort((x, y) => x - y);
                        const u = [3, 1, 2].toSorted((x, y) => y - x);
                        innerSum += t[0] + u[0];
                        return a - b;
                    });
                    const outer2 = [4, 2, 3, 1];
                    let vofSum = 0;
                    outer2.sort((a, b) => ({
                        valueOf() {
                            const t = [2, 1].sort((x, y) => x - y);
                            vofSum += t[0];
                            return a - b;
                        },
                    }));
                    return [outer.join(''), innerSum > 0, outer2.join(''), vofSum > 0].join('|');
                })()",
                "12345|true|1234|true",
            ),
            (
                "(() => {
                    const bound = [3, 1, 4, 2].sort(((sign, a, b) => (a - b) * sign).bind(null, -1)).join('');
                    let proxyHits = 0;
                    const prox = [3, 1, 4, 2].sort(new Proxy((a, b) => a - b, {
                        apply(t, th, args) { proxyHits++; return Reflect.apply(t, th, args) },
                    })).join('');
                    const caught = [5, 2, 4, 1, 3].sort((a, b) => {
                        try { throw 1 } catch {}
                        return a - b;
                    }).join('');
                    const big = [];
                    for (let i = 0; i < 600; i++) big.push((i * 397) % 600);
                    let calls = 0;
                    big.sort((a, b) => {
                        calls++;
                        if ((calls & 63) === 0) ({ k: calls });
                        return a - b;
                    });
                    return [bound, prox, proxyHits > 0, caught, calls > 4096, big.every((v, i) => v === i)].join('|');
                })()",
                "4321|1234|true|12345|true|true",
            ),
            (
                "(() => {
                    const orig = [5, 3, 1, 4, 2];
                    let threw = '';
                    try {
                        let n = 0;
                        orig.toSorted((a, b) => { if (++n === 3) throw new RangeError('stop'); return a - b });
                    } catch (e) { threw = e.name + ':' + e.message }
                    return [threw, orig.join(',')].join(' / ');
                })()",
                "RangeError:stop / 5,3,1,4,2",
            ),
        ];
        for (source, expected) in cases {
            assert_eq!(eval_fresh(source).expect(source), *expected, "{source}");
        }
        let mut engine = Engine::new().expect("engine");
        assert_eq!(
            engine
                .eval_script(
                    "const a = []; for (let i = 0; i < 200; i++) a.push({ v: (i * 73) % 200 }); \
                     a.sort((x, y) => x.v - y.v); a.every((o, i) => o.v === i)"
                )
                .expect("object sort"),
            "true"
        );
        assert_eq!(engine.realm().vm.heap.miscounted(), []);
    }

    #[test]
    fn in_loop_sort_fuel_matches_bound_comparator_at_every_budget() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "var calls = 0;
                 var src = [15, 4, 11, 2, 14, 7, 9, 0, 12, 5, 8, 1, 13, 3, 10, 6];
                 var plain = (a, b) => { calls++; return a - b };
                 var bound = plain.bind(); 0",
            )
            .expect("setup");
        for fuel in 8..=22 {
            let mut run_one = |cmp: &str| {
                engine.realm_mut().vm.reset_fuel(u64::MAX);
                engine
                    .eval_script("calls = 0; var copy = src.slice(); 0")
                    .expect("prep");
                engine.realm_mut().vm.reset_fuel(fuel);
                let result = engine
                    .eval_script(&format!("copy.sort({cmp}); 0"))
                    .map_err(|error| error.into_message());
                let left = engine.realm().vm.fuel;
                engine.realm_mut().vm.reset_fuel(u64::MAX);
                let state = engine
                    .eval_script("copy.join() + '|' + calls")
                    .expect("state");
                (result, left, state)
            };
            assert_eq!(run_one("plain"), run_one("bound"), "fuel {fuel}");
        }
    }

    #[test]
    fn trivial_numeric_comparator_matches_v8_across_edge_cases() {
        let cases: &[(&str, &str)] = &[
            (
                "(() => {
                    const forms = [
                        [(a, b) => a - b, (a, b) => b - a],
                        [function (a, b) { return a - b },
                         function (a, b) { return b - a }],
                        [function (a, b) { 'use strict'; return a - b },
                         function (a, b) { 'use strict'; return b - a }],
                        [({ m(a, b) { return a - b } }).m,
                         ({ m(a, b) { return b - a } }).m],
                    ];
                    const fmt = (a) => a.map((v) =>
                        Object.is(v, -0) ? '-0' : String(v)).join(',');
                    const out = [];
                    for (const [asc, desc] of forms) {
                        out.push(fmt([2, 1].sort(asc)));
                        out.push(fmt([1, 2].sort(desc)));
                        out.push(fmt([3, 1, 2].sort(asc)));
                        out.push(fmt([3, 1, 2].sort(desc)));
                        out.push(fmt([-2147483648, 2147483647].sort(asc)));
                        out.push(fmt([-2147483648, 2147483647].sort(desc)));
                    }
                    return out.join('|');
                })()",
                concat!(
                    "1,2|2,1|1,2,3|3,2,1|-2147483648,2147483647|",
                    "2147483647,-2147483648|",
                    "1,2|2,1|1,2,3|3,2,1|-2147483648,2147483647|",
                    "2147483647,-2147483648|",
                    "1,2|2,1|1,2,3|3,2,1|-2147483648,2147483647|",
                    "2147483647,-2147483648|",
                    "1,2|2,1|1,2,3|3,2,1|-2147483648,2147483647|",
                    "2147483647,-2147483648",
                ),
            ),
            (
                "(() => {
                    const fmt = (a) => a.map((v) =>
                        Object.is(v, -0) ? '-0' : String(v)).join(',');
                    const packed = [0, -1, 1, 2147483647, -2147483648];
                    const big = [];
                    for (let i = 0; i < 100; i++) big.push(((i * 37) % 100) - 50);
                    const asc = packed.slice().sort((x, y) => x - y);
                    const desc = packed.slice().sort((x, y) => y - x);
                    const bigAsc = big.slice().sort((x, y) => x - y);
                    const bigDesc = big.slice().sort((x, y) => y - x);
                    return [fmt(asc), fmt(desc), bigAsc.every((v, i) => v === i - 50),
                            bigDesc.every((v, i) => v === 49 - i)].join('|');
                })()",
                "-2147483648,-1,0,1,2147483647|2147483647,1,0,-1,-2147483648|true|true",
            ),
            (
                "(() => {
                    const fmt = (a) => a.map((v) =>
                        Object.is(v, -0) ? '-0' : String(v)).join(',');
                    const floats = [3.5, -1.25, 0.5, 2.5,
                        5e-324, -5e-324, 1e308, -1e308];
                    const zeros = [0, -0, 1, -0, 0, -1];
                    return [fmt(floats.slice().sort((a, b) => a - b)),
                            fmt(floats.slice().sort((a, b) => b - a)),
                            fmt(zeros.slice().sort((a, b) => a - b)),
                            fmt(zeros.slice().sort((a, b) => b - a))].join('|');
                })()",
                concat!(
                    "-1e+308,-1.25,-5e-324,5e-324,0.5,2.5,3.5,1e+308|",
                    "1e+308,3.5,2.5,0.5,5e-324,-5e-324,-1.25,-1e+308|",
                    "-1,0,-0,-0,0,1|1,0,-0,-0,0,-1",
                ),
            ),
            (
                "(() => {
                    const fmt = (a) => a.map((v) =>
                        Object.is(v, -0) ? '-0' : String(v)).join(',');
                    const nan = [3, NaN, 1, NaN, 2];
                    const inf = [3, Infinity, -Infinity, 1, 0, -0, 2];
                    return [fmt(nan.slice().sort((a, b) => a - b)),
                            fmt(nan.slice().sort((a, b) => b - a)),
                            fmt(inf.slice().sort((a, b) => a - b)),
                            fmt(inf.slice().sort((a, b) => b - a))].join('|');
                })()",
                concat!(
                    "3,NaN,1,NaN,2|3,NaN,2,1,NaN|",
                    "-Infinity,0,-0,1,2,3,Infinity|",
                    "Infinity,3,2,1,0,-0,-Infinity",
                ),
            ),
            (
                "(() => {
                    const a = [3, , 1];
                    a.sort((x, y) => x - y);
                    return [a.length, 0 in a, 1 in a, 2 in a, a[0], a[1]].join(',');
                })()",
                "3,true,true,false,1,3",
            ),
            (
                "(() => {
                    let gets = 0, sets = 0;
                    const a = [3, 1, 2];
                    Object.defineProperty(a, 1, {
                        configurable: true,
                        get() { gets++; return 1; },
                        set(v) { sets++; },
                    });
                    a.sort((x, y) => x - y);
                    return [gets > 0, sets > 0].join(',');
                })()",
                "true,true",
            ),
            (
                "(() => {
                    let hits = 0;
                    const p = new Proxy([3, 1, 2], {
                        get(t, k, r) {
                            if (k === '0' || k === '1' || k === '2') hits++;
                            return Reflect.get(t, k, r);
                        },
                    });
                    const r = Array.prototype.sort.call(p, (a, b) => a - b);
                    return [r === p, p[0], p[1], p[2], hits > 0].join(',');
                })()",
                "true,1,2,3,true",
            ),
            (
                "(() => {
                    let hits = 0;
                    const cmp = new Proxy((a, b) => a - b, {
                        apply(t, th, args) { hits++; return Reflect.apply(t, th, args); },
                    });
                    const a = [3, 1, 2].sort(cmp);
                    return [a.join(','), hits > 0].join('|');
                })()",
                "1,2,3|true",
            ),
            (
                "(() => {
                    let hits = 0;
                    const cmp = (a, b, c = (hits++, 0)) => a - b;
                    const a = [3, 1, 2].sort(cmp);
                    return [a.join(','), hits > 0].join('|');
                })()",
                "1,2,3|true",
            ),
            (
                "(() => {
                    const a = [3, 1, 2].sort(function (a, a) { return a - a; });
                    return a.join(',');
                })()",
                "3,1,2",
            ),
            (
                "(() => {
                    const a = [3, 1, 2].sort(((a, b) => a - b).bind(null));
                    return a.join(',');
                })()",
                "1,2,3",
            ),
            (
                "(() => {
                    let cmp = (a, b) => a - b;
                    const a = [3, 1, 2];
                    a.sort(cmp);
                    const first = a.join(',');
                    cmp = (a, b) => b - a;
                    a.sort(cmp);
                    return [first, a.join(',')].join('|');
                })()",
                "1,2,3|3,2,1",
            ),
        ];
        for (source, expected) in cases {
            assert_eq!(eval_fresh(source).expect(source), *expected, "{source}");
        }
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "var ints = [0, -1, 1, 2147483647, -2147483648]; \
                 var big = []; for (let i = 0; i < 100; i++) big.push(((i * 37) % 100) - 50); \
                 var inline2 = [2, 1]; var inline3 = [3, 1, 2]; 0",
            )
            .expect("setup");
        let ints_id = engine
            .eval_value("ints")
            .expect("ints")
            .as_object()
            .expect("array");
        let ints_before = engine.realm().vm.heap.elements_of(ints_id);
        assert_eq!(
            engine
                .eval_script("ints.sort((a, b) => a - b).join()")
                .expect("ints asc"),
            "-2147483648,-1,0,1,2147483647"
        );
        let ints_after = engine.realm().vm.heap.elements_of(ints_id);
        assert_eq!(ints_before, ints_after);
        let ints_kind = engine
            .realm()
            .vm
            .heap
            .elements
            .get(ints_after.expect("elements"))
            .expect("kind");
        assert!(matches!(
            ints_kind,
            ElementsKind::PackedI32(data)
                if data == &[-2147483648, -1, 0, 1, 2147483647]
        ));
        assert_eq!(
            engine
                .eval_script("ints.sort((a, b) => b - a).join()")
                .expect("ints desc"),
            "2147483647,1,0,-1,-2147483648"
        );
        let ints_after = engine
            .realm()
            .vm
            .heap
            .elements_of(ints_id)
            .expect("elements");
        let ints_kind = engine
            .realm()
            .vm
            .heap
            .elements
            .get(ints_after)
            .expect("kind");
        assert!(matches!(
            ints_kind,
            ElementsKind::PackedI32(data)
                if data == &[2147483647, 1, 0, -1, -2147483648]
        ));
        assert_eq!(
            engine
                .eval_script("big.sort((a, b) => a - b); big.every((v, i) => v === i - 50)")
                .expect("big"),
            "true"
        );
        let big_id = engine
            .eval_value("big")
            .expect("big")
            .as_object()
            .expect("array");
        let big_elements = engine
            .realm()
            .vm
            .heap
            .elements_of(big_id)
            .expect("elements");
        let big_kind = engine
            .realm()
            .vm
            .heap
            .elements
            .get(big_elements)
            .expect("kind");
        assert!(matches!(big_kind, ElementsKind::PackedI32(data) if data.len() == 100));
        assert_eq!(
            engine
                .eval_script("inline2.sort((a, b) => a - b).join()")
                .expect("inline2"),
            "1,2"
        );
        assert_eq!(
            engine
                .eval_script("inline3.sort((a, b) => b - a).join()")
                .expect("inline3"),
            "3,2,1"
        );
        assert_eq!(engine.realm().vm.heap.miscounted(), []);

        engine
            .eval_script(
                "var big = []; var bigFail = []; \
                 for (let i = 0; i < 200; i++) { \
                     big.push((i * 73) % 200); bigFail.push((i * 73) % 200); \
                 } \
                 var cmpAsc = (a, b) => a - b; \
                 var nanArr = [3, NaN, 1, 2]; \
                 var nanCmp = (a, b) => a - b; 0",
            )
            .expect("fuel setup");
        engine.realm_mut().vm.reset_fuel(100);
        assert_eq!(
            engine
                .eval_script("big.sort(cmpAsc)[199]")
                .expect("numeric fuel 100"),
            "199"
        );
        assert_eq!(engine.realm().vm.fuel, 50);
        engine.realm_mut().vm.reset_fuel(u64::MAX);
        assert_eq!(
            engine
                .eval_script("big.every((v, i) => v === i)")
                .expect("sorted 100"),
            "true"
        );

        engine.realm_mut().vm.reset_fuel(50);
        let error = engine
            .eval_script("bigFail.sort(cmpAsc)")
            .expect_err("numeric fuel 50");
        assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE);
        assert_eq!(engine.realm().vm.fuel, 0);
        engine.realm_mut().vm.reset_fuel(u64::MAX);
        assert_eq!(
            engine
                .eval_script("bigFail[0] + ',' + bigFail[1]")
                .expect("unsorted 50"),
            "0,73"
        );

        engine.realm_mut().vm.reset_fuel(100);
        assert_eq!(
            engine
                .eval_script("nanArr.sort(nanCmp)[0]")
                .expect("nan fuel 100"),
            "3"
        );
        assert_eq!(engine.realm().vm.fuel, 97);
        assert_eq!(engine.realm().vm.work_remainder, 0);
        engine.realm_mut().vm.reset_fuel(u64::MAX);
        assert_eq!(
            engine.eval_script("nanArr.join()").expect("nan order"),
            "3,NaN,1,2"
        );

        let lazy_source = "(() => {
            const cmp = (a, b) => a - b;
            const a = [3, 1, 2];
            a.sort(cmp);
            a.sort(cmp);
            return a.join();
        })()";
        let options = RealmOptions {
            lazy: LazyPolicy {
                min_bytes: 0,
                force: true,
            },
            ..RealmOptions::default()
        };
        assert_eq!(
            crate::eval_fresh_with_options(lazy_source, options).expect(lazy_source),
            "1,2,3"
        );
    }
}
