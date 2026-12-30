// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use alloc::vec;
use alloc::vec::Vec;

use crate::heap::{FLAG_IS_PROTO, RegExpProtocol};

pub(super) const NO_SINGLE: u32 = u32::MAX;

#[inline(always)]
fn match_shape_fast(vm: &mut Vm) -> ShapeId {
    if let Some(shape) = vm.heap.regexp_lookups.match_shape {
        return shape;
    }
    plain::match_shape(vm)
}

pub(super) struct FastRxHead {
    pub(super) id: Oid,
    pub(super) raw_li: V,
    pub(super) source: Sid,
    pub(super) flags: Flags,
    pub(super) compiled: crate::heap::CompiledHandle,
    pub(super) intrinsic_proto: bool,
}

/// Validates a plain RegExp receiver and reads header, `lastIndex`, source, and flags in one
/// `cells` slice. Inlining keeps every field in registers with zero `sret` or stack spills.
#[inline(always)]
pub(super) fn fast_rx_head(vm: &Vm, rx: V) -> Option<FastRxHead> {
    let id = rx.as_object()?;
    let id_raw = id.raw() as usize;
    let cells = vm.heap.cells.get(id_raw..id_raw + 3)?;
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
        return None;
    }
    let proto_raw = (word0 >> 32) as u32;
    let intrinsic_proto = vm
        .intrinsics
        .regexp_proto
        .is_some_and(|p| p.raw() == proto_raw);
    Some(FastRxHead {
        id,
        raw_li,
        source: Sid(payload as u32),
        flags: Flags((word3 >> 32) as u16),
        compiled: crate::heap::CompiledHandle {
            slot: u32::from((word3 >> 48) as u16),
            stamp: (payload >> 32) as u32,
        },
        intrinsic_proto,
    })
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
fn slice_range_len(vm: &mut Vm, input: Sid, input_len: u32, start: u32, end: u32) -> V {
    let len = end.saturating_sub(start);
    if len == 0 {
        return sv(Sid::EMPTY);
    }
    if start == 0 && len == input_len {
        return sv(input);
    }
    sv(vm.heap.strings.slice(input, start, len))
}

#[inline(always)]
fn slice_capture_len(vm: &mut Vm, input: Sid, input_len: u32, capture: &Option<Range<usize>>) -> V {
    match capture {
        Some(range) => slice_range_len(vm, input, input_len, range.start as u32, range.end as u32),
        None => V::UNDEFINED,
    }
}

#[inline(never)]
fn collect_many_captures(
    vm: &mut Vm,
    input: Sid,
    input_len: u32,
    first: V,
    captures: &[Option<Range<usize>>],
) -> Vec<V> {
    let mut elements = Vec::with_capacity(1 + captures.len());
    elements.push(first);
    for capture in captures {
        elements.push(slice_capture_len(vm, input, input_len, capture));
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
    let input_len = vm.heap.strings.len(input);
    build_simple_match_array_len(vm, input, input_len, packed, captures)
}

#[inline(never)]
pub(super) fn build_simple_match_array_len(
    vm: &mut Vm,
    input: Sid,
    input_len: u32,
    packed: u64,
    captures: &[Option<Range<usize>>],
) -> V {
    let start = packed as u32;
    let end = (packed >> 32) as u32;
    let input_value = sv(input);
    let id = alloc_match_array(vm, input_value);
    let v0 = slice_range_len(vm, input, input_len, start, end);
    let elements = match captures {
        [] => ElementsKind::InlineValue(v0),
        [c1] => {
            let v1 = slice_capture_len(vm, input, input_len, c1);
            ElementsKind::PackedValues(vec![v0, v1])
        }
        [c1, c2] => {
            let v1 = slice_capture_len(vm, input, input_len, c1);
            let v2 = slice_capture_len(vm, input, input_len, c2);
            ElementsKind::PackedValues(vec![v0, v1, v2])
        }
        _ => ElementsKind::PackedValues(collect_many_captures(vm, input, input_len, v0, captures)),
    };
    finish_match_array(vm, id, start, input_value, elements)
}

/// Builds a capturing match array for a verified flat ASCII input in one heap step.
/// Under `gc_zeal`, allocates the array before capture strings so GC never sweeps them.
#[inline(never)]
pub(super) fn build_ascii_match_array(
    vm: &mut Vm,
    input: Sid,
    input_len: u32,
    packed: u64,
    captures: &[Option<Range<usize>>],
) -> V {
    let start = packed as u32;
    let end = (packed >> 32) as u32;
    let input_value = sv(input);
    #[cfg(not(feature = "gc_zeal"))]
    {
        let shape = match_shape_fast(vm);
        let proto = vm.intrinsics.array_proto;
        let mut elements = if captures.len() >= 4 {
            vm.heap.take_match_elements_buf(1 + captures.len())
        } else {
            Vec::with_capacity(1 + captures.len())
        };
        vm.heap.strings.fill_ascii_captures(
            input,
            input_len,
            (start, end),
            captures,
            &mut elements,
        );
        vm.heap
            .alloc_match_array_packed(shape, proto, num(start), input_value, elements)
    }
    #[cfg(feature = "gc_zeal")]
    {
        let id = alloc_match_array(vm, input_value);
        let mut elements = Vec::with_capacity(1 + captures.len());
        vm.heap.strings.fill_ascii_captures(
            input,
            input_len,
            (start, end),
            captures,
            &mut elements,
        );
        finish_match_array(
            vm,
            id,
            start,
            input_value,
            ElementsKind::PackedValues(elements),
        )
    }
}

#[inline(never)]
fn finish_test_captures(vm: &mut Vm, input: Sid, packed: u64) -> V {
    engine::with_last_captures(|captures| {
        let range = (packed as u32 as usize)..((packed >> 32) as u32 as usize);
        legacy::record_scratch(vm, input, &range, captures);
    });
    TRUE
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
    flags: Flags,
    raw_li: V,
    start: u32,
    tracked: bool,
    is_test: bool,
    intrinsic_proto: bool,
    pcs: u64,
) -> u64 {
    let data = vm.heap.header(id).regexp_data();
    if start > vm.heap.strings.len(input) {
        if tracked {
            plain::store_inline_li(vm, id, raw_li, 0);
        }
        return if is_test {
            FALSE.to_bits()
        } else {
            V::NULL.to_bits()
        };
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
        });
    match out {
        Ok(value) => value.unwrap_or(V::EMPTY).to_bits(),
        Err(error) => crate::vm::raise_regexp_error(vm, pcs, error),
    }
}

#[cold]
#[inline(never)]
fn exhaust_regexp_packed(vm: &mut Vm, pcs: u64) -> u64 {
    let error = vm.exhaust_fuel();
    crate::vm::raise_regexp_error(vm, pcs, error)
}

/// Fast path for `RegExp.prototype.exec` and `RegExp.prototype.test` from `regexp_packed`.
/// Reads header and `lastIndex` in one slice and runs cached ASCII matches without closures.
#[inline(always)]
pub(crate) fn exec_or_test_shortcut(
    vm: &mut Vm,
    rx: V,
    input_val: V,
    is_test: bool,
    pcs: u64,
) -> u64 {
    let Some(input) = input_val.as_string() else {
        return V::EMPTY.to_bits();
    };
    let Some(head) = fast_rx_head(vm, rx) else {
        return V::EMPTY.to_bits();
    };
    if is_test && (!head.intrinsic_proto || !plain::protocol(vm).has(RegExpProtocol::EXEC)) {
        return V::EMPTY.to_bits();
    }
    let tracked = head.flags.0 & (Flags::GLOBAL | Flags::STICKY) != 0;
    let Some(start) = decode_start(head.raw_li, tracked) else {
        return V::EMPTY.to_bits();
    };
    let (id, raw_li, flags, compiled, intrinsic_proto) = (
        head.id,
        head.raw_li,
        head.flags,
        head.compiled,
        head.intrinsic_proto,
    );
    let mut res = if compiled.stamp != 0 {
        let handle = u64::from(compiled.slot) | (u64::from(compiled.stamp) << 32);
        engine::exec_ascii_shortcut(
            vm,
            handle,
            id,
            raw_li,
            input,
            start,
            tracked,
            is_test,
            intrinsic_proto,
        )
    } else {
        engine::ASCII_HANDLE_MISS
    };
    if res == engine::ASCII_HANDLE_MISS {
        let handle = engine::resolve_handle(vm, id, flags);
        if handle == 0 {
            return V::EMPTY.to_bits();
        }
        res = engine::exec_ascii_shortcut(
            vm,
            handle,
            id,
            raw_li,
            input,
            start,
            tracked,
            is_test,
            intrinsic_proto,
        );
    }
    if res == engine::ASCII_NOT_ASCII {
        return exec_shortcut_slow(
            vm,
            id,
            input,
            flags,
            raw_li,
            start,
            tracked,
            is_test,
            intrinsic_proto,
            pcs,
        );
    }
    if res == engine::ASCII_FALLBACK || res == engine::ASCII_HANDLE_MISS {
        return V::EMPTY.to_bits();
    }
    if res == engine::ASCII_EXHAUSTED {
        return exhaust_regexp_packed(vm, pcs);
    }
    res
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
    use alloc::string::String;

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

    #[test]
    fn exec_ascii_shortcut_single_borrow_captures_and_scratch_reuse() {
        let source = r#"(() => {
            const out = [];
            const input = "http://example.com/a/b?q=1#h";
            const re1 = /(((\w+):\/\/)([^\/:]*)(:(\d+))?)?([^#?]*)(\?([^#]*))?(#(.*))?/;
            const m = re1.exec(input);
            out.push([m[0] === input, m.length, m[1], m[2], m[3], m[4],
                m[5] === undefined, m[6] === undefined, m[7], m[8], m[9], m[10], m[11]]
                .join(","));
            out.push([RegExp.$1, RegExp.$2, RegExp.$3, RegExp.$4, RegExp.$5,
                RegExp.$6, RegExp.$7, RegExp.$8, RegExp.$9].join(","));
            out.push(RegExp.lastParen + "," + RegExp.lastMatch);
            const miss = /^ba/.exec("hello");
            out.push(String(miss));
            const w = /\w+/.exec("hi");
            out.push([w[0], w.length, RegExp.$1, RegExp.$2].join(","));
            const pair = /(\d+)-(\w+)/.exec("12-ab");
            out.push([pair[0], pair[1], pair[2], pair.length, RegExp.$1, RegExp.$2,
                RegExp.lastParen].join(","));
            const again = re1.exec("http://x/y");
            out.push([again[0], again[1], again[3], again[4], again[7],
                RegExp.$1, RegExp.$3].join(","));
            const g = /(\w)(\d)/g;
            const g1 = g.exec("a1 b2");
            const l1 = g.lastIndex;
            const g2 = g.exec("a1 b2");
            const l2 = g.lastIndex;
            const g3 = g.exec("a1 b2");
            out.push([g1[0], g1[1], g1[2], g1.index, l1, g2[0], g2.index, l2,
                g3 === null, g.lastIndex].join(","));
            const gb = g.exec("a1 b2");
            out.push([gb[0], gb.index, g.lastIndex].join(","));
            const y = /(\w)(\d)/y;
            y.lastIndex = 1;
            const y1 = y.exec("a1 b2");
            out.push([y1 === null, y.lastIndex].join(","));
            y.lastIndex = 3;
            const y2 = y.exec("a1 b2");
            out.push([y2[0], y2[1], y2[2], y2.index, y.lastIndex].join(","));
            const y3 = y.test("a1 b2");
            out.push([y3, y.lastIndex].join(","));
            const gtest = /(\w)(\d)/g;
            gtest.lastIndex = 0;
            const t1 = gtest.test("a1 b2");
            const tl1 = gtest.lastIndex;
            const t2 = gtest.test("a1 b2");
            const tl2 = gtest.lastIndex;
            const t3 = gtest.test("a1 b2");
            out.push([t1, tl1, t2, tl2, t3, gtest.lastIndex].join(","));
            const oob = /(\w)(\d)/g;
            oob.lastIndex = 99;
            out.push([oob.exec("a1 b2"), oob.lastIndex, oob.test("a1 b2"),
                oob.lastIndex].join(","));
            const u = /(caf.)/.exec("caf\u00e9");
            out.push([u[0], u[1], u.index, RegExp.$1].join(","));
            out.push(["caf\u00e9".match(/(caf.)/)[1], "caf\u00e9".match(/caf./)[0]]
                .join(","));
            return out.join(" ; ");
        })()"#;
        let expected = concat!(
            "true,12,http://example.com,http://,http,example.com,true,true,/a/b,",
            "?q=1,q=1,#h,h ; http://example.com,http://,http,example.com,,,/a/b,?q=1,q=1 ; ",
            "h,http://example.com/a/b?q=1#h ; null ; hi,1,, ; ",
            "12-ab,12,ab,3,12,ab,ab ; http://x/y,http://x,http,x,/y,http://x,http ; ",
            "a1,a,1,0,2,b2,3,5,true,0 ; a1,0,2 ; true,0 ; b2,b,2,3,5 ; false,0 ; ",
            "true,2,true,5,false,0 ; ,0,true,2 ; caf\u{e9},caf\u{e9},0,caf\u{e9} ; ",
            "caf\u{e9},caf\u{e9}"
        );
        assert_eq!(eval_fresh(source).expect("unbounded"), expected);
        assert_eq!(eval_finite(source), expected);

        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                r#"var rx = /b/g; rx.exec("b"); var hay = "a".repeat(200) + "b";
                   var longCap = "a".repeat(8000) + "-b";
                   var cap = /(\w+)-(\w+)/g; cap.exec("ab-cd");"#,
            )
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
        engine.realm_mut().vm.reset_fuel(500);
        let error = engine
            .eval_script("cap.lastIndex = 0; cap.exec(longCap)")
            .expect_err("exhaust");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
        engine.realm_mut().vm.reset_fuel(u64::MAX);
        assert_eq!(
            engine
                .eval_script("cap.lastIndex = 0; cap.exec('xy-zw')[2]")
                .expect("recover"),
            "zw"
        );
    }

    #[test]
    fn ascii_capture_match_array_reuse_and_legacy_flush() {
        let script = r##"(() => {
            const re1 = /(((\w+):\/\/)([^\/:]*)(:(\d+))?)?([^#?]*)(\?([^#]*))?(#(.*))?/;
            const urls = [
                "a",
                "http://example.com/abcde",
                "http://example.com/abcdefghijklm",
                "http://example.com/abcdefghijklmn",
                "http://example.com:8080/a/b/c/d/e/f?q=1&x=2#frag-tail-1234567890-abcdefghijklmnop",
            ];
            const expected = [
                ["a", undefined, undefined, undefined, undefined, undefined, undefined,
                    "a", undefined, undefined, undefined, undefined],
                ["http://example.com/abcde", "http://example.com", "http://", "http",
                    "example.com", undefined, undefined, "/abcde", undefined, undefined,
                    undefined, undefined],
                ["http://example.com/abcdefghijklm", "http://example.com", "http://", "http",
                    "example.com", undefined, undefined, "/abcdefghijklm", undefined, undefined,
                    undefined, undefined],
                ["http://example.com/abcdefghijklmn", "http://example.com", "http://", "http",
                    "example.com", undefined, undefined, "/abcdefghijklmn", undefined, undefined,
                    undefined, undefined],
                ["http://example.com:8080/a/b/c/d/e/f?q=1&x=2#frag-tail-1234567890-abcdefghijklmnop",
                    "http://example.com:8080", "http://", "http", "example.com", ":8080", "8080",
                    "/a/b/c/d/e/f", "?q=1&x=2", "q=1&x=2",
                    "#frag-tail-1234567890-abcdefghijklmnop",
                    "frag-tail-1234567890-abcdefghijklmnop"],
            ];
            const keys = "0,1,2,3,4,5,6,7,8,9,10,11,index,input,groups";
            let bad = "";
            for (let u = 0; u < urls.length; u++) {
                const m = re1.exec(urls[u]);
                if (m.length !== 12) bad += "len" + u + ";";
                if (Object.keys(m).join(",") !== keys) bad += "keys" + u + ";";
                if (m.groups !== undefined) bad += "groups" + u + ";";
                if (m.index !== 0 || m.input !== urls[u]) bad += "meta" + u + ";";
                for (let i = 0; i < 12; i++) {
                    if (m[i] !== expected[u][i]) bad += "cap" + u + ":" + i + ";";
                }
                if (u === 0) {
                    m[1] = "X";
                    delete m.index;
                    if (m[1] !== "X" || m.index !== undefined) bad += "mutate;";
                }
            }
            const longStatics = [RegExp.$1, RegExp.$2, RegExp.$3, RegExp.$4, RegExp.$5,
                RegExp.$6, RegExp.$7, RegExp.$8, RegExp.$9, RegExp.lastParen,
                RegExp.lastMatch].join("|");
            const wantLong = ["http://example.com:8080", "http://", "http", "example.com",
                ":8080", "8080", "/a/b/c/d/e/f", "?q=1&x=2", "q=1&x=2",
                "frag-tail-1234567890-abcdefghijklmnop", urls[4]].join("|");
            if (longStatics !== wantLong) bad += "longStatics;";
            re1.exec("http://example.com/a/b");
            const stale1 = [RegExp.$1, RegExp.$2, RegExp.$3, RegExp.$4, RegExp.$5,
                RegExp.$6, RegExp.$7, RegExp.$8, RegExp.$9, RegExp.lastParen].join("|");
            if (stale1 !== "http://example.com|http://|http|example.com|||/a/b|||") {
                bad += "stale1:" + stale1 + ";";
            }
            /(x)(y)/.exec("xy");
            const stale2 = [RegExp.$1, RegExp.$2, RegExp.$3, RegExp.$4, RegExp.$5,
                RegExp.$6, RegExp.$7, RegExp.$8, RegExp.$9, RegExp.lastParen].join("|");
            if (stale2 !== "x|y||||||||y") bad += "stale2:" + stale2 + ";";
            /(a)(b)?/.exec("a");
            const opt = [RegExp.$1, RegExp.$2, RegExp.lastParen].join("|");
            if (opt !== "a||") bad += "opt:" + opt + ";";
            return bad === "" ? "true" : bad;
        })()"##;
        assert_eq!(eval_fresh(script).expect("fresh"), "true");
        assert_eq!(eval_finite(script), "true");

        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1 << 60);
        let before = engine
            .eval_script(
                r##"(() => {
                    const re1 = /(((\w+):\/\/)([^\/:]*)(:(\d+))?)?([^#?]*)(\?([^#]*))?(#(.*))?/;
                    const url = "http://example.com:8080/a/b/c/d/e/f?q=1&x=2#frag-tail-1234567890-abcdefghijklmnop";
                    re1.exec(url);
                    return [RegExp.$1, RegExp.$2, RegExp.$3, RegExp.$4, RegExp.$5,
                        RegExp.$6, RegExp.$7, RegExp.$8, RegExp.$9, RegExp.lastParen,
                        RegExp.lastMatch].join("|");
                })()"##,
            )
            .expect("before gc");
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        let after = engine
            .eval_script(
                r##"[RegExp.$1, RegExp.$2, RegExp.$3, RegExp.$4, RegExp.$5,
                    RegExp.$6, RegExp.$7, RegExp.$8, RegExp.$9, RegExp.lastParen,
                    RegExp.lastMatch].join("|")"##,
            )
            .expect("after gc");
        let expected = concat!(
            "http://example.com:8080|http://|http|example.com|:8080|8080|/a/b/c/d/e/f|",
            "?q=1&x=2|q=1&x=2|frag-tail-1234567890-abcdefghijklmnop|",
            "http://example.com:8080/a/b/c/d/e/f?q=1&x=2#frag-tail-1234567890-abcdefghijklmnop"
        );
        assert_eq!(before, expected);
        assert_eq!(after, expected);
    }
}
