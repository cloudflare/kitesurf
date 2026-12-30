// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::{String, ToString};
use core::cell::RefCell;

use crate::Atom;
use crate::Engine;
use crate::builtins::typed_array::view::{
    alloc_external_buffer, alloc_external_data_view, alloc_external_typed_array,
    externalize_buffer, typed_array_proto_for_kind,
};
use crate::builtins::typed_array_ops::TypedArrayKind as Kind;
use crate::collections::FxHashMap;
use crate::compiler::bytecode::{IcKind, InlineCache, PicEntry, PicTable};
use crate::compiler::{deserialize_chunk, serialize_chunk, verify_chunk};
use crate::eval_fresh;
use crate::host::{HostHandle, HostHooks};
use crate::realm::Realm;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};
use crate::vm::Vm;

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

struct TestBufferHost {
    buffers: RefCell<FxHashMap<u32, (u32, bool)>>,
    views: RefCell<FxHashMap<u32, Option<(u32, u32)>>>,
}

impl TestBufferHost {
    fn new() -> Self {
        Self {
            buffers: RefCell::new(FxHashMap::default()),
            views: RefCell::new(FxHashMap::default()),
        }
    }

    fn set_buffer(&self, raw: u32, len: u32, detached: bool) {
        self.buffers.borrow_mut().insert(raw, (len, detached));
    }

    fn set_view(&self, raw: u32, value: Option<(u32, u32)>) {
        self.views.borrow_mut().insert(raw, value);
    }
}

impl HostHooks<Vm> for TestBufferHost {
    fn host_buffer_len(&mut self, _vm: &mut Vm, h: HostHandle) -> Option<(u32, bool)> {
        self.buffers.borrow().get(&h.raw()).copied()
    }

    fn host_view_len(
        &mut self,
        _vm: &mut Vm,
        h: HostHandle,
        _is_data_view: bool,
    ) -> Option<(u32, u32)> {
        self.views.borrow().get(&h.raw()).copied().flatten()
    }
}

fn keep(vm: &mut Vm, id: ObjectId) -> ObjectId {
    vm.heap.roots.push(Value::from_object(id));
    id
}

fn bind_global(realm: &mut Realm, name: &str, value: Value) {
    let atom = realm.vm.intern(name);
    realm.vm.declare_global(atom, value, true);
}

fn global_value(vm: &mut Vm, name: &str) -> Value {
    let atom = vm.intern(name);
    vm.global_binding(atom).expect(name).value
}

fn eval_text(realm: &mut Realm, host: &mut TestBufferHost, src: &str) -> String {
    let value = realm
        .eval_value(src, host)
        .unwrap_or_else(|error| panic!("{src}: {error}"));
    if let Some(int) = value.as_i32() {
        return int.to_string();
    }
    if value.is_f64() {
        return crate::builtins::number_ops::number_to_string(value.as_f64_unchecked(), 10);
    }
    let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, host, value)
        .unwrap_or_else(|error| panic!("{src}: {error}"));
    let Some(id) = text.as_string() else {
        return String::new();
    };
    realm.vm.heap.strings.to_rust_string_lossy(id)
}

#[test]
fn warm_local_buffer_ic_tracks_resize_and_detach() {
    let source = r#"
        (() => {
          const len = (x) => x.length;
          const bl = (x) => x.byteLength;
          const bo = (x) => x.byteOffset;
          const polyLen = (x) => x.length;
          const polyBl = (x) => x.byteLength;
          const polyBo = (x) => x.byteOffset;
          const pObj = { length: 9, byteLength: 9, byteOffset: 9 };
          const arr = [1, 2];
          const baseTa = new Uint8Array(4);
          const baseDv = new DataView(new ArrayBuffer(4));
          const baseAb = new ArrayBuffer(4);
          for (let i = 0; i < 3; i++) {
            len(baseTa); bl(baseTa); bo(baseTa);
            len(baseDv); bl(baseDv); bo(baseDv);
            len(baseAb); bl(baseAb); bo(baseAb);
            polyLen(pObj); polyBl(pObj); polyBo(pObj);
            polyLen(arr); polyBl(arr); polyBo(arr);
            polyLen(baseTa); polyBl(baseTa); polyBo(baseTa);
            polyLen(baseDv); polyBl(baseDv); polyBo(baseDv);
            polyLen(baseAb); polyBl(baseAb); polyBo(baseAb);
          }
          const safe = (fn, x) => {
            try { return String(fn(x)); } catch (e) { return e.name; }
          };
          const triM = (x) => len(x) + ',' + bl(x) + ',' + bo(x);
          const triP = (x) => polyLen(x) + ',' + polyBl(x) + ',' + polyBo(x);
          const pairM = (x) => safe(bl, x) + ',' + safe(bo, x);
          const pairP = (x) => safe(polyBl, x) + ',' + safe(polyBo, x);
          const out = [];
          const rb = new ArrayBuffer(8, { maxByteLength: 16 });
          const tf = new Uint8Array(rb, 4, 4);
          const tt = new Uint8Array(rb, 4);
          const df = new DataView(rb, 4, 4);
          const dt = new DataView(rb, 4);
          const snap = () => [
            triM(tf), triM(tt), pairM(df), pairM(dt), String(rb.byteLength),
            triP(tf), triP(tt), pairP(df), pairP(dt),
          ].join(';');
          out.push(snap());
          rb.resize(4);
          out.push(snap());
          rb.resize(2);
          out.push(snap());
          rb.resize(16);
          out.push(snap());
          const detached = (mode) => {
            const b = new ArrayBuffer(8, { maxByteLength: 16 });
            const ta = new Uint8Array(b, 4, 4);
            const dv = new DataView(b, 4, 4);
            triM(ta); pairM(dv); triP(ta); pairP(dv);
            b[mode]();
            return [triM(ta), pairM(dv), triP(ta), pairP(dv), String(b.byteLength)]
              .join(';');
          };
          out.push(detached('transfer'));
          out.push(detached('transferToFixedLength'));
          return out.join('\n');
        })()
    "#;
    let expected = [
        "4,4,4;4,4,4;4,4;4,4;8;4,4,4;4,4,4;4,4;4,4",
        "0,0,0;0,0,4;TypeError,TypeError;0,4;4;0,0,0;0,0,4;TypeError,TypeError;0,4",
        "0,0,0;0,0,0;TypeError,TypeError;TypeError,TypeError;2;0,0,0;0,0,0;\
         TypeError,TypeError;TypeError,TypeError",
        "4,4,4;12,12,4;4,4;12,4;16;4,4,4;12,12,4;4,4;12,4",
        "0,0,0;TypeError,TypeError;0,0,0;TypeError,TypeError;0",
        "0,0,0;TypeError,TypeError;0,0,0;TypeError,TypeError;0",
    ];
    let mut realm = Realm::new().expect("realm");
    let mut host = TestBufferHost::new();
    let text = eval_text(&mut realm, &mut host, source);
    assert_eq!(text, expected.join("\n"));
}

#[test]
fn warm_external_buffer_ic_tracks_host_resize_and_detach() {
    let mut realm = Realm::new().expect("realm");
    let mut host = TestBufferHost::new();
    host.set_buffer(1, 8, false);
    let ab_proto = realm.vm.intrinsics.array_buffer_proto.expect("ab proto");
    let ta_proto =
        typed_array_proto_for_kind(&mut realm.vm, &mut host, Kind::Uint8).expect("ta proto");
    let dv_proto = realm.vm.intrinsics.data_view_proto.expect("dv proto");
    let ext_rb = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(1),
        8,
        16,
        true,
        false,
        false,
        Some(ab_proto),
    );
    keep(&mut realm.vm, ext_rb);
    let vtf = alloc_external_typed_array(
        &mut realm.vm,
        ext_rb,
        Kind::Uint8.code(),
        4,
        4,
        Some(ta_proto),
        HostHandle::new(10),
        false,
    );
    keep(&mut realm.vm, vtf);
    let vtt = alloc_external_typed_array(
        &mut realm.vm,
        ext_rb,
        Kind::Uint8.code(),
        4,
        4,
        Some(ta_proto),
        HostHandle::new(11),
        true,
    );
    keep(&mut realm.vm, vtt);
    let vdf = alloc_external_data_view(
        &mut realm.vm,
        ext_rb,
        4,
        4,
        Some(dv_proto),
        HostHandle::new(12),
    );
    keep(&mut realm.vm, vdf);
    let vdt = alloc_external_typed_array(
        &mut realm.vm,
        ext_rb,
        u8::MAX,
        4,
        4,
        Some(dv_proto),
        HostHandle::new(13),
        true,
    );
    keep(&mut realm.vm, vdt);
    host.set_view(10, Some((4, 4)));
    host.set_view(11, Some((4, 4)));
    host.set_view(12, Some((4, 4)));
    host.set_view(13, Some((4, 4)));
    bind_global(&mut realm, "extRb", Value::from_object(ext_rb));
    bind_global(&mut realm, "vtf", Value::from_object(vtf));
    bind_global(&mut realm, "vtt", Value::from_object(vtt));
    bind_global(&mut realm, "vdf", Value::from_object(vdf));
    bind_global(&mut realm, "vdt", Value::from_object(vdt));
    for (name, expr) in [
        ("wtf", "new Uint8Array(extRb, 4, 4)"),
        ("wtt", "new Uint8Array(extRb, 4)"),
        ("wdf", "new DataView(extRb, 4, 4)"),
        ("wdt", "new DataView(extRb, 4)"),
    ] {
        let value = realm.eval_value(expr, &mut host).expect(expr);
        bind_global(&mut realm, name, value);
    }
    let setup = r#"
        (() => {
          const len = (x) => x.length;
          const bl = (x) => x.byteLength;
          const bo = (x) => x.byteOffset;
          const polyLen = (x) => x.length;
          const polyBl = (x) => x.byteLength;
          const polyBo = (x) => x.byteOffset;
          const localTa = new Uint8Array(6);
          const obj = { length: 1, byteLength: 1, byteOffset: 1 };
          const arr = [1, 2];
          for (let i = 0; i < 3; i++) {
            len(localTa); bl(localTa); bo(localTa);
            polyLen(localTa); polyBl(localTa); polyBo(localTa);
            polyLen(obj); polyBl(obj); polyBo(obj);
            polyLen(arr); polyBl(arr); polyBo(arr);
          }
          const safe = (fn, x) => {
            try { return String(fn(x)); } catch (e) { return e.name; }
          };
          const triM = (x) => len(x) + ',' + bl(x) + ',' + bo(x);
          const triP = (x) => polyLen(x) + ',' + polyBl(x) + ',' + polyBo(x);
          const pairM = (x) => safe(bl, x) + ',' + safe(bo, x);
          const pairP = (x) => safe(polyBl, x) + ',' + safe(polyBo, x);
          globalThis.snapM = () => [
            triM(vtf), triM(vtt), pairM(vdf), pairM(vdt),
            triM(wtf), triM(wtt), pairM(wdf), pairM(wdt),
            String(extRb.byteLength),
          ].join('|');
          globalThis.snapP = () => [
            triP(vtf), triP(vtt), pairP(vdf), pairP(vdt),
            triP(wtf), triP(wtt), pairP(wdf), pairP(wdt),
            String(extRb.byteLength),
          ].join('|');
          return [snapM(), snapP()].join('\n');
        })()
    "#;
    let initial = "4,4,4|4,4,4|4,4|4,4|4,4,4|4,4,4|4,4|4,4|8";
    assert_eq!(
        eval_text(&mut realm, &mut host, setup),
        [initial, initial].join("\n")
    );
    let shrink4 = "0,0,0|0,0,4|TypeError,TypeError|0,4|\
        0,0,0|0,0,4|TypeError,TypeError|0,4|4";
    host.set_buffer(1, 4, false);
    host.set_view(10, Some((0, 0)));
    host.set_view(11, Some((0, 4)));
    host.set_view(12, None);
    host.set_view(13, Some((0, 4)));
    assert_eq!(
        eval_text(&mut realm, &mut host, "[snapM(), snapP()].join('\\n')"),
        [shrink4, shrink4].join("\n")
    );
    let shrink2 = "0,0,0|0,0,0|TypeError,TypeError|TypeError,TypeError|\
        0,0,0|0,0,0|TypeError,TypeError|TypeError,TypeError|2";
    host.set_buffer(1, 2, false);
    host.set_view(10, Some((0, 0)));
    host.set_view(11, Some((0, 0)));
    host.set_view(12, None);
    host.set_view(13, None);
    assert_eq!(
        eval_text(&mut realm, &mut host, "[snapM(), snapP()].join('\\n')"),
        [shrink2, shrink2].join("\n")
    );
    let grow16 = "4,4,4|12,12,4|4,4|12,4|\
        4,4,4|12,12,4|4,4|12,4|16";
    host.set_buffer(1, 16, false);
    host.set_view(10, Some((4, 4)));
    host.set_view(11, Some((12, 4)));
    host.set_view(12, Some((4, 4)));
    host.set_view(13, Some((12, 4)));
    assert_eq!(
        eval_text(&mut realm, &mut host, "[snapM(), snapP()].join('\\n')"),
        [grow16, grow16].join("\n")
    );
    let detach = "0,0,0|0,0,0|TypeError,TypeError|TypeError,TypeError|\
        0,0,0|0,0,0|TypeError,TypeError|TypeError,TypeError|0";
    host.set_buffer(1, 0, true);
    host.set_view(10, Some((0, 0)));
    host.set_view(11, Some((0, 0)));
    host.set_view(12, None);
    host.set_view(13, None);
    assert_eq!(
        eval_text(&mut realm, &mut host, "[snapM(), snapP()].join('\\n')"),
        [detach, detach].join("\n")
    );
}

#[test]
fn warm_local_typed_length_stays_fast_after_external_mix_and_externalize() {
    let mut realm = Realm::new().expect("realm");
    let mut host = TestBufferHost::new();
    host.set_buffer(1, 8, false);
    host.set_view(20, Some((8, 0)));
    let ab_proto = realm.vm.intrinsics.array_buffer_proto.expect("ab proto");
    let ta_proto =
        typed_array_proto_for_kind(&mut realm.vm, &mut host, Kind::Uint8).expect("ta proto");
    let ext_buf = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(1),
        8,
        16,
        true,
        false,
        false,
        Some(ab_proto),
    );
    keep(&mut realm.vm, ext_buf);
    let ext_ta = alloc_external_typed_array(
        &mut realm.vm,
        ext_buf,
        Kind::Uint8.code(),
        0,
        8,
        Some(ta_proto),
        HostHandle::new(20),
        true,
    );
    keep(&mut realm.vm, ext_ta);
    bind_global(&mut realm, "extTa", Value::from_object(ext_ta));
    let setup = r#"
        (() => {
          const getLen = (x) => x.length;
          globalThis.getLen = getLen;
          globalThis.localTa = new Uint8Array(10);
          globalThis.toExtBuf = new ArrayBuffer(8);
          globalThis.toExt = new Uint8Array(toExtBuf);
          const out = [];
          for (let i = 0; i < 3; i++) {
            out.push(getLen(localTa), getLen(toExt));
          }
          return out.join(',');
        })()
    "#;
    assert_eq!(eval_text(&mut realm, &mut host, setup), "10,8,10,8,10,8");
    assert_eq!(eval_text(&mut realm, &mut host, "getLen(extTa)"), "8");
    assert_eq!(eval_text(&mut realm, &mut host, "getLen(extTa)"), "8");
    let to_ext_buf = global_value(&mut realm.vm, "toExtBuf")
        .as_object()
        .expect("toExtBuf");
    host.set_buffer(2, 8, false);
    externalize_buffer(&mut realm.vm, to_ext_buf, HostHandle::new(2), 8);
    host.set_buffer(2, 4, false);
    host.set_buffer(1, 4, false);
    host.set_view(20, Some((4, 0)));
    assert_eq!(eval_text(&mut realm, &mut host, "getLen(toExt)"), "0");
    assert_eq!(eval_text(&mut realm, &mut host, "getLen(extTa)"), "4");
    host.set_buffer(2, 0, true);
    host.set_buffer(1, 0, true);
    host.set_view(20, Some((0, 0)));
    assert_eq!(eval_text(&mut realm, &mut host, "getLen(toExt)"), "0");
    assert_eq!(eval_text(&mut realm, &mut host, "getLen(extTa)"), "0");
    if !cfg!(feature = "gc_zeal") {
        let before = crate::counters::total(crate::counters::Event::ReadMiss);
        let result = eval_text(
            &mut realm,
            &mut host,
            "let s = 0; for (let i = 0; i < 40; i++) s += getLen(localTa); s",
        );
        assert_eq!(result, "400");
        let misses = crate::counters::total(crate::counters::Event::ReadMiss) - before;
        assert_eq!(misses, 0);
    }
}

#[test]
fn dictionary_array_length_tracks_index_and_method_mutations() {
    let source = r#"
        (() => {
          const mk = () => {
            const a = [1, 2, 3];
            for (let i = 0; i < 70; i++) a['k' + i] = i;
            a.length = 6;
            return a;
          };
          const lens = (a) => [a.length, a['length'], Reflect.get(a, 'length'),
            Object.getOwnPropertyDescriptor(a, 'length').value].join(',');
          const out = [];
          let a = mk();
          a[10] = 9;
          out.push(lens(a));
          a.length = a.length - 1;
          out.push(lens(a), 10 in a, a[10]);
          a = mk(); a.push(9); out.push(lens(a));
          a = mk(); a.unshift(9); out.push(lens(a));
          a = mk(); a.splice(1, 1, 7, 8, 9); out.push(lens(a));
          a = mk(); a[10] = 9; out.push(a.pop(), a.shift(), lens(a));
          a = mk(); Object.defineProperty(a, '10', { value: 9 }); out.push(lens(a));
          a = mk(); out.push(Reflect.set(a, '10', 9), lens(a));
          a = mk(); a.length = 0; out.push(lens(a));
          a.length = 20; out.push(lens(a));
          a = mk();
          Object.defineProperty(a, 'length', { writable: false });
          out.push(Object.getOwnPropertyDescriptor(a, 'length').writable);
          a[4] = 99;
          let threw = '';
          try { (function () { 'use strict'; a[10] = 9; })(); } catch (e) { threw = e.name; }
          out.push(threw, Reflect.set(a, '10', 9),
            Reflect.defineProperty(a, '10', { value: 9 }));
          threw = '';
          try { a.push(9); } catch (e) { threw = e.name; }
          out.push(threw, lens(a), 10 in a);
          a = mk();
          Object.defineProperty(a, '10', { value: 9, configurable: false });
          a.length = 2;
          out.push(lens(a), a[10]);
          a = mk();
          const c = Object.create(a);
          a[10] = 9;
          out.push(c.length);
          return out.join('|');
        })()
    "#;
    assert_eq!(
        eval(source),
        "11,11,11,11|10,10,10,10|false||7,7,7,7|7,7,7,7|8,8,8,8|9|1|9,9,9,9|\
         11,11,11,11|true|11,11,11,11|0,0,0,0|20,20,20,20|false|TypeError|false|\
         false|TypeError|6,6,6,6|false|11,11,11,11|9|11"
    );
}

#[test]
fn dictionary_array_length_ic_modes_and_large_lengths() {
    let source = r#"
        (() => {
          const out = [];
          const mkDict = () => {
            const d = {};
            for (let i = 0; i < 70; i++) d['k' + i] = i;
            return d;
          };
          const mkArray = (len) => {
            const a = [1, 2, 3];
            for (let i = 0; i < 70; i++) a['k' + i] = i;
            a.length = len;
            return a;
          };
          const getMono = (o) => o.length;
          const d = mkDict();
          d.length = 5;
          for (let i = 0; i < 8; i++) getMono(d);
          let a = mkArray(6);
          a[10] = 9;
          out.push(getMono(a), getMono(d));
          const getPoly = (o) => o.length;
          const p1 = { a: 1, length: 1 };
          const p2 = [1, 2];
          for (let i = 0; i < 8; i++) { getPoly(p1); getPoly(p2); getPoly(d); }
          out.push(getPoly(a));
          const getMega = (o) => o.length;
          const megas = [];
          for (let i = 0; i < 10; i++) {
            const o = { length: i };
            o['s' + i] = i;
            megas.push(o);
          }
          for (let i = 0; i < 4; i++) for (const o of megas) getMega(o);
          out.push(getMega(a));
          a = mkArray(2000000);
          a[10] = 9;
          out.push(a.length, a[10]);
          a = mkArray(2000000);
          Object.defineProperty(a, '10', { value: 9 });
          out.push(a.length);
          a = mkArray(2000000);
          Object.defineProperty(a, '10', {
            value: 9, writable: true, enumerable: true, configurable: true
          });
          out.push(a.length);
          a = mkArray(2000000);
          Object.defineProperty(a, 'length', { writable: false });
          out.push(a.length);
          (function () { 'use strict'; a[5] = 42; })();
          out.push(a[5]);
          let threw = '';
          try { (function () { 'use strict'; a[2000000] = 1; })(); } catch (e) { threw = e.name; }
          out.push(threw, 2000000 in a);
          a = mkArray(2000000);
          a[2000005] = 7;
          out.push(a.length);
          Object.defineProperty(a, '2000005', { value: 7, configurable: true });
          Object.defineProperty(a, 'length', { value: 5 });
          out.push(a.length, 2000005 in a);
          a = mkArray(2000000);
          a[4294967294] = 1;
          out.push(a.length);
          a[4294967295] = 2;
          out.push(a.length, a[4294967295]);
          return out.join('|');
        })()
    "#;
    assert_eq!(
        eval(source),
        "11|5|11|11|2000000|9|2000000|2000000|2000000|42|TypeError|false|\
         2000006|5|false|4294967295|4294967295|2"
    );
}
