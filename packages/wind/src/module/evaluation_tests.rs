// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Dynamic import settlement: recorded errors, single evaluation, and host access.

use alloc::format;
use alloc::string::String;

use super::runtime::{ImportProgress, ModuleRuntime, ModuleSource};
use super::runtime_tests::{Loader, TestHost, as_text, drive, realm, run_module};
use crate::builtins::promise::drain_microtasks;
use crate::counters::{Event, total};
use crate::error::JsError;
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, get_property};

/// Routes `import()` from scripts and microtasks to one runtime, as an embedder does.
/// Every clock read advances one millisecond, so elapsed-time loops need no real clock.
struct ImportHost {
    runtime: Option<ModuleRuntime>,
    loader: Loader,
    host: TestHost,
}

impl ImportHost {
    fn new(sources: &[(&str, &str)]) -> Self {
        let mut loader = Loader::default();
        for (url, text) in sources {
            loader.source(url, text);
        }
        Self {
            runtime: Some(ModuleRuntime::new()),
            loader,
            host: TestHost::new(),
        }
    }

    fn load(&mut self, r: &mut Realm, url: &str) -> Result<Value, JsError> {
        let mut runtime = self.runtime.take().expect("idle runtime");
        let mut loader = std::mem::take(&mut self.loader);
        let result = run_module(&mut runtime, r, &mut loader, url, None, &mut self.host);
        (self.runtime, self.loader) = (Some(runtime), loader);
        result
    }

    fn run(&mut self, r: &mut Realm, source: &str) -> String {
        r.eval_value(source, self).expect("script");
        let mut runtime = self.runtime.take().expect("idle runtime");
        let mut loader = std::mem::take(&mut self.loader);
        let result = drive(&mut runtime, r, &mut loader, &mut self.host);
        (self.runtime, self.loader) = (Some(runtime), loader);
        result.expect("job loop");
        self.output(r)
    }

    fn output(&mut self, r: &mut Realm) -> String {
        let mut runtime = self.runtime.take().expect("idle runtime");
        let mut loader = std::mem::take(&mut self.loader);
        let result = drive(&mut runtime, r, &mut loader, &mut self.host);
        (self.runtime, self.loader) = (Some(runtime), loader);
        result.expect("job loop");
        drain_microtasks(&mut r.vm, self, 4096).expect("drain");
        let value = r.eval_value("out.join()", self).expect("output");
        as_text(&r.vm, value)
    }
}

impl HostHooks<Vm> for ImportHost {
    fn host_import_dynamic(
        &mut self,
        vm: &mut Vm,
        spec: Value,
        referrer: Option<&str>,
        opts: Value,
    ) -> Result<ObjectId, JsError> {
        self.host.host_import_dynamic(vm, spec, referrer, opts)
    }

    fn now_ms(&self) -> f64 {
        self.host.now_ms()
    }
}

const TRY_EACH: &str = "globalThis.out = [];\
    async function tryEach(names, expected) {\
      for (const name of names) {\
        try { await import('./' + name); out.push(name + ':fulfilled'); }\
        catch (error) { out.push(error === globalThis[expected]); }\
      }\
    }";

const FAILED_CYCLE: [(&str, &str); 5] = [
    (
        "root",
        "import './left'; await 0; throw globalThis.boom = new RangeError('root failed');",
    ),
    ("left", "import './right'; await 0; export const left = 1;"),
    ("right", "import './root'; await 0; export const right = 2;"),
    ("side", "import './right'; await 0;"),
    ("entry", "import './root'; import './side';"),
];

#[test]
fn fulfilled_cycle_members_reject_with_the_error_of_their_root() {
    let mut sources = FAILED_CYCLE.to_vec();
    sources.push((
        "late",
        "import { left } from './left'; globalThis.ran = left;",
    ));
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    let script = format!(
        "{TRY_EACH} tryEach(['entry', 'left', 'right', 'root', 'side', 'late', 'left'], 'boom')\
         .then(() => out.push(typeof ran));"
    );
    assert_eq!(
        host.run(&mut r, &script),
        "true,true,true,true,true,true,true,undefined"
    );
}

#[test]
fn deferred_cycle_member_throws_the_error_of_its_root() {
    let mut sources = FAILED_CYCLE.to_vec();
    sources.push((
        "lazy",
        "import defer * as ns from './left';\
         try { out.push(ns.left); } catch (error) { out.push(error === boom); }",
    ));
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    let script = format!("{TRY_EACH} tryEach(['entry', 'lazy'], 'boom');");
    assert_eq!(host.run(&mut r, &script), "true,true,lazy:fulfilled");
}

#[test]
fn self_importing_module_evaluates_once() {
    let source = "globalThis.runs = (globalThis.runs || 0) + 1;\
        globalThis.out = [];\
        export const own = 5;\
        Promise.all([import('./again'), import('./again')]).then(async ([a, b]) => {\
          const c = await import('./again');\
          const d = await import('./again');\
          out.push(a === b && b === c && c === d, d.own, runs);\
        }).catch((error) => out.push(String(error)));";
    let (mut r, mut host) = (realm(), ImportHost::new(&[("again", source)]));
    host.load(&mut r, "again").expect("module");
    assert_eq!(host.output(&mut r), "true,5,1");
    assert_eq!(host.loader.loads_of("again"), 1);
    let (mut r, mut host) = (realm(), ImportHost::new(&[("again", source)]));
    assert_eq!(host.run(&mut r, "import('./again');"), "true,5,1");
}

#[test]
fn async_generators_settle_yielded_imports_in_order() {
    for thrown in ["'plain text'", "{ tag: 1 }", "new Error('object')"] {
        let bad = format!("throw globalThis.boom = {thrown};");
        let sources = [("good", "export const n = 7;"), ("bad", bad.as_str())];
        let (mut r, mut host) = (realm(), ImportHost::new(&sources));
        let script = "globalThis.out = [];\
            async function* direct() { yield import('./good'); yield import('./bad'); }\
            async function* awaited() {\
              await Promise.resolve(); yield import('./good');\
              await Promise.resolve(); yield import('./bad');\
            }\
            const steps = [direct(), awaited()].flatMap((g) => [g.next(), g.next(), g.next()]);\
            (async () => {\
              for (const step of steps) {\
                try { const { value, done } = await step; out.push(done ? 'done' : value.n); }\
                catch (error) { out.push(error === boom); }\
              }\
            })();";
        assert_eq!(
            host.run(&mut r, script),
            "7,true,done,7,true,done",
            "{thrown}"
        );
    }
}

#[test]
fn equal_looking_errors_keep_their_own_identity() {
    let sources = [
        ("one", "throw globalThis.first = new Error('same');"),
        ("two", "throw globalThis.second = new Error('same');"),
        ("engine", "missing.name;"),
        (
            "entry",
            "await tryEach(['one'], 'first'); await tryEach(['two'], 'second');\
             await tryEach(['one'], 'first'); await tryEach(['two'], 'second');\
             const caught = () => import('./engine').catch((error) => error);\
             const error = await caught();\
             out.push(error instanceof ReferenceError, error === await caught());",
        ),
    ];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    r.eval_value(TRY_EACH, &mut host).expect("helper");
    host.load(&mut r, "entry").expect("entry");
    assert_eq!(host.output(&mut r), "true,true,true,true,true,true");
}

#[test]
fn nested_failures_stay_recorded_for_every_importer() {
    let sources = [
        ("bad", "throw globalThis.boom = new Error('nested');"),
        ("wrap", "import './bad';"),
        ("first", "await tryEach(['wrap'], 'boom');"),
        (
            "entry",
            "await import('./first'); await tryEach(['bad', 'wrap'], 'boom');",
        ),
    ];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    r.eval_value(TRY_EACH, &mut host).expect("helper");
    host.load(&mut r, "entry").expect("entry");
    host.output(&mut r);
    let script = "tryEach(['bad', 'wrap'], 'boom');";
    assert_eq!(host.run(&mut r, script), "true,true,true,true,true");
}

#[test]
fn async_siblings_finish_after_a_synchronous_failure() {
    let sources = [
        ("slow", "await 0; globalThis.log = 'slow';"),
        (
            "parent",
            "import './slow'; log += '+parent'; export const n = 1;",
        ),
        ("bad", "throw globalThis.boom = new Error('sync');"),
        ("entry", "import './parent'; import './bad';"),
    ];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    let script = format!(
        "{TRY_EACH} tryEach(['entry'], 'boom').then(() => import('./parent'))\
         .then((ns) => out.push(log, ns.n));"
    );
    assert_eq!(host.run(&mut r, &script), "true,slow+parent,1");
}

#[test]
fn imported_modules_read_the_active_host_clock() {
    let slow = "const start = Date.now(); let last = start;\
        while (last - start < 20) last = Date.now();\
        export const took = last - start;";
    let entry = "globalThis.out = []; import('./slow').then((ns) => out.push(ns.took));";
    let sources = [("slow", slow), ("entry", entry)];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    r.vm.reset_fuel(100_000);
    host.load(&mut r, "entry").expect("entry");
    r.vm.reset_fuel(u64::MAX);
    assert_eq!(host.output(&mut r), "20");
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    r.vm.reset_fuel(100_000);
    r.eval_value(entry, &mut host).expect("script");
    r.vm.reset_fuel(u64::MAX);
    assert_eq!(host.output(&mut r), "20");
}

fn eval_text_simple(r: &mut Realm, host: &mut dyn HostHooks<Vm>, source: &str) -> String {
    drain_microtasks(&mut r.vm, host, 4096).expect("drain");
    let value = r.eval_value(source, host).expect("eval");
    let value = if value.as_string().is_some() {
        value
    } else {
        crate::vm::ops::to_string_value_with_host(&mut r.vm, host, value).expect("stringify")
    };
    as_text(&r.vm, value)
}

fn get(vm: &mut Vm, object: Value, name: &str) -> Value {
    let atom = vm.atoms.intern(name);
    get_property(vm, &mut crate::DefaultHost, object, atom).expect("get property")
}

#[test]
fn dynamic_import_shares_one_evaluated_dependency() {
    let sources = [
        (
            "shared.js",
            "globalThis.sharedRuns=(globalThis.sharedRuns||0)+1; export const instance=globalThis.sharedRuns; export const token={}; export let counter=0; export function bump(){return ++counter;}",
        ),
        (
            "chunk.js",
            "import {instance,bump,token} from './shared.js'; export const chunkInstance=instance, chunkToken=token, chunkBump=bump();",
        ),
        (
            "entry.js",
            "import {instance,bump,token} from './shared.js'; globalThis.out=[]; out.push(instance,bump()); const c=await import('./chunk.js'); out.push(c.chunkInstance,c.chunkBump,instance,bump(),c.chunkToken===token);",
        ),
    ];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    host.load(&mut r, "entry.js").expect("entry");
    assert_eq!(
        eval_text_simple(&mut r, &mut host, "out.join(',')"),
        "1,1,1,2,1,3,true"
    );
    assert_eq!(
        eval_text_simple(&mut r, &mut host, "globalThis.sharedRuns"),
        "1"
    );
}

#[test]
fn imports_inside_imported_modules_share_one_module_map() {
    let sources = [
        (
            "shared.js",
            "globalThis.runs = (globalThis.runs || 0) + 1; export const token = {};",
        ),
        ("middle.js", "export const found = import('./shared.js');"),
        (
            "left.js",
            "export const found = import('./middle.js').then((middle) => middle.found);",
        ),
        ("right.js", "export const found = import('./shared.js');"),
        (
            "entry.js",
            "const sides = await Promise.all([import('./left.js'), import('./right.js')]);\
             const [a, b] = await Promise.all(sides.map((side) => side.found));\
             globalThis.out = [a === b, a.token === b.token, runs].join();",
        ),
    ];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    host.load(&mut r, "entry.js").expect("entry");
    assert_eq!(eval_text_simple(&mut r, &mut host, "out"), "true,true,1");
}

#[test]
fn dynamic_import_cycle_reuses_the_importing_module() {
    let sources = [
        (
            "a.js",
            "globalThis.aRuns=(globalThis.aRuns||0)+1; globalThis.order=(globalThis.order||'')+'a;'; export const fromA='A'; export const p=import('./b.js'); globalThis.order+='a-sync;';",
        ),
        (
            "b.js",
            "import {fromA} from './a.js'; globalThis.order+='b:'+fromA+';'; export const fromB='B';",
        ),
        (
            "entry.js",
            "import {p} from './a.js'; const ns=await p; globalThis.result=[ns.fromB,globalThis.aRuns,globalThis.order].join('|');",
        ),
    ];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    host.load(&mut r, "entry.js").expect("entry");
    assert_eq!(
        eval_text_simple(&mut r, &mut host, "globalThis.result"),
        "B|1|a;a-sync;b:A;"
    );
}

#[test]
fn self_import_of_throwing_module_gets_the_same_error() {
    let sources = [
        (
            "self.js",
            "globalThis.selfRuns=(globalThis.selfRuns||0)+1; const own=import('./self.js'); globalThis.ownPromise=own.then(()=>'fulfilled',e=>e); throw globalThis.selfBoom=new Error('boom');",
        ),
        (
            "entry.js",
            "globalThis.out=[]; try{await import('./self.js');}catch(e){out.push('entry:'+e.message);} const ownErr=await globalThis.ownPromise; out.push(ownErr===globalThis.selfBoom, ownErr&&ownErr.message, globalThis.selfRuns);",
        ),
    ];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    host.load(&mut r, "entry.js").expect("entry");
    assert_eq!(
        eval_text_simple(&mut r, &mut host, "out.join('|')"),
        "entry:boom|true|boom|1"
    );
}

#[test]
fn failed_module_imported_again_keeps_its_error() {
    let sources = [
        (
            "bad.js",
            "globalThis.badRuns=(globalThis.badRuns||0)+1; throw globalThis.boom=new Error('boom');",
        ),
        (
            "entry.js",
            "globalThis.out=[]; const e1=await import('./bad.js').then(()=>null,e=>e); const e2=await import('./bad.js').then(()=>null,e=>e); out.push(globalThis.badRuns,e1===globalThis.boom,e2===e1,e1.message);",
        ),
    ];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    host.load(&mut r, "entry.js").expect("entry");
    assert_eq!(
        eval_text_simple(&mut r, &mut host, "out.join(',')"),
        "1,true,true,boom"
    );
}

#[test]
fn parallel_imports_of_one_url_share_the_namespace() {
    let sources = [
        (
            "slow.js",
            "globalThis.slowRuns=(globalThis.slowRuns||0)+1; await 0; export const v=globalThis.slowRuns;",
        ),
        (
            "entry.js",
            "const [a,b]=await Promise.all([import('./slow.js'),import('./slow.js')]); globalThis.out=[a===b,a.v,b.v,globalThis.slowRuns];",
        ),
    ];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    host.load(&mut r, "entry.js").expect("entry");
    assert_eq!(
        eval_text_simple(&mut r, &mut host, "out.join(',')"),
        "true,1,1,1"
    );
}

#[test]
fn top_level_await_module_shared_by_two_siblings_runs_once() {
    let sources = [
        (
            "tla.js",
            "globalThis.tlaRuns=(globalThis.tlaRuns||0)+1; await 0; export const value='T';",
        ),
        (
            "left.js",
            "import {value} from './tla.js'; globalThis.left=value; export const l=1;",
        ),
        (
            "right.js",
            "import {value} from './tla.js'; globalThis.right=value; export const r=2;",
        ),
        (
            "entry.js",
            "import './left.js'; import './right.js'; await 0; export const out=[globalThis.tlaRuns,globalThis.left,globalThis.right];",
        ),
    ];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    let ns = host.load(&mut r, "entry.js").expect("entry");
    assert_eq!(
        eval_text_simple(&mut r, &mut host, "globalThis.tlaRuns"),
        "1"
    );
    assert_eq!(eval_text_simple(&mut r, &mut host, "globalThis.left"), "T");
    assert_eq!(eval_text_simple(&mut r, &mut host, "globalThis.right"), "T");
    let atom = r.vm.atoms.intern("__ns");
    r.vm.declare_global(atom, ns, true);
    assert_eq!(
        eval_text_simple(&mut r, &mut host, "__ns.out.join(',')"),
        "1,T,T"
    );
}

#[test]
fn rejected_top_level_await_gives_importers_the_same_error() {
    let sources = [
        (
            "reject.js",
            "await 0; throw globalThis.tlaBoom=new RangeError('tla failed'); export const x=1;",
        ),
        (
            "entry.js",
            "globalThis.out=[]; const e1=await import('./reject.js').then(()=>null,e=>e); const e2=await import('./reject.js').then(()=>null,e=>e); out.push(e1===globalThis.tlaBoom,e2===e1,e1 instanceof RangeError,e1.message);",
        ),
    ];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    host.load(&mut r, "entry.js").expect("entry");
    assert_eq!(
        eval_text_simple(&mut r, &mut host, "out.join(',')"),
        "true,true,true,tla failed"
    );
}

#[test]
fn siblings_run_around_a_top_level_await_module() {
    let sources = [
        (
            "tla.js",
            "globalThis.log=globalThis.log||[]; log.push('tla-start'); await 0; log.push('tla-end');",
        ),
        (
            "sibling.js",
            "globalThis.log.push('sibling'); export const ok=true;",
        ),
        (
            "entry.js",
            "import './tla.js'; import './sibling.js'; globalThis.log.push('entry'); export const order=globalThis.log.slice();",
        ),
    ];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    let ns = host.load(&mut r, "entry.js").expect("entry");
    let atom = r.vm.atoms.intern("__ns");
    r.vm.declare_global(atom, ns, true);
    assert_eq!(
        eval_text_simple(&mut r, &mut host, "__ns.order.join(',')"),
        "tla-start,sibling,tla-end,entry"
    );
}

#[test]
fn dynamic_import_inside_top_level_await_module_waits() {
    let sources = [
        (
            "inner.js",
            "globalThis.log5=globalThis.log5||[]; log5.push('inner-start'); await 0; log5.push('inner-end'); export const n=5;",
        ),
        (
            "outer.js",
            "globalThis.log5=globalThis.log5||[]; log5.push('outer-start'); const m=await import('./inner.js'); log5.push('outer-got:'+m.n); export const o=1;",
        ),
        (
            "entry.js",
            "await import('./outer.js'); globalThis.order5=globalThis.log5.slice();",
        ),
    ];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    host.load(&mut r, "entry.js").expect("entry");
    assert_eq!(
        eval_text_simple(&mut r, &mut host, "globalThis.order5.join(',')"),
        "outer-start,inner-start,inner-end,outer-got:5"
    );
}

#[test]
fn host_later_resolved_promise_keeps_module_waiting() {
    let mut l = Loader::default();
    l.source(
        "entry",
        "globalThis.log=[]; export const v=await new Promise((resolve)=>{ globalThis.resolveLater=resolve; });\
         globalThis.log.push(v); export const done=true;",
    );
    let (mut r, mut rt) = (realm(), ModuleRuntime::new());
    let mut host = TestHost::new();
    let id = rt
        .start_import(&mut r.vm, Some(&mut host), &mut l, "entry", None)
        .expect("start");
    let progress = rt
        .poll_import(&mut r.vm, Some(&mut host), &mut l, id)
        .expect("poll");
    assert!(matches!(progress, ImportProgress::Waiting(_)));
    assert_eq!(
        eval_text_simple(&mut r, &mut host, "globalThis.log.length"),
        "0"
    );
    // The test host is the "timer": it fires the saved resolver between polls.
    r.eval_value("resolveLater(7)", &mut host)
        .expect("resolve later");
    let namespace =
        run_module(&mut rt, &mut r, &mut l, "entry", None, &mut host).expect("module completes");
    assert_eq!(get(&mut r.vm, namespace, "v").as_i32(), Some(7));
    assert_eq!(get(&mut r.vm, namespace, "done").as_bool(), Some(true));
    assert_eq!(
        eval_text_simple(&mut r, &mut host, "globalThis.log.join(',')"),
        "7"
    );
}

#[test]
fn functions_resolve_the_variables_of_their_module_once() {
    let sources = [
        (
            "counter.js",
            "let own=0; export let sum=0; export function bump(){own=own+1; sum=sum+own;}",
        ),
        (
            "entry.js",
            "import {sum,bump} from './counter.js'; globalThis.run=()=>{for(let i=0;i<10;i++) bump(); return sum;}; run();",
        ),
    ];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    host.load(&mut r, "entry.js").expect("entry");
    let before = total(Event::GlobalMiss);
    assert_eq!(eval_text_simple(&mut r, &mut host, "run()"), "210");
    assert_eq!(total(Event::GlobalMiss) - before, 1);
}

/// Every module waits until the ones before it have run, and a deferred one can wait for ever.
/// Until then only the graph knows its code, and no collection sees the graph.
#[test]
fn modules_that_have_not_run_yet_keep_their_code() {
    fn collect(
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        vm.collect_garbage(host);
        Ok(Value::UNDEFINED)
    }
    let sources = [
        (
            "first",
            "churn(); export let a = 1; export const read = () => a; a = await Promise.resolve(2); churn();",
        ),
        ("late", "churn(); export const c = (() => 5)();"),
        (
            "entry",
            "import { a, read } from './first'; import defer * as late from './late'; churn();\
             const own = () => a + read(); out.push(own()); churn(); out.push(late.c, own());",
        ),
        (
            "next",
            "import { read } from './first'; churn(); out.push(read());",
        ),
    ];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    let atom = r.vm.intern("collect");
    let value = r.vm.register_native(atom, collect);
    r.vm.declare_global(atom, value, true);
    let churn = "globalThis.out = []; function churn() { collect(); \
        for (let i = 0; i < 12; i++) new Function('return (() => {})()')(); collect() }";
    r.eval_value(churn, &mut host).expect("helper");
    host.load(&mut r, "entry").expect("entry");
    assert_eq!(host.output(&mut r), "4,5,4");
    assert_eq!(host.run(&mut r, "churn(); import('./next');"), "4,5,4,2");
}

#[test]
fn dynamic_import_namespace_live_bindings_and_invariants() {
    let sources = [
        (
            "counter.js",
            "export let count = 0; export function inc() { count++; }",
        ),
        ("empty.js", "export {}"),
    ];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    let script = "globalThis.out = [];\
        (async () => {\
          const m = await import('./counter.js');\
          const empty = await import('./empty.js');\
          const again = await import('./counter.js');\
          out.push(\
            m === again,\
            Object.prototype.toString.call(m),\
            m[Symbol.toStringTag],\
            Object.getPrototypeOf(m) === null,\
            Object.isExtensible(m),\
            Object.isSealed(m),\
            Object.isFrozen(m),\
            Object.isFrozen(empty),\
          );\
          m.inc();\
          out.push(m.count);\
          const cd = Object.getOwnPropertyDescriptor(m, 'count');\
          out.push(cd.value, cd.writable, cd.enumerable, cd.configurable);\
          const td = Object.getOwnPropertyDescriptor(m, Symbol.toStringTag);\
          out.push(td.value, td.writable, td.enumerable, td.configurable);\
          const strictSet = (() => {\
            'use strict';\
            try { m.count = 99; return false; }\
            catch (e) { return e instanceof TypeError; }\
          })();\
          const strictDelete = (() => {\
            'use strict';\
            try { delete m.count; return false; }\
            catch (e) { return e instanceof TypeError; }\
          })();\
          const missingDelete = (() => { 'use strict'; return delete m.missing; })();\
          out.push(strictSet, strictDelete, missingDelete);\
          out.push(\
            Reflect.set(m, 'count', 99),\
            Reflect.deleteProperty(m, 'count'),\
            Reflect.defineProperty(m, 'count', { value: 99 }),\
            Reflect.defineProperty(m, 'extra', { value: 1 }),\
            Reflect.defineProperty(m, Symbol.toStringTag, { value: 'Module' }),\
            Reflect.setPrototypeOf(m, null),\
            Reflect.setPrototypeOf(m, {}),\
          );\
          const child = Object.create(m);\
          const inherited = Reflect.set(m, 'count', 99, child);\
          const childStrict = (() => {\
            'use strict';\
            try { child.count = 99; return false; }\
            catch (e) { return e instanceof TypeError; }\
          })();\
          out.push(inherited, childStrict);\
        })().catch((error) => out.push('error:' + error));";
    assert_eq!(
        host.run(&mut r, script),
        "true,[object Module],Module,true,false,true,false,true,\
         1,1,true,true,false,Module,false,false,false,true,true,true,\
         false,false,false,false,true,true,false,false,true"
    );
}

#[test]
fn dynamic_import_namespace_matches_static_reexport_and_circular_bindings() {
    let sources = [
        (
            "a.js",
            "import { bumpB, bVal } from './b.js';\
             export let aVal = 1;\
             export function bumpA() { aVal++; }\
             export function readB() { return bVal; }\
             export { bumpB };",
        ),
        (
            "b.js",
            "import { aVal } from './a.js';\
             export let bVal = 10;\
             export function bumpB() { bVal++; }\
             export function readA() { return aVal; }",
        ),
        (
            "re.js",
            "export { aVal, bumpA } from './a.js';\
             export * as aNs from './a.js';",
        ),
        (
            "entry.js",
            "import * as staticA from './a.js';\
             import * as b from './b.js';\
             const dynA = await import('./a.js');\
             const re = await import('./re.js');\
             const same = dynA === staticA;\
             const reSame = re.aNs === staticA;\
             re.bumpA();\
             const aUpdates = [dynA.aVal, staticA.aVal, re.aVal, b.readA()].join(',');\
             dynA.bumpB();\
             globalThis.out = [same, reSame, aUpdates, dynA.readB()];",
        ),
    ];
    let (mut r, mut host) = (realm(), ImportHost::new(&sources));
    host.load(&mut r, "entry.js").expect("entry");
    assert_eq!(
        eval_text_simple(&mut r, &mut host, "out.join(',')"),
        "true,true,2,2,2,2,11"
    );
}

#[test]
fn dynamic_import_namespace_json_and_text_invariants() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.typed(
        "json-data",
        "json",
        ModuleSource::Json(String::from("{\"a\":1}")),
    );
    l.typed(
        "text-data",
        "text",
        ModuleSource::Text(String::from("hello")),
    );
    let json = {
        let mut host = TestHost::new();
        run_module(
            &mut rt,
            &mut r,
            &mut l,
            "json-data",
            Some("json"),
            &mut host,
        )
        .expect("json")
    };
    let text = {
        let mut host = TestHost::new();
        run_module(
            &mut rt,
            &mut r,
            &mut l,
            "text-data",
            Some("text"),
            &mut host,
        )
        .expect("text")
    };
    let json_again = {
        let mut host = TestHost::new();
        run_module(
            &mut rt,
            &mut r,
            &mut l,
            "json-data",
            Some("json"),
            &mut host,
        )
        .expect("json again")
    };
    let text_again = {
        let mut host = TestHost::new();
        run_module(
            &mut rt,
            &mut r,
            &mut l,
            "text-data",
            Some("text"),
            &mut host,
        )
        .expect("text again")
    };
    assert_eq!(json, json_again);
    assert_eq!(text, text_again);
    let json_atom = r.vm.intern("jsonNs");
    r.vm.declare_global(json_atom, json, true);
    let text_atom = r.vm.intern("textNs");
    r.vm.declare_global(text_atom, text, true);
    let probe = "\
        const tag = Symbol.toStringTag;\
        function check(ns) {\
          const keys = Reflect.ownKeys(ns);\
          return [\
            Object.prototype.toString.call(ns) === '[object Module]',\
            Object.getPrototypeOf(ns) === null,\
            Object.isExtensible(ns) === false,\
            Reflect.set(ns, 'default', 2) === false,\
            Reflect.deleteProperty(ns, 'default') === false,\
            keys.length === 2 && keys[0] === 'default' && keys[1] === tag,\
          ].join(',');\
        }\
        globalThis.out = [check(jsonNs), check(textNs)].join('|');";
    r.eval_value(probe, &mut crate::DefaultHost).expect("probe");
    let out = r.eval_value("out", &mut crate::DefaultHost).expect("out");
    let expected = "true,true,true,true,true,true|true,true,true,true,true,true";
    assert_eq!(as_text(&r.vm, out), expected);
}
