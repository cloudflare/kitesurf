// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Loops and patterns over built-in iterators, which skip the calls a page could observe.

use alloc::format;
use alloc::string::ToString;

fn check(cases: &[(&str, &str)]) {
    for (body, expected) in cases {
        let source = format!("const log = []; {body}; log.join()");
        let actual = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
        assert_eq!(actual, *expected, "{body}");
    }
}

#[test]
fn arrays_are_read_while_the_loop_runs() {
    check(&[
        (
            "for (const v of [1, 'a', null, {}]) log.push(typeof v)",
            "number,string,object,object",
        ),
        ("for (const v of [1, , 3]) log.push(v)", "1,,3"),
        (
            "const a = [1, 2]; for (const v of a) { log.push(v); if (v < 5) a.push(v + 3) }",
            "1,2,4,5,7",
        ),
        (
            "const a = [1, 2, 3, 4]; for (const v of a) { log.push(v); a.length = 2 }",
            "1,2",
        ),
        (
            "const a = [1, 2, 3]; for (const v of a) { log.push(v); a.shift() }",
            "1,3",
        ),
        (
            "const a = [1.5, 2.5]; for (const v of a) { log.push(v); a[1] = 'x' }",
            "1.5,x",
        ),
        (
            "Array.prototype[1] = 'proto'; for (const v of [1, , 3]) log.push(v)",
            "1,proto,3",
        ),
        (
            "const a = [1, 2]; Object.defineProperty(a, 1, { get: () => 'got' }); \
          for (const v of a) log.push(v)",
            "1,got",
        ),
        (
            "const a = []; a[5000] = 'far'; let n = 0; for (const v of a) n++; log.push(n)",
            "5001",
        ),
        (
            "class Sub extends Array {} for (const v of Sub.of(1, 2)) log.push(v)",
            "1,2",
        ),
        (
            "(function () { for (const v of arguments) log.push(v) })(1, 2)",
            "1,2",
        ),
        ("for (const v of new Uint8Array([1, 2])) log.push(v)", "1,2"),
        ("for (const v of 'a\u{1F600}b') log.push(v.length)", "1,2,1"),
        (
            "for (const [i, v] of ['x', 'y'].entries()) log.push(i + v)",
            "0x,1y",
        ),
        ("for (const i of ['x', 'y'].keys()) log.push(i)", "0,1"),
    ]);
}

#[test]
fn patterns_read_only_what_they_need() {
    check(&[
        (
            "const [a, , b = 9, ...rest] = [1, 2, undefined, 4, 5]; log.push(a, b, rest.length, rest)",
            "1,9,2,4,5",
        ),
        (
            "const [a, b, ...rest] = [1]; log.push(a, b, rest.length)",
            "1,,0",
        ),
        (
            "const [] = [1]; let x, o = {}; [x, o.y = 7] = [1]; log.push(x, o.y)",
            "1,7",
        ),
        (
            "const [[a], { b }] = [[1], { b: 2 }]; log.push(a, b)",
            "1,2",
        ),
        ("let a = 1, b = 2; [a, b] = [b, a]; log.push(a, b)", "2,1"),
        (
            "const f = ([a, b]) => a + b; log.push(f([1, 2]), f('xy'), f(new Set([3, 4])))",
            "3,xy,7",
        ),
        (
            "function* g() { try { yield 1; yield 2 } finally { log.push('closed') } } \
          const [a] = g(); log.push(a)",
            "closed,1",
        ),
        (
            "for (const v of [null, 1, {}]) try { const [a] = v } catch (e) { log.push(e.name) }",
            "TypeError,TypeError,TypeError",
        ),
    ]);
}

#[test]
fn maps_and_sets_are_read_while_the_loop_runs() {
    check(&[
        (
            "const m = new Map([[1, 'a'], [2, 'b']]); \
          for (const [k, v] of m) { log.push(k + v); if (k < 4) m.set(k + 2, 'c'); m.delete(k) }",
            "1a,2b,3c,4c,5c",
        ),
        (
            "const s = new Set([1, 2, 3]); for (const v of s) { log.push(v); s.delete(2) }",
            "1,3",
        ),
        (
            "const m = new Map([[1, 2]]); for (const v of m.values()) log.push(v); for (const k of m.keys()) log.push(k)",
            "2,1",
        ),
        (
            "const s = new Set([1]); for (const [a, b] of s.entries()) log.push(a, b)",
            "1,1",
        ),
        (
            "const it = new Map([[1, 2]]).keys(); for (const k of it) log.push(k); log.push(it.next().done)",
            "1,true",
        ),
    ]);
}

#[test]
fn a_page_that_changes_iteration_is_still_called() {
    const NEXT: &str = "const proto = Object.getPrototypeOf([][Symbol.iterator]());";
    let changed_next = format!(
        "{NEXT} const next = proto.next; \
        proto.next = function () {{ log.push('next'); return next.call(this) }}; \
        for (const v of [1]) log.push(v); const [a] = [2]; log.push(a)"
    );
    let early_exit = format!(
        "{NEXT} proto.return = function () {{ log.push('return'); return {{}} }}; \
        for (const v of [1, 2]) break; const [a] = [1]; const [b] = []; \
        try {{ for (const v of [1]) throw 'x' }} catch (e) {{ log.push(e) }}"
    );
    let late_return = format!(
        "{NEXT} for (const v of [1, 2, 3]) {{ log.push(v); if (v === 2) {{ \
        proto.return = function () {{ log.push('left', this.next().value); return {{}} }}; break }} }}"
    );
    check(&[
        (
            "Array.prototype[Symbol.iterator] = function* () { yield 'page' }; \
          for (const v of [1]) log.push(v); const [a] = [1]; log.push(a)",
            "page,page",
        ),
        (
            "const a = [1]; a[Symbol.iterator] = function* () { yield 'own' }; for (const v of a) log.push(v)",
            "own",
        ),
        (
            "const a = [1, 2]; for (const v of a) { log.push(v); a[Symbol.iterator] = null }",
            "1,2",
        ),
        (&changed_next, "next,1,next,next,2"),
        (&early_exit, "return,return,return,x"),
        (&late_return, "1,2,left,3"),
        (
            "const it = { [Symbol.iterator]() { return { next: 5 } } }; \
          try { for (const v of it); } catch (e) { log.push(e.name) }",
            "TypeError",
        ),
        (
            "const a = [7]; a[Symbol.iterator] = () => 0; try { for (const v of a); } catch (e) { log.push(e.name) }",
            "TypeError",
        ),
        (
            "Symbol = null; for (const v of [1]) log.push(v); const [a] = new Set([2]); log.push(a)",
            "1,2",
        ),
        (
            "Object.defineProperty(Object.prototype, 'value', { set() { log.push('set') }, configurable: true }); \
          for (const v of new Map([[1, 2]]).keys()) log.push(v); log.push([5].values().next().value)",
            "1,5",
        ),
    ]);
}

#[test]
fn errors_and_early_exits_leave_loops_as_before() {
    check(&[
        (
            "Object.defineProperty(Array.prototype, 7, { get() { throw 'hole' } }); \
          const a = [1]; a[8] = 2; \
          try { for (const v of a) if (v) log.push(v) } catch (e) { log.push(e) } \
          try { const [, , , , , , , b] = a } catch (e) { log.push(e) }",
            "1,hole,hole",
        ),
        (
            "outer: for (const a of [1, 2]) for (const b of [3, 4]) { log.push(a + b); if (b === 3) continue outer }",
            "4,5",
        ),
        (
            "const f = () => { for (const v of [1, 2, 3]) if (v === 2) return v }; log.push(f())",
            "2",
        ),
        (
            "function* g() { for (const v of [1, 2, 3]) yield v * 2 } log.push(...g()); \
          const it = g(); it.next(); log.push(it.return(9).value, it.next().done)",
            "2,4,6,9,true",
        ),
        (
            "function* g() { const [a, b = yield 'ask'] = [1]; log.push(a, b) } const it = g(); \
          log.push(it.next().value); it.next('told')",
            "ask,1,told",
        ),
        (
            "const fs = []; for (const v of [1, 2]) fs.push(() => v); log.push(...fs.map((f) => f()))",
            "1,2",
        ),
    ]);
}

#[test]
fn loops_over_arrays_create_no_objects() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script("const list = Array(1000).fill(1); let sum = 0; function add() { for (const v of list) sum += v }")
        .expect("setup");
    engine.eval_script("add()").expect("warm up");
    let live = engine.realm().vm.heap.live_bytes();
    engine.eval_script("add()").expect("loop");
    let grown = engine.realm().vm.heap.live_bytes().saturating_sub(live);
    assert!(grown < 1000 * 32, "{grown} bytes for 1000 steps");
}

#[test]
fn map_pair_loops_handle_mutations_exits_and_patterns() {
    check(&[
        (
            "const m = new Map([[1, 'a']]); for (const [k, v] of m) { log.push(k + v); if (k === 1) { m.set(2, 'b'); m.set(3, 'c') } }",
            "1a,2b,3c",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b'], [3, 'c']]); for (const [k, v] of m) { log.push(k + v); if (k === 1) { m.delete(2); m.delete(1) } }",
            "1a,3c",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b']]); for (const [k, v] of m) { log.push(k + v); m.clear() }",
            "1a",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b']]); for (const [k, v] of m) { log.push(k + v); m.clear(); if (k === 1) m.set(9, 'z') }",
            "1a,9z",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b'], [3, 'c']]); for (const [k, v] of m) { log.push(k + v); break }",
            "1a",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b']]); outer: for (const [k, v] of m) { for (const x of [1, 2]) { log.push(k + v + x); break outer } }",
            "1a1",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b'], [3, 'c']]); for (const [k, v] of m) { if (k === 2) continue; log.push(k + v) }",
            "1a,3c",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b']]); const f = () => { for (const [k, v] of m) { log.push(k + v); return k } }; log.push(f())",
            "1a,1",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b']]); try { for (const [k, v] of m) { log.push(k + v); throw 'boom' } } catch (e) { log.push(e) }",
            "1a,boom",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b'], [3, 'c']]); const mapIter = Object.getPrototypeOf(m.entries()); for (const [k, v] of m) { log.push(k + v); if (k === 1) { mapIter.return = function () { log.push(this.next().value.join('')); return {} }; break } } delete mapIter.return",
            "1a,2b",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b'], [3, 'c']]); const mapIter = Object.getPrototypeOf(m.entries()); try { for (const [k, v] of m) { log.push(k + v); if (k === 1) { mapIter.return = function () { log.push(this.next().value.join('')); return {} }; throw 'boom' } } } catch (e) { log.push(e) } delete mapIter.return",
            "1a,2b,boom",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b']]); function* g() { for (let [k, v] of m) yield k + ':' + v } const it = g(); log.push(it.next().value, it.next().value, it.next().done)",
            "1:a,2:b,true",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b'], [3, 'c']]); const mapIter = Object.getPrototypeOf(m.entries()); let closedWith = ''; function* g() { for (let [k, v] of m) yield k + ':' + v } const it = g(); log.push(it.next().value); mapIter.return = function () { closedWith = this.next().value.join(''); return {} }; log.push(it.return(9).value); log.push(closedWith); log.push(it.next().done); delete mapIter.return",
            "1:a,9,2b,true",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b']]); const fs = []; for (const [k, v] of m) fs.push(() => k + ':' + v); log.push(...fs.map((f) => f()))",
            "1:a,2:b",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b']]); const out = []; for (let [k, v] of m) { k += 10; v += '!'; out.push(k + v) } log.push(out.join())",
            "11a!,12b!",
        ),
        (
            "const m = new Map([[1, undefined], [2, 3]]); for (const [k, v = 9] of m) log.push(k + ':' + v)",
            "1:9,2:3",
        ),
        (
            "const m = new Map([[undefined, 'u'], [2, 'b']]); for (const [k = 7, v] of m) log.push(k + ':' + v)",
            "7:u,2:b",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b']]); for (const [, v] of m) log.push(v)",
            "a,b",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b']]); for (const [k, ] of m) log.push(k)",
            "1,2",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b']]); for (const [k, ...r] of m) log.push(k + r.join(''))",
            "1a,2b",
        ),
        (
            "const m = new Map([[[1], 'x'], [[2], 'y']]); for (const [[a], v] of m) log.push(a + v)",
            "1x,2y",
        ),
        (
            "const m = new Map([[1, { x: 'a' }], [2, { x: 'b' }]]); for (const [k, { x }] of m) log.push(k + x)",
            "1a,2b",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b']]); for (const [k] of m) log.push(k)",
            "1,2",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b']]); for (const [k, v, w] of m) log.push(k + v + w)",
            "1aundefined,2bundefined",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b']]); for (var [k, v] of m) log.push(k + v); log.push(k + v)",
            "1a,2b,2b",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b']]); let k, v; for ([k, v] of m) log.push(k + v); log.push(k + v)",
            "1a,2b,2b",
        ),
        (
            "for (const [k, v] of [[1, 2], [3, 4]]) log.push(k + v)",
            "3,7",
        ),
        (
            "function* g() { yield [1, 2]; yield [3, 4] } for (const [k, v] of g()) log.push(k + v)",
            "3,7",
        ),
        (
            "const m = new Map([[1, 'a'], [2, 'b']]); for (const [k, v] of m.entries()) log.push(k + v)",
            "1a,2b",
        ),
    ]);
}
