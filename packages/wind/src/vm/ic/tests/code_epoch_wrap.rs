// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cache clearing on code swap-out, collection, and truncate wrap is checked deterministically.
//! Each test verifies that swapped or freed chunks cannot match stale cache entries.

use std::sync::{Arc, Mutex};
use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use crate::compiler::bytecode::ChunkStorage;
use crate::error::JsError;
use crate::host::{CodeStore, HostHooks};
use crate::value::{ChunkId, Value};
use crate::vm::Vm;
use crate::{DefaultHost, Engine};

#[derive(Default)]
struct MemCodeStore {
    min_bytes: usize,
    entries: Mutex<Vec<Option<Vec<u8>>>>,
}

impl CodeStore for MemCodeStore {
    fn min_bytes(&self) -> usize {
        self.min_bytes
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        let mut entries = self.entries.lock().expect("entries");
        if let Some(index) = entries.iter().position(Option::is_none) {
            entries[index] = Some(bytes.to_vec());
            Some(index as u32 + 1)
        } else {
            entries.push(Some(bytes.to_vec()));
            Some(entries.len() as u32)
        }
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        let entries = self.entries.lock().expect("entries");
        let Some(Some(bytes)) = entries.get((key as usize).saturating_sub(1)) else {
            return false;
        };
        let Some(end) = offset.checked_add(len) else {
            return false;
        };
        let Some(slice) = bytes.get(offset..end) else {
            return false;
        };
        out.clear();
        out.extend_from_slice(slice);
        true
    }

    fn release(&self, key: u32, _len: usize) {
        let mut entries = self.entries.lock().expect("entries");
        if let Some(slot) = entries.get_mut((key as usize).saturating_sub(1)) {
            *slot = None;
        }
    }
}

fn global_value(vm: &mut Vm, name: &str) -> Value {
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom).expect(name).value
}

fn call_global(vm: &mut Vm, name: &str, args: &[Value]) -> Value {
    let callee = global_value(vm, name);
    vm.call_value(callee, Value::UNDEFINED, args, &mut DefaultHost)
        .expect(name)
}

fn call_global_text(vm: &mut Vm, name: &str, args: &[Value]) -> String {
    let value = call_global(vm, name, args);
    let id = value.as_string().expect("string");
    vm.heap.strings.to_rust_string_lossy(id)
}

fn global_chunk(vm: &Vm, name: &str) -> ChunkId {
    let atom = vm.atoms.find(name).expect("atom");
    let value = vm.global_binding(atom).expect("global").value;
    let id = value.as_object().expect("closure");
    crate::vm::call::closure_parts(vm, id)
        .expect("closure parts")
        .1
}

fn spill_trigger_body() -> String {
    let locals = (0..=158)
        .map(|i| format!("v{i}=a"))
        .collect::<Vec<_>>()
        .join(",");
    let mut expr = "a".to_owned();
    for i in (0..=104).rev() {
        expr = format!("((v{i}+a)+{expr})");
    }
    format!(
        "(function(a){{let {locals};{}return {expr};}})(1)",
        "()=>1;".repeat(20)
    )
}

#[derive(Clone, Copy)]
enum AccessorCase {
    Shape,
    Proto,
    OwnDict,
}

impl AccessorCase {
    fn setup(self) -> &'static str {
        match self {
            Self::Shape => {
                r#"
                var targetObj = { x: 41 };
                function accGetter() { return this.x + 1; }
                Object.defineProperty(targetObj, 'a', { get: accGetter, configurable: true });
                function otherFn() { return 7; }
                function readIt(o) { return o.a; }
                function warm() {
                    let s = 0;
                    for (let i = 0; i < 4; i++) s += readIt(targetObj);
                    return s;
                }
                function readOnce() { return readIt(targetObj); }
                otherFn();
            "#
            }
            Self::Proto => {
                r#"
                var protoObj = {};
                function accGetter() { return this.x + 1; }
                Object.defineProperty(protoObj, 'a', { get: accGetter, configurable: true });
                var targetObj = Object.create(protoObj);
                targetObj.x = 41;
                function otherFn() { return 7; }
                function readIt(o) { return o.a; }
                function warm() {
                    let s = 0;
                    for (let i = 0; i < 4; i++) s += readIt(targetObj);
                    return s;
                }
                function readOnce() { return readIt(targetObj); }
                otherFn();
            "#
            }
            Self::OwnDict => {
                r#"
                var targetObj = { x: 41 };
                function accGetter() { return this.x + 1; }
                Object.defineProperty(targetObj, 'a', { get: accGetter, configurable: true });
                Object.defineProperty(targetObj, '0', {
                    value: 1, writable: false, configurable: true,
                });
                function otherFn() { return 7; }
                function readIt(o) { return o.a; }
                function warm() {
                    let s = 0;
                    for (let i = 0; i < 4; i++) s += readIt(targetObj);
                    return s;
                }
                function readOnce() { return readIt(targetObj); }
                otherFn();
            "#
            }
        }
    }
}

fn probe_getter(vm: &mut Vm, kind: AccessorCase) -> bool {
    let getter = global_value(vm, "accGetter");
    let target = global_value(vm, "targetObj");
    let target_id = target.as_object().expect("target");
    match kind {
        AccessorCase::Shape => crate::vm::ic::probe_shape_getter(vm, getter).is_some(),
        AccessorCase::Proto | AccessorCase::OwnDict => {
            let atom_a = vm.atoms.find("a").expect("atom a");
            let word0 = vm.heap.get_word(target_id.raw(), 0);
            crate::vm::ic::probe_ordinary_getter_set(vm, word0, target_id, atom_a, false).is_some()
        }
    }
}

fn run_evict_getter_case(kind: AccessorCase, restore_before_call: bool) {
    let mut engine = Engine::new().expect("engine");
    let store = Arc::new(MemCodeStore {
        min_bytes: 1,
        entries: Default::default(),
    });
    {
        let vm = &mut engine.realm_mut().vm;
        vm.set_code_store(store.clone());
    }
    engine.eval_script(kind.setup()).expect("setup");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    assert_eq!(call_global(vm, "warm", &[]), Value::from_i32(168));
    assert_eq!(call_global(vm, "warm", &[]), Value::from_i32(168));
    if !cfg!(feature = "gc_zeal") {
        assert!(probe_getter(vm, kind));
    }
    let base_evictions = vm.chunks.evictions();
    let getter_id = global_value(vm, "accGetter").as_object().expect("getter");
    let getter_chunk = crate::vm::call::closure_parts(vm, getter_id)
        .expect("getter closure")
        .1;
    let other_id = global_value(vm, "otherFn").as_object().expect("other");
    let other_chunk = crate::vm::call::closure_parts(vm, other_id)
        .expect("other closure")
        .1;
    assert!(
        vm.evict_chunk(getter_chunk, store.as_ref())
            .expect("evict getter")
    );
    assert!(matches!(
        vm.chunks.get(getter_chunk).map(|c| &c.storage),
        Some(ChunkStorage::Swapped(_))
    ));
    assert!(!probe_getter(vm, kind));
    vm.chunks
        .set_evictions_for_test(base_evictions.wrapping_add((1 << 24) - 1));
    assert!(
        vm.evict_chunk(other_chunk, store.as_ref())
            .expect("evict other")
    );
    assert_eq!(vm.chunks.evictions(), base_evictions.wrapping_add(1 << 24));
    if restore_before_call {
        assert!(vm.load_chunk(getter_chunk).expect("restore"));
    }
    assert!(!probe_getter(vm, kind));
    assert_eq!(call_global(vm, "readOnce", &[]), Value::from_i32(42));
}

#[test]
fn getter_caches_are_dropped_when_code_is_swapped_out() {
    for kind in [
        AccessorCase::Shape,
        AccessorCase::Proto,
        AccessorCase::OwnDict,
    ] {
        for restore_before_call in [false, true] {
            run_evict_getter_case(kind, restore_before_call);
        }
    }
}

fn on_first(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    assert!(vm.parked_gen.is_parked());
    let gen_chunk = global_chunk(vm, "gen");
    let store = vm.code_store.clone().expect("store");
    vm.chunks.set_evictions_for_test(u32::MAX);
    assert!(
        vm.evict_chunk(gen_chunk, store.as_ref())
            .expect("evict gen")
    );
    assert!(!vm.parked_gen.is_parked());
    assert_eq!(vm.chunks.evictions(), u32::MAX);
    Ok(Value::UNDEFINED)
}

#[test]
fn call_ctor_field_init_parked_and_pos_caches_are_dropped_on_swap() {
    let mut engine = Engine::new().expect("engine");
    let store = Arc::new(MemCodeStore {
        min_bytes: 1,
        entries: Default::default(),
    });
    {
        let vm = &mut engine.realm_mut().vm;
        vm.set_code_store(store.clone());
        let atom = vm.intern("onFirst");
        let value = vm.register_native(atom, on_first);
        vm.declare_global(atom, value, true);
    }
    engine
        .eval_script(
            r#"
                function plainFn(x) { return x + 10; }
                class Boxed {
                    f = 7;
                    constructor(v) { this.v = v + this.f; }
                }
                function otherFn() { return 9; }
                function* gen() { yield 10; yield 20; yield 30; }
                function runGen() {
                    let sum = 0;
                    for (const v of gen()) {
                        if (v === 10) onFirst();
                        sum += v;
                    }
                    return sum;
                }
                function stackLine() { return new Error().stack; }
                function makeBoxed(v) { return new Boxed(v).v; }
                function warmAll() {
                    const a = plainFn(1) + plainFn(2);
                    const b = new Boxed(1).v + new Boxed(2).v;
                    const s = stackLine();
                    otherFn();
                    return [a, b, s.includes('stackLine')].join(':');
                }
            "#,
        )
        .expect("setup");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    for _ in 0..2 {
        assert_eq!(call_global_text(vm, "warmAll", &[]), "23:17:true");
    }
    let boxed_id = global_value(vm, "Boxed").as_object().expect("Boxed");
    let field_init_chunk = crate::vm::super_construct::field_init(vm, boxed_id)
        .and_then(Value::as_object)
        .and_then(|id| crate::vm::call::closure_parts(vm, id))
        .expect("field init closure")
        .1;
    let plain_chunk = global_chunk(vm, "plainFn");
    let boxed_chunk = global_chunk(vm, "Boxed");
    let stack_chunk = global_chunk(vm, "stackLine");
    let other_chunk = global_chunk(vm, "otherFn");
    assert_eq!(call_global(vm, "runGen", &[]), Value::from_i32(60));
    assert!(vm.evict_chunk(plain_chunk, store.as_ref()).expect("plain"));
    assert!(vm.evict_chunk(boxed_chunk, store.as_ref()).expect("boxed"));
    assert!(
        vm.evict_chunk(field_init_chunk, store.as_ref())
            .expect("field init")
    );
    assert!(vm.evict_chunk(stack_chunk, store.as_ref()).expect("stack"));
    vm.chunks.set_evictions_for_test(u32::MAX);
    assert!(vm.evict_chunk(other_chunk, store.as_ref()).expect("other"));
    assert_eq!(vm.chunks.evictions(), u32::MAX);
    assert_eq!(
        call_global(vm, "plainFn", &[Value::from_i32(5)]),
        Value::from_i32(15)
    );
    assert_eq!(
        call_global(vm, "makeBoxed", &[Value::from_i32(5)]),
        Value::from_i32(12)
    );
    assert!(call_global_text(vm, "stackLine", &[]).contains("stackLine"));
    assert_eq!(call_global(vm, "runGen", &[]), Value::from_i32(60));
}

#[test]
fn settled_literal_table_is_dropped_when_code_is_swapped_out() {
    let mut engine = Engine::new().expect("engine");
    let store = Arc::new(MemCodeStore {
        min_bytes: 1,
        entries: Default::default(),
    });
    engine.realm_mut().vm.set_code_store(store.clone());
    engine
        .eval_script("function lit() { return {}; } function otherFn() { return 9; } otherFn();")
        .expect("setup");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    for _ in 0..12 {
        call_global(vm, "lit", &[]);
    }
    if !cfg!(feature = "gc_zeal") {
        assert!(vm.heap.literal_settled.is_some());
    }
    let other_chunk = global_chunk(vm, "otherFn");
    assert!(vm.evict_chunk(other_chunk, store.as_ref()).expect("other"));
    assert!(vm.heap.literal_settled.is_none());
    assert!(call_global(vm, "lit", &[]).as_object().is_some());
}

#[test]
fn sweep_clears_call_and_getter_caches_before_truncate_wrap() {
    let mut engine = Engine::new().expect("engine");
    let body = spill_trigger_body();
    let setup = r#"
        var oldFn = null, oldGetter = null, holder = null;
        var newFn = null, newGetter = null, newHolder = null;
        function readIt(o) { return o.a; }
        function warm(o) {
            let s = 0;
            for (let i = 0; i < 4; i++) s += readIt(o);
            return s;
        }
        function callOld() { return oldFn(); }
        function callNew() { return newFn(); }
        function makeOld() {
            oldFn = new Function('return 11');
            oldGetter = new Function('return this.x + 1');
            holder = { x: 41 };
            Object.defineProperty(holder, 'a', { get: oldGetter, configurable: true });
        }
        function dropOld() { oldFn = null; oldGetter = null; holder = null; }
        function makeNew() {
            newFn = new Function('return 22');
            newGetter = new Function('return this.x + 1');
            newHolder = { x: 41 };
            Object.defineProperty(newHolder, 'a', { get: newGetter, configurable: true });
        }
        function triggerTruncate(src) { return eval(src); }
        var truncSrc = ""#
        .to_owned()
        + &body
        + r#"";
    "#;
    engine.eval_script(&setup).expect("setup");
    let vm = &mut engine.realm_mut().vm;
    call_global(vm, "makeOld", &[]);
    let old_getter_val = global_value(vm, "oldGetter");
    let old_getter_id = old_getter_val.as_object().expect("old getter");
    let holder = global_value(vm, "holder");
    assert_eq!(call_global(vm, "warm", &[holder]), Value::from_i32(168));
    assert_eq!(call_global(vm, "warm", &[holder]), Value::from_i32(168));
    assert_eq!(call_global(vm, "callOld", &[]), Value::from_i32(11));
    assert_eq!(call_global(vm, "callOld", &[]), Value::from_i32(11));
    if !cfg!(feature = "gc_zeal") {
        assert!(crate::vm::ic::probe_shape_getter(vm, old_getter_val).is_some());
    }
    call_global(vm, "dropOld", &[]);
    let stats = vm.collect_garbage(&mut DefaultHost);
    assert!(stats.chunks_freed > 0);
    call_global(vm, "makeNew", &[]);
    let new_getter_val = global_value(vm, "newGetter");
    let trunc_src = global_value(vm, "truncSrc");
    let ev_before = vm.chunks.evictions();
    call_global(vm, "triggerTruncate", &[trunc_src]);
    let k = vm.chunks.evictions().wrapping_sub(ev_before);
    let fallback = std::env::var_os("WIND_FORCE_LAZY").is_some()
        || cfg!(feature = "gc_zeal")
        || cfg!(feature = "preparse_all");
    let base_evictions = 0u32;
    if k == 0 {
        assert!(fallback, "expected truncate evictions");
        vm.chunks
            .set_evictions_for_test(base_evictions.wrapping_sub(1));
        vm.chunks.note_eviction();
    } else {
        vm.collect_garbage(&mut DefaultHost);
        vm.chunks
            .set_evictions_for_test(base_evictions.wrapping_sub(k));
        call_global(vm, "triggerTruncate", &[trunc_src]);
    }
    assert_eq!(vm.chunks.evictions(), u32::MAX);
    assert_eq!(call_global(vm, "callNew", &[]), Value::from_i32(22));
    assert!(crate::vm::ic::probe_shape_getter(vm, Value::from_object(old_getter_id)).is_none());
    assert!(crate::vm::ic::probe_shape_getter(vm, new_getter_val).is_none());
}
