// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast symbol-keyed reads, writes, and `in` checks via `ProtoCache` shape and proto tables.
//! Leaves accessors, proxies, host objects, globals, and private names to the slow paths.

use core::num::NonZeroI32;

use crate::atom::Atom;
use crate::compiler::bytecode::decode_bx;
use crate::heap::{FLAG_IS_PROTO, ObjectKind};
use crate::value::{ObjectId, ShapeId, SymbolId, Value};
use crate::vm::Vm;
use crate::vm::call_cold::is_private_atom;
use crate::vm::dispatch_cold::Pin;

const STEP_TWO: NonZeroI32 = NonZeroI32::new(2).unwrap();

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

#[inline(always)]
fn write_slot(vm: &mut Vm, id: ObjectId, inline_cap: u16, offset: u16, value: Value) -> bool {
    if offset < inline_cap {
        if value.is_gc_managed() {
            vm.heap.set_inline_value(id, offset as u8, value);
        } else {
            vm.heap.set_inline_primitive(id, offset as u8, value);
        }
        return true;
    }
    crate::vm::property::write_own_slot(vm, id, offset, value).is_ok()
}

/// Assigns `id[symbol] = value` for non-exotic objects without leaving `set_elem_by_name`.
/// Setters, read-only slots, non-extensible adds, proxies, and hosts return `false`.
#[inline(never)]
pub(super) fn write_symbol(vm: &mut Vm, id: ObjectId, symbol: SymbolId, value: Value) -> bool {
    let atom = Atom::from_symbol(symbol);
    if is_private_atom(atom) {
        return false;
    }
    let g = id.raw() as usize;
    let Some(&[g0, g1]) = vm.heap.cells.get(g..).and_then(|s| s.first_chunk::<2>()) else {
        return false;
    };
    let shape = ShapeId(g0[0] as u32);
    let word3 = g1[1];
    let flags = word3 as u16;
    let kind = ((word3 >> 16) & 0xFF) as u8;
    if shape == ShapeId::PROXY
        || kind == ObjectKind::Host as u8
        || kind == ObjectKind::Proxy as u8
        || kind == ObjectKind::Free as u8
    {
        return false;
    }
    if shape.is_dynamic()
        && let Some(slot) = crate::vm::ic::place_inline(vm, shape, atom)
    {
        if !slot.flags.is_writable() || slot.flags.is_accessor() {
            return false;
        }
        let inline_cap = ((word3 >> 24) & 0xFF) as u16;
        if flags & FLAG_IS_PROTO != 0 {
            if read_slot(vm, id, g, inline_cap, slot.offset).to_bits() == value.to_bits() {
                return true;
            }
            let written = write_slot(vm, id, inline_cap, slot.offset, value);
            if written {
                vm.heap.shapes.bump_proto_for_object(id);
            }
            return written;
        }
        return write_slot(vm, id, inline_cap, slot.offset, value);
    }
    if shape == ShapeId::DICT {
        return crate::vm::plain_object::assign(vm, id, atom, value);
    }
    if kind != ObjectKind::Ordinary as u8 {
        return false;
    }
    let header = vm.heap.header(id);
    header.is_extensible()
        && crate::vm::ic::may_add(vm, header.proto, atom)
        && crate::vm::property::add_computed(vm, id, header, atom, value).is_ok()
}

/// Evaluates `symbol in target` inside `loop_ops::run` via `ProtoCache` without `exec_ext`.
/// Proxies, host objects, globals, non-object targets, and private names bail to `exec_ext`.
#[inline(never)]
pub(crate) fn in_symbol_in_loop(
    vm: &mut Vm,
    pin: Pin,
    word: u32,
    payload: u32,
) -> Option<NonZeroI32> {
    let symbol = pin.reg(usize::from(payload as u8)).as_symbol()?;
    let id = pin.reg(usize::from((payload >> 8) as u8)).as_object()?;
    let atom = Atom::from_symbol(symbol);
    if is_private_atom(atom) || vm.global_object == Some(id) {
        return None;
    }
    let g = id.raw() as usize;
    let &[g0, g1] = vm.heap.cells.get(g..)?.first_chunk::<2>()?;
    let shape = ShapeId(g0[0] as u32);
    let kind = ((g1[1] >> 16) & 0xFF) as u8;
    if shape == ShapeId::PROXY
        || kind == ObjectKind::Host as u8
        || kind == ObjectKind::Proxy as u8
        || kind == ObjectKind::Free as u8
    {
        return None;
    }
    let dst = usize::from(decode_bx(word) as u8);
    if shape.is_dynamic() {
        if crate::vm::ic::place_inline(vm, shape, atom).is_some() {
            pin.set_reg(dst, Value::TRUE);
            return Some(STEP_TWO);
        }
    } else if shape == ShapeId::DICT {
        let aux = (g0[1] >> 32) as u32;
        if vm.heap.dicts.get_raw(aux)?.contains_key(atom) {
            pin.set_reg(dst, Value::TRUE);
            return Some(STEP_TWO);
        }
    } else if shape != ShapeId::EMPTY && shape != ShapeId::DENSE_ARRAY {
        return None;
    }
    let Some(proto) = ObjectId::from_raw((g0[0] >> 32) as u32) else {
        pin.set_reg(dst, Value::FALSE);
        return Some(STEP_TWO);
    };
    let found = crate::vm::ic::probe_has_on_proto(vm, proto, atom)?;
    pin.set_reg(dst, if found { Value::TRUE } else { Value::FALSE });
    Some(STEP_TWO)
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

    #[test]
    fn symbol_writes_cover_shapes_overflow_dicts_adds_and_bailouts() {
        let source = r#"
            const s1 = Symbol("s1"), s2 = Symbol("s2"), sSet = Symbol("set");
            const sRo = Symbol("ro"), sNew = Symbol("new");
            const proto = { [s1]: 1 };
            let pSetVal = 0;
            Object.defineProperty(proto, sSet, {
                set(v) { pSetVal = v + this.x; },
                configurable: true,
            });
            Object.defineProperty(proto, sRo, { value: 5, writable: false, configurable: true });
            const o = Object.assign(Object.create(proto), { x: 10, [s1]: 2 });
            for (let i = 0; i < 4; i++) o[s1] = i;
            const c = Object.assign(Object.create(proto), { x: 10 });
            const cBefore = c[s1];
            proto[s1] = 99;
            const cAfter = c[s1];
            c[sSet] = 7;
            let roErr = "";
            try { (function() { "use strict"; c[sRo] = 8; })(); } catch (e) { roErr = e.name; }
            const wide = {
                a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8, i: 9, j: 10, k: 11, l: 12,
                [s1]: 1,
            };
            wide[s1] = "w2";
            const dict = {};
            for (let i = 0; i < 80; i++) dict["k" + i] = i;
            dict[s1] = "d1";
            dict[s1] = "d2";
            dict[s2] = "dnew";
            const fresh = { b: 1 };
            fresh[s2] = 20;
            fresh.a = 2;
            fresh[s1] = 10;
            const keyOrder = Reflect.ownKeys(fresh).map(String).join(",");
            const ownRo = {};
            Object.defineProperty(ownRo, sRo, { value: 3, writable: false });
            let ownRoErr = "";
            try {
                (function() { "use strict"; ownRo[sRo] = 4; })();
            } catch (e) { ownRoErr = e.name; }
            let ownSetVal = 0;
            const ownSet = {};
            Object.defineProperty(ownSet, sSet, { set(v) { ownSetVal = v; } });
            ownSet[sSet] = 44;
            const sealed = Object.preventExtensions({});
            let extErr = "";
            try {
                (function() { "use strict"; sealed[sNew] = 1; })();
            } catch (e) { extErr = e.name; }
            const log = [];
            const px = new Proxy({}, {
                set(t, k, v) { log.push(String(k) + "=" + v); t[k] = v; return true; },
            });
            px[s1] = 55;
            globalThis[s1] = 123;
            const gVal = globalThis[s1];
            delete globalThis[s1];
            [
                o[s1], cBefore, cAfter, pSetVal, roErr, wide[s1], dict[s1], dict[s2],
                keyOrder, ownRo[sRo], ownRoErr, ownSetVal, extErr, px[s1], log.join(","), gVal,
            ].join("|")
        "#;
        assert_eq!(
            eval(source),
            "3|1|99|17|TypeError|w2|d2|dnew|b,a,Symbol(s2),Symbol(s1)|3|TypeError|44|TypeError|\
             55|Symbol(s1)=55|123"
        );
    }

    #[test]
    fn symbol_in_operator_covers_own_proto_undefined_getters_and_exotics() {
        let source = r#"
            const s1 = Symbol("s1"), s2 = Symbol("s2"), sUndef = Symbol("undef");
            const sMiss = Symbol("miss"), sGet = Symbol("get"), sDyn = Symbol("dyn");
            let getCalls = 0;
            const proto = { [s2]: 42, [sUndef]: undefined };
            Object.defineProperty(proto, sGet, {
                get() { getCalls++; return 1; },
                configurable: true,
            });
            const o = Object.assign(Object.create(proto), { [s1]: 1 });
            const wide = {
                a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8, i: 9, j: 10, k: 11, l: 12,
                [s1]: 1,
            };
            const dict = {};
            for (let i = 0; i < 80; i++) dict["k" + i] = i;
            dict[s1] = 1;
            const arr = [1, 2];
            arr[s1] = 1;
            const nul = Object.create(null);
            nul[s1] = 1;
            const ownGet = {};
            Object.defineProperty(ownGet, sGet, { get() { getCalls++; return 2; } });
            const out = [];
            for (let i = 0; i < 3; i++) {
                out.length = 0;
                out.push(
                    s1 in o, s2 in o, sUndef in o, sMiss in o, sGet in o, sGet in ownGet,
                    s1 in wide, s1 in dict, sMiss in dict, s1 in arr, Symbol.iterator in arr,
                    s1 in nul, sMiss in nul, sDyn in o,
                );
            }
            proto[sDyn] = 1;
            const d1 = sDyn in o;
            proto[sDyn] = undefined;
            const d2 = sDyn in o;
            delete proto[sDyn];
            const d3 = sDyn in o;
            const log = [];
            const px = new Proxy({ [s1]: 1 }, {
                has(t, k) { log.push("t:" + String(k)); return k in t; },
            });
            const pxHit = s1 in px;
            const pxProto = new Proxy({ [sDyn]: 1 }, {
                has(t, k) { log.push("p:" + String(k)); return k in t; },
            });
            Object.setPrototypeOf(o, pxProto);
            const pxProtoHit = sDyn in o;
            const errs = [];
            for (const bad of [42, null, "str"]) {
                try { s1 in bad; errs.push("no"); } catch (e) { errs.push(e.name); }
            }
            out.join(",") + "|" + [
                d1, d2, d3, getCalls, pxHit, pxProtoHit, log.join(","), errs.join(","),
            ].join("|")
        "#;
        assert_eq!(
            eval(source),
            "true,true,true,false,true,true,true,true,false,true,true,true,false,false|\
             true|true|false|0|true|true|t:Symbol(s1),p:Symbol(dyn)|TypeError,TypeError,TypeError"
        );
    }
}
