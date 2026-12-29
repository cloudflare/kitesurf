use super::runtime::{ImportProgress, ModuleRuntime};
use super::runtime_tests::{Loader, TestHost, as_text, drive, realm, run_module};
use crate::error::JsError;
use crate::vm::{Vm, get_property};
    host: TestHost,
        let mut loader = Loader::default();
            loader.source(url, text);
        }
        Self {
            runtime: Some(ModuleRuntime::new()),
            loader,
            host: TestHost::new(),
        let result = run_module(&mut runtime, r, &mut loader, url, None, &mut self.host);
        let mut runtime = self.runtime.take().expect("idle runtime");
        let mut loader = std::mem::take(&mut self.loader);
        let result = drive(&mut runtime, r, &mut loader, &mut self.host);
        (self.runtime, self.loader) = (Some(runtime), loader);
        result.expect("job loop");
        let mut runtime = self.runtime.take().expect("idle runtime");
        let mut loader = std::mem::take(&mut self.loader);
        let result = drive(&mut runtime, r, &mut loader, &mut self.host);
        (self.runtime, self.loader) = (Some(runtime), loader);
        result.expect("job loop");
        referrer: Option<&str>,
        self.host.host_import_dynamic(vm, spec, referrer, opts)
        self.host.now_ms()
              await Promise.resolve(); yield import('./good');\
              await Promise.resolve(); yield import('./bad');\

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
