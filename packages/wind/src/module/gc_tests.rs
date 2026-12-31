// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::borrow::ToOwned;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use super::runtime::{ImportProgress, ModuleId, ModuleRuntime, ModuleSource, take_thrown_value};
use super::runtime_tests::{EntryRun, Loader, TestHost, as_text, drive, realm, run_module};
use crate::error::JsError;
use crate::heap::SlabClass;
#[cfg(not(feature = "gc_zeal"))]
use crate::heap::{ObjHeader, ObjectKind};
use crate::host::{HostHandle, HostHooks};
use crate::realm::Realm;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{Vm, get_property, set_property};
fn churn_and_collect(r: &mut Realm, host: &mut TestHost) {
    r.vm.end_job();
    r.vm.collect_young(host);
    let script = "for (let i = 0; i < 64; i++) {\
        const s = 'churn_payload_' + i + '_0123456789_abcdefghijklmnopqrstuvwxyz';\
        const o = { s, n: i };\
        const b = (1n << 128n) + BigInt(i);\
        const y = Symbol('churn_symbol_' + i + '_0123456789');\
    }";
    r.eval_value(script, host).expect("churn");
    r.vm.collect_garbage(host);
    r.vm.collect_young(host);
}
fn host_namespace(r: &mut Realm, host: &mut TestHost, text: &str) -> Value {
    let base = r.vm.enter_roots();
    let text = Value::from_string(r.vm.heap.alloc_latin1(text.as_bytes()));
    r.vm.root_temp(text);
    let object = r.vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
    r.vm.root_temp(object);
    let atom = r.vm.atoms.intern("value");
    set_property(&mut r.vm, host, object, atom, text, true).expect("set");
    r.vm.exit_roots(base);
    object
}
#[cfg(not(feature = "gc_zeal"))]
fn push_old_garbage(r: &mut Realm, host: &mut TestHost) {
    let base = r.vm.heap.roots.push_frame();
    for _ in 0..190_000 {
        let header = ObjHeader::new(ObjectKind::Ordinary);
        let id = r.vm.heap.alloc_object(SlabClass::Class4, header);
        r.vm.heap.roots.push(Value::from_object(id));
    }
    for _ in 0..40_000 {
        let id = r.vm.heap.alloc_latin1(b"dead_lazy_filler_0123456789");
        r.vm.heap.roots.push(Value::from_string(id));
    }
    r.vm.collect_young(host);
    r.vm.heap.roots.pop_frame(base);
}
struct Ctx {
    r: Realm,
    l: Loader,
    rt: ModuleRuntime,
    host: TestHost,
}
impl Ctx {
    fn new() -> Self {
        Self {
            r: realm(),
            l: Loader::default(),
            rt: ModuleRuntime::new(),
            host: TestHost::new(),
        }
    }
    fn run(&mut self, url: &str) -> Result<Value, JsError> {
        run_module(
            &mut self.rt,
            &mut self.r,
            &mut self.l,
            url,
            None,
            &mut self.host,
        )
    }
    fn start(&mut self, url: &str) -> Result<ModuleId, JsError> {
        self.rt
            .start_import(&mut self.r.vm, Some(&mut self.host), &mut self.l, url, None)
    }
    fn fail(&mut self, url: &str) {
        let error = self.run(url).expect_err("module throws");
        let _ = take_thrown_value(&mut self.r.vm, &error);
    }
    fn run_error(&mut self, url: &str) -> Value {
        let error = self.run(url).expect_err("module throws");
        take_thrown_value(&mut self.r.vm, &error).expect("thrown value")
    }
    fn set_global(&mut self, name: &str, value: Value) {
        let atom = self.r.vm.atoms.intern(name);
        self.r.vm.declare_global(atom, value, true);
    }
    fn get(&mut self, object: Value, name: &str) -> Value {
        let atom = self.r.vm.atoms.intern(name);
        get_property(&mut self.r.vm, &mut self.host, object, atom).expect(name)
    }
    fn text(&mut self, object: Value, name: &str) -> String {
        let value = self.get(object, name);
        as_text(&self.r.vm, value)
    }
    fn eval(&mut self, source: &str) -> Value {
        self.r.eval_value(source, &mut self.host).expect(source)
    }
    fn dynamic_error(&mut self, url: &str) -> Value {
        let script = format!(
            "var gc_dyn_error, gc_dyn_result;\
             import('./{url}').then(\
               () => {{ gc_dyn_result = 'fulfilled'; }},\
               (e) => {{ gc_dyn_error = e; gc_dyn_result = 'rejected'; }});"
        );
        self.eval(&script);
        drive(&mut self.rt, &mut self.r, &mut self.l, &mut self.host).expect("drive import");
        let result = self.eval("gc_dyn_result");
        assert_eq!(as_text(&self.r.vm, result), "rejected");
        self.eval("gc_dyn_error")
    }
    fn same(&mut self, a: Value, b: Value) -> bool {
        self.set_global("gc_probe_a", a);
        self.set_global("gc_probe_b", b);
        self.eval("gc_probe_a === gc_probe_b").as_bool() == Some(true)
    }
    fn start_pending(&mut self, url: &str) -> ModuleId {
        let id = self.start(url).expect("start");
        let progress = self
            .rt
            .poll_import(&mut self.r.vm, Some(&mut self.host), &mut self.l, id)
            .expect("poll");
        match progress {
            ImportProgress::Waiting(promises) => assert!(!promises.is_empty()),
            ImportProgress::Done(_) => panic!("expected pending module"),
        }
        id
    }
}
fn check_reimport(c: &mut Ctx, url: &str, check: &str) {
    let first = c.run_error(url);
    let second = c.dynamic_error(url);
    assert!(c.same(first, second), "{url}");
    c.set_global("gc_probe", first);
    let ok = c.eval(check);
    assert_eq!(ok.as_bool(), Some(true), "{url}");
}
#[test]
fn failed_module_thrown_values_survive_gc_across_jobs() {
    let mut c = Ctx::new();
    c.l.source("err_str", "throw 'mod_err_str_' + 'payload_0123456789';");
    c.l.source(
        "err_obj",
        "throw { tag: 'mod_err_obj_' + '0123456789', list: [1, 2, 3] };",
    );
    c.l.source("err_sym", "throw Symbol('mod_err_sym_' + '0123456789');");
    c.l.source("err_big", "throw (1n << 128n) + 7n;");
    for url in ["err_str", "err_obj", "err_sym", "err_big"] {
        c.fail(url);
    }
    churn_and_collect(&mut c.r, &mut c.host);
    let names = ["err_str", "err_obj", "err_sym", "err_big"];
    let checks = [
        "String(gc_probe) === 'mod_err_str_payload_0123456789'",
        "gc_probe.tag === 'mod_err_obj_0123456789' && gc_probe.list.join() === '1,2,3'",
        "String(gc_probe.description) === 'mod_err_sym_0123456789'",
        "String(gc_probe) === '340282366920938463463374607431768211463'",
    ];
    for i in 0..names.len() {
        check_reimport(&mut c, names[i], checks[i]);
    }
}
#[test]
fn failed_async_module_rejected_values_survive_gc_across_jobs() {
    let mut c = Ctx::new();
    c.l.source(
        "err_async_str",
        "await Promise.resolve(); throw 'async_err_str_' + 'payload_0123456789';",
    );
    c.l.source(
        "err_async_obj",
        "await Promise.resolve();\
         throw { tag: 'async_err_obj_' + '0123456789',\
           get message() {\
             for (let i = 0; i < 64; i++) {\
               const s = 'async_getter_' + i + '_0123456789';\
               const o = { s, list: [i, i + 1] };\
             }\
             return 'async_err_msg_' + '0123456789';\
           } };",
    );
    c.l.source("tla_dep", "await Promise.resolve(); export const ok = 1;");
    c.l.source(
        "sync_parent",
        "import { ok } from './tla_dep'; throw 'parent_err_' + '0123456789';",
    );
    for url in ["err_async_str", "err_async_obj", "sync_parent"] {
        c.fail(url);
    }
    churn_and_collect(&mut c.r, &mut c.host);
    let names = ["err_async_str", "err_async_obj", "sync_parent"];
    let checks = [
        "String(gc_probe) === 'async_err_str_payload_0123456789'",
        "gc_probe.tag === 'async_err_obj_0123456789'\
         && gc_probe.message === 'async_err_msg_0123456789'",
        "String(gc_probe) === 'parent_err_0123456789'",
    ];
    for i in 0..names.len() {
        check_reimport(&mut c, names[i], checks[i]);
    }
}
#[test]
fn failed_deferred_module_thrown_value_survives_gc_across_jobs() {
    let mut c = Ctx::new();
    c.l.source(
        "dep",
        "export const x = 1; throw 'defer_err_' + 'payload_0123456789';",
    );
    c.l.source(
        "entry1",
        "import defer * as ns from './dep';\
         let caught;\
         try { ns.x; } catch (e) { caught = e; }\
         globalThis.deferFirst = typeof caught + ':' + caught;",
    );
    c.l.source(
        "entry2",
        "import defer * as ns from './dep';\
         export const second = (() => { try { return ns.x; } catch (e) { return e; } })();",
    );
    c.run("entry1").expect("entry1");
    let first = c.eval("deferFirst");
    assert_eq!(
        as_text(&c.r.vm, first),
        "string:defer_err_payload_0123456789"
    );
    churn_and_collect(&mut c.r, &mut c.host);
    let ns2 = c.run("entry2").expect("entry2");
    let second = c.get(ns2, "second");
    assert!(second.is_string(), "second: {second:?}");
    assert_eq!(as_text(&c.r.vm, second), "defer_err_payload_0123456789");
    let dynamic = c.dynamic_error("dep");
    assert!(dynamic.is_string(), "dynamic: {dynamic:?}");
    assert_eq!(as_text(&c.r.vm, dynamic), "defer_err_payload_0123456789");
    assert!(c.same(second, dynamic));
}
#[test]
fn prepared_json_text_and_namespace_survive_gc_before_retry() {
    let mut c = Ctx::new();
    let json = "{\"title\":\"json_title_payload_0123456789\",\
        \"items\":[1,2,3,\"json_item_payload_0123456789\"],\
        \"nested\":{\"deep\":\"json_deep_payload_0123456789\"}}";
    c.l.typed("data.json", "json", ModuleSource::Json(json.to_owned()));
    let note = "note_payload_0123456789_long_text_abcdefghijklmnopqrstuvwxyz";
    c.l.typed("note.txt", "text", ModuleSource::Text(note.to_owned()));
    let host_text = "host_ns_payload_0123456789_long_text";
    let base = c.r.vm.enter_roots();
    let host_ns = host_namespace(&mut c.r, &mut c.host, host_text);
    c.r.vm.root_temp(host_ns);
    c.l.add("host_ns", None, ModuleSource::Namespace(host_ns));
    c.l.source(
        "entry",
        "import data from './data.json' with { type: 'json' };\
         import note from './note.txt' with { type: 'text' };\
         import { value as hostValue } from './host_ns';\
         import { missing as missingValue } from './missing';\
         export const jsonTitle = data.title;\
         export const jsonItems = data.items.join(',');\
         export const jsonDeep = data.nested.deep;\
         export const text = note;\
         export const host = hostValue;\
         export const missing = missingValue;",
    );
    assert!(c.start("entry").is_err());
    c.r.vm.exit_roots(base);
    churn_and_collect(&mut c.r, &mut c.host);
    c.l.source("missing", "export const missing = 'missing_ok';");
    let ns = c.run("entry").expect("retry");
    assert_eq!(c.text(ns, "jsonTitle"), "json_title_payload_0123456789");
    assert_eq!(
        c.text(ns, "jsonItems"),
        "1,2,3,json_item_payload_0123456789"
    );
    assert_eq!(c.text(ns, "jsonDeep"), "json_deep_payload_0123456789");
    assert_eq!(c.text(ns, "text"), note);
    assert_eq!(c.text(ns, "host"), host_text);
    assert_eq!(c.text(ns, "missing"), "missing_ok");
}
#[test]
fn pending_async_module_promises_and_namespaces_survive_gc() {
    let mut c = Ctx::new();
    c.l.source(
        "pending",
        "const { promise, resolve } = Promise.withResolvers();\
         globalThis.resolvePending = resolve;\
         await promise;\
         export const value = 'pending_payload_' + '0123456789';",
    );
    let id = c.start_pending("pending");
    churn_and_collect(&mut c.r, &mut c.host);
    c.eval("resolvePending('done')");
    c.host.entry = Some(EntryRun {
        id,
        outcome: None,
        waiting: Vec::new(),
    });
    drive(&mut c.rt, &mut c.r, &mut c.l, &mut c.host).expect("drive");
    let entry = c.host.entry.take().expect("entry");
    let ns = entry.outcome.expect("entry").expect("module");
    assert_eq!(c.text(ns, "value"), "pending_payload_0123456789");
    churn_and_collect(&mut c.r, &mut c.host);
    let live = c.rt.namespace(&mut c.r.vm, id).expect("namespace");
    assert_eq!(live, ns);
    assert_eq!(c.text(live, "value"), "pending_payload_0123456789");
}
#[cfg(not(feature = "gc_zeal"))]
#[test]
fn module_values_survive_lazy_sweep() {
    let mut c = Ctx::new();
    c.l.source("failed_str", "throw 'lazy_err_' + 'payload_0123456789';");
    c.l.source("failed_obj", "throw { tag: 'lazy_obj_' + '0123456789' };");
    let json = ModuleSource::Json("{\"title\":\"lazy_json_payload_0123456789\"}".to_owned());
    c.l.typed("data.json", "json", json);
    let text = ModuleSource::Text("lazy_text_payload_0123456789".to_owned());
    c.l.typed("note.txt", "text", text);
    c.l.source(
        "prep",
        "import data from './data.json' with { type: 'json' };\
         import note from './note.txt' with { type: 'text' };\
         import { x } from './missing';\
         export const result = data.title + '|' + note + '|' + x;",
    );
    c.fail("failed_str");
    c.fail("failed_obj");
    assert!(c.start("prep").is_err());
    c.r.vm.end_job();
    push_old_garbage(&mut c.r, &mut c.host);
    c.r.vm.collect_due(&mut c.host);
    assert!(c.r.vm.heap.unswept.is_some());
    let churn_base = c.r.vm.heap.roots.push_frame();
    let mut steps = 0;
    while c.r.vm.heap.unswept.is_some() {
        let heap = &mut c.r.vm.heap;
        let obj = heap.alloc_object(SlabClass::Class4, ObjHeader::new(ObjectKind::Ordinary));
        let text = heap.alloc_latin1(b"lazy_churn_payload_0123456789");
        heap.roots.push(Value::from_object(obj));
        heap.roots.push(Value::from_string(text));
        heap.sweep_step();
        steps += 1;
        assert!(steps < 2000, "lazy sweep did not finish");
    }
    c.r.vm.heap.roots.pop_frame(churn_base);
    let thrown = c.run_error("failed_str");
    assert_eq!(as_text(&c.r.vm, thrown), "lazy_err_payload_0123456789");
    let thrown = c.run_error("failed_obj");
    assert_eq!(c.text(thrown, "tag"), "lazy_obj_0123456789");
    c.l.source("missing", "export const x = 'missing_ok';");
    let ns = c.run("prep").expect("prep");
    let expected = "lazy_json_payload_0123456789|lazy_text_payload_0123456789|missing_ok";
    assert_eq!(c.text(ns, "result"), expected);
    assert!(c.r.vm.heap.miscounted().is_empty());
}
#[test]
fn module_runtime_clear_releases_vm_module_roots() {
    let mut c = Ctx::new();
    c.l.source("failed_str", "throw 'clear_err_' + '0123456789';");
    c.l.source("failed_obj", "throw { tag: 'clear_obj_' + '0123456789' };");
    c.l.typed(
        "data.json",
        "json",
        ModuleSource::Json("{\"n\":1}".to_owned()),
    );
    let text = ModuleSource::Text("clear_text".to_owned());
    c.l.typed("note.txt", "text", text);
    let base = c.r.vm.enter_roots();
    let host_ns = host_namespace(&mut c.r, &mut c.host, "clear_host_ns");
    c.r.vm.root_temp(host_ns);
    c.l.add("host_ns", None, ModuleSource::Namespace(host_ns));
    c.l.source(
        "prep",
        "import data from './data.json' with { type: 'json' };\
         import note from './note.txt' with { type: 'text' };\
         import { value } from './host_ns';\
         import { missing } from './missing';\
         export const out = [data.n, note, value, missing].join(',');",
    );
    let linked_ns = host_namespace(&mut c.r, &mut c.host, "clear_linked");
    c.r.vm.root_temp(linked_ns);
    c.l.add("linked_ns", None, ModuleSource::Namespace(linked_ns));
    c.l.source("dep", "export const x = 1;");
    c.l.source(
        "deferred",
        "import defer * as ns from './dep'; export const read = () => ns.x;",
    );
    c.l.source(
        "pending",
        "const { promise, resolve } = Promise.withResolvers();\
         globalThis.clearResolve = resolve;\
         await promise;\
         export const value = 'pending';",
    );
    c.fail("failed_str");
    c.fail("failed_obj");
    assert!(c.start("prep").is_err());
    c.run("linked_ns").expect("linked ns");
    c.r.vm.exit_roots(base);
    c.run("deferred").expect("deferred");
    c.start_pending("pending");
    assert!(c.r.vm.module_roots.iter().any(|v| v != Value::UNDEFINED));
    c.rt.clear(&mut c.r.vm);
    assert!(c.r.vm.module_roots.iter().all(|v| v == Value::UNDEFINED));
    c.r.vm.collect_garbage(&mut c.host);
    c.l.source("fresh", "export const value = 7;");
    let ns = c.run("fresh").expect("fresh");
    let value = c.get(ns, "value");
    assert_eq!(value.as_i32(), Some(7));
    assert!(c.r.vm.module_roots.iter().any(|v| v != Value::UNDEFINED));
}

#[derive(Default)]
struct BridgeModuleHost {
    before_gc_calls: u64,
    cached_object: Option<ObjectId>,
    swept_handles: Vec<HostHandle>,
}

impl HostHooks<Vm> for BridgeModuleHost {
    fn before_gc(&mut self, _vm: &mut Vm) {
        self.before_gc_calls += 1;
        self.cached_object = None;
    }

    fn on_host_object_swept(&mut self, handle: HostHandle) {
        self.swept_handles.push(handle);
    }
}

#[test]
fn module_namespace_and_eval_collect_with_real_host() {
    let mut r = realm();
    let mut loader = Loader::default();
    let mut rt = ModuleRuntime::new();
    loader.source("leaf", "export const a = 1, b = 2;");
    loader.source("mid", "import * as ns from './leaf'; export { ns };");
    loader.source(
        "entry",
        "import * as leafNs from './leaf';
         import defer * as defNs from './mid';
         for (let i = 0; i < 40; i++) new Uint8Array(65536);
         eval('1');
         export const sum = leafNs.a + defNs.ns.b;",
    );
    let mut host = BridgeModuleHost::default();
    r.vm.end_job();
    let cached = r.vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
    host.cached_object = Some(cached.as_object().expect("cached"));
    let handle = HostHandle::new(91);
    let _ = r.vm.alloc_host_object(handle, false);
    #[cfg(not(feature = "gc_zeal"))]
    let gc_before = r.vm.heap.gc_count();
    let before_gc_before = host.before_gc_calls;
    let id = rt
        .start_import(&mut r.vm, Some(&mut host), &mut loader, "entry", None)
        .expect("start");
    let ns = match rt
        .poll_import(&mut r.vm, Some(&mut host), &mut loader, id)
        .expect("poll")
    {
        ImportProgress::Done(ns) => ns,
        ImportProgress::Waiting(_) => panic!("expected done"),
    };
    assert!(host.before_gc_calls > before_gc_before);
    assert!(host.cached_object.is_none());
    #[cfg(not(feature = "gc_zeal"))]
    {
        let gc_after = r.vm.heap.gc_count();
        assert!(gc_after > gc_before);
        assert_eq!(
            host.before_gc_calls - before_gc_before,
            gc_after - gc_before
        );
        assert!(host.swept_handles.contains(&handle));
    }
    let again = rt.namespace(&mut r.vm, id).expect("ns");
    assert_eq!(ns.to_bits(), again.to_bits());
    let sum_atom = r.vm.atoms.intern("sum");
    let sum = get_property(&mut r.vm, &mut host, ns, sum_atom).expect("sum");
    assert_eq!(sum.as_i32(), Some(3));
}
