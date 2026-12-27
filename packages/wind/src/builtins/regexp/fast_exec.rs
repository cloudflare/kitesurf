// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::heap::RegExpProtocol;

pub(super) const NO_SINGLE: u32 = u32::MAX;

#[inline(always)]
fn match_shape_fast(vm: &mut Vm) -> ShapeId {
    if let Some(shape) = vm.heap.regexp_lookups.match_shape {
        return shape;
    }
    plain::match_shape(vm)
}

#[inline(always)]
fn alloc_match_array(vm: &mut Vm, input_value: V) -> Oid {
    let shape = match_shape_fast(vm);
    let proto = vm.intrinsics.array_proto;
    #[cfg(feature = "gc_zeal")]
    {
        vm.with_root(input_value, |vm| {
            fresh_object(vm, ObjectKind::Array, SlabClass::Class2, shape, proto)
        })
    }
    #[cfg(not(feature = "gc_zeal"))]
    {
        let _ = input_value;
        fresh_object(vm, ObjectKind::Array, SlabClass::Class2, shape, proto)
    }
}

#[inline(always)]
fn finish_match_array(
    vm: &mut Vm,
    id: Oid,
    start: u32,
    input_value: V,
    elements: ElementsKind,
) -> V {
    let elements_id = vm.heap.alloc_elements(elements);
    let base = id.raw() as usize;
    if let Some(cell) = vm.heap.cells.get_mut(base..base + 3) {
        cell[0][1] = u64::from(elements_id.raw());
        cell[2] = [num(start).to_bits(), input_value.to_bits()];
    }
    V::from_object(id)
}

#[inline(always)]
fn slice_range(vm: &mut Vm, input: Sid, start: u32, end: u32) -> V {
    let len = end.saturating_sub(start);
    if len == 0 {
        return sv(Sid::EMPTY);
    }
    sv(vm.heap.strings.slice(input, start, len))
}

#[inline(always)]
fn slice_capture(vm: &mut Vm, input: Sid, capture: &Option<Range<usize>>) -> V {
    match capture {
        Some(range) => slice_range(vm, input, range.start as u32, range.end as u32),
        None => V::UNDEFINED,
    }
}

#[cold]
#[inline(never)]
fn collect_many_captures(
    vm: &mut Vm,
    input: Sid,
    first: V,
    captures: &[Option<Range<usize>>],
) -> Vec<V> {
    let mut elements = Vec::with_capacity(1 + captures.len());
    elements.push(first);
    for capture in captures {
        elements.push(slice_capture(vm, input, capture));
    }
    elements
}

#[inline(never)]
pub(super) fn build_match_array_0(vm: &mut Vm, input: Sid, packed: u64, single_raw: u32) -> V {
    let start = packed as u32;
    let end = (packed >> 32) as u32;
    let input_value = sv(input);
    let id = alloc_match_array(vm, input_value);
    let first = if single_raw != NO_SINGLE {
        sv(Sid(single_raw))
    } else {
        slice_range(vm, input, start, end)
    };
    finish_match_array(vm, id, start, input_value, ElementsKind::InlineValue(first))
}

/// Builds a match array for a simple pattern without named groups or `d` indices.
/// Computes 0-2 capture slices before `vec!` so LLVM omits unwind cleanup on the hot path.
#[inline(never)]
pub(super) fn build_simple_match_array(
    vm: &mut Vm,
    input: Sid,
    packed: u64,
    captures: &[Option<Range<usize>>],
) -> V {
    let start = packed as u32;
    let end = (packed >> 32) as u32;
    let input_value = sv(input);
    let id = alloc_match_array(vm, input_value);
    let v0 = slice_range(vm, input, start, end);
    let elements = match captures {
        [] => ElementsKind::InlineValue(v0),
        [c1] => {
            let v1 = slice_capture(vm, input, c1);
            ElementsKind::PackedValues(vec![v0, v1])
        }
        [c1, c2] => {
            let v1 = slice_capture(vm, input, c1);
            let v2 = slice_capture(vm, input, c2);
            ElementsKind::PackedValues(vec![v0, v1, v2])
        }
        _ => ElementsKind::PackedValues(collect_many_captures(vm, input, v0, captures)),
    };
    finish_match_array(vm, id, start, input_value, elements)
}

#[inline(never)]
fn finish_test_captures(vm: &mut Vm, input: Sid, packed: u64) -> V {
    engine::with_last_captures(|captures| {
        let range = (packed as u32 as usize)..((packed >> 32) as u32 as usize);
        legacy::record_captures(
            vm,
            input,
            (range.start as u32, range.end as u32),
            legacy::CaptureSpans::Usize(captures),
        );
    });
    TRUE
}

#[inline(never)]
pub(crate) fn test_literal_direct(vm: &mut Vm, source: Sid, flags_bits: u16, input: Sid) -> V {
    let verdict = plain::protocol(vm);
    if !verdict.has(RegExpProtocol::EXEC) || !verdict.has(RegExpProtocol::TEST) {
        return V::EMPTY;
    }
    let handle = engine::lookup_handle_u64(vm, source, Flags(flags_bits));
    if handle == 0 {
        return V::EMPTY;
    }
    let Some(text) = vm.heap.strings.fast_ascii_bytes(input) else {
        return V::EMPTY;
    };
    let res =
        engine::exec_ascii_cached(handle, text, 0, &mut vm.fuel, &mut vm.regex_work_remainder);
    if res == engine::ASCII_FALLBACK
        || res == engine::ASCII_HANDLE_MISS
        || res == engine::ASCII_EXHAUSTED
    {
        return V::EMPTY;
    }
    if res == engine::ASCII_NO_MATCH {
        return FALSE;
    }
    let packed = res & !engine::ASCII_HAS_CAPTURES;
    if res & engine::ASCII_HAS_CAPTURES != 0 {
        return finish_test_captures(vm, input, packed);
    }
    legacy::record_match_only(vm, input, packed as u32, (packed >> 32) as u32);
    TRUE
}

#[cfg(test)]
mod tests {
    use crate::counters::{Event, total};
    use crate::{Engine, eval_fresh};

    fn eval_finite(source: &str) -> String {
        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1 << 60);
        engine.eval_script(source).expect("eval")
    }

    #[test]
    fn fast_exec_captures_and_single_char_matches() {
        let source = r#"(() => {
            const out = [];
            const r0e = /(?:)/g;
            const m0e = r0e.exec("abc");
            out.push([m0e[0], m0e.length, m0e.index, m0e.input, m0e.groups,
                r0e.lastIndex, RegExp.lastMatch].join(","));
            const r0s = /b/y;
            r0s.lastIndex = 1;
            const m0s = r0s.exec("abc");
            out.push([m0s[0], m0s.length, m0s.index, r0s.lastIndex, RegExp.lastMatch].join(","));
            out.push([r0s.exec("abc"), r0s.lastIndex].join(","));
            const r0m = /[a-z]+/y;
            r0m.lastIndex = 2;
            const m0m = r0m.exec("12hello34");
            out.push([m0m[0], m0m.index, r0m.lastIndex, RegExp.lastMatch].join(","));
            const r1 = /(#?)([a-z]+)/y;
            r1.lastIndex = 0;
            const m1a = r1.exec("foo");
            out.push([m1a[0], m1a[1], m1a[2], m1a.length, r1.lastIndex,
                RegExp.$1, RegExp.$2, RegExp.lastParen].join(","));
            const r1opt = /(x)?a/y;
            const m1b = r1opt.exec("a");
            out.push([m1b[0], m1b[1] === undefined, m1b.length, RegExp.$1].join(","));
            const r3 = /(a)(b)?(c)(d)/;
            const m3 = r3.exec("xacdy");
            out.push([m3[0], m3[1], m3[2] === undefined, m3[3], m3[4], m3.length, m3.index,
                RegExp.$1, RegExp.$2, RegExp.$3, RegExp.$4, RegExp.lastParen].join(","));
            return out.join(" ; ");
        })()"#;
        let expected = concat!(
            ",1,0,abc,,0, ; b,1,1,2,b ; ,0 ; hello,2,7,hello ; ",
            "foo,,foo,3,3,,foo,foo ; a,true,2, ; acd,a,true,c,d,5,1,a,,c,d,d"
        );
        assert_eq!(eval_fresh(source).expect("unbounded"), expected);
        assert_eq!(eval_finite(source), expected);
    }

    #[test]
    fn fast_exec_last_index_strings_and_fallbacks() {
        let source = r#"(() => {
            const out = [];
            const rNegZero = /a/y;
            rNegZero.lastIndex = -0;
            const mNz = rNegZero.exec("b");
            out.push([mNz, Object.is(rNegZero.lastIndex, 0)].join(","));
            const rNan = /a/g;
            rNan.lastIndex = NaN;
            out.push([rNan.exec("a")[0], rNan.lastIndex].join(","));
            const rNeg = /a/g;
            rNeg.lastIndex = -5;
            out.push([rNeg.exec("a")[0], rNeg.lastIndex].join(","));
            const rOob = /a/g;
            rOob.lastIndex = 99;
            out.push([rOob.exec("a"), rOob.lastIndex, rOob.test("a"), rOob.lastIndex].join(","));
            const rHuge = /a/g;
            rHuge.lastIndex = 1e15;
            out.push([rHuge.exec("a"), rHuge.lastIndex].join(","));
            const rPlain = /a/;
            rPlain.lastIndex = 5;
            out.push([rPlain.exec("ba")[0], rPlain.lastIndex,
                rPlain.test("zz"), rPlain.lastIndex].join(","));
            let symErr = "";
            try {
                const rSym = /a/;
                rSym.lastIndex = Symbol();
                rSym.exec("a");
            } catch (e) {
                symErr = e.name;
            }
            out.push(symErr);
            const long = "0123456789".repeat(10) + "target" + "0123456789".repeat(10);
            const sliced = long.slice(20, 120);
            const rope = "x".repeat(60) + "needle" + "y".repeat(60);
            out.push([
                /^$/.test(""),
                /a/.exec("a")[0],
                /bc/.exec("abcd")[0],
                /target/.exec(long).index,
                /target/.exec(sliced).index,
                /f\u00e9/.exec("caf\u00e9")[0],
                /needle/.exec(rope).index,
            ].join(","));
            const uRe = /\u{1F600}/yu;
            uRe.lastIndex = 2;
            const uMatch = uRe.exec("a\u{1F600}b");
            out.push([uMatch ? uMatch.index : "null", uRe.lastIndex].join(","));
            class Sub extends RegExp {}
            const sub = new Sub("xyz", "g");
            const sm = sub.exec("0xyz");
            out.push([sm[0], sm.index, sub.lastIndex].join(","));
            const nullProto = /pq/g;
            Object.setPrototypeOf(nullProto, null);
            const nm = RegExp.prototype.exec.call(nullProto, "rpqs");
            out.push([nm[0], nm.index, nullProto.lastIndex].join(","));
            const extra = /hi/g;
            extra.tag = 1;
            const em = extra.exec("ahi");
            out.push([em[0], em.index, extra.lastIndex, RegExp.lastMatch].join(","));
            const asProto = /ok/g;
            const child = Object.create(asProto);
            const pm = asProto.exec("xok");
            out.push([pm[0], pm.index, asProto.lastIndex, child.lastIndex].join(","));
            return out.join(" ; ");
        })()"#;
        let expected = concat!(
            ",true ; a,1 ; a,1 ; ,0,true,1 ; ,0 ; a,5,false,5 ; TypeError ; ",
            "true,a,bc,100,80,f\u{00e9},60 ; 1,3 ; xyz,1,4 ; pq,1,3 ; hi,1,3,hi ; ok,1,3,3"
        );
        assert_eq!(eval_fresh(source).expect("unbounded"), expected);
        assert_eq!(eval_finite(source), expected);
    }

    #[test]
    fn fast_exec_shortcut_avoids_builtin_calls_under_finite_fuel() {
        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1 << 60);
        let setup = r#"
            const r0 = /[a-z]+/y;
            const r1 = /(#?)[a-z]+/y;
            const r2 = /([a-z]+)(\d+)/y;
            const r3 = /(a)(b)?(c)/y;
            const rt = /^[a-z]+$/;
            const long = "0123456789".repeat(8) + "hello" + "0123456789".repeat(8);
            const sliced = long.slice(20, 110);
            function spin(n) {
                let sum = 0;
                for (let i = 0; i < n; i++) {
                    r0.lastIndex = 80;
                    const m0 = r0.exec(long);
                    sum += m0[0].length;
                    r0.lastIndex = 0;
                    if (r0.exec(long) === null) sum += 1;
                    r1.lastIndex = 60;
                    const m1 = r1.exec(sliced);
                    sum += m1[0].length + m1[1].length;
                    r2.lastIndex = 0;
                    const m2 = r2.exec("ab12");
                    sum += m2[1].length + m2[2].length;
                    r3.lastIndex = 0;
                    const m3 = r3.exec("ac");
                    sum += m3[1].length + (m3[2] === undefined ? 1 : 0) + m3[3].length;
                    if (rt.test("hello")) sum += 1;
                    if (!rt.test("123")) sum += 1;
                    const fresh = /[a-z]+/y;
                    fresh.lastIndex = 80;
                    sum += fresh.exec(long)[0].length;
                }
                return sum;
            }
            spin(1)
        "#;
        assert_eq!(engine.eval_script(setup).expect("warmup"), "25");
        let before = total(Event::BuiltinCall);
        assert_eq!(engine.eval_script("spin(10)").expect("spin"), "250");
        if !cfg!(feature = "gc_zeal") {
            assert_eq!(total(Event::BuiltinCall) - before, 0);
        }
    }

    #[test]
    fn fast_exec_finite_fuel_charges_and_exhausts() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(r#"var hay = "a".repeat(200) + "b"; var rx = /b/g; rx.exec("b");"#)
            .expect("warmup");
        engine.realm_mut().vm.reset_fuel(10_000);
        assert_eq!(
            engine
                .eval_script(r#"rx.lastIndex = 0; rx.exec(hay).index"#)
                .expect("hit"),
            "200"
        );
        assert!(engine.realm().vm.fuel < 10_000);
        engine.realm_mut().vm.reset_fuel(u64::MAX);
        engine
            .eval_script(
                r#"var s = "a".repeat(80) + "!"; var slow = /(?:a|a)*$/y; slow.exec("a");"#,
            )
            .expect("warmup slow");
        engine.eval_script("slow.lastIndex = 1").expect("set li");
        engine.realm_mut().vm.reset_fuel(2_000);
        let error = engine.eval_script("slow.exec(s)").expect_err("exhaust");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
        engine.realm_mut().vm.reset_fuel(u64::MAX);
        assert_eq!(engine.eval_script("slow.lastIndex").expect("li"), "1");
    }

    #[test]
    fn fast_exec_and_replace_on_tail_appended_buffer_strings() {
        let source = r#"(() => {
            const out = [];
            let s = "";
            let snap = "";
            const chars = "0123456789abcdef";
            for (let i = 0; i < 80; i++) {
                s += chars[i & 15];
                if (i === 40) snap = s;
            }
            s += "-hit-";
            for (let i = 0; i < 20; i++) s += "x";
            const r0 = /-hit-/g;
            const m0 = r0.exec(s);
            out.push([m0[0], m0.index, r0.lastIndex, RegExp.lastMatch].join(","));
            const r1 = /-(hit)-/y;
            r1.lastIndex = 80;
            const m1 = r1.exec(s);
            out.push([m1[0], m1[1], m1.index, r1.lastIndex].join(","));
            out.push([/-hit-/.test(s), /zzz/.test(s)].join(","));
            out.push(s.replace(/-hit-/g, "+OK+").slice(78, 86));
            out.push([snap.length, /-hit-/.test(snap), /a/.exec(snap).index].join(","));
            const sub = s.slice(10, 95);
            out.push([
                /-hit-/.exec(sub).index,
                /-hit-/.test(sub),
                sub.replace(/-hit-/g, "!").slice(69, 73),
            ].join(","));
            let lat = "";
            for (let i = 0; i < 70; i++) lat += "a";
            lat += "\u00c3\u00a9Z";
            const mLat = /Z/.exec(lat);
            out.push([
                lat.length,
                mLat.index,
                /\u00c3\u00a9/.test(lat),
                lat.replace(/Z/g, "!").slice(70),
            ].join(","));
            return out.join(" ; ");
        })()"#;
        let expected = concat!(
            "-hit-,80,85,-hit- ; -hit-,hit,80,85 ; true,false ; ef+OK+xx ; ",
            "41,false,10 ; 70,true,f!xx ; 73,72,true,\u{00c3}\u{00a9}!"
        );
        assert_eq!(eval_fresh(source).expect("unbounded"), expected);
        assert_eq!(eval_finite(source), expected);
    }
    #[test]
    fn test_literal_direct_guards_and_inert_args() {
        let source = r#"(() => {
            const out = [];
            const s1 = "hello5";
            const s2 = "hello";
            out.push(/^[a-z]+\d$/.test(s1) + ":" + /^[a-z]+\d$/.test(s2));
            out.push(/a/g.test("ba") + ":" + /a/y.test("ab") + ":" + /a/y.test("ba"));
            /(a)(b)/.test("xaby");
            out.push([RegExp.lastMatch, RegExp.$1, RegExp.$2, RegExp.lastParen,
                RegExp.leftContext, RegExp.rightContext, RegExp.input].join(","));
            const miss = /zzz/.test("abc");
            out.push("miss:" + RegExp.lastMatch + ":" + RegExp.$1);
            const desc = Object.getOwnPropertyDescriptor(RegExp.prototype, "test");
            const testSeen = [];
            const origTest = RegExp.prototype.test;
            RegExp.prototype.test = function(s) {
                testSeen.push(this);
                return origTest.call(this, s);
            };
            /^[a-z]+\d$/.test("hello5");
            /^[a-z]+\d$/.test("hello6");
            RegExp.prototype.test = origTest;
            out.push(["test", testSeen.length, testSeen[0] !== testSeen[1],
                testSeen[0].lastIndex].join(":"));
            const execSeen = [];
            const origExec = RegExp.prototype.exec;
            RegExp.prototype.exec = function(s) {
                execSeen.push(this);
                return origExec.call(this, s);
            };
            /^[a-z]+\d$/.test("hello5");
            /^[a-z]+\d$/.test("hello6");
            RegExp.prototype.exec = origExec;
            out.push(["exec", execSeen.length, execSeen[0] !== execSeen[1]].join(":"));
            const orderLog = [];
            Object.defineProperty(RegExp.prototype, "test", {
                get() { orderLog.push("get"); return desc.value; },
                configurable: true
            });
            const orderRes = /a/.test((orderLog.push("arg"), "a"));
            Object.defineProperty(RegExp.prototype, "test", desc);
            out.push("order:" + orderRes + ":" + orderLog.join(","));
            Object.defineProperty(RegExp.prototype, "test", {
                get() { throw new RangeError("boom"); },
                configurable: true
            });
            let getterErr = "";
            try { /^[a-z]+\d$/.test(s1); } catch (e) { getterErr = e.name + ":" + e.message; }
            Object.defineProperty(RegExp.prototype, "test", desc);
            out.push("getterErr:" + getterErr);
            delete RegExp.prototype.test;
            let delErr = "";
            try { /^[a-z]+\d$/.test(s1); } catch (e) { delErr = e.name; }
            Object.defineProperty(RegExp.prototype, "test", desc);
            out.push("del:" + delErr);
            const n = 123;
            out.push([/123/.test(n), /\u00e9/.test("caf\u00e9"), /a/d.test("a"),
                /(?<x>a)/.test("a")].join(":"));
            const boxLog = [];
            const box = { toString() { boxLog.push("box"); return "ab"; } };
            out.push(/ab/.test(box) + ":" + boxLog.join(","));
            return out.join(" | ");
        })()"#;
        let expected = concat!(
            "true:false | true:true:false | ab,a,b,b,x,y,xaby | miss:ab:a | ",
            "test:2:true:0 | exec:2:true | order:true:get,arg | ",
            "getterErr:RangeError:boom | del:TypeError | true:true:true:true | true:box"
        );
        assert_eq!(eval_fresh(source).expect("test_literal_direct"), expected);
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                r#"function spin(s) {
                    let c = 0;
                    for (let i = 0; i < 10; i++) if (/^[a-z]+\d$/.test(s)) c++;
                    return c;
                } spin("hello5");"#,
            )
            .expect("warm");
        if !cfg!(feature = "gc_zeal") {
            let before = total(Event::BuiltinCall);
            assert_eq!(engine.eval_script(r#"spin("hello5")"#).expect("spin"), "10");
            assert_eq!(total(Event::BuiltinCall) - before, 0);
        }
    }

    #[test]
    fn regexp_prototype_shaped_and_patches_match_v8() {
        let mut engine = Engine::new().expect("engine");
        let regexp_proto = engine
            .realm()
            .vm
            .intrinsics
            .regexp_proto
            .expect("regexp proto");
        assert!(engine.realm().vm.heap.shape_of(regexp_proto).is_dynamic());
        let source = r#"(() => {
            const out = [];
            const r = /hello\d/;
            let hits = 0;
            for (let i = 0; i < 5; i++) if (r.test("hello5")) hits++;
            out.push(hits);
            out.push(RegExp.lastMatch + ":" + RegExp.input);
            const rc = /(abc)(\d)/;
            const m = rc.exec("abc7");
            out.push(m[0] + ":" + RegExp.$1 + ":" + RegExp.$2);
            const origExec = RegExp.prototype.exec;
            RegExp.prototype.exec = function () { return null; };
            const patchedExec = /hello5/.test("hello5");
            RegExp.prototype.exec = origExec;
            const restoredExec = /hello5/.test("hello5");
            out.push(patchedExec, restoredExec);
            const origMatch = RegExp.prototype[Symbol.match];
            RegExp.prototype[Symbol.match] = function () { return "M"; };
            const patchedMatch = "hello5".match(/hello\d/);
            RegExp.prototype[Symbol.match] = origMatch;
            out.push(patchedMatch);
            const origSplit = RegExp.prototype[Symbol.split];
            RegExp.prototype[Symbol.split] = function () { return "S"; };
            const patchedSplit = "a,b".split(/,/);
            RegExp.prototype[Symbol.split] = origSplit;
            out.push(patchedSplit);
            const flagsDesc = Object.getOwnPropertyDescriptor(RegExp.prototype, "flags");
            Object.defineProperty(RegExp.prototype, "flags", { value: "z", configurable: true });
            const patchedFlags = /a/.flags;
            Object.defineProperty(RegExp.prototype, "flags", flagsDesc);
            const restoredFlags = /a/gi.flags;
            out.push(patchedFlags, restoredFlags);
            return out.join("|");
        })()"#;
        assert_eq!(
            engine.eval_script(source).expect("regexp proto patches"),
            "5|hello5:hello5|abc7:abc:7|false|true|M|S|z|gi"
        );
    }
}
