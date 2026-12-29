// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lazy snapshot sharing, rebuild accounting, and eviction tests.

use std::sync::{Arc, Mutex};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::Engine;
use crate::compiler::lazy::LazyCompilerSnapshot;
use crate::compiler::scope::snapshot::{reset_snapshot_counts, snapshot_counts};
use crate::host::CodeStore as SwapStore;
use crate::value::ChunkId;
use crate::vm::{SharedCodeStore, Vm};

#[derive(Default)]
struct MemStore {
    entries: Mutex<Vec<Option<Vec<u8>>>>,
}

impl SwapStore for MemStore {
    fn min_bytes(&self) -> usize {
        1
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        let mut entries = self.entries.lock().expect("entries");
        entries.push(Some(bytes.to_vec()));
        Some(entries.len() as u32)
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        let entries = self.entries.lock().expect("entries");
        let Some(Some(bytes)) = entries.get((key as usize).saturating_sub(1)) else {
            return false;
        };
        if offset + len > bytes.len() {
            return false;
        }
        out.clear();
        out.extend_from_slice(&bytes[offset..offset + len]);
        true
    }

    fn release(&self, key: u32, _len: usize) {
        let mut entries = self.entries.lock().expect("entries");
        if let Some(slot) = entries.get_mut((key as usize).saturating_sub(1)) {
            *slot = None;
        }
    }
}

fn lazy_engine() -> (Engine, Arc<MemStore>) {
    let mut engine = Engine::new().expect("engine");
    let store = Arc::new(MemStore::default());
    let shared: Arc<SharedCodeStore> = store.clone();
    let vm = &mut engine.realm_mut().vm;
    vm.enable_lazy_compilation_forced();
    vm.set_code_store(shared);
    (engine, store)
}

fn evict_all(vm: &mut Vm, store: &dyn SwapStore) {
    for raw in 1..=vm.chunks.len() as u32 {
        let Some(raw) = core::num::NonZeroU32::new(raw) else {
            continue;
        };
        let id = ChunkId::new(raw);
        if vm.chunks.is_builtin(id) {
            continue;
        }
        if vm.chunks.get(id).is_some_and(|c| c.as_resident().is_some()) {
            vm.evict_chunk(id, store).expect("evict");
        }
    }
}

fn eval(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn compiler_of(vm: &Vm, name: &str) -> Arc<LazyCompilerSnapshot> {
    let atom = vm.atoms.find(name).expect("atom");
    let (id, entry) = vm
        .lazy_store
        .entries
        .iter()
        .enumerate()
        .find_map(|(index, entry)| {
            (entry.is_live() && entry.name() == atom).then_some((index as u32, *entry))
        })
        .expect("entry");
    Arc::clone(vm.lazy_store.snapshot_of(id, &entry).expect("snapshot"))
}

#[test]
fn synthetic_5000_siblings_and_blocks_copy_bindings_linearly() {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let mut source = String::from("function outer() {\n");
    for i in 0..5_000 {
        source.push_str(&format!("let f{i} = () => 1;\n"));
    }
    source.push_str("}\nouter(); 0");
    reset_snapshot_counts();
    eval(&mut engine, &source);
    let (scope_builds, copied_bindings) = snapshot_counts();
    assert!(scope_builds <= 4, "scope_builds {scope_builds}");
    assert!(
        copied_bindings <= 10_000,
        "copied_bindings {copied_bindings}"
    );

    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let mut source = String::from("function outer() {\n");
    for i in 0..50 {
        source.push_str(&format!("let o{i} = {i};\n"));
    }
    for i in 0..5_000 {
        source.push_str(&format!(
            "{{ let x = {i}; function g() {{ return x + o0; }} }}\n"
        ));
    }
    source.push_str("}\nouter(); 0");
    reset_snapshot_counts();
    eval(&mut engine, &source);
    let (scope_builds, copied_bindings) = snapshot_counts();
    assert!(scope_builds <= 5_005, "scope_builds {scope_builds}");
    assert!(
        copied_bindings <= 20_000,
        "copied_bindings {copied_bindings}"
    );
}

#[test]
fn param_defaults_moved_tdz_arguments_and_direct_eval_match_v8_both_orders_and_after_eviction() {
    let setup = r#"
function makeF1() {
  function f1(a = () => b, b = 2, c = () => a) {
    var b = 5;
    const g = () => b;
    return [c()(), g(), typeof a].join(",");
  }
  function f1rev(a = () => b, b = 2, c = () => a) {
    var b = 5;
    const g = () => b;
    return [g(), typeof a, c()()].join(",");
  }
  return [f1, f1rev];
}
function makeF2() {
  function f2(p0, p1, p2, p3, p4, p5, p6, p7, p8, p9, p10, p11,
      t = (() => { try { return x; } catch (e) { return e.name; } })(),
      arguments = () => x, x = 7, y = () => arguments) {
    var x = 13;
    const g = () => x + p11;
    return [t, y()(), g(), typeof arguments, p0 + (arguments() - 7)].join(",");
  }
  function f2rev(p0, p1, p2, p3, p4, p5, p6, p7, p8, p9, p10, p11,
      t = (() => { try { return x; } catch (e) { return e.name; } })(),
      arguments = () => x, x = 7, y = () => arguments) {
    var x = 13;
    const g = () => x + p11;
    return [g(), typeof arguments, y()(), t, p0 + (arguments() - 7)].join(",");
  }
  return [f2, f2rev];
}
function outerEval() {
  eval("var z = 1");
  const s1 = () => z;
  const s2 = () => z + 10;
  return [s1, s2];
}
function outerEvalSplit() {
  const s1 = () => { eval("var z = 1"); return z; };
  const s2 = () => { try { return z; } catch (e) { return e.name; } };
  return [s1, s2];
}
var f1s = makeF1();
var f2s = makeF2();
0
"#;
    let f2_args = "1,2,3,4,5,6,7,8,9,10,11,12";
    for reverse in [false, true] {
        let (mut engine, _) = lazy_engine();
        eval(&mut engine, setup);
        let f1_first = if reverse { "f1s[1]()" } else { "f1s[0]()" };
        let f1_second = if reverse { "f1s[0]()" } else { "f1s[1]()" };
        let (f1_first_want, f1_second_want) = if reverse {
            ("5,function,2", "2,5,function")
        } else {
            ("2,5,function", "5,function,2")
        };
        assert_eq!(eval(&mut engine, f1_first), f1_first_want);
        assert_eq!(eval(&mut engine, f1_second), f1_second_want);

        let f2_first = if reverse {
            format!("f2s[1]({f2_args})")
        } else {
            format!("f2s[0]({f2_args})")
        };
        let f2_second = if reverse {
            format!("f2s[0]({f2_args})")
        } else {
            format!("f2s[1]({f2_args})")
        };
        let (f2_first_want, f2_second_want) = if reverse {
            (
                "25,function,7,ReferenceError,1",
                "ReferenceError,7,25,function,1",
            )
        } else {
            (
                "ReferenceError,7,25,function,1",
                "25,function,7,ReferenceError,1",
            )
        };
        assert_eq!(eval(&mut engine, &f2_first), f2_first_want);
        assert_eq!(eval(&mut engine, &f2_second), f2_second_want);

        let eval_first = if reverse { "ev[1]()" } else { "ev[0]()" };
        let eval_second = if reverse { "ev[0]()" } else { "ev[1]()" };
        let (eval_first_want, eval_second_want) = if reverse { ("11", "1") } else { ("1", "11") };
        eval(&mut engine, "var ev = outerEval(); 0");
        assert_eq!(eval(&mut engine, eval_first), eval_first_want);
        assert_eq!(eval(&mut engine, eval_second), eval_second_want);

        let split_first = if reverse { "es[1]()" } else { "es[0]()" };
        let split_second = if reverse { "es[0]()" } else { "es[1]()" };
        let (split_first_want, split_second_want) = if reverse {
            ("ReferenceError", "1")
        } else {
            ("1", "ReferenceError")
        };
        eval(&mut engine, "var es = outerEvalSplit(); 0");
        assert_eq!(eval(&mut engine, split_first), split_first_want);
        assert_eq!(eval(&mut engine, split_second), split_second_want);
    }

    let (mut engine, store) = lazy_engine();
    eval(&mut engine, setup);
    assert_eq!(eval(&mut engine, "f1s[0]()"), "2,5,function");
    evict_all(&mut engine.realm_mut().vm, store.as_ref());
    assert_eq!(eval(&mut engine, "f1s[1]()"), "5,function,2");
    assert_eq!(eval(&mut engine, "f1s[0]()"), "2,5,function");

    assert_eq!(
        eval(&mut engine, &format!("f2s[0]({f2_args})")),
        "ReferenceError,7,25,function,1"
    );
    evict_all(&mut engine.realm_mut().vm, store.as_ref());
    assert_eq!(
        eval(&mut engine, &format!("f2s[1]({f2_args})")),
        "25,function,7,ReferenceError,1"
    );

    eval(&mut engine, "var ev = outerEval(); 0");
    assert_eq!(eval(&mut engine, "ev[0]()"), "1");
    evict_all(&mut engine.realm_mut().vm, store.as_ref());
    assert_eq!(eval(&mut engine, "ev[1]()"), "11");
    assert_eq!(eval(&mut engine, "ev[0]()"), "1");

    eval(&mut engine, "var es = outerEvalSplit(); 0");
    assert_eq!(eval(&mut engine, "es[0]()"), "1");
    evict_all(&mut engine.realm_mut().vm, store.as_ref());
    assert_eq!(eval(&mut engine, "es[1]()"), "ReferenceError");
    assert_eq!(eval(&mut engine, "es[0]()"), "1");
}

#[test]
fn shared_arc_snapshots_isolate_siblings_and_invalidate_on_with_privates_and_super() {
    let setup = r#"
var sharedApi = (function() {
  let b0=0,b1=1,b2=2,b3=3,b4=4,b5=5,b6=6,b7=7,b8=8,b9=9,b10=10,b11=11,b12=12,b13=13,b14=14,b15=15;
  function f1() { const pad = b1+b2+b3+b4+b5+b6+b7+b8+b9+b10; return b0 + 1; }
  function tiny() { return 1; }
  function f2() {
    const pad = b1+b2+b3+b4+b5+b6+b7+b8+b9+b10;
    const inner = () => b11 + 1;
    return inner;
  }
  function evalZ() { return eval("[b8 * 4, b7 * 4, b12].join(',')"); }
  function f3() { const pad = b1+b2+b3+b4+b5+b6+b7+b8+b9+b10; return evalZ(); }
  return { f1: f1, f2: f2, f3: f3 };
})();
0
"#;
    let mut engine = Engine::new().expect("engine");
    let store = Arc::new(MemStore::default());
    let shared: Arc<SharedCodeStore> = store.clone();
    {
        let vm = &mut engine.realm_mut().vm;
        vm.enable_lazy_compilation(64);
        vm.set_code_store(shared);
    }
    eval(&mut engine, setup);
    let (f1, f2, f3) = {
        let vm = &engine.realm().vm;
        (
            compiler_of(vm, "f1"),
            compiler_of(vm, "f2"),
            compiler_of(vm, "f3"),
        )
    };
    assert!(Arc::ptr_eq(&f1, &f2));
    assert!(Arc::ptr_eq(&f2, &f3));

    assert_eq!(eval(&mut engine, "sharedApi.f1()"), "1");
    evict_all(&mut engine.realm_mut().vm, store.as_ref());
    assert_eq!(eval(&mut engine, "sharedApi.f2()()"), "12");
    assert_eq!(eval(&mut engine, "sharedApi.f3()"), "32,28,12");
    assert_eq!(
        eval(
            &mut engine,
            "[sharedApi.f1(), sharedApi.f2()(), sharedApi.f3()].join(',')"
        ),
        "1,12,32,28,12"
    );

    let (mut engine, _) = lazy_engine();
    let checks = r#"
function runChecks() {
  function withCheck() {
    let x = 1;
    let inside;
    with ({ x: 99 }) { inside = x; }
    return [x, inside, x].join(",");
  }
  function classCheck() {
    class A { #v = 11; get() { return this.#v; } }
    class B { #v = 22; get() { return this.#v; } }
    return [new A().get(), new B().get()].join(",");
  }
  function superCheck() {
    class Base {}
    class Derived extends Base {
      constructor() {
        const before = () => { try { return this; } catch (e) { return e.name; } };
        const first = before();
        super();
        const after = () => "ok";
        this.out = [first, after(), after()].join(",");
      }
    }
    return new Derived().out;
  }
  return [withCheck(), classCheck(), superCheck()].join("|");
}
runChecks();
"#;
    assert_eq!(
        eval(&mut engine, checks),
        "1,99,1|11,22|ReferenceError,ok,ok"
    );
}
