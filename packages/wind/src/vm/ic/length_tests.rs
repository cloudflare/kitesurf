// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;

use crate::Atom;
use crate::Engine;
use crate::compiler::bytecode::{IcKind, InlineCache, PicEntry, PicTable};
use crate::compiler::{deserialize_chunk, serialize_chunk, verify_chunk};
use crate::eval_fresh;
use crate::value::{ChunkId, ShapeId};

fn eval(source: &str) -> String {
    eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn dictionary_array_length_ignores_element_store_cache() {
    let script = "var out=[]; for (var k=0;k<3;k++){ var a=[]; a.length=100000; out.push(a.length); } out.join(',')";
    assert_eq!(eval(script), "100000,100000,100000");

    let script = "var out=[]; for (var k=0;k<3;k++){ var a=[1,2]; Reflect.set(a,'length',100000); out.push(a.length); } out.join(',')";
    assert_eq!(eval(script), "100000,100000,100000");

    let script = "var out=[]; for (var k=0;k<5;k++){ out.push((function(){ var a=[]; a.length=100000; return a.length; })()); } out.join(',')";
    assert_eq!(eval(script), "100000,100000,100000,100000,100000");

    let script = "var out=[]; for (var k=0;k<5;k++){ var a = k%2 ? [1,2] : []; if (k%2) { a.length=100000; } out.push(a.length); } out.join(',')";
    assert_eq!(eval(script), "0,100000,0,100000,0");
}

#[test]
fn ordinary_array_length_control() {
    assert_eq!(
        eval(
            "var a=[1,2,3]; var out=[]; for (var k=0;k<5;k++){ out.push(a.length); } out.join(',')"
        ),
        "3,3,3,3,3"
    );
    assert_eq!(eval("var a=[1,2]; a.length=0; a.length"), "0");
}

#[test]
fn typed_length_fast_path_and_fallbacks() {
    let source = r#"
        const len = (x) => x.length;
        const u8 = new Uint8Array(5);
        const i32 = new Int32Array(3);
        const sub = u8.subarray(2);
        const b = new ArrayBuffer(8);
        const det = new Uint8Array(b);
        const rb = new ArrayBuffer(8, { maxByteLength: 16 });
        const res = new Uint8Array(rb);
        const dv = new DataView(new ArrayBuffer(8));
        const ov = Object.setPrototypeOf(new Uint8Array(4), { length: 7 });
        const own = new Uint8Array(4);
        Object.defineProperty(own, 'length', { value: 99 });
        function fn(a, b) {}
        const out = [];
        for (let i = 0; i < 3; i++) out.push(len(u8));
        out.push(len(i32), len(sub), len(det));
        b.transfer();
        out.push(len(det));
        rb.resize(3);
        out.push(len(res), String(len(dv)), len(ov), len(own), len(fn));
        out.join(',')
    "#;
    assert_eq!(eval(source), "5,5,5,3,3,8,0,3,undefined,7,99,2");
}

#[test]
fn typed_length_invalidates_on_prototype_mutation() {
    let source = r#"
        const len = (x) => x.length;
        const a = new Uint8Array(6);
        const out = [len(a), len(a)];
        Object.defineProperty(Uint8Array.prototype, 'length', {
            value: 77,
            configurable: true,
        });
        out.push(len(a), len(a));
        out.join(',')
    "#;
    assert_eq!(eval(source), "6,6,77,77");
}

#[test]
fn typed_length_and_dv_byte_length_do_not_cross() {
    let source = r#"
        const getLen = (x) => x.length;
        const getBL = (x) => x.byteLength;
        const u8 = new Uint8Array(5);
        const dv = new DataView(new ArrayBuffer(12));
        const out = [getLen(u8), getLen(u8), String(getLen(dv))];
        const dvAsTa = Object.setPrototypeOf(
            new DataView(new ArrayBuffer(12)), Uint8Array.prototype
        );
        try { getLen(dvAsTa); out.push('ok'); } catch (e) { out.push(e.name); }
        out.push(getBL(dv), getBL(dv), getBL(u8));
        const taAsDv = Object.setPrototypeOf(new Uint8Array(5), DataView.prototype);
        try { getBL(taAsDv); out.push('ok'); } catch (e) { out.push(e.name); }
        out.join(',')
    "#;
    assert_eq!(eval(source), "5,5,undefined,TypeError,12,12,5,TypeError");
}

#[test]
fn pic_entries_zero_through_eight_overflow_and_mixed_kinds() {
    let source = r#"
        const read = (o) => o.v;
        const write = (o, x) => { o.v = x; };
        const makeWide = (tag, v) => {
          const o = {};
          o['k' + tag] = 1;
          o.p0 = 0; o.p1 = 1; o.p2 = 2; o.p3 = 3;
          o.p4 = 4; o.p5 = 5; o.p6 = 6; o.p7 = 7; o.p8 = 8;
          o.v = v;
          return o;
        };
        const objs = [];
        for (let i = 0; i < 8; i++) objs.push(makeWide(i, i * 10));
        const sum1 = objs.map((o) => read(o)).reduce((a, b) => a + b, 0);
        for (let i = 0; i < 8; i++) write(objs[i], i * 10 + 1);
        const sum2 = objs.map((o) => read(o)).reduce((a, b) => a + b, 0);
        const ninth = makeWide(8, 80);
        const m9 = read(ninth);
        write(ninth, 81);
        const mixedRead = (o) => o.x;
        const p = { x: 42 };
        const dict = { x: 7, a: 1 }; delete dict.a;
        const arr = [1, 2, 3]; arr.x = 9;
        const mixed = [{ x: 1 }, { a: 0, x: 2 }, Object.create(p), dict, arr];
        const m1 = mixed.map((o) => mixedRead(o)).join(',');
        const m2 = mixed.map((o) => mixedRead(o)).join(',');
        [sum1, sum2, m9, read(ninth), read(objs[0]), m1, m2].join('|')
    "#;
    assert_eq!(eval(source), "280|288|80|81|1|1,2,42,7,9|1,2,42,7,9");
}

#[test]
fn packed_ic_and_pic_swap_and_verify() {
    assert_eq!(core::mem::size_of::<PicTable>(), 96);
    assert_eq!(core::mem::size_of::<InlineCache>(), 16);
    let mut ic = InlineCache::with_fields(
        Atom(7),
        ShapeId(3),
        0x1234_5678,
        InlineCache::pack_aux(IcKind::OwnInline, 2),
    );
    assert_eq!(ic.shape, ShapeId(3));
    assert_eq!(ic.slot_or_pic(), 0x1234_5678);
    assert_eq!(ic.aux(), InlineCache::pack_aux(IcKind::OwnInline, 2));
    assert_eq!(ic.kind(), IcKind::OwnInline);
    assert_eq!(ic.aux_meta(), 2);
    ic.set_slot_or_pic(9);
    assert_eq!(ic.slot_or_pic(), 9);
    assert_eq!(ic.aux(), InlineCache::pack_aux(IcKind::OwnInline, 2));
    ic.set_aux(InlineCache::pack_aux(IcKind::ProtoConst, 5));
    assert_eq!(ic.aux(), InlineCache::pack_aux(IcKind::ProtoConst, 5));
    assert_eq!(ic.slot_or_pic(), 9);
    ic.set_slot_aux(11, 13);
    assert_eq!(ic.slot_or_pic(), 11);
    assert_eq!(ic.aux(), 13);

    let empty = PicTable::default();
    assert_eq!(empty.len(), 0);
    let mut two = PicTable::default();
    two.set_entry(
        0,
        PicEntry::new(
            ShapeId::EMPTY,
            0,
            InlineCache::pack_aux(IcKind::TypedLength, 0),
        ),
    );
    two.set_entry(
        1,
        PicEntry::new(ShapeId(4), 2, InlineCache::pack_aux(IcKind::OwnInline, 1)),
    );
    assert_eq!(two.len(), 2);
    let first = two.entry(0);
    assert!(!first.is_empty());
    assert_eq!(first.shape(), ShapeId::EMPTY);
    assert_eq!(first.aux(), InlineCache::pack_aux(IcKind::TypedLength, 0));
    let mut full = PicTable::default();
    for index in 0..8 {
        full.set_entry(
            index,
            PicEntry::new(
                ShapeId(index as u32 + 1),
                index as u32,
                InlineCache::pack_aux(IcKind::OwnInline, 1),
            ),
        );
    }
    assert_eq!(full.len(), 8);

    let mut engine = Engine::new().expect("engine");
    let source = "const f = (o) => o.a; f({a:1}); f({b:1,a:2}); f({c:1,a:3});";
    engine.eval_script(source).expect("eval");
    let mut found = None;
    {
        let vm = &engine.realm().vm;
        for index in 0..vm.chunks.len() {
            let id = ChunkId::from_index(index);
            let Some(chunk) = vm.chunks.get(id).and_then(|chunk| chunk.as_resident()) else {
                continue;
            };
            if chunk.pics.iter().any(|pic| pic.len() == 3) {
                found = Some(chunk.clone());
                break;
            }
        }
    }
    let body = found.expect("polymorphic chunk");
    let bytes = serialize_chunk(&body);
    let decoded = deserialize_chunk(&bytes).expect("deserialize");
    verify_chunk(&decoded).expect("decoded verifies");
    assert_eq!(decoded.ics.len(), body.ics.len());
    for (before, after) in body.ics.iter().zip(decoded.ics.iter()) {
        assert_eq!(
            (before.atom, before.shape, before.slot_aux),
            (after.atom, after.shape, after.slot_aux)
        );
    }
    assert_eq!(decoded.pics.len(), body.pics.len());
    for (before, after) in body.pics.iter().zip(decoded.pics.iter()) {
        assert_eq!(before.len(), after.len());
        for index in 0..8 {
            let (left, right) = (before.entry(index), after.entry(index));
            assert_eq!(
                (left.shape_aux, left.slot_or_target),
                (right.shape_aux, right.slot_or_target)
            );
        }
    }
    let pic = decoded
        .pics
        .iter()
        .find(|pic| pic.len() == 3)
        .expect("3-entry pic");
    assert!(
        pic.shape_aux[3..]
            .iter()
            .all(|&shape_aux| shape_aux == PicEntry::EMPTY_SHAPE_AUX)
    );

    let mut bad = decoded.clone();
    let table = bad
        .pics
        .iter_mut()
        .find(|pic| pic.len() == 3)
        .expect("3-entry pic");
    assert_eq!(table.shape_aux[3], PicEntry::EMPTY_SHAPE_AUX);
    table.set_entry(
        4,
        PicEntry::new(ShapeId(5), 1, InlineCache::pack_aux(IcKind::OwnInline, 1)),
    );
    assert!(verify_chunk(&bad).is_err());
}

#[test]
fn string_length_on_own_and_polymorphic_sites() {
    let source = r#"
        (() => {
          function lenOf(x) { return x.length; }
          const tok = { type: "kw", length: 5 };
          const big = { a:1,b:2,c:3,d:4,e:5,f:6,g:7,h:8,i:9,length:11 };
          const out = [];
          out.push(lenOf(tok), lenOf("hello!"), lenOf(tok), lenOf(""), lenOf({}),
            lenOf(big), lenOf("abc"));
          function lenStrFirst(x) { return x.length; }
          out.push(lenStrFirst("hi"), lenStrFirst(tok), lenStrFirst("world"),
            lenStrFirst([1, 2, 3]), lenStrFirst({}));
          let callErr = "";
          try { "abc".length(); } catch (e) { callErr = e.name; }
          out.push(lenOf(new String("boxed")), callErr);
          return out.join(",");
        })()
    "#;
    assert_eq!(eval(source), "5,6,5,0,,11,3,2,5,5,3,,5,TypeError");
    if !cfg!(feature = "gc_zeal") {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "function len(x) { return x.length; } const tok = { length: 5 }; \
                 len(tok); len('ab'); 0",
            )
            .expect("warm");
        let before = crate::counters::total(crate::counters::Event::ReadMiss);
        let result = engine
            .eval_script(
                "let s = 0; for (let i = 0; i < 40; i++) \
                 s += len(i & 1 ? 'abcd' : tok); s",
            )
            .expect("alternate");
        assert_eq!(result, "180");
        let misses = crate::counters::total(crate::counters::Event::ReadMiss) - before;
        assert_eq!(misses, 0);
    }
}
