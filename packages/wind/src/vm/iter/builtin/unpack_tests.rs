// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::atom::AtomTable;
use crate::builtins::typed_array::view::{
    alloc_external_buffer, alloc_external_typed_array, typed_array_proto_for_kind,
};
use crate::builtins::typed_array_ops::TypedArrayKind;
use crate::compiler::bytecode::{ChunkArena, ExtOp, ITER_STEP_SKIP_DONE, Opcode, decode_a, decode_op};
use crate::compiler::{compile_script, instruction_words};
use crate::heap::Heap;
use crate::host::{HostHandle, HostHooks};
use crate::parser::{EvalRules, parse_direct_eval, parse_script};
use crate::realm::Realm;
use crate::value::{ChunkId, Value};
use crate::vm::Vm;
use crate::vm::eval_scope::EvalScope;

#[test]
fn unpack_array_and_iter_step_cover_dense_holes_and_fallbacks() {
    let source = r#"(() => {
      const out = [];
      { const [a, b] = [1, 2]; out.push(`${a},${b}`); }
      { const [a, b, c, d] = [10, 20, 30, 40]; out.push(`${a},${b},${c},${d}`); }
      { const [a, b] = [1.5, 2.5]; out.push(`${a},${b}`); }
      { const [a, b] = ["x", { k: 3 }]; out.push(`${a},${b.k}`); }
      { const [a, b] = ["only"]; out.push(`${a},${b}`); }
      { const [a, b] = []; out.push(`${a},${b}`); }
      { const [a, b] = [9]; out.push(`${a},${b}`); }
      { let x = [4, 5], y = 0; [x, y] = [y, x]; out.push(`${x},${y[0]}:${y[1]}`); }
      { const src = [7, 8]; const [a, b] = src; out.push(`${a},${b}`); }
      Array.prototype[0] = 77;
      Array.prototype[1] = 88;
      try {
        const h1 = new Array(2);
        const [a1, b1] = h1;
        const h2 = [1, , 3];
        const [a2, b2] = h2;
        const sp = [];
        sp[5000] = 1;
        const [a3, b3] = sp;
        const short = [5];
        const [a4, b4] = short;
        const g = [];
        g.length = 2;
        const [p, q] = g;
        const zero = [1, 2];
        zero.length = 0;
        const [z1, z2] = zero;
        const popped = [3, 4];
        popped.pop();
        popped.pop();
        const [r1, r2] = popped;
        out.push(`${a1},${b1};${a2},${b2};${a3},${b3};${a4},${b4};` +
          `${p},${q};${z1},${z2};${r1},${r2}`);
      } finally {
        delete Array.prototype[0];
        delete Array.prototype[1];
      }
      { const [a, b] = new Set([3, 4, 5]); out.push(`${a},${b}`); }
      { const [a, b] = "hi!"; out.push(`${a},${b}`); }
      {
        const m = new Map([["k", 1], ["m", 2]]);
        const res = [];
        for (const [k, v] of m) res.push(`${k}=${v}`);
        out.push(res.join(","));
      }
      {
        const m = new Map([["p", 10], ["q", 20]]);
        const res = [];
        for (const [k, v] of m.entries()) res.push(`${k}=${v}`);
        out.push(res.join(","));
      }
      {
        const arr = [1, 2, 3];
        let log = [];
        for (const v of arr) {
          log.push(v);
          if (v === 1) arr.push(4);
          if (v === 2) arr.pop();
        }
        out.push(log.join(",") + ":" + arr.length);
      }
      return out.join("|");
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).expect("unpack"),
        concat!(
            "1,2|10,20,30,40|1.5,2.5|x,3|only,undefined|undefined,undefined|",
            "9,undefined|0,4:5|7,8|77,88;1,88;77,88;5,undefined;77,88;",
            "undefined,undefined;undefined,undefined|3,4|h,i|k=1,m=2|",
            "p=10,q=20|1,2,3:3"
        )
    );
}

#[test]
fn unpack_array_and_step_pair_respect_prototype_and_map_mutations() {
    let source = r#"(() => {
      const out = [];
      let closed = 0;
      const proto = Object.getPrototypeOf([][Symbol.iterator]());
      const fn = (a) => { const [x, y] = a; return `${x},${y}`; };
      out.push(fn([1, 2]));
      proto.return = function() { closed++; return { done: true }; };
      try {
        out.push(fn([3, 4]));
        out.push(fn([5]));
        out.push(String(closed));
      } finally {
        delete proto.return;
      }
      const m = new Map([["a", 1], ["b", 2], ["c", 3]]);
      const seen = [];
      for (const [k, v] of m) {
        seen.push(`${k}=${v}`);
        if (k === "a") { m.delete("b"); m.set("d", 4); }
      }
      out.push(seen.join(","));
      const m2 = new Map([["x", 9]]);
      const origIter = Array.prototype[Symbol.iterator];
      Array.prototype[Symbol.iterator] = function*() {
        yield this[1];
        yield this[0];
      };
      try {
        const swapped = [];
        for (const [k, v] of m2) swapped.push(`${k}:${v}`);
        out.push(swapped.join(","));
      } finally {
        Array.prototype[Symbol.iterator] = origIter;
      }
      return out.join("|");
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).expect("prototype and map"),
        "1,2|3,4|5,undefined|1|a=1,c=3,d=4|9:x"
    );
}

#[test]
fn for_of_sets_skip_done_flag_and_destructuring_emits_unpack_array() {
    let source = "function f(a) { let s = 0; for (const v of a) s += v; \
        const [x, y] = a; return s + x + y; }";
    let mut atoms = AtomTable::new();
    let program = parse_script(source, &mut atoms, false).expect("parse");
    let mut heap = Heap::new();
    let mut chunks = ChunkArena::new();
    compile_script(&program, &mut heap, &mut atoms, &mut chunks, false).expect("compile");
    let f = (1..=chunks.len() as u32)
        .filter_map(core::num::NonZeroU32::new)
        .filter_map(|raw| chunks.get(ChunkId::new(raw))?.as_resident())
        .find(|body| atoms.resolve(body.name) == Some("f"))
        .expect("f chunk");
    let (mut skip_done, mut unpack_two) = (false, false);
    let mut pc = 0;
    while let Some(&word) = f.code.get(pc) {
        if decode_op(word) == Opcode::Ext {
            let op = decode_a(word);
            let payload = f.code.get(pc + 1).copied().expect("ext payload");
            if op == ExtOp::IterStep as u8 && (payload & ITER_STEP_SKIP_DONE) != 0 {
                skip_done = true;
            }
            if op == ExtOp::UnpackArray as u8 && ((payload >> 24) & 0xFF) as u8 == 2 {
                unpack_two = true;
            }
        }
        pc += instruction_words(word);
    }
    assert!(skip_done, "for-of should set ITER_STEP_SKIP_DONE");
    assert!(
        unpack_two,
        "destructuring should emit UnpackArray of count 2"
    );
}

#[test]
fn unpack_array_slow_path_matches_iterator_protocol_and_emits_compact_code() {
    let source = r#"(() => {
      const out = [];
      let closed = 0;
      const throwing = {
        [Symbol.iterator]() { return this; },
        i: 0,
        next() {
          this.i++;
          if (this.i === 2) throw "e2";
          return { value: this.i, done: false };
        },
        return() { closed++; return { done: true }; }
      };
      try { const [a, b, c] = throwing; } catch (e) { out.push(e + ":" + closed); }
      const badReturn = {
        [Symbol.iterator]() { return this; },
        next() { return { value: 1, done: false }; },
        return() { return 42; }
      };
      try { const [a] = badReturn; } catch (e) { out.push(e.name); }
      const badMethod = {
        [Symbol.iterator]() { return this; },
        next() { return { value: 1, done: false }; },
        return: 7
      };
      try { const [a] = badMethod; } catch (e) { out.push(e.name); }
      let calls = 0;
      const short = {
        [Symbol.iterator]() { return this; },
        next() {
          calls++;
          if (calls === 1) return { value: 5, done: false };
          return { done: true };
        },
        return() { closed++; return { done: true }; }
      };
      const [a, b, c] = short;
      out.push([a, b, c, calls, closed].join(","));
      try { const [a] = null; } catch (e) { out.push(e.name); }
      try { const [a] = 42; } catch (e) { out.push(e.name); }
      return out.join("|");
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).expect("unpack slow path"),
        "e2:0|TypeError|TypeError|5,,,2,0|TypeError|TypeError"
    );

    let compact = "function g(a) { const [x, y] = a; return x + y; }";
    let mut atoms = AtomTable::new();
    let program = parse_script(compact, &mut atoms, false).expect("parse");
    let mut heap = Heap::new();
    let mut chunks = ChunkArena::new();
    compile_script(&program, &mut heap, &mut atoms, &mut chunks, false).expect("compile");
    let g = (1..=chunks.len() as u32)
        .filter_map(core::num::NonZeroU32::new)
        .filter_map(|raw| chunks.get(ChunkId::new(raw))?.as_resident())
        .find(|body| atoms.resolve(body.name) == Some("g"))
        .expect("g chunk");
    let mut delta = None;
    let mut pc = 0;
    while let Some(&word) = g.code.get(pc) {
        if decode_op(word) == Opcode::Ext {
            let op = decode_a(word);
            let payload = g.code.get(pc + 1).copied().expect("ext payload");
            if op == ExtOp::UnpackArray as u8 {
                delta = Some(payload & 0x00FF_FFFF);
            }
        }
        pc += instruction_words(word);
    }
    let delta = delta.expect("g should emit UnpackArray");
    assert_ne!(delta, 0, "general function needs the inline fallback");

    let eval_source = "(({ a, b: [c] = [1] }) => c)({ a: 1 })";
    let mut atoms = AtomTable::new();
    let mut program = parse_direct_eval(eval_source, &mut atoms, false, EvalRules::default())
        .expect("parse eval");
    let mut heap = Heap::new();
    let mut chunks = ChunkArena::new();
    let scope = EvalScope {
        script: true,
        ..Default::default()
    };
    program
        .compile_direct_eval(&mut heap, &mut atoms, &mut chunks, &scope, false, None)
        .map_err(crate::parser::PError::into_inner)
        .expect("compile eval");
    let mut eval_unpack = None;
    for raw in 1..=chunks.len() as u32 {
        let Some(body) = core::num::NonZeroU32::new(raw)
            .and_then(|raw| chunks.get(ChunkId::new(raw)))
            .and_then(|chunk| chunk.as_resident())
        else {
            continue;
        };
        let mut pc = 0;
        while let Some(&word) = body.code.get(pc) {
            if decode_op(word) == Opcode::Ext {
                let op = decode_a(word);
                let payload = body.code.get(pc + 1).copied().expect("ext payload");
                if op == ExtOp::UnpackArray as u8 {
                    eval_unpack = Some((payload & 0x00FF_FFFF, body));
                }
            }
            pc += instruction_words(word);
        }
    }
    let (delta, body) = eval_unpack.expect("eval arrow should emit UnpackArray");
    assert_eq!(delta, 0, "one-shot eval destructuring stays self-contained");
    assert!(body.handlers().is_empty());
    assert!(
        body.code.len() <= 20,
        "eval code has {} words",
        body.code.len()
    );
}

#[test]
fn unpack_array_builtin_covers_collections_iterators_subclasses_and_deep_recursion() {
    let depth = if cfg!(feature = "gc_zeal") { 120 } else { 1500 };
    let source = r#"(() => {
      const depth = __DEPTH__;
      const out = [];
      {
        const [a, b] = new Set([10, 20, 30]);
        out.push(`${a},${b}`);
      }
      const map = new Map([["k", 7], ["m", 8]]);
      {
        const [[k, v]] = map;
        out.push(`${k}=${v}`);
      }
      {
        const [a, b] = map.keys();
        out.push(`${a},${b}`);
      }
      {
        const [a, b] = map.values();
        out.push(`${a},${b}`);
      }
      {
        const [a, b] = new Int32Array([3, 4, 5]);
        out.push(`${a},${b}`);
      }
      {
        const [a, b] = new BigInt64Array([1n, -2n]);
        out.push(`${a},${b}`);
      }
      {
        const buffer = new ArrayBuffer(2);
        const view = new Uint8Array(buffer);
        buffer.transfer();
        try {
          const [a] = view;
          out.push("no");
        } catch (e) {
          out.push(e.name);
        }
      }
      {
        const [a, b, c] = "a\uD83D\uDE00b";
        out.push(`${a},${b.codePointAt(0)},${c}`);
      }
      {
        class Sub extends Array {}
        const [a, b] = new Sub(5, 6);
        out.push(`${a},${b}`);
      }
      {
        const array = [1, 2];
        const it = array.values();
        const [a, b] = it;
        array.push(3);
        const next = it.next();
        const done = it.next();
        out.push(`${a},${b},${next.value},${next.done},${done.done}`);
      }
      {
        const set = new Set([1, 2]);
        const it = set.values();
        const [a, b] = it;
        set.add(3);
        const next = it.next();
        const done = it.next();
        out.push(`${a},${b},${next.value},${next.done},${done.done}`);
      }
      {
        const keys = new Map([["a", 1], ["b", 2]]);
        const it = keys.keys();
        const [a, b] = it;
        keys.set("c", 3);
        const next = it.next();
        const done = it.next();
        out.push(`${a},${b},${next.done},${done.done}`);
      }
      {
        const array = [1];
        const it = array.values();
        const [a, b] = it;
        array.push(2);
        const next = it.next();
        out.push(`${a},${b},${next.done}`);
      }
      const rec = (n) => {
        if (n === 0) return 0;
        const iterable = {
          [Symbol.iterator]() {
            let first = true;
            return {
              next() {
                if (!first) return { value: undefined, done: true };
                first = false;
                return { value: n - 1, done: false };
              },
            };
          },
        };
        const [v] = iterable;
        return rec(v) + 1;
      };
      out.push(rec(depth));
      function* g(n) {
        if (n === 0) {
          yield 0;
          return;
        }
        const [v] = g(n - 1);
        yield v + 1;
      }
      {
        const [v] = g(depth);
        out.push(v);
      }
      {
        const set = new Set([1, 2]);
        set[Symbol.iterator] = function*() {
          yield 9;
          yield 8;
        };
        const [a, b] = set;
        out.push(`${a},${b}`);
      }
      return out.join("|");
    })()"#
        .replace("__DEPTH__", &depth.to_string());
    let expected = format!(
        "10,20|k=7|k,m|7,8|3,4|1,-2|TypeError|a,128512,b|5,6|\
         1,2,3,false,true|1,2,3,false,true|a,b,false,true|1,undefined,true|\
         {depth}|{depth}|9,8"
    );
    assert_eq!(
        crate::eval_fresh(&source).expect("unpack builtin"),
        expected
    );
}

struct ExternalTestHost {
    buffers: Vec<(u32, Vec<u8>, bool)>,
}

impl HostHooks<Vm> for ExternalTestHost {
    fn host_buffer_len(&mut self, _vm: &mut Vm, h: HostHandle) -> Option<(u32, bool)> {
        self.buffers
            .iter()
            .find(|(raw, _, _)| *raw == h.raw())
            .map(|(_, bytes, detached)| (bytes.len() as u32, *detached))
    }

    fn host_view_len(
        &mut self,
        _vm: &mut Vm,
        h: HostHandle,
        _is_data_view: bool,
    ) -> Option<(u32, u32)> {
        let buffer = match h.raw() {
            101 => 1,
            105 => 5,
            _ => return None,
        };
        self.buffers
            .iter()
            .find(|(raw, _, _)| *raw == buffer)
            .and_then(|(_, bytes, detached)| (!*detached).then_some((bytes.len() as u32, 0)))
    }

    fn host_buffer_read(
        &mut self,
        _vm: &mut Vm,
        h: HostHandle,
        offset: u32,
        out: &mut [u8],
    ) -> bool {
        let Some((_, bytes, detached)) = self.buffers.iter().find(|(raw, _, _)| *raw == h.raw())
        else {
            return false;
        };
        if *detached {
            return false;
        }
        let start = offset as usize;
        let Some(slice) = bytes.get(start..start + out.len()) else {
            return false;
        };
        out.copy_from_slice(slice);
        true
    }
}

fn eval_text(realm: &mut Realm, host: &mut ExternalTestHost, src: &str) -> String {
    let value = realm
        .eval_value(src, host)
        .unwrap_or_else(|error| panic!("{src}: {error}"));
    let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, host, value)
        .unwrap_or_else(|error| panic!("{src}: {error}"));
    let Some(id) = text.as_string() else {
        return String::new();
    };
    realm.vm.heap.strings.to_rust_string_lossy(id)
}

#[test]
fn unpack_and_spread_read_external_typed_arrays_through_host() {
    let mut realm = Realm::new().expect("realm");
    let mut host = ExternalTestHost {
        buffers: vec![
            (1, vec![97, 98, 99, 100], false),
            (
                2,
                vec![99, 0, 0, 0, 1, 0, 0, 0, 254, 255, 255, 255, 4, 0, 0, 0],
                false,
            ),
            (
                3,
                vec![0, 0, 0, 0, 0, 0, 248, 63, 0, 0, 0, 0, 0, 0, 208, 191],
                false,
            ),
            (
                4,
                vec![
                    1, 0, 0, 0, 0, 0, 0, 0, 254, 255, 255, 255, 255, 255, 255, 255,
                ],
                false,
            ),
            (5, vec![], false),
        ],
    };
    let ab_proto = realm.vm.intrinsics.array_buffer_proto.expect("ab proto");
    let u8_proto = typed_array_proto_for_kind(&mut realm.vm, &mut host, TypedArrayKind::Uint8);
    let buf1 = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(1),
        4,
        4,
        false,
        false,
        false,
        Some(ab_proto),
    );
    realm.vm.heap.roots.push(Value::from_object(buf1));
    let view1 = alloc_external_typed_array(
        &mut realm.vm,
        buf1,
        TypedArrayKind::Uint8.code(),
        0,
        4,
        u8_proto,
        HostHandle::new(101),
        false,
    );
    realm.vm.heap.roots.push(Value::from_object(view1));
    let buf2 = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(2),
        16,
        16,
        false,
        false,
        false,
        Some(ab_proto),
    );
    realm.vm.heap.roots.push(Value::from_object(buf2));
    let buf3 = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(3),
        16,
        16,
        false,
        false,
        false,
        Some(ab_proto),
    );
    realm.vm.heap.roots.push(Value::from_object(buf3));
    let buf4 = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(4),
        16,
        16,
        false,
        false,
        false,
        Some(ab_proto),
    );
    realm.vm.heap.roots.push(Value::from_object(buf4));
    let buf5 = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(5),
        0,
        0,
        false,
        false,
        false,
        Some(ab_proto),
    );
    realm.vm.heap.roots.push(Value::from_object(buf5));
    let view5 = alloc_external_typed_array(
        &mut realm.vm,
        buf5,
        TypedArrayKind::Uint8.code(),
        0,
        0,
        u8_proto,
        HostHandle::new(105),
        false,
    );
    realm.vm.heap.roots.push(Value::from_object(view5));
    let bind = |realm: &mut Realm, name: &str, value: Value| {
        let atom = realm.vm.intern(name);
        realm.vm.declare_global(atom, value, true);
    };
    bind(&mut realm, "extU8", Value::from_object(view1));
    bind(&mut realm, "extI32Buf", Value::from_object(buf2));
    bind(&mut realm, "extF64Buf", Value::from_object(buf3));
    bind(&mut realm, "extBigBuf", Value::from_object(buf4));
    bind(&mut realm, "emptyExt", Value::from_object(view5));
    let src = "(() => {
      const [a, b, c] = extU8;
      const [d, e, f] = new Int32Array(extI32Buf, 4, 2);
      const [g, h] = new Float64Array(extF64Buf);
      const [i, j] = new BigInt64Array(extBigBuf);
      return `${a},${b},${c}|${d},${e},${f}|${g},${h}|${i},${j}`;
    })()";
    assert_eq!(
        eval_text(&mut realm, &mut host, src),
        "97,98,99|1,-2,undefined|1.5,-0.25|1,-2"
    );
    assert_eq!(
        eval_text(
            &mut realm,
            &mut host,
            "eval(\"(() => { const [x] = extU8; return String(x); })()\")"
        ),
        "97"
    );
    host.buffers[0].2 = true;
    host.buffers[4].2 = true;
    let src = "(() => {
      const out = [];
      try { const [a] = extU8; out.push(\"ok\"); } catch (e) { out.push(e.name); }
      try { out.push([...emptyExt].length); } catch (e) { out.push(e.name); }
      return out.join(\"|\");
    })()";
    assert_eq!(eval_text(&mut realm, &mut host, src), "TypeError|TypeError");
}
