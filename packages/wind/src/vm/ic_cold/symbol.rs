// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast symbol-keyed property reads through `ProtoCache`'s shape-slot and prototype tables.
//! Leaves accessors, proxies, host objects, globals, and private names to `get_elem_slow`.

use crate::atom::Atom;
use crate::heap::ObjectKind;
use crate::value::{ObjectId, ShapeId, SymbolId, Value};
use crate::vm::Vm;
use crate::vm::call_cold::is_private_atom;

#[inline(always)]
fn read_slot(vm: &Vm, id: ObjectId, g: usize, inline_cap: u16, offset: u16) -> Value {
    let value = if offset < inline_cap {
        let slot = usize::from(offset);
        vm.heap
            .cells
            .get(g + 2 + (slot >> 1))
            .map_or(Value::EMPTY, |cell| Value::from_bits(cell[slot & 1]))
    } else {
        let index = u32::from(offset) - u32::from(inline_cap);
        vm.heap.outside_value(id, index).unwrap_or(Value::UNDEFINED)
    };
    if value.is_empty() {
        Value::EMPTY
    } else {
        value
    }
}

/// Reads `id[symbol]` for non-exotic objects through `ProtoCache`'s shape and prototype tables.
/// Accessors, proxies, host objects, private names, and globals return `Value::EMPTY`.
#[inline(never)]
pub(super) fn read_symbol(vm: &mut Vm, id: ObjectId, symbol: SymbolId) -> Value {
    let atom = Atom::from_symbol(symbol);
    if is_private_atom(atom) || vm.global_object == Some(id) {
        return Value::EMPTY;
    }
    let g = id.raw() as usize;
    let Some(&[g0, g1]) = vm.heap.cells.get(g..).and_then(|s| s.first_chunk::<2>()) else {
        return Value::EMPTY;
    };
    let shape = ShapeId(g0[0] as u32);
    let word3 = g1[1];
    let kind = ((word3 >> 16) & 0xFF) as u8;
    if shape == ShapeId::PROXY
        || kind == ObjectKind::Host as u8
        || kind == ObjectKind::Proxy as u8
        || kind == ObjectKind::Free as u8
    {
        return Value::EMPTY;
    }
    if shape.is_dynamic() {
        if let Some(slot) = crate::vm::ic::place_inline(vm, shape, atom) {
            if slot.flags.is_accessor() {
                return Value::EMPTY;
            }
            return read_slot(vm, id, g, ((word3 >> 24) & 0xFF) as u16, slot.offset);
        }
    } else if shape == ShapeId::DICT {
        let aux = (g0[1] >> 32) as u32;
        if let Some(entry) = vm.heap.dicts.get_raw(aux).and_then(|d| d.get(atom)) {
            return if entry.flags.is_accessor() || entry.value.is_empty() {
                Value::EMPTY
            } else {
                entry.value
            };
        }
    } else if shape != ShapeId::EMPTY && shape != ShapeId::DENSE_ARRAY {
        return Value::EMPTY;
    }
    let Some(proto) = ObjectId::from_raw((g0[0] >> 32) as u32) else {
        return Value::UNDEFINED;
    };
    crate::vm::ic::probe_or_search(vm, proto, atom)
}

/// Reads `str[symbol]` directly from `String.prototype` through `ProtoCache`.
/// Private names, accessors, and exotic prototypes return `Value::EMPTY` for the slow path.
#[inline(never)]
pub(super) fn read_string_symbol(vm: &mut Vm, symbol: SymbolId) -> Value {
    let atom = Atom::from_symbol(symbol);
    if is_private_atom(atom) {
        return Value::EMPTY;
    }
    let Some(proto) = vm.intrinsics.string_proto else {
        return Value::UNDEFINED;
    };
    crate::vm::ic::probe_or_search(vm, proto, atom)
}

#[cfg(test)]
mod tests {
    use crate::eval_fresh;

    fn eval(source: &str) -> String {
        eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn symbol_reads_cover_shapes_dicts_arrays_strings_accessors_and_exotics() {
        let source = r#"
            const s1 = Symbol("s1"), s2 = Symbol("s2"), sMiss = Symbol("miss");
            const sGet = Symbol("get"), sMeth = Symbol("meth");
            const proto = { [s2]: "p", [sMeth]() { return this.x; } };
            Object.defineProperty(proto, sGet, {
                get() { return this.x * 10; },
                configurable: true,
            });
            const o = Object.assign(Object.create(proto), { x: 3, [s1]: "own" });
            const wide = {
                a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8, i: 9, j: 10, k: 11, l: 12,
                [s1]: "wide",
            };
            const dict = {};
            for (let i = 0; i < 80; i++) dict["k" + i] = i;
            dict[s1] = "dict";
            Object.defineProperty(dict, sGet, { get() { return 99; }, configurable: true });
            const arr = [1, 2, 3];
            const arrOwn = [1, 2];
            arrOwn[s1] = "arr";
            const nul = Object.create(null);
            nul[s1] = "nul";
            const ownGet = { x: 5 };
            Object.defineProperty(ownGet, sGet, {
                get() { return this.x + 1; },
                configurable: true,
            });
            const log = [];
            const px = new Proxy({ [s1]: "px" }, {
                get(t, k) { log.push(String(k)); return t[k]; },
            });
            globalThis[s1] = "glob";
            class Secret { #a = 42; [s1] = "pub"; getA() { return this.#a; } }
            const sec = new Secret();
            const out = [];
            for (let i = 0; i < 3; i++) {
                out.length = 0;
                out.push(
                    o[s1], o[s2], String(o[sMiss]), o[sGet], o[sMeth](),
                    wide[s1], dict[s1], dict[sGet], String(dict[sMiss]),
                    typeof arr[Symbol.iterator], String(arr[sMiss]), arrOwn[s1],
                    nul[s1], String(nul[sMiss]), ownGet[sGet],
                    px[s1], globalThis[s1],
                    typeof "abc"[Symbol.iterator], String("abc"[sMiss]),
                    sec[s1], sec.getA(), Object.getOwnPropertySymbols(sec).length,
                );
            }
            delete globalThis[s1];
            out.join("|") + "||" + log.join(",")
        "#;
        assert_eq!(
            eval(source),
            "own|p|undefined|30|3|wide|dict|99|undefined|function|undefined|arr|nul|undefined|6|\
             px|glob|function|undefined|pub|42|1||Symbol(s1),Symbol(s1),Symbol(s1)"
        );
    }

    #[test]
    fn symbol_reads_invalidate_on_prototype_and_string_proto_mutations() {
        let source = r#"
            const s = Symbol("dyn");
            const proto = { [s]: 1 };
            const o = Object.assign(Object.create(proto), { x: 4 });
            const r1 = o[s];
            const r2 = o[s];
            proto[s] = 2;
            const r3 = o[s];
            delete proto[s];
            const r4 = String(o[s]);
            Object.defineProperty(proto, s, {
                get() { return this.x * 5; },
                configurable: true,
            });
            const r5 = o[s];
            const log = [];
            const pxProto = new Proxy({ [s]: 77 }, {
                get(t, k, r) { log.push(String(k) + ":" + (r === o)); return t[k]; },
            });
            Object.setPrototypeOf(o, pxProto);
            const r6 = o[s];
            String.prototype[s] = "str";
            const r7 = "hi"[s];
            Object.defineProperty(String.prototype, s, {
                get() { return "g:" + this; },
                configurable: true,
            });
            const r8 = "hi"[s];
            delete String.prototype[s];
            const r9 = String("hi"[s]);
            [r1, r2, r3, r4, r5, r6, log.join(","), r7, r8, r9].join("|")
        "#;
        assert_eq!(
            eval(source),
            "1|1|2|undefined|20|77|Symbol(dyn):true|str|g:hi|undefined"
        );
    }
}
