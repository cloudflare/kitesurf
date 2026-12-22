// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Programs without a loop have to collect their garbage too. Each one here creates much more than
//! it may ever have at the same time.

use crate::counters::{Event, total};
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::value::Value;
use crate::vm::Vm;

/// The gc_zeal build collects at every allocation, where the large programs would take hours. Small
/// ones still show that every value survives that is needed later.
const ZEAL: bool = cfg!(feature = "gc_zeal");
const MOST_LIVE_BYTES: usize = 8 << 20;

const SETUP: &str = "var data = Array(256).fill(1.5), large = Array(16384).fill(1.5),
    text = 'x'.repeat(2000), number = 1n << 16000n; 0";

/// Looks at the size of the heap whenever it is about to shrink.
#[derive(Default)]
struct Observer {
    peak: usize,
    collections: usize,
}

impl Observer {
    fn look(&mut self, vm: &Vm) {
        self.peak = self.peak.max(vm.heap.live_bytes());
    }

    fn expect_garbage(&mut self, vm: &Vm, bytes: usize, name: &str) {
        self.look(vm);
        assert!(self.peak < MOST_LIVE_BYTES, "{name}: {} bytes", self.peak);
        let fewest = if ZEAL { 0 } else { bytes / (4 << 20) };
        assert!(self.collections >= fewest, "{name}: {}", self.collections);
    }
}

impl HostHooks<Vm> for Observer {
    fn before_gc(&mut self, vm: &mut Vm) {
        self.look(vm);
        self.collections += 1;
    }
}

fn realm() -> Realm {
    let mut realm = Realm::new().expect("realm");
    let setup = realm.vm.eval_source(SETUP, &mut Observer::default());
    setup.expect("setup");
    realm
}

/// Every program runs a binary tree of calls, `$` levels below the first one, and counts them.
/// Each call creates about `bytes` and still needs that after the calls below it.
fn check_tree(name: &str, levels: u32, bytes: usize, source: &str) {
    let levels = if ZEAL { 3 } else { levels };
    let calls: u32 = (2 << levels) - 1;
    let mut realm = realm();
    let mut host = Observer::default();
    let source = source.replace('$', &levels.to_string());
    let result = realm.vm.eval_source(&source, &mut host);
    let result = result.unwrap_or_else(|error| panic!("{name}: {error}"));
    assert_eq!(result.as_f64(), Some(f64::from(calls)), "{name}");
    host.expect_garbage(&realm.vm, calls as usize * bytes, name);
}

#[test]
fn recursive_functions_collect_their_garbage() {
    check_tree(
        "a function",
        15,
        2048,
        "function f(n, one) { const own = [...data];
             return (n ? f(n - 1, { v: 1 }) + f(n - 1, { v: 1 }) : 0) + one.v * own.length / 256 }
         f($, { v: 1 })",
    );
    check_tree(
        "two functions",
        15,
        2048,
        "function a(n) { const own = [...data]; return (n ? b(n - 1) + b(n - 1) : 0) + own.length / 256 }
         function b(n) { const own = [...data]; return (n ? a(n - 1) + a(n - 1) : 0) + own.length / 256 }
         a($)",
    );
    check_tree(
        "closures",
        15,
        2048,
        "const f = (n) => { const own = [...data];
             const inner = () => (n ? f(n - 1) + f(n - 1) : 0) + own.length / 256; return inner() };
         f($)",
    );
    check_tree(
        "generators",
        13,
        2048,
        "function* g(n) { const own = [...data];
             if (n) { yield* g(n - 1); yield* g(n - 1) } yield own.length }
         [...g($)].length",
    );
}

/// The general way to call a constructor takes several times as long. It must not become the usual
/// one just because the heap keeps asking for a look.
#[test]
fn recursive_constructors_collect_their_garbage_and_stay_fast() {
    let before = total(Event::SlowCall);
    check_tree(
        "constructors",
        15,
        2048,
        "class Node { constructor(n, one) { const own = [...data];
             this.sum = (n ? new Node(n - 1, { v: 1 }).sum + new Node(n - 1, { v: 1 }).sum : 0)
                 + one.v * own.length / 256 } }
         new Node($, { v: 1 }).sum",
    );
    assert_eq!(total(Event::SlowCall) - before, 0);
}

/// Only the loop that builds the list calls anything. After that each getter reads the next.
#[test]
fn accessors_that_use_each_other_collect_their_garbage() {
    let body = "{ const own = [...data];
        return (this.next ? this.next.sum + this.next.sum : 0) + own.length / 256 }";
    let build = "let last = null; for (let i = 0; i <= $; i++) last = link(last);";
    for (name, link) in [
        (
            "getters of a class",
            format!(
                "class Link {{ constructor(next) {{ this.next = next }} get sum() {body} }}
                 const link = (next) => new Link(next);"
            ),
        ),
        (
            "getters of objects",
            format!("const link = (next) => ({{ next, get sum() {body} }});"),
        ),
    ] {
        check_tree(name, 15, 2048, &format!("{link} {build} last.sum"));
    }
    check_tree(
        "setters",
        15,
        2048,
        "let calls = 0;
         class Link { constructor(next) { this.next = next }
             set all(value) { const own = [...data];
                 if (this.next) { this.next.all = { v: value.v }; this.next.all = { v: value.v } }
                 calls += value.v * own.length / 256 } }
         let last = null; for (let i = 0; i <= $; i++) last = new Link(last);
         last.all = { v: 1 }; calls",
    );
}

#[test]
fn traps_that_use_other_proxies_collect_their_garbage() {
    let build = "let last = null;
        for (let i = 0; i <= $; i++) last = new Proxy({ next: last }, handler);";
    for (name, twice, start) in [
        ("get", "one += next.sum + next.sum", "last.sum"),
        ("get", "one += next[key] + next[key]", "last[['sum'][0]]"),
        (
            "set",
            "next.sum = value; next.sum = value",
            "last.sum = 1, calls",
        ),
        (
            "set",
            "next[key] = value; next[key] = value",
            "last[['sum'][0]] = 1, calls",
        ),
        ("has", "key in next; key in next", "'sum' in last, calls"),
    ] {
        let source = format!(
            "let calls = 0;
             const handler = {{ {name}(target, key, value) {{ const own = [...data];
                 const next = target.next; let one = own.length / 256;
                 if (next) {{ {twice} }} calls++; return one }} }};
             {build} {start}"
        );
        check_tree(twice, 15, 2048, &source);
    }
}

/// New pages of cells show how many objects there are. None of these programs needs many.
#[test]
fn garbage_that_is_not_in_cells_is_noticed() {
    check_tree(
        "strings",
        15,
        2000,
        "function s(n) { const own = text.padEnd(2001);
             return (n ? s(n - 1) + s(n - 1) : 0) + own.length - 2000 } s($)",
    );
    check_tree(
        "large numbers",
        15,
        2000,
        "function b(n) { const own = number + 1n;
             return (n ? b(n - 1) + b(n - 1) : 0) + Number(own > number) } b($)",
    );
    check_tree(
        "large arrays",
        10,
        131_072,
        "function l(n) { const own = large.slice();
             return (n ? l(n - 1) + l(n - 1) : 0) + own.length / 16384 } l($)",
    );
}

/// Pages do most of their work in timers and event handlers. Many of those are short, but there
/// can be any number of them.
#[test]
fn short_functions_that_an_embedder_calls_collect_garbage() {
    let calls = if ZEAL { 5 } else { 50_000 };
    let mut realm = realm();
    let mut host = Observer::default();
    let vm = &mut realm.vm;
    let source = "var handler = () => [...data].length; handler";
    let handler = vm.eval_source(source, &mut host).expect("handler");
    for _ in 0..calls {
        let result = vm.call_value(handler, Value::UNDEFINED, &[], &mut host);
        assert_eq!(result.expect("call").as_i32(), Some(256));
    }
    host.expect_garbage(vm, calls * 2048, "handler");
}

/// The slower path sees the real limit, so the last call that fits has to be the same one.
#[test]
#[cfg_attr(
    feature = "gc_zeal",
    ignore = "thousands of frames, each with a full collection"
)]
fn a_look_at_the_heap_does_not_change_how_deep_the_stack_gets() {
    let mut realm = realm();
    let host = &mut Observer::default();
    let source = "const depth = (body) => { let n = 0;
            const f = new Function('count', 'data', 'f', body + '; count(); f(count, data, f)');
            try { f(() => n++, data, f) } catch (e) { return e.name + n } };
        depth('') === depth('const own = [...data]') && depth('')";
    let result = realm.vm.eval_source(source, host).expect("depth");
    let id = result.as_string().expect("both are the same");
    let text = realm.vm.heap.strings.to_rust_string_lossy(id);
    assert!(text.starts_with("RangeError"), "{text}");
}
