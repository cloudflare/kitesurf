// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::heap::{FLAG_IS_PROTO, RegExpProtocol};

const NO_SINGLE: u32 = u32::MAX;

#[inline(always)]
fn match_shape_fast(vm: &mut Vm) -> ShapeId {
    if let Some(shape) = vm.heap.regexp_lookups.match_shape {
        return shape;
    }
    plain::match_shape(vm)
}

#[inline(always)]
fn protocol_exec_ok(vm: &mut Vm) -> bool {
    let Some(proto) = vm.intrinsics.regexp_proto else {
        return false;
    };
    let epoch = vm.heap.shapes.proto_epoch_for(proto);
    if let Some((seen, owner, verdict)) = vm.heap.regexp_lookups.protocol
        && seen == epoch
        && owner == proto
    {
        return verdict.has(RegExpProtocol::EXEC);
    }
    plain::protocol(vm).has(RegExpProtocol::EXEC)
}

#[inline(always)]
fn decode_start(raw_li: V, tracked: bool) -> Option<u32> {
    if let Some(int) = raw_li.as_i32() {
        return Some(if tracked { int.max(0) as u32 } else { 0 });
    }
    let number = raw_li.as_f64()?;
    if tracked {
        u32::try_from(plain::length_of(number)).ok()
    } else {
        Some(0)
    }
}

#[inline(always)]
fn single_ascii_match(text: &str, res: u64) -> u32 {
    if res & engine::ASCII_HAS_CAPTURES != 0 {
        return NO_SINGLE;
    }
    let m_start = res as u32 as usize;
    let m_end = (res >> 32) as u32 as usize;
    if m_end == m_start {
        return Sid::EMPTY.0;
    }
    if m_end == m_start + 1
        && let Some(&byte) = text.as_bytes().get(m_start)
    {
        debug_assert!(byte < 128);
        return u32::from(byte) + 1;
    }
    NO_SINGLE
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
fn finish_match_array(vm: &mut Vm, id: Oid, start: u32, input_value: V, elements: Vec<V>) -> V {
    let elements_id = vm.heap.alloc_elements(ElementsKind::PackedValues(elements));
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
fn build_match_array_0(vm: &mut Vm, input: Sid, packed: u64, single_raw: u32) -> V {
    let start = packed as u32;
    let end = (packed >> 32) as u32;
    let input_value = sv(input);
    let id = alloc_match_array(vm, input_value);
    let first = if single_raw != NO_SINGLE {
        sv(Sid(single_raw))
    } else {
        slice_range(vm, input, start, end)
    };
    finish_match_array(vm, id, start, input_value, vec![first])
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
        [] => vec![v0],
        [c1] => {
            let v1 = slice_capture(vm, input, c1);
            vec![v0, v1]
        }
        [c1, c2] => {
            let v1 = slice_capture(vm, input, c1);
            let v2 = slice_capture(vm, input, c2);
            vec![v0, v1, v2]
        }
        _ => collect_many_captures(vm, input, v0, captures),
    };
    finish_match_array(vm, id, start, input_value, elements)
}

#[inline(never)]
fn finish_test_captures(vm: &mut Vm, input: Sid, packed: u64) -> V {
    engine::with_last_captures(|captures| {
        let range = (packed as u32 as usize)..((packed >> 32) as u32 as usize);
        legacy::record_scratch(vm, input, &range, captures);
    });
    TRUE
}

#[inline(never)]
fn finish_exec_captures(vm: &mut Vm, input: Sid, packed: u64, intrinsic_proto: bool) -> V {
    engine::with_last_captures(|captures| {
        let range = (packed as u32 as usize)..((packed >> 32) as u32 as usize);
        if intrinsic_proto {
            legacy::record_scratch(vm, input, &range, captures);
        }
        build_simple_match_array(vm, input, packed, captures)
    })
}

fn finish_slow_hit(
    vm: &mut Vm,
    input: Sid,
    range: &Range<usize>,
    captures: &[Option<Range<usize>>],
    is_test: bool,
    intrinsic_proto: bool,
) -> V {
    if is_test {
        legacy::record_scratch(vm, input, range, captures);
        return TRUE;
    }
    if intrinsic_proto {
        legacy::record_scratch(vm, input, range, captures);
    }
    let packed = (range.start as u64) | ((range.end as u64) << 32);
    build_simple_match_array(vm, input, packed, captures)
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_shortcut_slow(
    vm: &mut Vm,
    id: Oid,
    input: Sid,
    regexp_idx: u32,
    flags: Flags,
    raw_li: V,
    start: u32,
    tracked: bool,
    is_test: bool,
    intrinsic_proto: bool,
) -> R<V> {
    let Some(&data) = vm.heap.regexps.get_raw(regexp_idx) else {
        return Ok(V::EMPTY);
    };
    if start > vm.heap.strings.len(input) {
        if tracked {
            plain::store_inline_li(vm, id, raw_li, 0);
        }
        return Ok(if is_test { FALSE } else { V::NULL });
    }
    let out =
        engine::exec_simple_cached(vm, id, &data, flags, input, start, |vm, range, captures| {
            match range {
                None => {
                    if tracked {
                        plain::store_inline_li(vm, id, raw_li, 0);
                    }
                    Ok(if is_test { FALSE } else { V::NULL })
                }
                Some(range) => {
                    if tracked {
                        plain::store_inline_li(vm, id, raw_li, range.end as u32);
                    }
                    Ok(finish_slow_hit(
                        vm,
                        input,
                        &range,
                        captures,
                        is_test,
                        intrinsic_proto,
                    ))
                }
            }
        })?;
    Ok(out.unwrap_or(V::EMPTY))
}

/// Fast path for `RegExp.prototype.exec` and `RegExp.prototype.test` from `regexp_packed`.
/// Reads header and `lastIndex` in one slice and runs cached ASCII matches without closures.
#[inline(always)]
pub(crate) fn exec_or_test_shortcut(vm: &mut Vm, rx: V, input_val: V, is_test: bool) -> R<V> {
    let Some(input) = input_val.as_string() else {
        return Ok(V::EMPTY);
    };
    let Some(id) = rx.as_object() else {
        return Ok(V::EMPTY);
    };
    let id_raw = id.raw() as usize;
    let Some(cells) = vm.heap.cells.get(id_raw..id_raw + 3) else {
        return Ok(V::EMPTY);
    };
    let word0 = cells[0][0];
    let payload = cells[1][0];
    let word3 = cells[1][1];
    let raw_li = V(cells[2][0]);
    const KIND_PROTO_MASK: u64 = (0xFFu64 << 16) | (FLAG_IS_PROTO as u64);
    const REGEXP_WORD: u64 = (ObjectKind::RegExp as u64) << 16;
    if (word3 & KIND_PROTO_MASK) != REGEXP_WORD
        || (word3 & (0xFFu64 << 24)) == 0
        || Some(ShapeId(word0 as u32)) != vm.heap.regexp_lookups.object_shape
    {
        return Ok(V::EMPTY);
    }
    let proto_raw = (word0 >> 32) as u32;
    let intrinsic_proto = vm
        .intrinsics
        .regexp_proto
        .is_some_and(|p| p.raw() == proto_raw);
    if is_test && (!intrinsic_proto || !protocol_exec_ok(vm)) {
        return Ok(V::EMPTY);
    }
    let regexp_idx = payload as u32;
    let Some(data) = vm.heap.regexps.get_raw(regexp_idx) else {
        return Ok(V::EMPTY);
    };
    let flags_bits = data.flags_bits;
    let compiled = data.compiled;
    if flags_bits & RegExpData::PARSED == 0 {
        return Ok(V::EMPTY);
    }
    let flags = Flags(flags_bits as u16);
    let tracked = flags.0 & (Flags::GLOBAL | Flags::STICKY) != 0;
    let Some(start) = decode_start(raw_li, tracked) else {
        return Ok(V::EMPTY);
    };
    let Some(text) = vm.heap.strings.fast_ascii_str(input) else {
        return exec_shortcut_slow(
            vm,
            id,
            input,
            regexp_idx,
            flags,
            raw_li,
            start,
            tracked,
            is_test,
            intrinsic_proto,
        );
    };
    if start as usize > text.len() {
        if tracked {
            plain::store_inline_li(vm, id, raw_li, 0);
        }
        return Ok(if is_test { FALSE } else { V::NULL });
    }
    let mut budget = vm.regex_work_budget();
    let mut single_raw = NO_SINGLE;
    let res = if compiled.stamp != 0 {
        let handle = u64::from(compiled.slot) | (u64::from(compiled.stamp) << 32);
        let res = engine::exec_ascii_cached(handle, text, start, &mut budget);
        if !is_test {
            single_raw = single_ascii_match(text, res);
        }
        res
    } else {
        engine::ASCII_HANDLE_MISS
    };
    let res = if res == engine::ASCII_HANDLE_MISS {
        let handle = engine::resolve_handle(vm, id, regexp_idx, flags);
        if handle == 0 {
            return Ok(V::EMPTY);
        }
        let Some(text) = vm.heap.strings.fast_ascii_str(input) else {
            return Ok(V::EMPTY);
        };
        let res = engine::exec_ascii_cached(handle, text, start, &mut budget);
        if !is_test {
            single_raw = single_ascii_match(text, res);
        }
        res
    } else {
        res
    };
    if res == engine::ASCII_FALLBACK {
        return Ok(V::EMPTY);
    }
    if res == engine::ASCII_EXHAUSTED {
        return Err(vm.exhaust_fuel());
    }
    if vm.fuel != u64::MAX && (budget != 0 || vm.fuel == 0) {
        vm.charge_regex_work(budget)?;
    }
    if res == engine::ASCII_NO_MATCH {
        if tracked {
            plain::store_inline_li(vm, id, raw_li, 0);
        }
        return Ok(if is_test { FALSE } else { V::NULL });
    }
    let packed = res & !engine::ASCII_HAS_CAPTURES;
    let m_end = (packed >> 32) as u32;
    if tracked {
        plain::store_inline_li(vm, id, raw_li, m_end);
    }
    if res & engine::ASCII_HAS_CAPTURES != 0 {
        return Ok(if is_test {
            finish_test_captures(vm, input, packed)
        } else {
            finish_exec_captures(vm, input, packed, intrinsic_proto)
        });
    }
    let range = (packed as u32 as usize)..(m_end as usize);
    if is_test {
        legacy::record_scratch(vm, input, &range, &[]);
        return Ok(TRUE);
    }
    if intrinsic_proto {
        legacy::record_scratch(vm, input, &range, &[]);
    }
    Ok(build_match_array_0(vm, input, packed, single_raw))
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
}
