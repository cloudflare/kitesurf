// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `concat` of plain arrays. The general path asks each argument whether it spreads and the
//! array for its constructor, which costs more than joining a few elements.

use core::iter::once;

use crate::atom::Atom;
use crate::builtins::object::{get_global, own_entry};
use crate::builtins::{MAX_DENSE_ARRAY_LEN, elements_from_owned};
use crate::heap::{ElementsKind, ObjectKind};
use crate::value::{ShapeId, Value};
use crate::vm::{Vm, new_array, plain_object};

use super::SYMBOL_CONCAT_SPREADABLE;

const SPREADABLE: Atom = Atom::from_symbol(SYMBOL_CONCAT_SPREADABLE);

enum Part<'a> {
    One(Value),
    All(&'a ElementsKind),
}

/// Joins `this` and `args`, or returns `None` when one of them is unusual. The caller keeps
/// them alive, and with them every element of the result.
pub(super) fn concat_plain(vm: &mut Vm, this: Value, args: &[Value]) -> Option<Value> {
    if !joins_by_default(vm) {
        return None;
    }
    let items = || once(this).chain(args.iter().copied());
    let mut length = 0;
    let mut integers = true;
    for item in items() {
        match part(vm, item)? {
            Part::One(value) => {
                length += 1;
                integers &= value.is_i32();
            }
            Part::All(kind) => {
                length += kind.len() as usize;
                integers &= matches!(kind, ElementsKind::PackedI32(_) | ElementsKind::Empty);
            }
        }
    }
    if length > MAX_DENSE_ARRAY_LEN as usize {
        return None;
    }
    let kind = if length > 0 && integers {
        let mut joined = Vec::with_capacity(length);
        for item in items() {
            match part(vm, item)? {
                Part::One(value) => joined.extend(value.as_i32()),
                Part::All(ElementsKind::PackedI32(data)) => joined.extend_from_slice(data),
                Part::All(_) => {}
            }
        }
        ElementsKind::PackedI32(joined)
    } else {
        let mut joined = Vec::with_capacity(length);
        for item in items() {
            match part(vm, item)? {
                Part::One(value) => joined.push(value),
                Part::All(kind) => kind.append_to(&mut joined),
            }
        }
        elements_from_owned(joined)
    };
    Some(new_array(vm, kind))
}

/// What `item` adds to the result. An array counts only with all its elements, because a
/// missing one leaves a hole or is inherited.
fn part(vm: &Vm, item: Value) -> Option<Part<'_>> {
    let Some(id) = item.as_object() else {
        return Some(Part::One(item));
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Ordinary {
        let spreads = plain_object::read(vm, id, SPREADABLE)?;
        let whole = spreads.is_none_or(|value| value.is_undefined());
        return whole.then_some(Part::One(item));
    }
    let plain = header.kind == ObjectKind::Array
        && header.shape == ShapeId::DENSE_ARRAY
        && header.proto == vm.intrinsics.array_proto;
    let kind = vm.heap.elements.get(header.elements.filter(|_| plain)?)?;
    match kind {
        ElementsKind::Sparse(_) => None,
        ElementsKind::PackedValues(data) if data.iter().any(|value| value.is_empty()) => None,
        _ => Some(Part::All(kind)),
    }
}

/// Whether nothing on the prototypes of arrays changes how they are joined. A page can give
/// all of them another constructor or keep them from spreading.
fn joins_by_default(vm: &mut Vm) -> bool {
    let (Some(array_proto), Some(object_proto)) =
        (vm.intrinsics.array_proto, vm.intrinsics.object_proto)
    else {
        return false;
    };
    let array = get_global(vm, "Array");
    let constructor = own_entry(vm, array_proto, Atom::CONSTRUCTOR);
    constructor.is_some_and(|entry| !entry.flags.is_accessor() && Some(entry.value) == array)
        && vm.heap.proto_of(array_proto) == Some(object_proto)
        && own_entry(vm, array_proto, SPREADABLE).is_none()
        && own_entry(vm, object_proto, SPREADABLE).is_none()
}

#[cfg(test)]
mod tests {
    use crate::counters::{Event, total};

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn plain_arrays_join_in_every_representation() {
        for (source, expected) in [
            ("[1, 2].concat([3, 4])", "[1,2,3,4]"),
            ("[1].concat(2, [], [3, 4], 5)", "[1,2,3,4,5]"),
            ("[1, 2].concat([0.5], [3])", "[1,2,0.5,3]"),
            (
                "[1].concat('a', [null, true], 'b')",
                "[1,\"a\",null,true,\"b\"]",
            ),
            ("[].concat()", "[]"),
            ("[].concat([], [])", "[]"),
            (
                "[].concat([[1], 2], { length: 1, 0: 9 })",
                "[[1],2,{\"0\":9,\"length\":1}]",
            ),
            ("[1].concat([, 2])", "[1,null,2]"),
            ("[].concat.call({ a: 1 }, [2])", "[{\"a\":1},2]"),
            ("[].concat.call('ab', 1).length", "2"),
        ] {
            assert_eq!(
                eval(&format!("JSON.stringify({source})")),
                expected,
                "{source}"
            );
        }
        let source = "const a = [1, 2], b = a.concat(); b.push(3); b[0] = 'x'; \
            const c = b.concat([4]); c[1] = {}; [a, b, c.length, 1 in [1].concat([, 2])].join(';')";
        assert_eq!(eval(source), "1,2;x,2,3;4;false");
    }

    #[test]
    fn pages_can_change_how_arrays_are_joined() {
        for (setup, expected) in [
            ("", "1,2,3,4|4|true"),
            ("b[Symbol.isConcatSpreadable] = false;", "1,2,3,4|3|true"),
            (
                "Array.prototype[Symbol.isConcatSpreadable] = false;",
                "1,2,3,4|2|true",
            ),
            (
                "Object.prototype[Symbol.isConcatSpreadable] = false;",
                "1,2,3,4|2|true",
            ),
            (
                "Object.defineProperty(b, 1, { get: () => 'got' });",
                "1,2,3,got|4|true",
            ),
            (
                "a.constructor = { [Symbol.species]: null };",
                "1,2,3,4|4|true",
            ),
            (
                "a.constructor = { [Symbol.species]: Sub };",
                "1,2,3,4|4|false",
            ),
            (
                "Array.prototype.constructor = { [Symbol.species]: Sub };",
                "1,2,3,4|4|false",
            ),
            ("a = Sub.from(a);", "1,2,3,4|4|false"),
            ("b = Sub.from(b);", "1,2,3,4|4|true"),
            ("Array.prototype[1] = 'up'; delete b[1];", "1,2,3,up|4|true"),
        ] {
            let source = format!(
                "let a = [1, 2], b = [3, 4]; class Sub extends Array {{}} {setup} \
                 const joined = a.concat(b); \
                 [joined.join(), joined.length, joined.constructor !== Sub \
                     && Object.getPrototypeOf(joined) === Array.prototype].join('|')"
            );
            assert_eq!(eval(&source), expected, "{setup}");
        }
        let spread = "const like = { length: 2, 0: 'a', 1: 'b', [Symbol.isConcatSpreadable]: true \
        }; \
            [].concat(like, new Proxy([1, 2], {}), Object.freeze([3])).join()";
        assert_eq!(eval(spread), "a,b,1,2,3");
    }

    #[test]
    fn joining_plain_arrays_looks_up_one_name() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "function join(n) { for (let i = 0; i < n; i++) [i, 2].concat([3], 4) } join(3)",
            )
            .expect("setup");
        let before = total(Event::Intern);
        engine.eval_script("join(100)").expect("join");
        assert!(total(Event::Intern) - before < 150);
    }
}
