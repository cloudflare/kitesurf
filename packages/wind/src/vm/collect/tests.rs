// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Programs without a loop have to collect their garbage too. Each one here creates much more than
//! it may ever have at the same time.

use core::cell::Cell;
use alloc::format;
use alloc::string::ToString;
use std::thread_local;

use crate::counters::{Event, total};
use crate::error::JsError;
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::value::Value;
use crate::vm::{NativeFnPtr, Vm};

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

thread_local! {
    static WATCHED_BITS: Cell<u64> = const { Cell::new(0) };
}

fn register_test_native(realm: &mut Realm, name: &str, func: NativeFnPtr) {
    let vm = &mut realm.vm;
    let atom = vm.intern(name);
    let value = vm.register_native(atom, func);
    vm.declare_global(atom, value, true);
}

fn native_gc_young(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    vm.collect_young(host);
    assert_eq!(vm.heap.miscounted(), []);
    Ok(Value::UNDEFINED)
}

fn native_gc_full(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    vm.collect_garbage(host);
    assert_eq!(vm.heap.miscounted(), []);
    Ok(Value::UNDEFINED)
}

fn native_watch(
    _: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    _: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    assert!(value.is_object(), "watch expects an object value");
    WATCHED_BITS.with(|slot| slot.set(value.to_bits()));
    Ok(Value::UNDEFINED)
}

fn native_in_regs(
    vm: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    _: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let target = WATCHED_BITS.with(Cell::get);
    let found = target != 0 && vm.regs.iter().any(|&v| v.to_bits() == target);
    Ok(if found { Value::TRUE } else { Value::FALSE })
}

/// Returning from any JS frame that survived a GC must drop its stale local objects from
/// `vm.regs` while preserving return values, constructors, method args, and generator loops.
#[test]
fn frames_surviving_gc_clear_stale_registers_and_preserve_results() {
    let mut realm = Realm::new().expect("realm");
    register_test_native(&mut realm, "gcYoung", native_gc_young);
    register_test_native(&mut realm, "gcFull", native_gc_full);
    register_test_native(&mut realm, "watch", native_watch);
    register_test_native(&mut realm, "inRegs", native_in_regs);
    let source = r#"
        function normalCall(gc) {
          gc();
          var dead = { k: 1 };
          watch(dead);
          var seenInside = inRegs();
          return seenInside ? 42 : -1;
        }
        function C(a, b) {
          gcYoung();
          var dead = { k: 2 };
          watch(dead);
          this.sum = a + b;
        }
        function RetObj() {
          gcFull();
          var dead = { k: 3 };
          watch(dead);
          return { v: 99 };
        }
        class Base {
          constructor(x) {
            gcYoung();
            var dead = { k: 4 };
            watch(dead);
            this.x = x;
          }
        }
        class Sub extends Base {
          constructor(x) {
            super(x);
            gcFull();
            var d2 = { k: 5 };
            watch(d2);
            this.y = x * 2;
          }
        }
        var box = {
          v: 0,
          set prop(x) {
            gcYoung();
            var dead = { k: 6 };
            watch(dead);
            this.v = x + 1;
          }
        };
        function setProp(o, v) { o.prop = v; }
        var mobj = {
          base: 5,
          get fn() {
            gcYoung();
            var dead = { k: 7 };
            watch(dead);
            return function(a, b) { return this.base + a + b; };
          }
        };
        function boom() {
          gcYoung();
          var dead = { k: 8 };
          watch(dead);
          throw "err";
        }
        function* genParam(x = (gcYoung(), 11)) {
          yield x;
          yield x + 1;
        }
        function* genLoop() {
          yield 1;
          gcYoung();
          yield 2;
          gcFull();
          yield 3;
        }
        var itObj = {
          [Symbol.iterator]() {
            let n = 0;
            return {
              next() {
                gcYoung();
                var dead = { k: 9 };
                watch(dead);
                return n < 3
                  ? { value: ++n, done: false }
                  : { value: undefined, done: true };
              }
            };
          }
        };
        function runAll() {
          var r1 = normalCall(gcYoung), z1 = inRegs();
          var r2 = normalCall(gcFull), z2 = inRegs();
          var c1 = new C(1, 2), z3 = inRegs();
          var c2 = new C(...[3, 4]), z4 = inRegs();
          var c3 = new RetObj(), z5 = inRegs();
          var c4 = new Sub(5), z6 = inRegs();
          var keep = 123;
          setProp({ prop: 0 }, 0);
          setProp({ a: 0, prop: 0 }, 1);
          setProp({ b: 0, prop: 0 }, 2);
          setProp({ c: 0, prop: 0 }, 3);
          setProp({ d: 0, prop: 0 }, 4);
          setProp({ e: 0, prop: 0 }, 5);
          setProp({ f: 0, prop: 0 }, 6);
          setProp({ g: 0, prop: 0 }, 7);
          setProp({ h: 0, prop: 0 }, 8);
          setProp({ i: 0, prop: 0 }, 9);
          setProp(box, 9);
          var z7 = inRegs();
          mobj.fn(1, 2);
          var mres = mobj.fn(10, 20), z8 = inRegs();
          var caught = "";
          try { boom(); } catch (e) { caught = e; }
          var z9 = inRegs();
          var gp = genParam();
          var gpr = gp.next().value + gp.next().value;
          var acc = 0;
          for (const v of genLoop()) {
            let a = v + 1, b = a + 2, c = b + 3, d = c + 4, e = d + 5, f = e + 6;
            let g = f + 7, h = g + 8, i = h + 9, j = i + 10, k = j + 11, l = k + 12;
            let m = l - 78;
            acc += m;
          }
          var sum = 0;
          for (const v of itObj) sum += v;
          var z10 = inRegs();
          return [
            r1, z1, r2, z2, c1.sum, z3, c2.sum, z4, c3.v, z5,
            c4.x, c4.y, z6, box.v, keep, z7, mres, z8, caught, z9,
            gpr, acc, sum, z10
          ].join(",");
        }
        runAll();
    "#;
    let mut host = Observer::default();
    let result = realm.vm.eval_source(source, &mut host).expect("runAll");
    let id = result.as_string().expect("string result");
    let actual = realm.vm.heap.strings.to_rust_string_lossy(id);
    assert_eq!(
        actual,
        "42,false,42,false,3,false,7,false,99,false,5,10,false,10,123,false,35,false,err,false,23,6,6,false"
    );
}

#[cfg(not(feature = "gc_zeal"))]
#[derive(Default)]
struct BridgeLikeHost {
    before_gc_calls: u64,
    cached_object: Option<crate::value::ObjectId>,
    swept_handles: alloc::vec::Vec<crate::host::HostHandle>,
}

#[cfg(not(feature = "gc_zeal"))]
impl HostHooks<Vm> for BridgeLikeHost {
    fn before_gc(&mut self, _vm: &mut Vm) {
        self.before_gc_calls += 1;
        self.cached_object = None;
    }

    fn on_host_object_swept(&mut self, handle: crate::host::HostHandle) {
        self.swept_handles.push(handle);
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn install_bootstrap_realm_collects_with_real_host() {
    let mut realm = Realm::new().expect("realm");
    while !realm.vm.heap.gc_due() {
        realm
            .vm
            .alloc_plain_object(crate::heap::SlabClass::Class3, crate::value::ShapeId::EMPTY);
    }
    let mut host = BridgeLikeHost::default();
    let cached = realm
        .vm
        .alloc_plain_object(crate::heap::SlabClass::Class0, crate::value::ShapeId::EMPTY);
    host.cached_object = Some(cached.as_object().expect("cached"));
    let handle = crate::host::HostHandle::new(88);
    let _ = realm.vm.alloc_host_object(handle, false);
    realm.vm.heap.ask_for_look();
    let gc_before = realm.vm.heap.gc_count();
    let before_gc_before = host.before_gc_calls;
    crate::builtins::install_bootstrap_realm(&mut realm.vm, &mut host).expect("install");
    let gc_after = realm.vm.heap.gc_count();
    assert!(gc_after > gc_before);
    assert_eq!(
        host.before_gc_calls - before_gc_before,
        gc_after - gc_before
    );
    assert!(host.cached_object.is_none());
    assert!(host.swept_handles.contains(&handle));
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
#[should_panic(expected = "stand-in host")]
fn automatic_collect_rejects_stand_in_while_real_host_active() {
    let mut realm = Realm::new().expect("realm");
    while !realm.vm.heap.gc_due() {
        realm
            .vm
            .alloc_plain_object(crate::heap::SlabClass::Class3, crate::value::ShapeId::EMPTY);
    }
    realm.vm.heap.ask_for_look();
    let _scope = crate::host::enter_host_scope(true, &BridgeLikeHost::default());
    realm.vm.safe_point(&mut crate::DefaultHost);
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn standalone_default_host_still_collects() {
    let mut realm = Realm::new().expect("realm");
    let result = realm
        .vm
        .eval_source(
            "for (let i = 0; i < 80; i++) new Uint8Array(65536); 1",
            &mut crate::DefaultHost,
        )
        .expect("eval");
    assert_eq!(result.as_i32(), Some(1));
    assert!(realm.vm.heap.gc_count() > 0);
}
