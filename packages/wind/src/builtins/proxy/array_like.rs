// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `f.apply(this, arguments)` is how older class libraries construct every object. Reading each
//! argument by name would intern its index and search the object, so plain elements are copied.

use alloc::vec;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::builtins::array_len;
use crate::builtins::object::own_entry;
use crate::heap::{ElementsKind, ObjHeader, ObjectKind};
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

pub(super) const MAX_ITEMS: usize = 1_000_000;

/// Returns `None` when an index could be missing from the elements, because the value may then
/// come from a getter, a prototype or a proxy. The caller reads those one property at a time.
pub(crate) fn copy_elements(vm: &mut Vm, value: Value) -> Option<Vec<Value>> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    let length = stored_length(vm, id, header)?;
    if length == 0 {
        return Some(Vec::new());
    }
    if length > MAX_ITEMS {
        return None;
    }
    if header.kind == ObjectKind::Array
        && header.elements.is_none()
        && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
    {
        if length > header.aux_u32 as usize {
            return None;
        }
        let mut items = Vec::with_capacity(length);
        for index in 0..length {
            let value = vm.heap.inline_value(id, index as u8);
            if value.is_empty() {
                return None;
            }
            items.push(value);
        }
        return Some(items);
    }
    match vm.heap.elements.get(header.elements?)? {
        ElementsKind::PackedValues(data) => {
            let items = data.get(..length)?;
            items
                .iter()
                .all(|item| !item.is_empty())
                .then(|| items.to_vec())
        }
        ElementsKind::PackedI32(data) => {
            let items = data.get(..length)?;
            Some(items.iter().map(|&item| Value::from_i32(item)).collect())
        }
        ElementsKind::PackedF64(data) => {
            let items = data.get(..length)?;
            Some(items.iter().map(|&item| Value::from_f64(item)).collect())
        }
        ElementsKind::InlineI32 { len, data } => {
            let items = ElementsKind::inline_i32_slice(*len, data).get(..length)?;
            Some(items.iter().map(|&item| Value::from_i32(item)).collect())
        }
        ElementsKind::InlineValue(value) => {
            if length > 1 {
                return None;
            }
            Some(vec![*value])
        }
        ElementsKind::Empty | ElementsKind::Sparse(_) => None,
    }
}

pub(crate) fn stored_length(vm: &mut Vm, id: ObjectId, header: ObjHeader) -> Option<usize> {
    if header.kind == ObjectKind::Array {
        return Some(array_len(vm, id) as usize);
    }
    if header.kind != ObjectKind::Ordinary {
        return None;
    }
    let entry = own_entry(vm, id, Atom::LENGTH)?;
    if entry.flags.is_accessor() {
        return None;
    }
    usize::try_from(entry.value.as_i32()?).ok()
}

#[cfg(test)]
mod tests {
    use alloc::{format, vec};
    use alloc::string::String;

    use crate::counters::{Event, total};

    /// Each list is also read one property at a time in script, which never uses the copy.
    /// The cases cover every storage kind and every way an index can be missing from it.
    const LISTS: &str = r#"
        const args = function () { return arguments };
        const strict = function () { 'use strict'; return arguments };
        const edit = (list, change) => { change(list); return list };
        const define = (list, key, desc) => Object.defineProperty(list, key, desc);
        class Sub extends Array {}
        const lists = {
            plain: args(1, 'a', null, undefined, {}), strict: strict(1, 2), none: args(),
            assigned: edit(args(1, 2), (a) => { a[0] = 'x' }),
            appended: edit(args(1, 2), (a) => { a[2] = 'x' }),
            shortened: edit(args(1, 2, 3), (a) => { a.length = 1 }),
            lengthened: edit(args(1, 2), (a) => { a.length = 4 }),
            deleted: edit(args(1, 2, 3), (a) => { delete a[1] }),
            getter: edit(args(1, 2), (a) => define(a, '0', { get: () => 'got' })),
            hidden: edit(args(1, 2), (a) => define(a, '1', { value: 'h', enumerable: false })),
            lengthGetter: edit(args(1, 2), (a) => define(a, 'length', { get: () => 1 })),
            lengthText: edit(args(1, 2, 3), (a) => { a.length = '2' }),
            lengthNegative: edit(args(1, 2), (a) => { a.length = -1 }),
            lengthFraction: edit(args(1, 2, 3), (a) => { a.length = 1.9 }),
            lengthMissing: edit(args(1, 2), (a) => { delete a.length }),
            frozen: Object.freeze(args(1, 2)), frozenArray: Object.freeze([1, 2]),
            ints: [1, 2, 3], floats: [1.5, -0, NaN], mixed: [1, 'a', {}], empty: [],
            holes: [1, , 3], trailing: new Array(3), grown: edit([1], (a) => { a.length = 3 }),
            named: edit([1, 2], (a) => { a.extra = 1; a.other = 2; delete a.extra }),
            arrayGetter: edit([1, 2, 3], (a) => define(a, '1', { get: () => 'got' })),
            subclass: Sub.from([1, 2]), child: Object.create([1, 2]),
            like: { length: 2, 0: 'a', 1: 'b' }, likeMissing: { length: 3, 0: 'a' },
            inheritedLength: Object.create({ length: 1, 0: 'a' }), text: new String('ab'),
            typed: new Uint8Array([1, 2]), typedFloat: new Float64Array([1.5, 2]),
            proxied: new Proxy([1, 2], {}), proxiedArgs: new Proxy(args(1, 2), {}),
        };
        const oneByOne = (list) => {
            const out = [], length = Math.trunc(Number(list.length)) || 0;
            for (let i = 0; i < length; i++) out.push(list[i]);
            return out;
        };
        const same = (a, b) => a.length === b.length && a.every((v, i) => Object.is(v, b[i]));
        const calls = {
            apply: (list) => ((...rest) => rest).apply(null, list),
            reflect: (list) => Reflect.apply((...rest) => rest, null, list),
            construct: (list) => Reflect.construct(function (...rest) { this.rest = rest }, list).rest,
        };
        const inherited = { value: 'inherited', configurable: true, writable: true };
        define(Object.prototype, '3', inherited); define(Array.prototype, '1', inherited);
        const wrong = [];
        for (const name in lists) for (const call in calls)
            if (!same(calls[call](lists[name]), oneByOne(lists[name]))) wrong.push(call + ' ' + name);
        delete Object.prototype[3]; delete Array.prototype[1];
        return wrong.join() + '|' + Object.keys(lists).length;
    "#;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn argument_lists_match_a_property_by_property_read() {
        assert_eq!(eval(&format!("(() => {{ {LISTS} }})()")), "|36");
    }

    #[test]
    fn arguments_are_copied_without_interning_each_index() {
        let interns = |count: usize| {
            let mut engine = crate::Engine::new().expect("engine");
            let list = vec!["1"; count].join(",");
            let source = format!(
                "function inner(a, b) {{ return a }} \
                 function outer() {{ return inner.apply(this, arguments) }} \
                 function spin(n) {{ const list = [{list}]; \
                     for (let i = 0; i < n; i++) {{ outer({list}); inner.apply(null, list) }} }} \
                 spin(3)"
            );
            engine.eval_script(&source).expect("setup");
            let before = total(Event::Intern);
            engine.eval_script("spin(10)").expect("spin");
            total(Event::Intern) - before
        };
        assert_eq!(interns(9), interns(1));
    }

    #[test]
    fn claimed_array_like_length_does_not_preallocate() {
        assert_eq!(
            eval(
                "(() => { const p = new Proxy({length: 4294967295}, {}); try { Reflect.apply(function(){}, null, p); return 'ok' } catch(e) { return e.name + '|' + e.message } })()"
            ),
            "RangeError|array-like is too large"
        );
        assert_eq!(
            eval(
                "(() => { const p = new Proxy({length: 1000000}, { get(t,k,r){ if (k === 'length') return 1000000; throw new Error('stop') } }); try { Reflect.apply(function(){}, null, p); return 'ok' } catch(e) { return e.message } })()"
            ),
            "stop"
        );
    }

    #[test]
    fn proxied_lists_and_key_lists_keep_their_checks() {
        assert_eq!(
            eval(
                "(() => { const log = []; const list = new Proxy([1, 2], { \
                     get: (t, k) => { log.push(k); return t[k] } }); \
                 (() => {}).apply(null, list); \
                 const keys = (list) => { try { \
                     return Object.keys(new Proxy({ a: 1 }, { ownKeys: () => list })).join() } \
                     catch (e) { return e.name } }; \
                 const large = (() => { try { (() => {}).apply(null, { length: 1000001 }) } \
                     catch (e) { return e.name } })(); \
                 return [log.join(), keys(['a']), keys(['a', 1]), keys([1.5]), large].join('|') })()"
            ),
            "length,0,1|a|TypeError|TypeError|RangeError"
        );
    }
}
