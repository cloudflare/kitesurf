// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Dynamic import settlement: recorded errors, single evaluation, and host access.

use std::cell::Cell;

use super::runtime::ModuleRuntime;
use super::runtime_tests::{Loader, as_text, realm};
use crate::builtins::promise::drain_microtasks;
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

/// Routes `import()` from scripts and microtasks to one runtime, as an embedder does.
/// Every clock read advances one millisecond, so elapsed-time loops need no real clock.
#[derive(Default)]
struct ImportHost {
    runtime: Option<ModuleRuntime>,
    loader: Loader,
    now: Cell<f64>,
}

impl ImportHost {
    fn new(sources: &[(&str, &str)]) -> Self {
        let mut host = Self {
            runtime: Some(ModuleRuntime::new()),
            ..Self::default()
        };
        for (url, text) in sources {
            host.loader.source(url, text);
        }
        host
    }

    fn load(&mut self, r: &mut Realm, url: &str) -> Result<Value, JsError> {
        let mut runtime = self.runtime.take().expect("idle runtime");
        let mut loader = std::mem::take(&mut self.loader);
        let result = runtime.load_and_evaluate_vm_with_host_typed(
            &mut r.vm,
            Some(self),
            url,
            None,
            &mut loader,
        );
        (self.runtime, self.loader) = (Some(runtime), loader);
        result
    }

    fn run(&mut self, r: &mut Realm, source: &str) -> String {
        r.eval_value(source, self).expect("script");
        self.output(r)
    }

    fn output(&mut self, r: &mut Realm) -> String {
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
        _referrer: Option<&str>,
        opts: Value,
    ) -> Result<ObjectId, JsError> {
        let mut runtime = self.runtime.take().expect("idle runtime");
        let mut loader = std::mem::take(&mut self.loader);
        let outer = Some(&mut *self as &mut dyn HostHooks<Vm>);
        let result = runtime.dynamic_import_vm_with_host(vm, outer, &mut loader, None, spec, opts);
        (self.runtime, self.loader) = (Some(runtime), loader);
        result?
            .as_object()
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "import returned no promise"))
    }

    fn now_ms(&self) -> f64 {
        self.now.set(self.now.get() + 1.0);
        self.now.get()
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
              yield await import('./good'); yield await import('./bad');\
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
