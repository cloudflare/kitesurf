// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::runtime::{ModuleRuntime, ModuleSource, ModuleSourceLoader};
use crate::error::{ErrorKind, JsError};
use crate::realm::Realm;
use crate::value::Value;
use crate::vm::{Vm, get_property, set_property};
use rustc_hash::FxHashMap;

type Res<T> = Result<T, JsError>;

#[derive(Default)]
pub(super) struct Loader {
    sources: FxHashMap<(String, Option<String>), ModuleSource>,
    loads: Vec<(String, Option<String>)>,
}

impl Loader {
    fn add(&mut self, spec: &str, mt: Option<&str>, source: ModuleSource) {
        self.sources
            .insert((spec.to_owned(), mt.map(str::to_owned)), source);
    }
    pub(super) fn source(&mut self, spec: &str, text: &str) {
        self.add(spec, None, ModuleSource::Source(text.to_owned()));
    }
    fn typed(&mut self, spec: &str, mt: &str, source: ModuleSource) {
        self.add(spec, Some(mt), source);
    }
    pub(super) fn loads_of(&self, spec: &str) -> usize {
        self.loads.iter().filter(|(url, _)| url == spec).count()
    }
}

impl ModuleSourceLoader for Loader {
    fn resolve_specifier(
        &mut self,
        spec: &str,
        referrer: Option<&str>,
        _mt: Option<&str>,
    ) -> Res<String> {
        let Some(rest) = spec.strip_prefix("./") else {
            return Ok(spec.to_owned());
        };
        let Some((dir, _)) = referrer.and_then(|url| url.rsplit_once('/')) else {
            return Ok(rest.to_owned());
        };
        Ok(format!("{dir}/{rest}"))
    }
    fn load_source(&mut self, url: &str, mt: Option<&str>) -> Res<ModuleSource> {
        let key = (url.to_owned(), mt.map(str::to_owned));
        self.loads.push(key.clone());
        self.sources.get(&key).cloned().ok_or_else(|| {
            JsError::new(
                ErrorKind::TypeError,
                format!("module source missing for {url}"),
            )
        })
    }
}

pub(super) fn realm() -> Realm {
    Realm::new().expect("realm")
}

fn load_typed(
    rt: &mut ModuleRuntime,
    r: &mut Realm,
    l: &mut Loader,
    spec: &str,
    mt: Option<&str>,
) -> Value {
    rt.load_and_evaluate_vm_with_host_typed(&mut r.vm, None, spec, mt, l)
        .expect("load typed")
}

fn get(vm: &mut Vm, object: Value, name: &str) -> Value {
    let atom = vm.atoms.intern(name);
    let mut host = crate::DefaultHost;
    get_property(vm, &mut host, object, atom).expect("get property")
}

fn set(vm: &mut Vm, object: Value, name: &str, value: Value) {
    let atom = vm.atoms.intern(name);
    let mut host = crate::DefaultHost;
    set_property(vm, &mut host, object, atom, value, true).expect("set property");
}

fn call(vm: &mut Vm, function: Value) -> Value {
    let mut host = crate::DefaultHost;
    vm.call_value(function, Value::UNDEFINED, &[], &mut host)
        .expect("call")
}

pub(super) fn as_text(vm: &Vm, value: Value) -> String {
    let id = value.as_string().expect("string value");
    vm.heap.strings.to_rust_string_lossy(id)
}

#[test]
fn typed_evaluation_reuses_module_and_namespace() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let src = "globalThis.__ks_eval_count = (globalThis.__ks_eval_count || 0) + 1;\
        export const count = globalThis.__ks_eval_count;";
    l.source("entry", src);
    let first = load_typed(&mut rt, &mut r, &mut l, "entry", None);
    let second = load_typed(&mut rt, &mut r, &mut l, "entry", None);
    assert_eq!(first, second);
    assert_eq!(l.loads_of("entry"), 1);
    assert_eq!(get(&mut r.vm, first, "count").as_i32(), Some(1));
    let count = r
        .eval_value("globalThis.__ks_eval_count", &mut crate::DefaultHost)
        .expect("global count");
    assert_eq!(count.as_i32(), Some(1));
}

#[test]
fn typed_module_sources_cache_separately() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.typed("data", "text", ModuleSource::Text("hello".to_owned()));
    l.typed("data", "json", ModuleSource::Json("{\"n\":4}".to_owned()));
    l.source("data", "export const kind='js';");
    let text = load_typed(&mut rt, &mut r, &mut l, "data", Some("text"));
    let json = load_typed(&mut rt, &mut r, &mut l, "data", Some("json"));
    let plain = load_typed(&mut rt, &mut r, &mut l, "data", None);
    let hello = get(&mut r.vm, text, "default");
    assert_eq!(as_text(&r.vm, hello), "hello");
    let data = get(&mut r.vm, json, "default");
    assert_eq!(get(&mut r.vm, data, "n").as_i32(), Some(4));
    let kind = get(&mut r.vm, plain, "kind");
    assert_eq!(as_text(&r.vm, kind), "js");
    let text_again = load_typed(&mut rt, &mut r, &mut l, "data", Some("text"));
    assert_eq!(text, text_again);
    let seen: Vec<(String, Option<String>)> = l
        .loads
        .iter()
        .filter(|(url, _)| url == "data")
        .cloned()
        .collect();
    assert_eq!(seen.len(), 3);
    assert!(seen.contains(&("data".to_owned(), Some("text".to_owned()))));
    assert!(seen.contains(&("data".to_owned(), Some("json".to_owned()))));
    assert!(seen.contains(&("data".to_owned(), None)));
}

#[test]
fn import_conversions_keep_active_host() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let src = "const spec = { toString: () => import.meta.resolve('./dep') };\
        export const url = import.meta.resolve(spec);\
        export const pending = import(spec);";
    l.source("dir/main", src);
    l.source("dir/dep", "export const value = 7;");
    let ns = load_typed(&mut rt, &mut r, &mut l, "dir/main", None);
    let url = get(&mut r.vm, ns, "url");
    assert_eq!(as_text(&r.vm, url), "dir/dep");
    let pending = get(&mut r.vm, ns, "pending");
    assert_eq!(get(&mut r.vm, pending, "__ks_state").as_i32(), Some(1));
    let dep = get(&mut r.vm, pending, "__ks_value");
    assert_eq!(get(&mut r.vm, dep, "value").as_i32(), Some(7));
}

#[test]
fn namespace_module_reads_live_host_properties() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let host_ns = r
        .eval_value("({x: 1, default: 2})", &mut crate::DefaultHost)
        .expect("host namespace");
    l.add("host", None, ModuleSource::Namespace(host_ns));
    let main = "import {x} from './host';import def from './host';\
        import * as all from './host';export {x, def};\
        export function read(){return x + ':' + def;}\
        export function readAll(){return all.x + ':' + all.default;}";
    l.source("main", main);
    let ns = load_typed(&mut rt, &mut r, &mut l, "main", None);
    let read = get(&mut r.vm, ns, "read");
    let read_all = get(&mut r.vm, ns, "readAll");
    let first = call(&mut r.vm, read);
    assert_eq!(as_text(&r.vm, first), "1:2");
    let first_all = call(&mut r.vm, read_all);
    assert_eq!(as_text(&r.vm, first_all), "1:2");
    set(&mut r.vm, host_ns, "x", Value::from_i32(5));
    set(&mut r.vm, host_ns, "default", Value::from_i32(6));
    assert_eq!(get(&mut r.vm, ns, "x").as_i32(), Some(5));
    assert_eq!(get(&mut r.vm, ns, "def").as_i32(), Some(6));
    let second = call(&mut r.vm, read);
    assert_eq!(as_text(&r.vm, second), "5:6");
    let second_all = call(&mut r.vm, read_all);
    assert_eq!(as_text(&r.vm, second_all), "5:6");
    let cached = load_typed(&mut rt, &mut r, &mut l, "main", None);
    assert_eq!(ns, cached);
}

#[test]
fn module_export_namespace_getter_wrapper() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let src = "var d = Object.defineProperty;\n\
        var w = (t, e) => { for (var k in e) d(t, k, { get: e[k], enumerable: true }); };\n\
        var NS = {};\n\
        w(NS, { Provider: () => P });\n\
        class P { static instance() { return 'static-ns'; } }\n\
        export { NS };";
    l.source("g18", src);
    let ns = load_typed(&mut rt, &mut r, &mut l, "g18", None);
    let inner = get(&mut r.vm, ns, "NS");
    let provider = get(&mut r.vm, inner, "Provider");
    let instance_fn = get(&mut r.vm, provider, "instance");
    let got = call(&mut r.vm, instance_fn);
    assert_eq!(as_text(&r.vm, got), "static-ns");
}

fn eval_text(r: &mut Realm, source: &str) -> String {
    let mut host = crate::DefaultHost;
    crate::builtins::promise::drain_microtasks(&mut r.vm, &mut host, 4096).expect("drain");
    let value = r.eval_value(source, &mut host).expect("eval");
    as_text(&r.vm, value)
}

#[test]
fn module_using_disposes_active_resources_on_throw() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let src = "globalThis.log = [];\
        using a = { [Symbol.dispose]() { log.push('a'); } };\
        using b = { [Symbol.dispose]() { log.push('b'); } };\
        log.push('body');\
        if (log.length) throw new RangeError('boom');\
        using c = { [Symbol.dispose]() { log.push('c'); } };";
    l.source("entry", src);
    let error = rt
        .load_and_evaluate_vm_with_host_typed(&mut r.vm, None, "entry", None, &mut l)
        .expect_err("module throws");
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert_eq!(error.message, "boom");
    assert_eq!(eval_text(&mut r, "log.join()"), "body,b,a");
}

#[test]
fn module_using_rejects_import_with_suppressed_disposal_error() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.source(
        "sync",
        "using a = { [Symbol.dispose]() { throw new Error('dispose'); } };\
        throw new Error('body');",
    );
    l.source(
        "async",
        "await using a = { async [Symbol.asyncDispose]() { throw new Error('async dispose'); } };\
        await Promise.reject(new Error('rejected'));",
    );
    l.source(
        "entry",
        "globalThis.out = {};\
        const report = (key) => (e) => {\
          out[key] = [e instanceof SuppressedError, e.error.message, e.suppressed.message].join();\
        };\
        import('./sync').then(() => { out.sync = 'fulfilled'; }, report('sync'));\
        import('./async').then(() => { out.async = 'fulfilled'; }, report('async'));",
    );
    load_typed(&mut rt, &mut r, &mut l, "entry", None);
    assert_eq!(
        eval_text(&mut r, "out.sync + '|' + out.async"),
        "true,dispose,body|true,async dispose,rejected"
    );
}

#[test]
fn module_await_using_settles_disposal_before_importer_runs() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.source(
        "dep",
        "globalThis.log = [];\
        await using n = null;\
        await using a = { async [Symbol.asyncDispose]() { await null; log.push('async'); } };\
        using s = { [Symbol.dispose]() { log.push('sync'); } };\
        log.push('body');",
    );
    l.source("entry", "import './dep'; globalThis.seen = log.join();");
    load_typed(&mut rt, &mut r, &mut l, "entry", None);
    assert_eq!(eval_text(&mut r, "seen"), "body,sync,async");
}

#[test]
fn reclaim_atoms_preserves_live_global_namespace_keys() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    r.vm.pin_bootstrap_atoms();
    let host_ns = r
        .eval_value(
            "({ btoken: 'baked-token', other: 1 })",
            &mut crate::DefaultHost,
        )
        .expect("host ns");
    l.sources
        .insert(("baked".to_owned(), None), ModuleSource::Namespace(host_ns));
    l.source(
        "importer",
        "import { other } from './baked'; export const v = other;",
    );
    let _ = load_typed(&mut rt, &mut r, &mut l, "importer", None);
    let _ = r.vm.reclaim_atoms(0);
    let g18 = "var d = Object.defineProperty;\n\
        var w = (t, e) => { for (var k in e) d(t, k, { get: e[k], enumerable: true }); };\n\
        var NS = {};\n\
        w(NS, { Provider: () => P });\n\
        class P { static instance() { return 'static-ns'; } }\n\
        export { NS };";
    l.source("g18", g18);
    let ns = load_typed(&mut rt, &mut r, &mut l, "g18", None);
    let inner = get(&mut r.vm, ns, "NS");
    let provider = get(&mut r.vm, inner, "Provider");
    let instance_fn = get(&mut r.vm, provider, "instance");
    let got = call(&mut r.vm, instance_fn);
    assert_eq!(as_text(&r.vm, got), "static-ns");
}

#[test]
fn module_class_computed_key_await_evaluates_eagerly_under_defer() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.source(
        "dep",
        "export class C { static [await Promise.resolve('k')]() { return 'v'; } }\
        globalThis.order = (globalThis.order || '') + 'dep:' + C.k() + ';';",
    );
    l.source(
        "entry",
        "import defer * as ns from './dep';\
        globalThis.order = (globalThis.order || '') + 'entry;';",
    );
    load_typed(&mut rt, &mut r, &mut l, "entry", None);
    assert_eq!(eval_text(&mut r, "order"), "dep:v;entry;");
}

#[test]
fn module_object_key_and_pattern_await_evaluates_eagerly_under_defer() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.source(
        "obj",
        "const o = { [await Promise.resolve('k')]: 'v' };\
        globalThis.order = (globalThis.order || '') + 'obj:' + o.k + ';';",
    );
    l.source(
        "decl",
        "const { [await 'k']: v, w = await Promise.resolve('d') } = { k: 'v' };\
        globalThis.order = (globalThis.order || '') + 'decl:' + v + w + ';';",
    );
    l.source(
        "catch",
        "try { throw {}; } catch ({ e = await Promise.resolve('c') }) {\
        globalThis.order = (globalThis.order || '') + 'catch:' + e + ';'; }",
    );
    l.source(
        "loop",
        "for (const [x = await Promise.resolve('l')] of [[]]) {\
        globalThis.order = (globalThis.order || '') + 'loop:' + x + ';'; }",
    );
    l.source(
        "plain",
        "const { a = 'p' } = {}; globalThis.order = (globalThis.order || '') + a;",
    );
    l.source(
        "entry",
        "import defer * as a from './obj'; import defer * as b from './decl';\
        import defer * as c from './catch'; import defer * as d from './loop';\
        import defer * as e from './plain';\
        globalThis.order = (globalThis.order || '') + 'entry;';",
    );
    load_typed(&mut rt, &mut r, &mut l, "entry", None);
    assert_eq!(
        eval_text(&mut r, "order"),
        "obj:v;decl:vd;catch:c;loop:l;entry;"
    );
}

fn default_export(
    rt: &mut ModuleRuntime,
    r: &mut Realm,
    l: &mut Loader,
    index: usize,
    src: &str,
    probe: &str,
) -> String {
    let url = format!("default{index}");
    let text = format!(
        "globalThis.out = 'not run'; export default {src};\n\
        import('./{url}').then((ns) => {{ const d = ns.default; out = String({probe}); }},\
        (e) => {{ out = 'error ' + e; }});"
    );
    l.source(&url, &text);
    load_typed(rt, r, l, &url, None);
    eval_text(r, "out")
}

#[test]
fn anonymous_default_exports_are_named_default() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let cases = [
        (
            "class { valueOf() { return 45; } }",
            "d.name + new d().valueOf()",
            "default45",
        ),
        (
            "(class { valueOf() { return 45; } })",
            "d.name + new d().valueOf()",
            "default45",
        ),
        (
            "(function () { return 99; })",
            "d.name + ':' + d()",
            "default:99",
        ),
        (
            "(function* () { return 24601; })",
            "d.name + d().next().value",
            "default24601",
        ),
        (
            "(() => 1)",
            "d.name + ':' + d() + ':' + typeof d",
            "default:1:function",
        ),
        (
            "(async function () {})",
            "d.name + ':' + (d() instanceof Promise)",
            "default:true",
        ),
        (
            "class { static x = this.name; }",
            "d.name + ':' + d.x",
            "default:default",
        ),
        (
            "(class { static x = this.name; })",
            "d.name + ':' + d.x",
            "default:default",
        ),
    ];
    let mut got = Vec::new();
    for (index, (src, probe, _)) in cases.iter().enumerate() {
        got.push(default_export(&mut rt, &mut r, &mut l, index, src, probe));
    }
    let want: Vec<&str> = cases.iter().map(|case| case.2).collect();
    assert_eq!(got, want);
}

#[test]
fn default_exports_keep_explicit_and_static_names() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let cases = [
        ("class cName {}", "cName"),
        ("(class cName {})", "cName"),
        ("(function fName() {})", "fName"),
        ("(function* gName() {})", "gName"),
        ("function fName() {}", "fName"),
        ("class { static name() { return 'm'; } }", "m"),
        ("(class { static name() { return 'm'; } })", "m"),
        ("class { static ['name']() { return 'c'; } }", "c"),
        ("(class { static ['name']() { return 'c'; } })", "c"),
        ("(class cName { static name() { return 'm'; } })", "m"),
        ("class { static name = 'f'; }", "f"),
        ("(class { static name = 'f'; })", "f"),
        ("(0, function () {})", ""),
    ];
    let probe = "typeof d.name === 'function' ? d.name() : d.name";
    let mut got = Vec::new();
    for (index, (src, _)) in cases.iter().enumerate() {
        got.push(default_export(&mut rt, &mut r, &mut l, index, src, probe));
    }
    let want: Vec<&str> = cases.iter().map(|case| case.1).collect();
    assert_eq!(got, want);
}

fn hoisted_default(
    rt: &mut ModuleRuntime,
    r: &mut Realm,
    l: &mut Loader,
    index: usize,
    decl: &str,
    probe: &str,
) -> String {
    let url = format!("hoisted{index}");
    let text = format!(
        "import d from './{url}'; globalThis.out = 'not run'; let early;\
        try {{ early = String({probe}); }} catch (e) {{ early = 'error ' + e; }}\n\
        export default {decl}\n\
        import('./{url}').then((ns) => {{ out = early + '|' + (ns.default === d); }},\
        (e) => {{ out = 'error ' + e; }});"
    );
    l.source(&url, &text);
    load_typed(rt, r, l, &url, None);
    eval_text(r, "out")
}

#[test]
fn hoisted_default_functions_are_named_before_evaluation() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let cases = [
        (
            "function () { return 7; }",
            "d.name + ':' + d()",
            "default:7|true",
        ),
        (
            "function* () { yield 8; }",
            "d.name + ':' + d().next().value",
            "default:8|true",
        ),
        (
            "async function () {}",
            "d.name + ':' + (d() instanceof Promise)",
            "default:true|true",
        ),
        (
            "async function* () {}",
            "d.name + ':' + typeof d().next",
            "default:function|true",
        ),
        (
            "function fName() { return 7; }",
            "d.name + ':' + d()",
            "fName:7|true",
        ),
        (
            "function* gName() {}",
            "d.name + ':' + typeof d",
            "gName:function|true",
        ),
        (
            "async function aName() {}",
            "d.name + ':' + typeof d",
            "aName:function|true",
        ),
        (
            "async function* agName() {}",
            "d.name + ':' + typeof d",
            "agName:function|true",
        ),
    ];
    let mut got = Vec::new();
    for (index, (decl, probe, _)) in cases.iter().enumerate() {
        got.push(hoisted_default(&mut rt, &mut r, &mut l, index, decl, probe));
    }
    let want: Vec<&str> = cases.iter().map(|case| case.2).collect();
    assert_eq!(got, want);
}

#[test]
fn functions_are_ready_before_any_module_of_a_cycle_runs() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    // `b` runs first: it calls into `a`, whose body has not started.
    l.source(
        "a",
        "import { seen } from 'b'; import * as self from 'a';\
         export function named() { return later === undefined ? 'named' : later; }\
         export async function pending() {}\
         export default function () { return typeof set; }\
         export var later; function set(v) { later = v; } export { set, seen, self };\
         export let value = 1; export function readValue() { return value; }",
    );
    l.source(
        "b",
        "import dflt, { named, set, pending, readValue, self } from 'a';\
         let early; try { readValue(); early = 'no error' } catch (e) { early = e.name }\
         const first = named(); set('set early');\
         export const seen = [first, named(), dflt(), dflt.name, pending() instanceof Promise,\
           self.named === named, early].join();",
    );
    let ns = load_typed(&mut rt, &mut r, &mut l, "a", None);
    let seen = get(&mut r.vm, ns, "seen");
    let want = "named,set early,function,default,true,true,ReferenceError";
    assert_eq!(as_text(&r.vm, seen), want);
    let later = get(&mut r.vm, ns, "later");
    assert_eq!(as_text(&r.vm, later), "set early");
}
