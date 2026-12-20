// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Promise builtins, unhandled rejection tracking, and FIFO microtasks.

use std::collections::VecDeque;

use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::heap::{FLAG_CALLABLE, ObjectKind};
use crate::host::{HostHooks, RejectionOp};
use crate::realm::Realm;
use crate::value::{SymbolId, Value};
use crate::vm::{Vm, get_property, set_element, set_property};

use super::{R, arg, array_get, array_len, err, global_fn, make_array, to_bool, with_roots};

const SLOT_QUEUE: u32 = 31;
const SLOT_QUEUE_HEAD: u32 = 30;

const PROMISE_PRELUDE: &str = r#"(function() {
  function isObject(v) {
    return v !== null && (typeof v === "object" || typeof v === "function");
  }
  function isCallable(v) {
    return typeof v === "function";
  }
  function report(p, rejected) {
    __ks_promise_report(p, rejected);
  }
  function createPromise() {
    var p = Object.create(Promise.prototype);
    p.__ks_state = 0;
    p.__ks_value = undefined;
    p.__ks_handlers = [];
    p.__ks_handled = false;
    p.__ks_reported = false;
    return p;
  }
  function maybeReport(p) {
    queueMicrotask(function() {
      if (!p.__ks_handled && !p.__ks_reported && p.__ks_state === 2) {
        p.__ks_reported = true;
        report(p, true);
      }
    });
  }
  function scheduleReaction(handler, state, value) {
    queueMicrotask(function() {
      var callback = state === 1 ? handler.onF : handler.onR;
      var child = handler.promise;
      if (callback === null) {
        settle(child, state, value);
        return;
      }
      try {
        resolvePromise(child, callback(value));
      } catch (error) {
        settle(child, 2, error);
      }
    });
  }
  function settle(p, state, value) {
    if (p.__ks_state !== 0) {
      return;
    }
    p.__ks_state = state;
    p.__ks_value = value;
    var handlers = p.__ks_handlers;
    p.__ks_handlers = [];
    if (state === 2 && !p.__ks_handled && handlers.length === 0) {
      maybeReport(p);
    }
    for (var i = 0; i < handlers.length; i++) {
      scheduleReaction(handlers[i], state, value);
    }
  }
  function resolvePromise(p, resolution) {
    if (resolution === p) {
      settle(p, 2, new TypeError("Chaining cycle detected for promise"));
      return;
    }
    if (!isObject(resolution)) {
      settle(p, 1, resolution);
      return;
    }
    var then;
    try {
      then = resolution.then;
    } catch (error) {
      settle(p, 2, error);
      return;
    }
    if (!isCallable(then)) {
      settle(p, 1, resolution);
      return;
    }
    var called = false;
    function onResolve(value) {
      if (called) { return; }
      called = true;
      resolvePromise(p, value);
    }
    function onReject(reason) {
      if (called) { return; }
      called = true;
      settle(p, 2, reason);
    }
    queueMicrotask(function() {
      try {
        resolution.then(onResolve, onReject);
      } catch (error) {
        onReject(error);
      }
    });
  }
  function Promise(executor) {
    if (!(this instanceof Promise)) {
      throw new TypeError("Promise constructor requires new");
    }
    if (!isCallable(executor)) {
      throw new TypeError("Promise executor is not a function");
    }
    var p = createPromise();
    var done = false;
    function resolve(value) {
      if (done) { return; }
      done = true;
      resolvePromise(p, value);
    }
    function reject(reason) {
      if (done) { return; }
      done = true;
      settle(p, 2, reason);
    }
    try {
      executor(resolve, reject);
    } catch (error) {
      reject(error);
    }
    return p;
  }
  function addHandler(p, handler) {
    p.__ks_handled = true;
    if (p.__ks_state === 0) {
      p.__ks_handlers.push(handler);
      return;
    }
    if (p.__ks_reported) {
      p.__ks_reported = false;
      report(p, false);
    }
    scheduleReaction(handler, p.__ks_state, p.__ks_value);
  }
  Promise.prototype.then = function(onFulfilled, onRejected) {
    var child = createPromise();
    addHandler(this, {
      onF: isCallable(onFulfilled) ? onFulfilled : null,
      onR: isCallable(onRejected) ? onRejected : null,
      promise: child
    });
    return child;
  };
  Promise.prototype.catch = function(onRejected) {
    return this.then(undefined, onRejected);
  };
  Promise.prototype.finally = function(onFinally) {
    if (!isCallable(onFinally)) {
      return this.then(onFinally, onFinally);
    }
    return this.then(function(value) {
      return Promise.resolve(onFinally()).then(function() { return value; });
    }, function(reason) {
      return Promise.resolve(onFinally()).then(function() { throw reason; });
    });
  };
  Promise.prototype.constructor = Promise;
  function toArray(value) {
    if (Array.isArray(value)) { return value; }
    if (typeof value === "string") {
      var chars = [];
      for (var s = 0; s < value.length; s++) { chars.push(value.slice(s, s + 1)); }
      return chars;
    }
    if (isObject(value) && isCallable(value.next)) {
      var items = [];
      var step = value.next();
      while (isObject(step) && !step.done) {
        items.push(step.value);
        step = value.next();
      }
      return items;
    }
    if (isObject(value) && typeof value.length === "number") {
      var list = [];
      for (var i = 0; i < value.length; i++) { list.push(value[i]); }
      return list;
    }
    throw new TypeError("value is not iterable");
  }
  function aggregate(items, mode) {
    return new Promise(function(resolve, reject) {
      var count = items.length;
      var results = [];
      for (var i = 0; i < count; i++) { results.push(undefined); }
      if (count === 0) {
        if (mode === 3) {
          var empty = new Error("All promises were rejected");
          empty.name = "AggregateError";
          empty.errors = results;
          reject(empty);
        } else {
          resolve(results);
        }
        return;
      }
      var remaining = count;
      function track(index) {
        return function(value) {
          if (mode === 1) {
            results[index] = value;
            remaining--;
            if (remaining === 0) { resolve(results); }
          } else if (mode === 2) {
            results[index] = { status: "fulfilled", value: value };
            remaining--;
            if (remaining === 0) { resolve(results); }
          } else {
            resolve(value);
          }
        };
      }
      function trackError(index) {
        return function(reason) {
          if (mode === 1) { reject(reason); return; }
          if (mode === 2) {
            results[index] = { status: "rejected", reason: reason };
            remaining--;
            if (remaining === 0) { resolve(results); }
            return;
          }
          results[index] = reason;
          remaining--;
          if (remaining === 0) {
            var error = new Error("All promises were rejected");
            error.name = "AggregateError";
            error.errors = results;
            reject(error);
          }
        };
      }
      for (var j = 0; j < count; j++) {
        Promise.resolve(items[j]).then(track(j), trackError(j));
      }
    });
  }
  Promise.resolve = function(value) {
    if (value instanceof Promise) { return value; }
    var p = createPromise();
    resolvePromise(p, value);
    return p;
  };
  Promise.reject = function(reason) {
    var p = createPromise();
    settle(p, 2, reason);
    return p;
  };
  Promise.all = function(iterable) { return aggregate(toArray(iterable), 1); };
  Promise.allSettled = function(iterable) { return aggregate(toArray(iterable), 2); };
  Promise.any = function(iterable) { return aggregate(toArray(iterable), 3); };
  Promise.race = function(iterable) {
    var items = toArray(iterable);
    return new Promise(function(resolve, reject) {
      for (var i = 0; i < items.length; i++) {
        Promise.resolve(items[i]).then(resolve, reject);
      }
    });
  };
  Promise.withResolvers = function() {
    var resource = {};
    resource.promise = new Promise(function(resolve, reject) {
      resource.resolve = resolve;
      resource.reject = reject;
    });
    return resource;
  };
  Promise.try = function(callback) {
    var args = [];
    for (var i = 1; i < arguments.length; i++) { args.push(arguments[i]); }
    return new Promise(function(resolve, reject) {
      try {
        if (args.length === 0) {
          resolve(callback());
        } else if (args.length === 1) {
          resolve(callback(args[0]));
        } else if (args.length === 2) {
          resolve(callback(args[0], args[1]));
        } else {
          resolve(callback.apply(undefined, args));
        }
      } catch (error) {
        reject(error);
      }
    });
  };
  return Promise;
})()"#;

/// FIFO microtask queue for standalone scheduling and tests.
#[derive(Default, Debug)]
pub struct MicrotaskQueue {
    jobs: VecDeque<Value>,
}

impl MicrotaskQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enqueue(&mut self, job: Value) {
        self.jobs.push_back(job);
    }

    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    pub fn len(&self) -> usize {
        self.jobs.len()
    }

    /// Drains up to `max_steps` queued jobs in FIFO order.
    pub fn drain_microtasks(&mut self, vm: &mut Vm, max_steps: usize) -> R<usize> {
        let mut host = crate::DefaultHost;
        with_roots(vm, |vm| {
            for &job in self.jobs.iter() {
                vm.root_temp(job);
            }
            let mut count = 0usize;
            while count < max_steps {
                let Some(job) = self.jobs.pop_front() else {
                    break;
                };
                run_job(vm, &mut host, job)?;
                count += 1;
            }
            Ok(count)
        })
    }
}

fn hidden_atom(slot: u32) -> Atom {
    Atom::from_symbol(SymbolId(slot))
}

fn get_hidden(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value, slot: u32) -> R<Value> {
    get_property(vm, host, target, hidden_atom(slot))
}

fn set_hidden(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    slot: u32,
    value: Value,
) -> R<()> {
    set_property(vm, host, target, hidden_atom(slot), value, false)?;
    Ok(())
}

fn is_callable(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    matches!(header.kind, ObjectKind::Closure | ObjectKind::NativeFn)
        || (header.kind == ObjectKind::Host && header.flags & FLAG_CALLABLE != 0)
}

fn promise_ctor(vm: &mut Vm) -> Option<Value> {
    let atom = vm.atoms.intern("Promise");
    vm.global_binding(atom).map(|binding| binding.value)
}

fn ensure_queue(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> R<Value> {
    let Some(ctor) = promise_ctor(vm) else {
        return Err(err(ErrorKind::TypeError, "Promise constructor is missing"));
    };
    with_roots(vm, |vm| {
        vm.root_temp(ctor);
        let existing = get_hidden(vm, host, ctor, SLOT_QUEUE)?;
        if existing.is_object() {
            return Ok(existing);
        }
        let queue = make_array(vm, &[])?;
        vm.root_temp(queue);
        set_hidden(vm, host, ctor, SLOT_QUEUE, queue)?;
        Ok(queue)
    })
}

fn enqueue_job(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, job: Value) -> R<()> {
    with_roots(vm, |vm| {
        vm.root_temp(job);
        let queue = ensure_queue(vm, host)?;
        vm.root_temp(queue);
        let id = queue
            .as_object()
            .ok_or_else(|| err(ErrorKind::InternalError, "microtask queue is invalid"))?;
        let len = array_len(vm, id);
        set_element(vm, host, queue, Value::from_i32(len as i32), job, false)?;
        Ok(())
    })
}

fn run_job(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, job: Value) -> R<()> {
    if !is_callable(vm, job) {
        return Err(err(ErrorKind::TypeError, "microtask is not callable"));
    }
    let _ = vm.call_value(job, Value::UNDEFINED, &[], host)?;
    Ok(())
}

/// Drains queued promise and `queueMicrotask` jobs in FIFO order.
pub fn drain_microtasks(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, max_steps: usize) -> R<usize> {
    let mut count = 0usize;
    while count < max_steps {
        let Some(ctor) = promise_ctor(vm) else {
            break;
        };
        let queue = with_roots(vm, |vm| {
            vm.root_temp(ctor);
            get_hidden(vm, host, ctor, SLOT_QUEUE)
        })?;
        let Some(queue_id) = queue.as_object() else {
            break;
        };
        let head = with_roots(vm, |vm| {
            vm.root_temp(ctor);
            let value = get_hidden(vm, host, ctor, SLOT_QUEUE_HEAD)?;
            Ok(value.as_i32().unwrap_or(0).max(0) as u32)
        })?;
        if head >= array_len(vm, queue_id) {
            break;
        }
        let job = array_get(vm, queue_id, head);
        let outcome = with_roots(vm, |vm| {
            vm.root_temp(ctor);
            vm.root_temp(job);
            set_element(
                vm,
                host,
                queue,
                Value::from_i32(head as i32),
                Value::UNDEFINED,
                false,
            )?;
            set_hidden(
                vm,
                host,
                ctor,
                SLOT_QUEUE_HEAD,
                Value::from_i32(head as i32 + 1),
            )?;
            run_job(vm, host, job)
        });
        outcome?;
        count += 1;
    }
    Ok(count)
}

fn queue_microtask(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let callback = arg(args, 0);
    if !is_callable(vm, callback) {
        return Err(err(
            ErrorKind::TypeError,
            "queueMicrotask callback is not callable",
        ));
    }
    enqueue_job(vm, host, callback)?;
    Ok(Value::UNDEFINED)
}

fn report_promise(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let promise = arg(args, 0);
    let id = promise
        .as_object()
        .ok_or_else(|| err(ErrorKind::TypeError, "invalid promise"))?;
    let op = if to_bool(vm, arg(args, 1)) {
        RejectionOp::Reject
    } else {
        RejectionOp::Handle
    };
    host.on_promise_rejection(vm, id, op);
    Ok(Value::UNDEFINED)
}

/// Installs `Promise`, its statics and prototype, and `queueMicrotask`.
pub fn install_promise_builtins(vm: &mut Vm, _realm: &mut Realm) {
    let mut host = crate::DefaultHost;
    let base = vm.enter_roots();
    global_fn(vm, "queueMicrotask", queue_microtask);
    let report_atom = vm.atoms.intern("__ks_promise_report");
    let report_fn = vm.register_native(report_atom, report_promise);
    vm.declare_global(report_atom, report_fn, true);
    let promise = vm
        .eval_source(PROMISE_PRELUDE, &mut host)
        .expect("promise prelude compiles");
    vm.root_temp(promise);
    let promise_atom = vm.atoms.intern("Promise");
    vm.declare_global(promise_atom, promise, true);
    vm.exit_roots(base);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::HostHooks;
    use crate::realm::Realm;
    use crate::value::ObjectId;
    use crate::vm::ops;

    #[derive(Default)]
    struct RecordingHost {
        events: Vec<(ObjectId, RejectionOp)>,
    }

    impl HostHooks<Vm> for RecordingHost {
        fn on_promise_rejection(&mut self, _vm: &mut Vm, promise: ObjectId, op: RejectionOp) {
            self.events.push((promise, op));
        }
    }

    fn make_realm() -> Realm {
        let mut realm = Realm::new().expect("realm");
        let mut vm = std::mem::take(&mut realm.vm);
        crate::builtins::generator::install_iterator_builtins(&mut vm, &mut realm);
        install_promise_builtins(&mut vm, &mut realm);
        realm.vm = vm;
        realm
    }

    fn eval_value(realm: &mut Realm, host: &mut RecordingHost, src: &str) -> R<Value> {
        realm.vm.eval_source(src, host)
    }

    fn eval_drain(realm: &mut Realm, host: &mut RecordingHost, src: &str) -> R<String> {
        let value = eval_value(realm, host, src)?;
        let text = ops::to_string_value(&mut realm.vm, value)?;
        let id = text
            .as_string()
            .ok_or_else(|| err(ErrorKind::TypeError, "no string"))?;
        let result = realm.vm.heap.strings.to_rust_string_lossy(id);
        drain_microtasks(&mut realm.vm, host, 1024)?;
        Ok(result)
    }

    #[test]
    fn promise_chains_and_microtasks_are_fifo() {
        let mut realm = make_realm();
        let mut host = RecordingHost::default();
        let src = r#"
            var order = [];
            order.push("a");
            Promise.resolve(1)
              .then(function(v) { order.push("b" + v); return v + 1; })
              .then(function(v) { order.push("c" + v); });
            queueMicrotask(function() { order.push("q"); });
            order.push("z");
            order.join(",");
        "#;
        assert_eq!(eval_drain(&mut realm, &mut host, src).expect("eval"), "a,z");
        let result = eval_drain(&mut realm, &mut host, "order.join(',')").expect("result");
        assert_eq!(result, "a,z,b1,q,c2");
    }

    #[test]
    fn promise_statics_and_resolvers_work() {
        let mut realm = make_realm();
        let mut host = RecordingHost::default();
        let all = r#"
            var allResult = "";
            Promise.all([Promise.resolve(1), 2, Promise.resolve(3)])
              .then(function(v) { allResult = v.join("|"); });
            Promise.allSettled([Promise.resolve(1), Promise.reject("bad")])
              .then(function(v) {
                settledResult = v[0].status + ":" + v[0].value + ":" + v[1].reason;
              });
            Promise.race([new Promise(function() {}), Promise.resolve("fast")])
              .then(function(v) { raceResult = v; });
            Promise.any([Promise.reject("no"), Promise.resolve(9)])
              .then(function(v) { anyResult = String(v); });
            Promise.any([Promise.reject("a"), Promise.reject("b")])
              .catch(function(e) { anyError = e.name + ":" + e.errors.join(""); });
            var w = Promise.withResolvers();
            w.promise.then(function(v) { resolverResult = v; });
            w.resolve(7);
            Promise.try(function(a, b) { return a + b; }, 2, 3)
              .then(function(v) { tryResult = v; });
            Promise.resolve({ then: function(resolve) { resolve(41); } })
              .then(function(v) { thenableResult = v + 1; });
            "ok";
        "#;
        assert_eq!(eval_drain(&mut realm, &mut host, all).expect("all"), "ok");
        let checks = r#"
            allResult + "," + settledResult + "," + raceResult + "," +
            anyResult + "," + anyError + "," + resolverResult + "," +
            tryResult + "," + thenableResult;
        "#;
        assert_eq!(
            eval_drain(&mut realm, &mut host, checks).expect("checks"),
            "1|2|3,fulfilled:1:bad,fast,9,AggregateError:ab,7,5,42"
        );
        let self_resolve = r#"
            var w = Promise.withResolvers();
            w.resolve(w.promise);
            w.promise.catch(function(e) { selfError = e.name; });
            "ok";
        "#;
        assert_eq!(
            eval_drain(&mut realm, &mut host, self_resolve).expect("self"),
            "ok"
        );
        assert_eq!(
            eval_drain(&mut realm, &mut host, "selfError").expect("err"),
            "TypeError"
        );
        let finally = r#"
            var trace = "";
            Promise.resolve(5)
              .finally(function() { trace = trace + "f"; })
              .then(function(v) { trace = trace + v; });
            "ok";
        "#;
        assert_eq!(
            eval_drain(&mut realm, &mut host, finally).expect("finally"),
            "ok"
        );
        assert_eq!(
            eval_drain(&mut realm, &mut host, "trace").expect("trace"),
            "f5"
        );
        let try_throw = r#"
            Promise.try(function() { throw new Error("boom"); })
              .catch(function(e) { caught = e.message; });
            "ok";
        "#;
        assert_eq!(
            eval_drain(&mut realm, &mut host, try_throw).expect("try"),
            "ok"
        );
        assert_eq!(
            eval_drain(&mut realm, &mut host, "caught").expect("caught"),
            "boom"
        );
        let neg = r#"
            var bad = false;
            try { Promise(); } catch (e) { bad = e.name === "TypeError"; }
            bad;
        "#;
        assert_eq!(eval_drain(&mut realm, &mut host, neg).expect("neg"), "true");
    }

    #[test]
    fn unhandled_rejections_report_and_handlers_clear_them() {
        let mut realm = make_realm();
        let mut host = RecordingHost::default();
        let src = r#"
            var unhandled = Promise.reject("first");
            var handled = Promise.reject("second");
            handled.catch(function() {});
            "ok";
        "#;
        assert_eq!(eval_drain(&mut realm, &mut host, src).expect("eval"), "ok");
        assert_eq!(host.events.len(), 1);
        assert_eq!(host.events[0].1, RejectionOp::Reject);
        let attached = r#"
            var late = Promise.reject("third");
            "ok";
        "#;
        assert_eq!(
            eval_drain(&mut realm, &mut host, attached).expect("late"),
            "ok"
        );
        assert_eq!(host.events.len(), 2);
        assert_eq!(host.events[1].1, RejectionOp::Reject);
        assert_eq!(
            eval_drain(
                &mut realm,
                &mut host,
                "late.catch(function(v) { caught = v; }); 'ok'"
            )
            .expect("catch"),
            "ok"
        );
        assert_eq!(host.events.len(), 3);
        assert_eq!(host.events[2].1, RejectionOp::Handle);
        assert_eq!(
            eval_drain(&mut realm, &mut host, "caught").expect("caught"),
            "third"
        );
        let neg = r#"
            var clean = Promise.resolve(1);
            clean.then(function() {});
            "ok";
        "#;
        let before = host.events.len();
        assert_eq!(eval_drain(&mut realm, &mut host, neg).expect("neg"), "ok");
        assert_eq!(host.events.len(), before);
    }

    #[test]
    fn standalone_microtask_queue_is_fifo_and_bounded() {
        let mut realm = make_realm();
        let mut host = RecordingHost::default();
        let setup = r#"
            var seq = [];
            var fns = [
              function() { seq.push(1); },
              function() { seq.push(2); },
              function() { seq.push(3); }
            ];
            "ok";
        "#;
        assert_eq!(
            eval_drain(&mut realm, &mut host, setup).expect("init"),
            "ok"
        );
        let functions: Vec<Value> = (0..3)
            .map(|index| eval_value(&mut realm, &mut host, &format!("fns[{index}]")).expect("fn"))
            .collect();
        let mut queue = MicrotaskQueue::new();
        for function in functions {
            queue.enqueue(function);
        }
        assert_eq!(queue.len(), 3);
        assert!(!queue.is_empty());
        assert_eq!(queue.drain_microtasks(&mut realm.vm, 1).expect("step"), 1);
        assert_eq!(
            eval_drain(&mut realm, &mut host, "seq.join(',')").expect("seq"),
            "1"
        );
        assert_eq!(queue.len(), 2);
        assert_eq!(queue.drain_microtasks(&mut realm.vm, 10).expect("rest"), 2);
        assert!(queue.is_empty());
        assert_eq!(
            eval_drain(&mut realm, &mut host, "seq.join(',')").expect("seq"),
            "1,2,3"
        );
        let mut fresh = MicrotaskQueue::new();
        let empty: Vec<Value> = Vec::new();
        assert!(empty.is_empty());
        assert_eq!(fresh.drain_microtasks(&mut realm.vm, 5).expect("empty"), 0);
    }
}
