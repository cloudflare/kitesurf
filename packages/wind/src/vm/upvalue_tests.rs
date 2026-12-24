// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Closures and the variables they share, while the function that declared these still runs,
//! after it returned, and while it is suspended.

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};

use crate::Engine;
use crate::host::CodeStore;
use crate::value::ChunkId;

fn check(source: &str, expected: &str) {
    // The single-pass compiler rejects array spread, which selects the AST compiler.
    for prefix in ["", "[...[]]; "] {
        let source = format!("{prefix}{source}");
        let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
        assert_eq!(result, expected, "{source}");
    }
}

#[test]
fn every_level_of_a_recursion_keeps_its_own_variable() {
    check(
        "(() => {
            const kept = [];
            function walk(n) {
                let own = n;
                const add = () => ++own;
                kept.push(add);
                if (n > 0) walk(n - 1);
                add();
                return own;
            }
            const top = walk(300);
            return [top, kept[0](), kept[299](), kept[300](), kept[0]()].join();
        })()",
        "301,302,3,2,303",
    );
}

#[test]
fn closures_share_variables_captured_in_any_order() {
    check(
        "(() => {
            let a = 1, b = 2, c = 3, d = 4;
            const all = () => [a, b, c, d].join('');
            const add = [() => d++, () => a++, () => c++, () => b++];
            for (const f of add) f();
            a = 7;
            return all() + a + b + c + d;
        })()",
        "73457345",
    );
    check(
        "(() => {
            let a = 1, b = 2, c = 3, d = 4, e = 5, f = 6;
            const sum = () => a + b + c + d + e + f, none = () => 7;
            a = 10;
            return [sum(), none()].join();
        })()",
        "30,7",
    );
}

#[test]
fn a_round_of_a_loop_closes_only_its_own_variables() {
    check(
        "(() => {
            let outer = 0;
            const kept = [];
            for (let i = 0; i < 3; i++) {
                let inner = i * 10;
                kept.push(() => { outer += inner + i; inner++ });
                outer++;
            }
            for (const f of kept) f();
            kept[0]();
            return [outer, kept.length].join();
        })()",
        "37,3",
    );
}

#[test]
fn suspended_functions_find_their_variables_again() {
    check(
        "(() => {
            function* numbers() {
                let a = 1, b = 2;
                const swap = () => { const c = a; a = b; b = c };
                yield swap;
                yield a * 10 + b;
                swap();
                yield a * 10 + b;
            }
            const one = numbers(), two = numbers();
            const swap = one.next().value, other = two.next().value;
            swap();
            const seen = [one.next().value, two.next().value];
            swap(); other(); other();
            seen.push(one.next().value, two.next().value);
            return seen.join();
        })()",
        "21,12,21,21",
    );
}

#[test]
fn scopes_of_eval_and_with_stay_reachable() {
    check(
        "(() => {
            let x = 1;
            const add = eval('() => ++x');
            add();
            x += 10;
            return [add(), x].join();
        })()",
        "13,13",
    );
    check(
        "Function('o', 'with (o) { return () => x }')({ x: 5 })()",
        "5",
    );
}

#[test]
fn returning_leaves_the_last_values_in_the_closure() {
    check(
        "(() => {
            function late() { let x = 1; const read = () => x; try { return read } finally { x = 2 } }
            function mapped(a) { const read = () => a; arguments[0] = 5; return read }
            function Counter() { let count = 0; this.next = () => ++count }
            const counter = new Counter;
            return [late()(), mapped(1)(), counter.next(), counter.next()].join();
        })()",
        "2,5,1,2",
    );
}

/// Closing the variables of a function called in between used to clear the mark that sent the
/// constructor through these checks, and `new` returned an uninitialized value.
#[test]
fn a_derived_constructor_that_called_a_closure_factory_still_checks_its_result() {
    const RUN: &str = "
        const make = (x) => () => x;
        class A {}
        const run = (body) => { try { return body() } catch (error) { return error.name } };
    ";
    for (source, expected) in [
        (
            "class B extends A { constructor() { super(); make(1); return 1 } } run(() => new B)",
            "TypeError",
        ),
        (
            "class B extends A { constructor() { make(1) } } run(() => new B)",
            "ReferenceError",
        ),
        (
            "class B extends A {
                 constructor() { super(); const self = () => this; make(1); this.own = self() === this }
             }
             run(() => new B().own)",
            "true",
        ),
        (
            "class B extends A { constructor() { super(); make(1); return { other: 3 } } }
             run(() => new B().other)",
            "3",
        ),
        (
            "class B { constructor() { make(1); return 1 } } run(() => new B() instanceof B)",
            "true",
        ),
    ] {
        check(&format!("{RUN}{source}"), expected);
    }
}

#[test]
fn tail_scan_reuses_and_inserts_open_upvalues_in_order() {
    check(
        "(() => {
            function make(a, b, c, d, e) {
                const f1 = () => a + b + c + d + e;
                const f2 = () => a + c + e;
                const f3 = () => b + d;
                const f4 = () => {
                    let x = 10, y = 20;
                    const g1 = () => a + x + y;
                    const g2 = () => b + x;
                    const g3 = () => d + y;
                    x += 1; y += 2;
                    return g1() + ':' + g2() + ':' + g3();
                };
                a += 100; e += 1000;
                return [f1(), f2(), f3(), f4()].join('|');
            }
            function deep(n) {
                let v = n;
                const get = () => v;
                if (n === 0) return [get];
                const rest = deep(n - 1);
                const rev = () => v * 10;
                v += 1;
                return [get, rev, ...rest];
            }
            const d = deep(5);
            return make(1, 2, 3, 4, 5) + '||' + d.map((f) => f()).join(',');
        })()",
        "1115|1109|6|134:13:26||6,60,5,50,4,40,3,30,2,20,0",
    );
}

#[derive(Default)]
struct SyncCodeStore(Mutex<Vec<Vec<u8>>>);

impl CodeStore for SyncCodeStore {
    fn min_bytes(&self) -> usize {
        1
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        let mut entries = self.0.lock().expect("entries");
        entries.push(bytes.to_vec());
        Some(entries.len() as u32 - 1)
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        let entries = self.0.lock().expect("entries");
        let Some(bytes) = entries.get(key as usize) else {
            return false;
        };
        let Some(slice) = bytes.get(offset..offset.saturating_add(len)) else {
            return false;
        };
        out.clear();
        out.extend_from_slice(slice);
        true
    }

    fn release(&self, key: u32, _len: usize) {
        let mut entries = self.0.lock().expect("entries");
        if let Some(entry) = entries.get_mut(key as usize) {
            entry.clear();
        }
    }
}

#[test]
fn create_closure_restores_evicted_parent_and_child_chunks() {
    let store = Arc::new(SyncCodeStore::default());
    let mut engine = Engine::new().expect("engine");
    let shared: Arc<dyn CodeStore + Send + Sync> = store.clone();
    engine.realm_mut().vm.set_code_store(shared);
    engine
        .eval_script("function make(a, b) { let c = a + b; return () => a + b + c; }")
        .expect("setup");
    let mut evicted = 0;
    {
        let vm = &mut engine.realm_mut().vm;
        let len = vm.chunks.len() as u32;
        for raw in 1..=len {
            let id = ChunkId::new(NonZeroU32::new(raw).expect("nonzero"));
            if vm.evict_chunk(id, store.as_ref()).expect("evict") {
                evicted += 1;
            }
        }
    }
    assert!(evicted >= 2, "evicted {evicted}");
    assert_eq!(engine.eval_script("make(10, 20)()").expect("restore"), "60");

    let mut bare = Engine::new().expect("engine");
    bare.eval_script("function make(a) { return () => a; } make(1)()")
        .expect("setup");
    {
        let vm = &mut bare.realm_mut().vm;
        let len = vm.chunks.len() as u32;
        for raw in 1..=len {
            let id = ChunkId::new(NonZeroU32::new(raw).expect("nonzero"));
            vm.evict_chunk(id, store.as_ref()).expect("evict");
        }
    }
    assert!(bare.eval_script("make(7)()").is_err());
}
