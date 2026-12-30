// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct shortcuts for `Object.create` and `Object.defineProperties` on plain shaped
//! descriptor bags, avoiding `Vec` staging and repeated shape walks on common calls.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::builtins::fresh_object;
use crate::heap::{FLAG_EXTENSIBLE, FLAG_IS_PROTO, ObjectKind};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;
use crate::vm::property::{read_own_slot, write_own_slot};
use crate::vm::property_cold::atom_index;

use super::descriptor::scan_desc;
use super::imp::is_callable;

const MAX_FAST_PROPS: u16 = 8;

#[derive(Clone, Copy)]
enum PlainPropKind {
    Data { value: Value, flags: PropertyFlags },
    GetterOnly { getter: Value, flags: PropertyFlags },
}

#[derive(Clone, Copy)]
struct PlainProp {
    atom: Atom,
    kind: PlainPropKind,
}

#[inline(always)]
fn read_plain_prop_desc(vm: &mut Vm, desc_id: ObjectId) -> Option<PlainPropKind> {
    let out = scan_desc(vm, desc_id)?;
    if !out.set.is_undefined() {
        return None;
    }
    if out.has_accessor && !out.get.is_undefined() && !is_callable(vm, out.get) {
        return None;
    }
    if out.has_accessor {
        Some(PlainPropKind::GetterOnly {
            getter: out.get,
            flags: out.flags,
        })
    } else {
        Some(PlainPropKind::Data {
            value: out.value,
            flags: out.flags,
        })
    }
}

fn collect_plain_props(vm: &mut Vm, props_id: ObjectId) -> Option<SmallVec<[PlainProp; 8]>> {
    if vm.global_object == Some(props_id) {
        return None;
    }
    let props_hdr = vm.heap.header(props_id);
    if props_hdr.kind != ObjectKind::Ordinary || props_hdr.elements.is_some() {
        return None;
    }
    if props_hdr.shape == ShapeId::EMPTY {
        return Some(SmallVec::new());
    }
    let count = vm.heap.shapes.plain_spread_count(props_hdr.shape)?;
    if count > MAX_FAST_PROPS {
        return None;
    }
    let mut pending: SmallVec<[PlainProp; 8]> = SmallVec::new();
    let mut cursor = props_hdr.shape;
    while cursor.is_dynamic() {
        let (atom, offset, parent) = {
            let shape = vm.heap.shapes.shape(cursor)?;
            (
                shape.last_atom(),
                shape.last_slot().offset,
                shape.parent().unwrap_or(ShapeId::EMPTY),
            )
        };
        if atom_index(vm, atom).is_some() {
            return None;
        }
        let desc_val = read_own_slot(vm, props_id, props_hdr, offset);
        let desc_id = desc_val.as_object()?;
        let kind = read_plain_prop_desc(vm, desc_id)?;
        pending.push(PlainProp { atom, kind });
        cursor = parent;
    }
    Some(pending)
}

type PlannedSlots = (ShapeId, SmallVec<[(u16, Value); 8]>, bool);

fn plan_plain_props(
    vm: &mut Vm,
    start_shape: ShapeId,
    pending: &[PlainProp],
) -> Option<PlannedSlots> {
    let mut shape = start_shape;
    let mut slots: SmallVec<[(u16, Value); 8]> = SmallVec::new();
    let mut has_acc = false;
    for prop in pending.iter().rev() {
        if shape != ShapeId::EMPTY && vm.heap.shapes.lookup(shape, prop.atom).is_some() {
            return None;
        }
        let (flags, val) = match prop.kind {
            PlainPropKind::Data { value, flags } => (flags, value),
            PlainPropKind::GetterOnly { getter, flags } => {
                has_acc = true;
                (flags.union(PropertyFlags::ACCESSOR), getter)
            }
        };
        let next = vm.heap.shapes.transition_bounded(shape, prop.atom, flags);
        if next == ShapeId::DICT {
            return None;
        }
        let offset = vm.heap.shapes.shape(next)?.last_slot().offset;
        slots.push((offset, val));
        shape = next;
    }
    Some((shape, slots, has_acc))
}

#[inline(always)]
fn write_planned_slots(vm: &mut Vm, id: ObjectId, inline_cap: u16, slots: &[(u16, Value)]) -> bool {
    if slots.last().is_some_and(|&(offset, _)| offset < inline_cap) {
        for &(offset, val) in slots {
            vm.heap.set_inline_value(id, offset as u8, val);
        }
        return true;
    }
    for &(offset, val) in slots {
        if offset < inline_cap {
            vm.heap.set_inline_value(id, offset as u8, val);
        } else if write_own_slot(vm, id, offset, val).is_err() {
            return false;
        }
    }
    true
}

/// Allocates an ordinary object for `Object.create` and defines plain shaped descriptors in
/// one pass; non-object prototypes and non-plain descriptor bags fall back to `object_create`.
#[inline(never)]
pub(crate) fn create_shortcut(
    vm: &mut Vm,
    argc: u8,
    first: Value,
    second: Value,
    site_bits: u64,
) -> Value {
    if argc == 0 {
        return Value::EMPTY;
    }
    let proto = if first.is_null() {
        None
    } else if let Some(id) = first.as_object() {
        Some(id)
    } else {
        return Value::EMPTY;
    };
    if argc < 2 || second.is_undefined() {
        if proto.is_none() {
            return crate::vm::create_null_learn(vm, site_bits);
        }
        let class = crate::vm::class_for_create(vm, proto, None);
        let id = fresh_object(vm, ObjectKind::Ordinary, class, ShapeId::EMPTY, proto);
        return Value::from_object(id);
    }
    let Some(props_id) = second.as_object() else {
        return Value::EMPTY;
    };
    let Some(pending) = collect_plain_props(vm, props_id) else {
        return Value::EMPTY;
    };
    if pending.is_empty() {
        let class = crate::vm::class_for_create(vm, proto, None);
        let id = fresh_object(vm, ObjectKind::Ordinary, class, ShapeId::EMPTY, proto);
        return Value::from_object(id);
    }
    let Some((final_shape, slots, has_acc)) = plan_plain_props(vm, ShapeId::EMPTY, &pending) else {
        return Value::EMPTY;
    };
    let class = crate::vm::class_for_create(vm, proto, Some(pending.len() as u16));
    let id = fresh_object(vm, ObjectKind::Ordinary, class, final_shape, proto);
    let inline_cap = u16::from(vm.heap.inline_cap(id));
    if !write_planned_slots(vm, id, inline_cap, &slots) {
        return Value::EMPTY;
    }
    if has_acc {
        vm.heap.shapes.bump_own_accessor_epoch();
    }
    Value::from_object(id)
}

/// Defines new non-index plain data or getter-only properties for `Object.defineProperties`.
/// Existing keys, setters, non-plain targets, or invalid descriptors fall back unmutated.
#[inline(never)]
pub(crate) fn define_properties_shortcut(
    vm: &mut Vm,
    argc: u8,
    first: Value,
    second: Value,
) -> Value {
    if argc < 2 {
        return Value::EMPTY;
    }
    let (Some(target_id), Some(props_id)) = (first.as_object(), second.as_object()) else {
        return Value::EMPTY;
    };
    if vm.global_object == Some(target_id) {
        return Value::EMPTY;
    }
    let target_hdr = vm.heap.header(target_id);
    if target_hdr.kind != ObjectKind::Ordinary
        || target_hdr.flags & FLAG_EXTENSIBLE == 0
        || matches!(target_hdr.shape, ShapeId::DICT | ShapeId::PROXY)
    {
        return Value::EMPTY;
    }
    let Some(pending) = collect_plain_props(vm, props_id) else {
        return Value::EMPTY;
    };
    if pending.is_empty() {
        return first;
    }
    let Some((final_shape, slots, has_acc)) = plan_plain_props(vm, target_hdr.shape, &pending)
    else {
        return Value::EMPTY;
    };
    if !write_planned_slots(vm, target_id, u16::from(target_hdr.inline_cap), &slots) {
        return Value::EMPTY;
    }
    vm.heap.set_shape(target_id, final_shape);
    if has_acc {
        vm.heap.shapes.bump_own_accessor_epoch();
    }
    if target_hdr.flags & FLAG_IS_PROTO != 0 {
        vm.heap.shapes.bump_proto_for_object(target_id);
    }
    first
}

#[cfg(test)]
mod tests {
    use alloc::string::String;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn create_shortcut_handles_null_proto_descriptors_and_bailouts() {
        let source = r#"(() => {
          const out = [];
          const base = { kind() { return 7; } };
          const n0 = Object.create(null);
          const f0 = Object.create(base);
          const f1 = Object.create(base, undefined);
          const f2 = Object.create(base, {});
          out.push([
            Object.getPrototypeOf(n0) === null,
            Object.getPrototypeOf(f0) === base,
            Object.getPrototypeOf(f1) === base,
            Object.getPrototypeOf(f2) === base,
            f0.kind(),
          ].join(","));

          const d0 = Object.create(base, {
            x: { value: 10, writable: true, enumerable: true, configurable: true },
            y: { get() { return this.x + 1; }, enumerable: true },
          });
          const dx = Object.getOwnPropertyDescriptor(d0, "x");
          const dy = Object.getOwnPropertyDescriptor(d0, "y");
          out.push([
            d0.x, d0.y, d0.kind(), Object.keys(d0).join(""),
            dx.writable, dx.enumerable, dx.configurable,
            typeof dy.get, dy.set === undefined, dy.enumerable, dy.configurable,
          ].join(","));

          const d1 = Object.create(null, {
            a: {},
            b: { get: undefined },
            c: { set: undefined },
            u: { value: 5, get bad() { throw new Error("boom"); } },
          });
          const da = Object.getOwnPropertyDescriptor(d1, "a");
          const db = Object.getOwnPropertyDescriptor(d1, "b");
          const dc = Object.getOwnPropertyDescriptor(d1, "c");
          out.push([
            "value" in da, da.value === undefined, da.writable, da.enumerable, da.configurable,
            "get" in db, db.get === undefined, db.set === undefined,
            "set" in dc, dc.get === undefined, dc.set === undefined,
            d1.u,
          ].join(","));

          const bag = Object.create({ inh: { value: 1 } });
          Object.defineProperty(bag, "hid", { value: { value: 2 }, enumerable: false });
          bag.own = { value: 3 };
          const fromBag = Object.create(base, bag);
          out.push(["inh" in fromBag, "hid" in fromBag, fromBag.own].join(","));

          Object.defineProperty(
            Object.prototype, "enumerable", { value: true, configurable: true },
          );
          const ep = Object.create(base, { p: { value: 4 } });
          const epEnum = Object.getOwnPropertyDescriptor(ep, "p").enumerable;
          delete Object.prototype.enumerable;
          const ep2 = Object.create(base, { p: { value: 4 } });
          out.push([epEnum, Object.getOwnPropertyDescriptor(ep2, "p").enumerable].join(","));

          const sym = Symbol("k");
          const extra = Object.create(base, {
            s: { get() { return this._s; }, set(v) { this._s = v; }, enumerable: true },
            [sym]: { value: 9 },
            0: { value: 3, enumerable: true },
          });
          extra.s = 12;
          const tenBag = {};
          for (let i = 0; i < 10; i++) tenBag["k" + i] = { value: i + 1 };
          const ten = Object.create(base, tenBag);
          let sum = 0;
          for (let i = 0; i < 10; i++) sum += ten["k" + i];
          out.push([extra.s, extra[sym], extra[0], sum].join(","));

          const errs = [];
          for (const fn of [
            () => Object.create(),
            () => Object.create(42),
            () => Object.create(base, null),
            () => Object.create(base, "ab"),
            () => Object.create(base, { a: { value: 1 }, b: 42 }),
            () => Object.create(base, { a: { get: 5 } }),
            () => Object.create(base, { a: { value: 1, get: undefined } }),
            () => new Object.create(null),
          ]) {
            try { fn(); errs.push("ok"); } catch (e) { errs.push(e.name); }
          }
          out.push(errs.join(","));

          return out.join("|");
        })()"#;
        assert_eq!(
            eval(source),
            "true,true,true,true,7|\
             10,11,7,xy,true,true,true,function,true,true,false|\
             true,true,false,false,false,true,true,true,true,true,true,5|\
             false,false,3|true,false|12,9,3,55|\
             TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError",
        );
        if !cfg!(feature = "gc_zeal") {
            let mut engine = crate::Engine::new().expect("engine");
            engine
                .eval_script("var base = { kind() { return 1; } }; 0;")
                .expect("setup");
            let before = crate::counters::total(crate::counters::Event::BuiltinCall);
            let sum = engine
                .eval_script(
                    "(() => { let s = 0; \
                     for (let i = 0; i < 32; i++) { \
                       const a = Object.create(null); \
                       const b = Object.create(base); \
                       const c = Object.create(base, {}); \
                       const d = Object.create(base, { \
                         x: { value: i, writable: true, enumerable: true, configurable: true }, \
                         y: { get() { return 1; } }, \
                       }); \
                       s += (a ? 0 : 1) + b.kind() + c.kind() + d.x + d.y; \
                     } return s; })()",
                )
                .expect("shortcut loop");
            assert_eq!(sum, "592");
            assert_eq!(
                crate::counters::total(crate::counters::Event::BuiltinCall) - before,
                0,
            );
        }
    }

    #[test]
    fn define_properties_shortcut_handles_plain_accessors_proto_cache_and_atomicity() {
        let source = r#"(() => {
          const out = [];
          const t0 = {};
          const ret = Object.defineProperties(t0, {
            a: { value: 7 },
            b: { get() { return 3; }, enumerable: true },
          });
          const da = Object.getOwnPropertyDescriptor(t0, "a");
          const db = Object.getOwnPropertyDescriptor(t0, "b");
          out.push([
            ret === t0, t0.a, t0.b, Object.keys(t0).join(""),
            da.writable, da.enumerable, da.configurable,
            typeof db.get, db.set === undefined, db.enumerable, db.configurable,
          ].join(","));

          const t1 = { first: 1 };
          Object.defineProperties(t1, {
            second: { value: 2, enumerable: true },
            third: { get() { return this.first + this.second; } },
          });
          out.push([t1.first, t1.second, t1.third, Object.keys(t1).join(",")].join(","));

          const a1 = {}, a2 = {};
          let e1 = "", e2 = "";
          try { Object.defineProperties(a1, { ok: { value: 1 }, bad: 99 }); }
          catch (e) { e1 = e.name; }
          try { Object.defineProperties(a2, { ok: { value: 1 }, bad: { value: 2, get: undefined } }); }
          catch (e) { e2 = e.name; }
          out.push([e1, "ok" in a1, e2, "ok" in a2].join(","));

          const r = { a: 1 };
          Object.defineProperties(r, { a: { value: 2, writable: false }, b: { value: 3 } });
          const self = { a: { value: 9 } };
          Object.defineProperties(self, self);
          out.push([r.a, Object.getOwnPropertyDescriptor(r, "a").writable, r.b, self.a].join(","));

          const p = {};
          const c = Object.create(p);
          let before;
          for (let i = 0; i < 4; i++) before = c.x;
          Object.defineProperties(p, { x: { value: 42 }, y: { get() { return 7; } } });
          let afterX, afterY;
          for (let i = 0; i < 4; i++) { afterX = c.x; afterY = c.y; }
          out.push([String(before), afterX, afterY].join(","));

          const frz = Object.freeze({});
          const frzOk = Object.defineProperties(frz, {}) === frz;
          const primOk = Object.defineProperties({}, 42);
          const errs = [];
          for (const fn of [
            () => Object.defineProperties(Object.preventExtensions({}), { a: { value: 1 } }),
            () => Object.defineProperties({}, "ab"),
            () => Object.defineProperties(1, {}),
            () => Object.defineProperties({}, null),
            () => Object.defineProperties({}),
            () => new Object.defineProperties({}, {}),
          ]) {
            try { fn(); errs.push("ok"); } catch (e) { errs.push(e.name); }
          }
          out.push([frzOk, typeof primOk, errs.join(",")].join(":"));

          const log = [];
          const gProps = {
            get a() { log.push("a"); return { value: 1 }; },
            get b() { log.push("b"); return { value: 2 }; },
          };
          const go = Object.defineProperties({}, gProps);
          out.push([go.a, go.b, log.join("")].join(","));

          const traps = [];
          const pr = new Proxy(
            {}, { defineProperty(t, k, d) { traps.push(k + "=" + d.value); return true; } },
          );
          Object.defineProperties(pr, { p: { value: 5 }, q: { value: 6 } });
          Object.defineProperties(globalThis, { __dp_multi: { value: 88, configurable: true } });
          const gv = [globalThis.__dp_multi, __dp_multi].join(",");
          delete globalThis.__dp_multi;
          out.push([traps.join(","), gv].join(":"));

          return out.join("|");
        })()"#;
        assert_eq!(
            eval(source),
            "true,7,3,b,false,false,false,function,true,true,false|\
             1,2,3,first,second|TypeError,false,TypeError,false|2,false,3,9|\
             undefined,42,7|\
             true:object:TypeError,TypeError,TypeError,TypeError,TypeError,TypeError|\
             1,2,ab|p=5,q=6:88,88",
        );
        if !cfg!(feature = "gc_zeal") {
            let mut engine = crate::Engine::new().expect("engine");
            let before = crate::counters::total(crate::counters::Event::BuiltinCall);
            let sum = engine
                .eval_script(
                    "(() => { let s = 0; \
                     for (let i = 0; i < 32; i++) { \
                       const o = Object.defineProperties({}, { \
                         a: { value: i }, \
                         b: { get() { return 1; } }, \
                       }); \
                       Object.defineProperties(o, {}); \
                       s += o.a + o.b; \
                     } return s; })()",
                )
                .expect("shortcut loop");
            assert_eq!(sum, "528");
            assert_eq!(
                crate::counters::total(crate::counters::Event::BuiltinCall) - before,
                0,
            );
        }
    }

    #[test]
    fn create_null_learns_inline_room_and_keeps_empty_and_dict_sites_compact() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                r#"
                function makeEmpty() { return Object.create(null); }
                function makeDict(n) {
                    const m = Object.create(null);
                    for (let i = 0; i < 20; i++) m["k_" + n + "_" + i] = i;
                    return m;
                }
                function makePair(v) {
                    const o = Object.create(null);
                    o.a = v;
                    o.b = 2;
                    return o;
                }
                function makeQuad(v) {
                    const o = Object.create(null);
                    o.a = v; o.b = 2; o.c = 3; o.d = 4;
                    return o;
                }
                function makeC1() {
                    const o = Object.create(null);
                    o.p = 1;
                    return o;
                }
                function makeEmptyWithP() {
                    const o = makeEmpty();
                    o.p = 1;
                    return o;
                }
                function setAInlineFirst(o, v) { o.a = v; return o; }
                function setAOverflowFirst(o, v) { o.a = v; return o; }
                function setAPairThenEmpty(o, v) { o.a = v; return o; }
                for (let i = 0; i < 16; i++) {
                    makeEmpty();
                    makeDict(i);
                    makePair(i);
                    makeQuad(i);
                    makeC1();
                }
                globalThis.resEmpty = makeEmpty();
                globalThis.resDict = makeDict(99);
                globalThis.resPair = makePair({ v: 77 });
                globalThis.resQuad = makeQuad(11);
                globalThis.resC1 = makeC1();
                globalThis.resEmptyP = makeEmptyWithP();
                const inlineFirst = [];
                setAInlineFirst(makeC1(), 100);
                setAInlineFirst(makeEmptyWithP(), 101);
                for (let i = 0; i < 8; i++) {
                    const target = i & 1 ? makeEmptyWithP() : makeC1();
                    const res = setAInlineFirst(target, i);
                    inlineFirst.push(res.p === 1 ? res.a : -1);
                }
                const overflowFirst = [];
                setAOverflowFirst(makeEmptyWithP(), 200);
                setAOverflowFirst(makeC1(), 201);
                setAOverflowFirst(makeEmptyWithP(), 202);
                for (let i = 0; i < 8; i++) {
                    const target = i & 1 ? makeC1() : makeEmptyWithP();
                    const res = setAOverflowFirst(target, i);
                    overflowFirst.push(res.p === 1 ? res.a : -1);
                }
                const pairThenEmpty = [];
                setAPairThenEmpty(makePair(1), 300);
                setAPairThenEmpty(makeEmpty(), 301);
                for (let i = 0; i < 6; i++) {
                    const target = i & 1 ? makeEmpty() : makePair(i);
                    pairThenEmpty.push(setAPairThenEmpty(target, i).a);
                }
                globalThis.mixedOut = [
                    inlineFirst.join(","),
                    overflowFirst.join(","),
                    pairThenEmpty.join(","),
                ].join(";");
                0
                "#,
            )
            .expect("setup");
        engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
        assert_eq!(
            engine
                .eval_script(
                    "[Object.getPrototypeOf(resEmpty) === null, \
                      Object.getPrototypeOf(resDict) === null, resDict.k_99_19, \
                      Object.getPrototypeOf(resPair) === null, resPair.a.v, resPair.b, \
                      resQuad.a, resQuad.d, mixedOut].join('|')"
                )
                .expect("verify"),
            "true|true|19|true|77|2|11|4|0,1,2,3,4,5,6,7;0,1,2,3,4,5,6,7;0,1,2,3,4,5"
        );
        let vm = &mut engine.realm_mut().vm;
        let global_obj = |vm: &mut crate::vm::Vm, name: &str| {
            let atom = vm.atoms.intern(name);
            vm.global_binding(atom)
                .expect(name)
                .value
                .as_object()
                .expect("object")
        };
        let empty_id = global_obj(vm, "resEmpty");
        let dict_id = global_obj(vm, "resDict");
        let pair_id = global_obj(vm, "resPair");
        let quad_id = global_obj(vm, "resQuad");
        let c1_id = global_obj(vm, "resC1");
        let empty_p_id = global_obj(vm, "resEmptyP");
        assert_eq!(vm.heap.shape_of(dict_id), crate::value::ShapeId::DICT);
        assert_eq!(vm.heap.header(empty_id).inline_cap, 0);
        assert_eq!(vm.heap.header(dict_id).inline_cap, 0);
        if !cfg!(feature = "gc_zeal") {
            assert_eq!(vm.heap.header(pair_id).inline_cap, 2);
            assert_eq!(vm.heap.outside_room(pair_id), 0);
            assert_eq!(vm.heap.header(quad_id).inline_cap, 4);
            assert_eq!(vm.heap.outside_room(quad_id), 0);
            assert_eq!(vm.heap.header(c1_id).inline_cap, 2);
            assert_eq!(vm.heap.header(empty_p_id).inline_cap, 0);
            assert_eq!(vm.heap.shape_of(c1_id), vm.heap.shape_of(empty_p_id));
            let count_ic = |vm: &mut crate::vm::Vm,
                            name: &str,
                            kind: crate::compiler::bytecode::IcKind| {
                let fn_id = global_obj(vm, name);
                let chunk = crate::vm::upvalue::closure_chunk(vm.heap.header(fn_id)).expect(name);
                let body = vm
                    .chunks
                    .get(chunk)
                    .and_then(|entry| entry.as_resident())
                    .expect("resident body");
                body.ics.iter().filter(|ic| ic.kind() == kind).count()
            };
            assert_eq!(
                count_ic(
                    vm,
                    "makePair",
                    crate::compiler::bytecode::IcKind::TransitionInline
                ),
                2
            );
            assert_eq!(
                count_ic(
                    vm,
                    "makePair",
                    crate::compiler::bytecode::IcKind::TransitionOverflow
                ),
                0
            );
            vm.eval_source("eval('(() => ({}))()')", &mut crate::DefaultHost)
                .expect("eval literal");
            vm.collect_garbage(&mut crate::DefaultHost);
            vm.eval_source(
                "globalThis.resPairAfterSweep = makePair(55); 0",
                &mut crate::DefaultHost,
            )
            .expect("after sweep");
            let pair_after_sweep = global_obj(vm, "resPairAfterSweep");
            assert_eq!(vm.heap.header(pair_after_sweep).inline_cap, 2);
            assert_eq!(vm.heap.outside_room(pair_after_sweep), 0);
            assert_eq!(
                vm.eval_source("resPairAfterSweep.a", &mut crate::DefaultHost)
                    .expect("read a")
                    .as_i32(),
                Some(55)
            );
            assert_eq!(
                count_ic(
                    vm,
                    "makePair",
                    crate::compiler::bytecode::IcKind::TransitionInline
                ),
                2
            );
            assert_eq!(
                count_ic(
                    vm,
                    "makePair",
                    crate::compiler::bytecode::IcKind::TransitionOverflow
                ),
                0
            );
            assert_eq!(
                count_ic(
                    vm,
                    "makePair",
                    crate::compiler::bytecode::IcKind::Polymorphic
                ),
                0
            );
            for name in ["setAInlineFirst", "setAOverflowFirst"] {
                assert_eq!(
                    count_ic(vm, name, crate::compiler::bytecode::IcKind::Polymorphic),
                    1,
                    "{name}"
                );
                assert_eq!(
                    count_ic(vm, name, crate::compiler::bytecode::IcKind::Megamorphic),
                    0,
                    "{name}"
                );
            }
        }
        vm.collect_garbage(&mut crate::DefaultHost);
        vm.heap.complete_sweep();
        assert!(vm.heap.miscounted().is_empty());
    }
}
