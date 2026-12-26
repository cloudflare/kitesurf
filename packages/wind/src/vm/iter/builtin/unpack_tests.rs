// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::atom::AtomTable;
use crate::compiler::bytecode::{ChunkArena, ExtOp, ITER_STEP_SKIP_DONE, Opcode, decode_a, decode_op};
use crate::compiler::{compile_script, instruction_words};
use crate::heap::Heap;
use crate::parser::parse_script;
use crate::value::ChunkId;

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
    assert!(g.code.len() <= 10, "g code has {} words", g.code.len());
    assert!(g.handlers().is_empty());
    let mut found = false;
    let mut pc = 0;
    while let Some(&word) = g.code.get(pc) {
        if decode_op(word) == Opcode::Ext {
            let op = decode_a(word);
            let payload = g.code.get(pc + 1).copied().expect("ext payload");
            if op == ExtOp::UnpackArray as u8 {
                assert_eq!(payload & 0x00FF_FFFF, 0);
                found = true;
            }
        }
        pc += instruction_words(word);
    }
    assert!(found, "g should emit UnpackArray");
}
