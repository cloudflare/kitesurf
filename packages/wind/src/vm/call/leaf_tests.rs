// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Exercises every decoded leaf plan, trivial tag, bailout path, and lifecycle edge.
//! Each test drives the real engine through Call and CallMethodIc so caching is included.

use std::sync::{Arc, Mutex};

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::super::super::Vm;
use crate::compiler::bytecode::entry::{Entry, TRIVIAL_SUB_ARGS, TrivialTag};
use crate::compiler::bytecode::leaf_plan::{
    LEAF_ARG_EQ_CONSTS, LEAF_ARG_IN_RANGES, LEAF_BIT_ASSIGN_THIS_GLOBAL,
    LEAF_BIT_TEST_OR_EQ_THIS_GLOBAL, LEAF_CMP_ARG_PROPS, LEAF_CMP_THIS_GLOBAL_PROP,
    LEAF_INC_THIS_PROP, LEAF_SELECT_THIS_GLOBAL_PROP, LEAF_SET_THIS_PROP, LEAF_THIS_PROP_ELEM_ARG,
    LEAF_THIS_PROP_PROP, LEAF_TYPEOF_ARG, decode_leaf_plan,
};
use crate::error::{ErrorKind, TerminationReason};
use crate::host::CodeStore;
use crate::value::ChunkId;
use crate::vm::FUEL_EXHAUSTED_MESSAGE;
use crate::{DefaultHost, Engine};

const EQ: &str = "function eq(name, got, want) { \
    if (got !== want) throw new Error(name + ': got ' + String(got) + ' want ' + String(want)); \
}";

fn run(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn check(engine: &mut Engine, body: &str) -> String {
    let source = format!("{EQ}\n(function(){{\n{body}\nreturn 'ok';\n}})()");
    run(engine, &source)
}

fn run_vm(vm: &mut Vm, source: &str) -> String {
    let value = vm
        .eval_source(source, &mut DefaultHost)
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    let text = crate::vm::ops::to_string_value_with_host(vm, &mut DefaultHost, value)
        .expect("string value");
    let id = text.as_string().expect("string");
    vm.heap.strings.to_rust_string_lossy(id)
}

fn global_chunk(vm: &Vm, name: &str) -> ChunkId {
    let atom = vm.atoms.find(name).expect("atom");
    let value = vm.global_binding(atom).expect("global").value;
    let id = value.as_object().expect("closure");
    crate::vm::call::closure_parts(vm, id)
        .expect("closure parts")
        .1
}

fn chunk_entry(vm: &Vm, name: &str) -> Entry {
    let chunk = global_chunk(vm, name);
    vm.chunks.get(chunk).expect("chunk").entry
}

fn chunk_plan_kind(vm: &Vm, name: &str) -> Option<u8> {
    let chunk = global_chunk(vm, name);
    vm.chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .and_then(decode_leaf_plan)
        .map(|plan| plan as u8)
}

#[derive(Default)]
struct MemCodeStore {
    min_bytes: usize,
    entries: Mutex<Vec<Option<Vec<u8>>>>,
}

impl CodeStore for MemCodeStore {
    fn min_bytes(&self) -> usize {
        self.min_bytes
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        let mut entries = self.entries.lock().expect("entries");
        if let Some(index) = entries.iter().position(Option::is_none) {
            entries[index] = Some(bytes.to_vec());
            Some(index as u32 + 1)
        } else {
            entries.push(Some(bytes.to_vec()));
            Some(entries.len() as u32)
        }
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        let entries = self.entries.lock().expect("entries");
        let Some(Some(bytes)) = entries.get((key as usize).saturating_sub(1)) else {
            return false;
        };
        let Some(end) = offset.checked_add(len) else {
            return false;
        };
        let Some(slice) = bytes.get(offset..end) else {
            return false;
        };
        out.clear();
        out.extend_from_slice(slice);
        true
    }

    fn release(&self, key: u32, _len: usize) {
        let mut entries = self.entries.lock().expect("entries");
        if let Some(slot) = entries.get_mut((key as usize).saturating_sub(1)) {
            *slot = None;
        }
    }
}

#[test]
fn leaf_plans_classify_and_execute_all_12_shapes_and_trivial_tags() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
var G_RUN = 7, G_MASK = 7, G_SET = 8, G_XOR = 3, G_HELD = 4, G_SUSP = 2;
var Dir = { NONE: 0, FWD: 1, BACK: -1 };
function leafPropProp() { return this.elms.length; }
function leafBoxProp() { return this.box.v; }
function leafElemArg(i) { return this.elms[i]; }
function leafSetPrim() { this.flag = false; }
function leafSetArg(v) { this.val = v; }
function leafSetGlobal() { this.state = G_RUN; }
function leafSetGlobalProp() { this.dir = Dir.NONE; }
function leafBitAnd() { this.state = this.state & G_MASK; }
function leafBitOr() { this.state = this.state | G_SET; }
function leafBitXor() { this.state = this.state ^ G_XOR; }
function leafBitTestLoose() { return (this.state & G_HELD) != 0 || (this.state == G_SUSP); }
function leafBitTestStrict() { return (this.state & G_HELD) !== 0 || (this.state === G_SUSP); }
function leafCmpNe() { return this.dir != Dir.NONE; }
function leafCmpEq() { return this.dir == Dir.NONE; }
function leafCmpSeq() { return this.dir === Dir.NONE; }
function leafCmpSne() { return this.dir !== Dir.NONE; }
function leafCmpLt() { return this.dir < Dir.NONE; }
function leafCmpLe() { return this.dir <= Dir.NONE; }
function leafCmpGt() { return this.dir > Dir.NONE; }
function leafCmpGe() { return this.dir >= Dir.NONE; }
function leafSelect() { return (this.dir == Dir.FWD) ? this.v1 : this.v2; }
function leafCmpArgLt(a, b) { return a.v < b.v; }
function leafCmpArgGt(a, b) { return a.v > b.v; }
function leafCmpArgEq(a, b) { return a.v === b.v; }
function leafInc() { return ++this.n; }
function leafDec() { return --this.n; }
function leafIncStmt() { ++this.n; }
function plusZero() { return this.n = this.n + 0; }
function leafEqConsts(e) { return 10 === e || 13 === e || 8232 === e || 8233 === e; }
function leafEqZero(e) { return 0 === e || 1 === e; }
function leafInRange1(e) { return e >= 48 && e <= 57; }
function leafInRange2(e) { return e >= 65 && e <= 90 || e >= 97 && e <= 122; }
function leafTypeofFn(e) { return "function" == typeof e; }
function leafTypeofObj(e) { return null !== e && "object" == typeof e; }
function trivPrim() { return true; }
function trivSmi() { return 7; }
function trivConst() { return 1.5; }
function makeTrivUpval() { let cap = 3; return function trivUpval() { return cap; }; }
var trivUpval = makeTrivUpval();
function trivField() { return this.x; }
function trivSub(a, b) { return a - b; }
function trivRsub(a, b) { return b - a; }
function trivReturnThis(a) { return this; }
function trivReturnParam1(a) { return a; }
function trivReturnParam2(a, b) { return b; }
function trivReturnUndef(a) { return; }
var trivArrowEmpty = () => {};
globalThis.box = { v: 1 };
var wObj = { elms: [1, 2], box: { v: 1 }, dir: 0, state: 13, n: 1 };
function warmAll() {
    leafPropProp.call(wObj); leafBoxProp(); leafBoxProp.call(wObj); leafElemArg.call(wObj, 0);
    leafSetPrim.call(wObj); leafSetArg.call(wObj, 1);
    leafSetGlobal.call(wObj); leafSetGlobalProp.call(wObj);
    leafBitAnd.call(wObj); leafBitOr.call(wObj); leafBitXor.call(wObj);
    leafBitTestLoose.call(wObj); leafBitTestStrict.call(wObj);
    leafCmpNe.call(wObj); leafCmpEq.call(wObj); leafCmpSeq.call(wObj); leafCmpSne.call(wObj);
    leafCmpLt.call(wObj); leafCmpLe.call(wObj); leafCmpGt.call(wObj); leafCmpGe.call(wObj);
    leafSelect.call(wObj);
    var a = { v: 1 }, b = { v: 2 };
    leafCmpArgLt(a, b); leafCmpArgGt(a, b); leafCmpArgEq(a, b);
    leafInc.call(wObj); leafDec.call(wObj); leafIncStmt.call(wObj);
    leafEqConsts(10); leafEqZero(0); leafInRange1(50); leafInRange2(65);
    leafTypeofFn(1); leafTypeofObj({});
    trivPrim(); trivSmi(); trivConst(); trivUpval(); trivField.call({ x: 1 });
    trivSub(3, 1); trivRsub(3, 1); trivReturnThis.call(wObj);
    trivReturnParam1(1); trivReturnParam2(1, 2); trivReturnUndef(1); trivArrowEmpty();
}
for (var i = 0; i < 2; i++) warmAll();
var proto = { elms: [1, 2], size: leafPropProp, at: leafElemArg };
var inh = Object.create(proto);
for (var i = 0; i < 2; i++) {
    proto.size(); inh.size(); proto.at(0); inh.at(1);
    leafPropProp.call(wObj); leafElemArg.call(wObj, 0);
}
"#,
    );
    let plans: [(&str, u8); 33] = [
        ("leafPropProp", LEAF_THIS_PROP_PROP),
        ("leafBoxProp", LEAF_THIS_PROP_PROP),
        ("leafElemArg", LEAF_THIS_PROP_ELEM_ARG),
        ("leafSetPrim", LEAF_SET_THIS_PROP),
        ("leafSetArg", LEAF_SET_THIS_PROP),
        ("leafSetGlobal", LEAF_SET_THIS_PROP),
        ("leafSetGlobalProp", LEAF_SET_THIS_PROP),
        ("leafBitAnd", LEAF_BIT_ASSIGN_THIS_GLOBAL),
        ("leafBitOr", LEAF_BIT_ASSIGN_THIS_GLOBAL),
        ("leafBitXor", LEAF_BIT_ASSIGN_THIS_GLOBAL),
        ("leafBitTestLoose", LEAF_BIT_TEST_OR_EQ_THIS_GLOBAL),
        ("leafBitTestStrict", LEAF_BIT_TEST_OR_EQ_THIS_GLOBAL),
        ("leafCmpNe", LEAF_CMP_THIS_GLOBAL_PROP),
        ("leafCmpEq", LEAF_CMP_THIS_GLOBAL_PROP),
        ("leafCmpSeq", LEAF_CMP_THIS_GLOBAL_PROP),
        ("leafCmpSne", LEAF_CMP_THIS_GLOBAL_PROP),
        ("leafCmpLt", LEAF_CMP_THIS_GLOBAL_PROP),
        ("leafCmpLe", LEAF_CMP_THIS_GLOBAL_PROP),
        ("leafCmpGt", LEAF_CMP_THIS_GLOBAL_PROP),
        ("leafCmpGe", LEAF_CMP_THIS_GLOBAL_PROP),
        ("leafSelect", LEAF_SELECT_THIS_GLOBAL_PROP),
        ("leafCmpArgLt", LEAF_CMP_ARG_PROPS),
        ("leafCmpArgGt", LEAF_CMP_ARG_PROPS),
        ("leafCmpArgEq", LEAF_CMP_ARG_PROPS),
        ("leafInc", LEAF_INC_THIS_PROP),
        ("leafDec", LEAF_INC_THIS_PROP),
        ("leafIncStmt", LEAF_INC_THIS_PROP),
        ("leafEqConsts", LEAF_ARG_EQ_CONSTS),
        ("leafEqZero", LEAF_ARG_EQ_CONSTS),
        ("leafInRange1", LEAF_ARG_IN_RANGES),
        ("leafInRange2", LEAF_ARG_IN_RANGES),
        ("leafTypeofFn", LEAF_TYPEOF_ARG),
        ("leafTypeofObj", LEAF_TYPEOF_ARG),
    ];
    for (name, kind) in plans {
        let vm = &engine.realm().vm;
        assert!(chunk_entry(vm, name).is_leaf(), "{name}");
        assert_eq!(chunk_plan_kind(vm, name), Some(kind), "{name}");
    }
    if !cfg!(feature = "gc_zeal") {
        let reps: [(&str, &str); 12] = [
            ("leafPropProp", "leafPropProp()"),
            ("leafElemArg", "leafElemArg(0)"),
            ("leafSetPrim", "leafSetPrim()"),
            ("leafBitAnd", "leafBitAnd()"),
            ("leafBitTestLoose", "leafBitTestLoose()"),
            ("leafCmpNe", "leafCmpNe()"),
            ("leafSelect", "leafSelect()"),
            ("leafCmpArgLt", "leafCmpArgLt({ v: 1 }, { v: 2 })"),
            ("leafInc", "leafInc()"),
            ("leafEqConsts", "leafEqConsts(10)"),
            ("leafInRange1", "leafInRange1(50)"),
            ("leafTypeofFn", "leafTypeofFn(1)"),
        ];
        run(
            &mut engine,
            "globalThis.elms = [1]; globalThis.dir = 1; globalThis.state = 13;              globalThis.n = 1; globalThis.v1 = 1; globalThis.v2 = 2; 0",
        );
        for (name, call) in reps {
            engine.realm_mut().vm.call_cache.clear();
            run(&mut engine, &format!("{call}; 0"));
            let vm = &engine.realm().vm;
            let chunk = global_chunk(vm, name);
            assert!(
                vm.call_cache
                    .leaf_plan_at(chunk, vm.chunks.evictions())
                    .is_some(),
                "{name}"
            );
        }
    }
    {
        let vm = &engine.realm().vm;
        assert!(!chunk_entry(vm, "plusZero").is_leaf());
        assert_eq!(chunk_plan_kind(vm, "plusZero"), None);
        assert_eq!(
            chunk_entry(vm, "trivPrim").trivial_tag(),
            TrivialTag::Prim as u8
        );
        assert_eq!(
            chunk_entry(vm, "trivSmi").trivial_tag(),
            TrivialTag::Smi as u8
        );
        assert_eq!(
            chunk_entry(vm, "trivConst").trivial_tag(),
            TrivialTag::ConstIdx as u8
        );
        assert_eq!(
            chunk_entry(vm, "trivUpval").trivial_tag(),
            TrivialTag::UpvalIdx as u8
        );
        assert_eq!(
            chunk_entry(vm, "trivField").trivial_tag(),
            TrivialTag::OwnFieldIc as u8
        );
        assert_eq!(chunk_entry(vm, "trivSub").trivial_tag(), TRIVIAL_SUB_ARGS);
        assert_eq!(
            chunk_entry(vm, "trivSub").trivial_sub_descending(),
            Some(false)
        );
        assert_eq!(chunk_entry(vm, "trivRsub").trivial_tag(), TRIVIAL_SUB_ARGS);
        assert_eq!(
            chunk_entry(vm, "trivRsub").trivial_sub_descending(),
            Some(true)
        );
        assert_eq!(chunk_entry(vm, "trivReturnThis").trivial_arg(), 257);
        assert_eq!(chunk_entry(vm, "trivReturnParam1").trivial_arg(), 1);
        assert_eq!(chunk_entry(vm, "trivReturnParam2").trivial_arg(), 2);
        assert_eq!(chunk_entry(vm, "trivReturnUndef").trivial_arg(), 256);
        assert!(chunk_entry(vm, "trivArrowEmpty").is_leaf());
    }
    assert_eq!(
        check(
            &mut engine,
            r#"
var o = { elms: [10, 20, 30], box: { v: 42 } };
eq("propProp", leafPropProp.call(o), 3);
eq("boxProp", leafBoxProp.call(o), 42);
eq("emptyProp", leafPropProp.call({ elms: [] }), 0);
var e = { elms: [10, 20] };
eq("elem0", leafElemArg.call(e, 0), 10);
eq("elem1", leafElemArg.call(e, 1), 20);
eq("elemMissing", leafElemArg.call(e, 2), undefined);
var ef = { elms: [1.5, 2.5] };
eq("elemF0", leafElemArg.call(ef, 0), 1.5);
eq("elemF1", leafElemArg.call(ef, 1), 2.5);
var ev = { elms: ["a", "b"] };
eq("elemV0", leafElemArg.call(ev, 0), "a");
eq("elemV1", leafElemArg.call(ev, 1), "b");
var sp = {}; leafSetPrim.call(sp); eq("setPrim", sp.flag, false);
var sa = {}; leafSetArg.call(sa, 9); eq("setArg", sa.val, 9);
var sg = {}; leafSetGlobal.call(sg); eq("setGlobal", sg.state, 7);
var sgp = {}; leafSetGlobalProp.call(sgp); eq("setGlobalProp", sgp.dir, 0);
var ba = { state: 13 }; leafBitAnd.call(ba); eq("bitAnd", ba.state, 5);
var bo = { state: 5 }; leafBitOr.call(bo); eq("bitOr", bo.state, 13);
var bx = { state: 13 }; leafBitXor.call(bx); eq("bitXor", bx.state, 14);
eq("bitLooseT", leafBitTestLoose.call({ state: 4 }), true);
eq("bitLooseE", leafBitTestLoose.call({ state: 2 }), true);
eq("bitLooseF", leafBitTestLoose.call({ state: 1 }), false);
eq("bitStrictT", leafBitTestStrict.call({ state: 4 }), true);
eq("bitStrictE", leafBitTestStrict.call({ state: 2 }), true);
eq("bitStrictF", leafBitTestStrict.call({ state: 1 }), false);
var d0 = { dir: 0 }, d1 = { dir: 1 }, dm = { dir: -1 };
eq("cmpNe1", leafCmpNe.call(d1), true); eq("cmpNe0", leafCmpNe.call(d0), false);
eq("cmpEq1", leafCmpEq.call(d0), true); eq("cmpEq0", leafCmpEq.call(d1), false);
eq("cmpSeq1", leafCmpSeq.call(d0), true); eq("cmpSeq0", leafCmpSeq.call(d1), false);
eq("cmpSne1", leafCmpSne.call(d1), true); eq("cmpSne0", leafCmpSne.call(d0), false);
eq("cmpLt1", leafCmpLt.call(dm), true); eq("cmpLt0", leafCmpLt.call(d0), false);
eq("cmpLe1", leafCmpLe.call(d0), true); eq("cmpLe0", leafCmpLe.call(d1), false);
eq("cmpGt1", leafCmpGt.call(d1), true); eq("cmpGt0", leafCmpGt.call(d0), false);
eq("cmpGe1", leafCmpGe.call(d0), true); eq("cmpGe0", leafCmpGe.call(dm), false);
eq("selA", leafSelect.call({ dir: 1, v1: 11, v2: 22 }), 11);
eq("selB", leafSelect.call({ dir: 0, v1: 11, v2: 22 }), 22);
eq("selC", leafSelect.call({ dir: 1, v1: 33, v2: 44 }), 33);
eq("selD", leafSelect.call({ dir: 0, v1: 33, v2: 44 }), 44);
eq("argLt1", leafCmpArgLt({ v: 1 }, { v: 2 }), true);
eq("argLt0", leafCmpArgLt({ v: 2 }, { v: 1 }), false);
eq("argGt1", leafCmpArgGt({ v: 2 }, { v: 1 }), true);
eq("argGt0", leafCmpArgGt({ v: 1 }, { v: 2 }), false);
eq("argEq1", leafCmpArgEq({ v: 2 }, { v: 2 }), true);
eq("argEq0", leafCmpArgEq({ v: 2 }, { v: 1 }), false);
var inc = { n: 1 }; eq("inc1", leafInc.call(inc), 2);
inc.n = 2147483647; eq("incMax", leafInc.call(inc), 2147483648);
inc.n = 1.5; eq("incFloat", leafInc.call(inc), 2.5);
var dec = { n: 5 }; eq("dec", leafDec.call(dec), 4);
var incs = { n: 1 }; leafIncStmt.call(incs); eq("incStmt", incs.n, 2);
var pz = { n: -0 }; eq("plusZero", Object.is(plusZero.call(pz), 0), true);
eq("eqC0", leafEqConsts(10), true); eq("eqC1", leafEqConsts(8233), true);
eq("eqC2", leafEqConsts(11), false); eq("eqC3", leafEqConsts(10.0), true);
eq("eqC4", leafEqConsts("10"), false); eq("eqC5", leafEqConsts(null), false);
eq("eqC6", leafEqConsts(undefined), false); eq("eqZ", leafEqZero(-0), true);
eq("r1a", leafInRange1(47), false); eq("r1b", leafInRange1(48), true);
eq("r1c", leafInRange1(57), true); eq("r1d", leafInRange1(58), false);
eq("r1e", leafInRange1(48.5), true); eq("r1f", leafInRange1(NaN), false);
eq("r1g", leafInRange1("50"), true);
eq("r2a", leafInRange2(65), true); eq("r2b", leafInRange2(91), false);
eq("r2c", leafInRange2(97), true); eq("r2d", leafInRange2(122), true);
eq("r2e", leafInRange2(123), false);
var vals = [null, undefined, {}, [], () => {}, 42, "s", Symbol(), 1n];
var tf = [false, false, false, false, true, false, false, false, false];
var to = [false, false, true, true, false, false, false, false, false];
for (var i = 0; i < vals.length; i++) {
    eq("tf" + i, leafTypeofFn(vals[i]), tf[i]);
    eq("to" + i, leafTypeofObj(vals[i]), to[i]);
}
eq("tp", trivPrim(), true); eq("ts", trivSmi(), 7); eq("tc", trivConst(), 1.5);
eq("tu", trivUpval(), 3); eq("tfi", trivField.call({ x: 8 }), 8);
eq("tsub", trivSub(5, 2), 3); eq("trsub", trivRsub(5, 2), -3);
eq("trthis", trivReturnThis.call(null) === globalThis, true);
eq("trp1", trivReturnParam1(11), 11); eq("trp2", trivReturnParam2(1, 22), 22);
eq("tru", trivReturnUndef(1), undefined); eq("tarrow", trivArrowEmpty(), undefined);
"#,
        ),
        "ok"
    );
}

#[test]
fn leaf_this_conversion_and_argument_arity() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
function param1(a) { return a; }
function param2(a, b) { return b; }
function at(i) { return this.elms[i]; }
function cmpLt(a, b) { return a.v < b.v; }
function retThis() { return this; }
function strictThis() { 'use strict'; return this; }
function sloppyThis() { return this === globalThis; }
"#,
    );
    assert_eq!(
        check(
            &mut engine,
            r#"
eq("missing0", param2(), undefined);
eq("missing1", param2(1), undefined);
eq("extraCall", param1(1, 2, 3), 1);
eq("extraMethod", at.call({ elms: [10, 20, 30] }, 1, 99, 100), 20);
var threw = false;
try { cmpLt({ v: 1 }); } catch (e) { threw = e instanceof TypeError; }
eq("missingThrows", threw, true);
eq("sloppyNull", retThis.call(null) === globalThis, true);
eq("sloppyUndef", retThis.call(undefined) === globalThis, true);
eq("sloppyExpr", sloppyThis.call(null), true);
eq("boxString", typeof retThis.call("a"), "object");
eq("fresh42", retThis.call(42) !== retThis.call(42), true);
eq("freshString", retThis.call("a") !== retThis.call("a"), true);
eq("boxBool", typeof retThis.call(true), "object");
eq("boxSymbol", typeof retThis.call(Symbol()), "object");
eq("strictNull", strictThis.call(null), null);
eq("strictUndef", strictThis.call(undefined), undefined);
eq("strictString", typeof strictThis.call("a"), "string");
eq("strictNumber", strictThis.call(42), 42);
"#,
        ),
        "ok"
    );
}

#[test]
fn leaf_bailouts_preserve_getters_setters_proxies_prototypes_and_valueof() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
var G_RUN = 7, G_MASK = 7;
function propLen() { return this.elms.length; }
function ownField() { return this.x; }
function elemAt(i) { return this.elms[i]; }
function setState() { this.state = G_RUN; }
function setVal(v) { this.val = v; }
function bitAnd() { this.state = this.state & G_MASK; }
function incProp() { return ++this.n; }
function cmpArgs(a, b) { return a.v < b.v; }
function inRange(e) { return e >= 48 && e <= 57; }
function subArgs(a, b) { return a - b; }
"#,
    );
    assert_eq!(
        check(
            &mut engine,
            r#"
var g1 = 0, g2 = 0, g3 = 0, g4 = 0;
var getObj = { get elms() { g1++; return [5]; } };
eq("getElms1", propLen.call(getObj), 1);
eq("getElms2", propLen.call(getObj), 1);
eq("getElmsCount", g1, 2);
var getField = { get x() { g2++; return 9; } };
eq("getField1", ownField.call(getField), 9);
eq("getField2", ownField.call(getField), 9);
eq("getFieldCount", g2, 2);
var Dir2 = { get NONE() { g3++; return 0; } };
function cmpDir() { return this.dir != Dir2.NONE; }
var dirObj = { dir: 1 };
eq("getDir1", cmpDir.call(dirObj), true);
eq("getDir2", cmpDir.call(dirObj), true);
eq("getDirCount", g3, 2);
var arr = [1];
Object.defineProperty(arr, 1, { get() { g4++; return 9; }, configurable: true });
eq("arrGet1", elemAt.call({ elms: arr }, 1), 9);
eq("arrGet2", elemAt.call({ elms: arr }, 1), 9);
eq("arrGetCount", g4, 2);
var hole = [10, , 30];
Array.prototype[1] = 77;
try { eq("hole", elemAt.call({ elms: hole }, 1), 77); } finally { delete Array.prototype[1]; }
var setLog = 0;
var setObj = { set state(v) { setLog++; this._v = v; } };
setState.call(setObj);
eq("setterFired", setLog, 1);
eq("setterVal", setObj._v, G_RUN);
var protoSet = { set state(v) { setLog++; this._s = v; } };
var child = Object.create(protoSet);
setState.call(child);
eq("inheritedSetter", setLog, 2);
eq("childNoOwn", Object.prototype.hasOwnProperty.call(child, "state"), false);
eq("childVal", child._s, G_RUN);
var ro = { val: 1 };
Object.defineProperty(ro, "val", { writable: false, configurable: true });
setVal.call(ro, 5);
eq("roSloppy", ro.val, 1);
function strictSet(v) { 'use strict'; this.val = v; }
var roStrict = { val: 1 };
Object.defineProperty(roStrict, "val", { writable: false, configurable: true });
var threw = false;
try { strictSet.call(roStrict, 5); } catch (e) { threw = e instanceof TypeError; }
eq("roStrict", threw, true);
eq("roStrictVal", roStrict.val, 1);
var frozen = Object.freeze({ val: 1 });
setVal.call(frozen, 2);
eq("frozenSloppy", frozen.val, 1);
threw = false;
try { strictSet.call(frozen, 2); } catch (e) { threw = e instanceof TypeError; }
eq("frozenStrict", threw, true);
var p = { state: 1 };
var c = Object.create(p);
setState.call(p);
eq("protoWrite", p.state, G_RUN);
eq("protoChild", c.state, G_RUN);
var traps = [];
var pt = { val: 0, v: 0, elms: [1, 2] };
var proxy = new Proxy(pt, {
    get(t, k) { traps.push("g:" + String(k)); return t[k]; },
    set(t, k, v) { traps.push("s:" + String(k)); t[k] = v; return true; },
});
setVal.call(proxy, 5);
eq("proxySetLog", traps.join(","), "s:val");
eq("proxySetVal", pt.val, 5);
traps.length = 0;
eq("proxyGet", propLen.call(proxy), 2);
eq("proxyGetLog", traps.join(","), "g:elms");
traps.length = 0;
eq("proxyArg", cmpArgs(proxy, { v: 1 }), true);
eq("proxyArgLog", traps.join(","), "g:v");
var vlog = [];
function vobj(name, value) { return { valueOf() { vlog.push(name); return value; } }; }
vlog.length = 0;
eq("cmpValueOf", cmpArgs({ v: vobj("a", 1) }, { v: vobj("b", 2) }), true);
eq("cmpValueOfLog", vlog.join(","), "a,b");
vlog.length = 0;
var bitObj = { state: vobj("r", 7) };
bitAnd.call(bitObj);
eq("bitValueOf", bitObj.state, 7 & G_MASK);
eq("bitValueOfLog", vlog.join(","), "r");
vlog.length = 0;
var incObj = { n: vobj("i", 1) };
eq("incValueOf", incProp.call(incObj), 2);
eq("incValueOfLog", vlog.join(","), "i");
vlog.length = 0;
eq("rangeValueOf", inRange(vobj("x", 50)), true);
eq("rangeValueOfLog", vlog.join(","), "x,x");
vlog.length = 0;
eq("subValueOf", subArgs(vobj("l", 5), vobj("r", 2)), 3);
eq("subValueOfLog", vlog.join(","), "l,r");
var mutLog = [];
var bad = { valueOf() { mutLog.push("throw"); throw new Error("stop"); } };
var holder = { n: bad };
var caught = false;
try { incProp.call(holder); } catch (e) { caught = e.message === "stop"; }
eq("throwCaught", caught, true);
eq("throwLog", mutLog.join(","), "throw");
eq("throwUnchanged", holder.n, bad);
"#,
        ),
        "ok"
    );
}

#[test]
fn leaf_error_stacks_tdz_redefinition_stack_limit_and_fuel() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
function getLen() { return this.elms.length; }
function writeRo(v) { 'use strict'; this.val = v; }
function tdzCase() {
    function readTdz() { return late; }
    var before = "";
    try { readTdz(); } catch (e) {
        before = e.name + ":" + String(e.stack).includes("readTdz");
    }
    let late = 9;
    return before + "|" + readTdz();
}
Object.defineProperty(globalThis, "G", { value: 4, writable: true, configurable: true });
Object.defineProperty(globalThis, "H", { value: 2, writable: true, configurable: true });
function setG() { this.state = G; }
function isHeld() { return (this.state & G) != 0 || (this.state == H); }
var gobj = { state: 0 };
for (var i = 0; i < 2; i++) { setG.call(gobj); isHeld.call(gobj); }
"#,
    );
    assert_eq!(
        check(
            &mut engine,
            r#"
var stackOk = true;
try { getLen.call({ elms: null }); stackOk = false; } catch (e) {
    if (typeof e !== "object" || !String(e.stack).includes("getLen")) stackOk = false;
}
try {
    var ro = { val: 1 };
    Object.defineProperty(ro, "val", { writable: false });
    writeRo.call(ro, 2);
    stackOk = false;
} catch (e) {
    if (!(e instanceof TypeError) || !String(e.stack).includes("writeRo")) stackOk = false;
}
var getterErr = { get elms() { throw new Error("leaf-boom"); } };
try { getLen.call(getterErr); stackOk = false; } catch (e) {
    if (e.message !== "leaf-boom" || !String(e.stack).includes("getLen")) stackOk = false;
}
eq("stacks", stackOk, true);
eq("tdz", tdzCase(), "ReferenceError:true|9");
var gCount = 0;
Object.defineProperty(globalThis, "G", {
    get() { gCount++; return 4; },
    configurable: true,
});
setG.call(gobj);
setG.call(gobj);
isHeld.call(gobj);
eq("globalRedef", gCount, 3);
eq("globalState", gobj.state, 4);
"#,
        ),
        "ok"
    );
    for call in ["recCall(100000)", "recProto(100000)"] {
        let mut stack_engine = Engine::new().expect("engine");
        run(
            &mut stack_engine,
            r#"
var la = { v: 1 }, lb = { v: 2 };
function cmpLeaf(a, b) { return a.v < b.v; }
var proto = { m: cmpLeaf };
function recCall(n) {
    if (cmpLeaf(la, lb)) { if (n <= 0) return 1; return recCall(n - 1); }
    return 0;
}
function recProto(n) {
    if (proto.m(la, lb)) { if (n <= 0) return 1; return recProto(n - 1); }
    return 0;
}
"#,
        );
        let error = stack_engine.eval_script(call).expect_err(call);
        assert_eq!(error.kind, ErrorKind::RangeError, "{call}");
    }
    let mut fuel_engine = Engine::new().expect("engine");
    run(
        &mut fuel_engine,
        r#"
function size() { return this.elms.length; }
var o = { elms: [1, 2, 3], size: size };
for (let i = 0; i < 2; i++) o.size();
"#,
    );
    fuel_engine.realm_mut().vm.reset_fuel(50);
    let error = fuel_engine
        .eval_script("let s = 0; for (let i = 0; i < 10000; i++) s += o.size();")
        .expect_err("fuel");
    assert_eq!(error.kind, ErrorKind::InternalError);
    assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE);
    let vm = &fuel_engine.realm().vm;
    assert!(vm.is_terminated());
    assert_eq!(
        vm.termination_reason(),
        Some(TerminationReason::FuelExhausted)
    );
    assert_eq!(vm.fuel, 0);
}

#[test]
fn leaf_demotion_gc_eviction_clone_lazy_and_rejections() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
function cmpProps(a, b) { return a.v < b.v; }
var ca = { v: 1 }, cb = { v: 2 };
for (var i = 0; i < 2; i++) cmpProps(ca, cb);
function ownField() { return this.x; }
var own = { x: 5 };
for (var i = 0; i < 2; i++) ownField.call(own);
"#,
    );
    {
        let vm = &engine.realm().vm;
        assert!(chunk_entry(vm, "cmpProps").is_leaf());
        assert_eq!(
            chunk_entry(vm, "ownField").trivial_tag(),
            TrivialTag::OwnFieldIc as u8
        );
    }
    run(
        &mut engine,
        r#"
var dx = { v: { valueOf() { return 1; } } };
var dy = { v: { valueOf() { return 2; } } };
for (var i = 0; i < 40; i++) {
    if (cmpProps(dx, dy) !== true) throw new Error("bad cmpProps");
}
var px = new Proxy({ x: 5 }, { get(t, k) { return t[k]; } });
for (var i = 0; i < 40; i++) {
    if (ownField.call(px) !== 5) throw new Error("bad ownField");
}
"#,
    );
    {
        let vm = &engine.realm().vm;
        assert!(!chunk_entry(vm, "cmpProps").is_leaf());
        assert_eq!(
            chunk_entry(vm, "ownField").trivial_tag(),
            TrivialTag::OwnFieldIc as u8
        );
    }
    run(
        &mut engine,
        r#"
function usesArgs() { return arguments.length; }
function usesRest(...a) { return a.length; }
function usesNewTarget() { return new.target; }
function usesEval() { return eval("1"); }
function usesWith(o) { with (o) { return x; } }
function usesTry() { try { return 1; } catch (e) { return 2; } }
async function usesAsync() { return 1; }
function* usesGen() { yield 1; }
class UsesClass { m() { return 1; } }
function plusZero() { return this.n = this.n + 0; }
"#,
    );
    for name in [
        "usesArgs",
        "usesRest",
        "usesNewTarget",
        "usesEval",
        "usesWith",
        "usesTry",
        "usesAsync",
        "usesGen",
        "UsesClass",
        "plusZero",
    ] {
        let vm = &engine.realm().vm;
        assert!(!chunk_entry(vm, name).is_leaf(), "{name}");
    }
    {
        let vm = &engine.realm().vm;
        assert_eq!(chunk_plan_kind(vm, "plusZero"), None);
    }
    let mut gc = Engine::new().expect("engine");
    run(
        &mut gc,
        r#"
function setVal(v) { this.val = v; }
var old = { val: null };
for (var i = 0; i < 2; i++) setVal.call(old, { k: 0 });
"#,
    );
    gc.realm_mut().vm.collect_garbage(&mut DefaultHost);
    for i in 0..24 {
        run(
            &mut gc,
            &format!("var y = {{ k: {i}, s: 's{i}' }}; setVal.call(old, y);"),
        );
        if i % 2 == 0 {
            gc.realm_mut().vm.collect_young(&mut DefaultHost);
        } else {
            gc.realm_mut().vm.collect_garbage(&mut DefaultHost);
        }
        assert_eq!(
            run(
                &mut gc,
                &format!("old.val && old.val.k === {i} && old.val.s === 's{i}' ? 'ok' : 'bad'")
            ),
            "ok",
            "object {i}"
        );
        run(&mut gc, &format!("setVal.call(old, 't{i}');"));
        gc.realm_mut().vm.collect_young(&mut DefaultHost);
        assert_eq!(
            run(&mut gc, &format!("old.val === 't{i}' ? 'ok' : 'bad'")),
            "ok",
            "string {i}"
        );
    }
    assert!(gc.realm().vm.heap.miscounted().is_empty());
    let mut ev = Engine::new().expect("engine");
    run(
        &mut ev,
        r#"
function evictLeaf() { return this.elms.length; }
var eo = { elms: [1, 2, 3] };
for (var i = 0; i < 2; i++) evictLeaf.call(eo);
"#,
    );
    let store = Arc::new(MemCodeStore::default());
    {
        let vm = &mut ev.realm_mut().vm;
        let chunk = global_chunk(vm, "evictLeaf");
        vm.set_code_store(store.clone());
        assert!(vm.evict_chunk(chunk, store.as_ref()).expect("evict"));
        vm.chunks.note_eviction();
    }
    assert_eq!(run(&mut ev, "evictLeaf.call(eo)"), "3");
    assert_eq!(run(&mut ev, "evictLeaf.call(eo)"), "3");
    let mut sat = Engine::new().expect("engine");
    run(
        &mut sat,
        r#"
function satLeaf() { return this.elms.length; }
var so = { elms: [4, 5] };
for (var i = 0; i < 2; i++) satLeaf.call(so);
"#,
    );
    {
        let vm = &mut sat.realm_mut().vm;
        let chunk = global_chunk(vm, "satLeaf");
        vm.chunks.set_evictions_for_test(u32::MAX);
        assert_eq!(vm.call_cache.leaf_plan_at(chunk, u32::MAX), None);
    }
    assert_eq!(run(&mut sat, "satLeaf.call(so)"), "2");
    {
        let vm = &sat.realm().vm;
        let chunk = global_chunk(vm, "satLeaf");
        assert_eq!(vm.call_cache.leaf_plan_at(chunk, u32::MAX), None);
    }
    let mut orig = Engine::new().expect("engine");
    run(
        &mut orig,
        r#"
var G = 1;
function setFromG() { this.state = G; }
function propLen() { return this.elms.length; }
function Proto() {}
Proto.prototype.m = propLen;
var po = new Proto();
po.elms = [1, 2];
var go = { state: 0 };
for (var i = 0; i < 2; i++) { setFromG.call(go); po.m(); }
"#,
    );
    let mut cloned = orig.realm().vm.clone();
    run(
        &mut orig,
        "G = 2; setFromG.call(go); Proto.prototype.m = function() { return 99; };",
    );
    assert_eq!(run(&mut orig, "go.state + ':' + po.m()"), "2:99");
    assert_eq!(run_vm(&mut cloned, "go.state + ':' + po.m()"), "1:2");
    let mut lazy = Engine::new().expect("engine");
    lazy.realm_mut().vm.enable_lazy_compilation_forced();
    assert_eq!(
        run(
            &mut lazy,
            r#"
function lazyLeaf() { return this.elms.length; }
var lo = { elms: [1, 2, 3, 4] };
var out = [];
for (var i = 0; i < 4; i++) out.push(lazyLeaf.call(lo));
out.join(',')
"#,
        ),
        "4,4,4,4"
    );
    assert!(chunk_entry(&lazy.realm().vm, "lazyLeaf").is_leaf());
}
