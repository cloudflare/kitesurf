// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! When the host hears about rejections. Each event carries the number of entries in `log`,
//! which shows the turn it arrived in relative to the jobs around it.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::builtins::promise::drain_microtasks;
use crate::host::{HostHooks, RejectionOp};
use crate::realm::Realm;
use crate::value::ObjectId;
use crate::vm::{Vm, get_property};

#[derive(Default)]
struct EventHost {
    promises: Vec<ObjectId>,
    events: Vec<String>,
}

impl HostHooks<Vm> for EventHost {
    fn on_promise_rejection(&mut self, vm: &mut Vm, promise: ObjectId, op: RejectionOp) {
        let known = self.promises.iter().position(|&id| id == promise);
        let number = known.unwrap_or_else(|| {
            self.promises.push(promise);
            self.promises.len() - 1
        });
        let log = vm.atoms.intern("log");
        let length = vm.atoms.intern("length");
        let log = vm.global_binding(log).expect("log").value;
        let turn = get_property(vm, &mut crate::DefaultHost, log, length).expect("length");
        let op = match op {
            RejectionOp::Reject => "reject",
            RejectionOp::Handle => "handle",
        };
        let turn = turn.as_i32().unwrap_or(-1);
        self.events.push(format!("{op}{number}@{turn}"));
    }
}

/// Runs every script followed by a full checkpoint, like the scripts of one page.
/// Later rows depend on that: a handler from the next script comes after the report.
fn events_of(scripts: &[&str]) -> String {
    let mut realm = Realm::new().expect("realm");
    let mut host = EventHost::default();
    let setup = "var log = []; const push = n => () => { log.push(n); };";
    for source in [&[setup][..], scripts].concat() {
        realm.vm.eval_source(source, &mut host).expect(source);
        drain_microtasks(&mut realm.vm, &mut host, 4096).expect("drain");
    }
    host.events.join(" ")
}

#[test]
fn promise_rejection_events_keep_their_turn() {
    let rows: &[(&[&str], &str)] = &[
        (
            &[
                "queueMicrotask(push(1)); Promise.reject(1); queueMicrotask(push(2)); \
               queueMicrotask(() => { log.push(3); queueMicrotask(push(4)); });",
            ],
            "reject0@1",
        ),
        (
            &[
                "new Promise((_, no) => { queueMicrotask(push(1)); no(); queueMicrotask(push(2)); });",
            ],
            "reject0@1",
        ),
        (&["Promise.reject(1).catch(push(1));"], ""),
        (
            &["var no; const p = new Promise((_, r) => { no = r; }); \
               queueMicrotask(() => p.catch(push(1))); no(); queueMicrotask(push(2));"],
            "",
        ),
        (
            &["var p = Promise.reject(1); queueMicrotask(() => p.catch(push(1)));"],
            "reject0@0 handle0@0",
        ),
        (&["Promise.reject(1).then(push(1));"], "reject0@0"),
        (&["Promise.reject(1).finally(push(1));"], "reject0@1"),
        (
            &["Promise.all([Promise.reject(1), Promise.reject(2)]); queueMicrotask(push(1));"],
            "reject0@1",
        ),
        (
            &["Promise.race([Promise.reject(1), Promise.reject(2)]); queueMicrotask(push(1));"],
            "reject0@1",
        ),
        (
            &["Promise.any([Promise.reject(1), Promise.reject(2)]); queueMicrotask(push(1));"],
            "reject0@1",
        ),
        (&["Promise.allSettled([Promise.reject(1)]);"], ""),
        (
            &["(async () => { queueMicrotask(push(1)); throw 1; })(); queueMicrotask(push(2));"],
            "reject0@1",
        ),
        (
            &["(async () => { try { await Promise.reject(1); } catch { log.push(1); } })();"],
            "",
        ),
        (
            &["(async () => { await Promise.reject(1); })(); queueMicrotask(push(1));"],
            "reject0@1",
        ),
        (
            &[
                "var p = Promise.reject(1);",
                "log.push(1); p.then(push(2), push(3));",
            ],
            "reject0@0 handle0@1",
        ),
        (
            &[
                "var p = (async () => { throw 1; })();",
                "(async () => { log.push(1); try { await p; } catch { log.push(2); } })();",
                "p.catch(push(3));",
            ],
            "reject0@0 handle0@1",
        ),
        (
            &["Promise.resolve({ then(_, no) { no(1); } }); queueMicrotask(push(1));"],
            "reject0@1",
        ),
        (
            &[
                "new Promise(r => r(Promise.reject(1))); queueMicrotask(push(1)); \
               queueMicrotask(() => queueMicrotask(push(2)));",
            ],
            "reject0@0 handle0@0 reject1@2",
        ),
        (
            &["async function* g() { throw 1; } g().next(); queueMicrotask(push(1));"],
            "reject0@0",
        ),
        (
            &[
                "async function* g() { yield 1; } var it = g(); it.throw(2); it.next(); it.throw(3);",
            ],
            "reject0@0 reject1@0",
        ),
        (
            &[
                "async function* g() { try { yield Promise.reject(1); } catch { log.push(1); } } \
               g().next();",
            ],
            "",
        ),
        (
            &[
                "async function boom() { throw 1; } boom().catch(() => {}); \
               queueMicrotask(push(1)); boom(); queueMicrotask(push(2));",
            ],
            "reject0@1",
        ),
        (
            &[
                "var p; async function boom() { throw 1; } boom().catch(() => {}); \
               p = boom(); queueMicrotask(() => p.catch(() => {}));",
            ],
            "reject0@0 handle0@0",
        ),
    ];
    let failures: Vec<String> = rows
        .iter()
        .map(|(scripts, expected)| (scripts, events_of(scripts), *expected))
        .filter(|(_, actual, expected)| actual != expected)
        .map(|(scripts, actual, expected)| format!("{scripts:?}\n  {actual}\n  {expected}"))
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
