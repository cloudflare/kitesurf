// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Promise builtins, unhandled rejection tracking, and FIFO microtasks.

use std::collections::VecDeque;

use crate::error::ErrorKind;
use crate::heap::{FLAG_CALLABLE, FLAG_CTOR, ObjectKind};
use crate::host::{HostHooks, RejectionOp};
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, get_property};

use super::object::{KeyKind, own_entry, own_keys};
use super::{FALSE, FLAG_NON_CONSTRUCTIBLE, R, TRUE, arg, err, global_fn, to_bool, with_roots};

const JS_CTOR_KEY: &str = "\0ks_promise_ctor_impl";

const PROMISE_PRELUDE: &str = r#"(function(hostThen, proposals) {
  var __windQueueMicrotask = queueMicrotask;
  function isObject(v) { return v !== null && (typeof v === "object" || typeof v === "function"); }
  function isCallable(v) { return typeof v === "function"; }
  function report(p, rejected) { __ks_promise_report(p, rejected); }
  function initFn(fn, name, length) { Object.defineProperty(fn, "length", {value: length, writable: false, enumerable: false, configurable: true}); Object.defineProperty(fn, "name", {value: name, writable: false, enumerable: false, configurable: true}); return fn; }
  function defMethod(obj, name, fn, length) { initFn(fn, name, length); Object.defineProperty(obj, name, {value: fn, writable: true, enumerable: false, configurable: true}); return fn; }
  function putDataProperty(obj, key, value) { Object.defineProperty(obj, key, {value: value, writable: true, enumerable: true, configurable: true}); }
  var origApply = Function.prototype.apply;
  var safeSym = Symbol();
  function withTempMethod(obj, fn, args) {
    var d;
    try {
      d = Object.getOwnPropertyDescriptor(obj, safeSym);
      Object.defineProperty(obj, safeSym, {value: fn, writable: true, configurable: true});
    } catch (e) { return null; }
    try {
      if (args.length === 0) { return {value: obj[safeSym]()}; }
      if (args.length === 1) { return {value: obj[safeSym](args[0])}; }
      if (args.length === 2) { return {value: obj[safeSym](args[0], args[1])}; }
      if (args.length === 3) { return {value: obj[safeSym](args[0], args[1], args[2])}; }
      if (args.length === 4) { return {value: obj[safeSym](args[0], args[1], args[2], args[3])}; }
      return null;
    } finally {
      if (d === undefined) { delete obj[safeSym]; }
      else { Object.defineProperty(obj, safeSym, d); }
    }
  }
  function originalApply(fn, thisArg, args) {
    var r = withTempMethod(fn, origApply, [thisArg, args]);
    return r === null ? undefined : r.value;
  }
  function callMethod(fn, thisArg, args) {
    if (!isObject(thisArg)) { return originalApply(fn, thisArg, args); }
    var r = withTempMethod(thisArg, fn, args);
    if (r !== null) { return r.value; }
    return originalApply(fn, thisArg, args);
  }
  function callArgs(fn, args) {
    if (args.length === 0) { return fn(); }
    if (args.length === 1) { return fn(args[0]); }
    if (args.length === 2) { return fn(args[0], args[1]); }
    if (args.length === 3) { return fn(args[0], args[1], args[2]); }
    if (args.length === 4) { return fn(args[0], args[1], args[2], args[3]); }
    if (args.length === 5) { return fn(args[0], args[1], args[2], args[3], args[4]); }
    if (args.length === 6) { return fn(args[0], args[1], args[2], args[3], args[4], args[5]); }
    if (args.length === 7) { return fn(args[0], args[1], args[2], args[3], args[4], args[5], args[6]); }
    return originalApply(fn, undefined, args);
  }
  function safeGet(obj, key) {
    if (obj === null || obj === undefined || (typeof obj !== "object" && typeof obj !== "function")) { return obj[key]; }
    var cur = obj;
    while (cur !== null) {
      var d = Object.getOwnPropertyDescriptor(cur, key);
      if (d !== undefined) {
        if (d.get !== undefined || d.set !== undefined) {
          return d.get === undefined ? undefined : callMethod(d.get, obj, []);
        }
        if (d.hasOwnProperty("value")) { return d.value; }
        return obj[key];
      }
      if (typeof key === "symbol") { return obj[key]; }
      cur = Object.getPrototypeOf(cur);
    }
    return undefined;
  }
  function isPromiseRecord(p) { return isObject(p) && typeof p.__ks_state === "number" && p.__ks_handlers !== undefined; }
  function maybeReport(p) {
    __windQueueMicrotask(function() { if (!p.__ks_handled && !p.__ks_reported && p.__ks_state === 2) { p.__ks_reported = true; report(p, true); } });
  }
  function scheduleReaction(handler, state, value) {
    __windQueueMicrotask(function() {
      var callback = state === 1 ? handler.onF : handler.onR;
      if (callback === null) {
        callArgs(state === 1 ? handler.resolve : handler.reject, [value]);
        return;
      }
      try { callArgs(handler.resolve, [callArgs(callback, [value])]); }
      catch (error) { callArgs(handler.reject, [error]); }
    });
  }
  function settle(p, state, value) {
    if (p.__ks_state !== 0) { return; }
    p.__ks_state = state; p.__ks_value = value;
    var handlers = p.__ks_handlers; p.__ks_handlers = [];
    if (state === 2 && !p.__ks_handled && handlers.length === 0) { maybeReport(p); }
    for (var i = 0; i < handlers.length; i++) { scheduleReaction(handlers[i], state, value); }
  }
  function resolvePromise(p, resolution) {
    if (resolution === p) { settle(p, 2, new TypeError("Chaining cycle detected for promise")); return; }
    if (!isObject(resolution)) { settle(p, 1, resolution); return; }
    var then;
    try { then = safeGet(resolution, "then"); }
    catch (error) { settle(p, 2, error); return; }
    if (!isCallable(then)) { settle(p, 1, resolution); return; }
    var called = false;
    var onResolve = initFn((value) => { if (new.target !== undefined) { throw new TypeError("not a constructor"); } if (called) { return; } called = true; resolvePromise(p, value); }, "", 1);
    var onReject = initFn((reason) => { if (new.target !== undefined) { throw new TypeError("not a constructor"); } if (called) { return; } called = true; settle(p, 2, reason); }, "", 1);
    __windQueueMicrotask(function() {
      try { callMethod(then, resolution, [onResolve, onReject]); }
      catch (error) { onReject(error); }
    });
  }
  var defProp = Object.defineProperty;
  function initPromise(executor) {
    "use strict";
    if (!isCallable(executor)) { throw new TypeError("Promise executor is not a function"); }
    var proto = (this !== null && (typeof this === "object" || typeof this === "function")) ? this : Promise.prototype;
    var p = Object.create(proto);
    defProp(p, "__ks_state", { value: 0, writable: true, enumerable: false, configurable: false });
    defProp(p, "__ks_value", { value: undefined, writable: true, enumerable: false, configurable: false });
    defProp(p, "__ks_handlers", { value: [], writable: true, enumerable: false, configurable: false });
    defProp(p, "__ks_handled", { value: false, writable: true, enumerable: false, configurable: false });
    defProp(p, "__ks_reported", { value: false, writable: true, enumerable: false, configurable: false });
    var done = false;
    var resolve = initFn((value) => { if (new.target !== undefined) { throw new TypeError("not a constructor"); } if (done) { return; } done = true; resolvePromise(p, value); }, "", 1);
    var reject = initFn((reason) => { if (new.target !== undefined) { throw new TypeError("not a constructor"); } if (done) { return; } done = true; settle(p, 2, reason); }, "", 1);
    try { executor(resolve, reject); } catch (error) { reject(error); }
    return p;
  }
  function Promise(executor) { return initPromise(executor); }
  function addHandler(p, handler) {
    p.__ks_handled = true;
    if (p.__ks_state === 0) { putDataProperty(p.__ks_handlers, p.__ks_handlers.length, handler); return; }
    if (p.__ks_reported) { p.__ks_reported = false; report(p, false); } scheduleReaction(handler, p.__ks_state, p.__ks_value);
  }
  function newPromiseCapability(C) {
    if (!isCallable(C)) { throw new TypeError("Promise capability constructor must be callable"); }
    var resolve; var reject;
    var executor = initFn((res, rej) => {
      if (new.target !== undefined) { throw new TypeError("not a constructor"); }
      if (resolve !== undefined || reject !== undefined) { throw new TypeError("Promise capability executor called twice"); }
      resolve = res; reject = rej;
    }, "", 2);
    var promise = new C(executor);
    if (!isCallable(resolve) || !isCallable(reject)) { throw new TypeError("Promise capability resolve/reject is not callable"); }
    return {promise: promise, resolve: resolve, reject: reject};
  }
  function speciesConstructor(O, defaultCtor) {
    var C = safeGet(O, "constructor");
    if (C === undefined) { return defaultCtor; }
    if (!isObject(C)) { throw new TypeError("constructor is not an object"); }
    var S = safeGet(C, Symbol.species);
    if (S === undefined || S === null) { return defaultCtor; }
    if (!isCallable(S)) { throw new TypeError("species is not a constructor"); }
    return S;
  }
  function invokeThenArgs(target, args) {
    var then = safeGet(target, "then");
    if (!isCallable(then)) { throw new TypeError("then is not callable"); }
    return callMethod(then, target, args);
  }
  function invokeThen(target, onF, onR) { return invokeThenArgs(target, [onF, onR]); }
  function invokeThenOne(target, onF) { return invokeThenArgs(target, [onF]); }
  function performThen(p, onF, onR, cap) {
    addHandler(p, {onF: isCallable(onF) ? onF : null, onR: isCallable(onR) ? onR : null, resolve: cap.resolve, reject: cap.reject});
  }
  function noop() {}
  function awaitReaction(value, onFulfilled, onRejected) {
    var p = promiseResolve(Promise, value);
    if (!isPromiseRecord(p)) {
      // A host promise is not a promise record, so only the host can subscribe to it.
      hostThen(p, onFulfilled, onRejected);
      return;
    }
    addHandler(p, {onF: isCallable(onFulfilled) ? onFulfilled : null, onR: isCallable(onRejected) ? onRejected : null, resolve: noop, reject: noop});
  }
  defMethod(Promise.prototype, "then", function(onFulfilled, onRejected) {
    if (new.target !== undefined) { throw new TypeError("not a constructor"); }
    if (!isPromiseRecord(this)) { return hostThen(this, onFulfilled, onRejected); }
    var cap = newPromiseCapability(speciesConstructor(this, Promise));
    performThen(this, onFulfilled, onRejected, cap);
    return cap.promise;
  }, 2);
  defMethod(Promise.prototype, "catch", function(onRejected) { if (new.target !== undefined) { throw new TypeError("not a constructor"); } return invokeThen(this, undefined, onRejected); }, 1);
  defMethod(Promise.prototype, "finally", function(onFinally) {
    if (new.target !== undefined) { throw new TypeError("not a constructor"); }
    var C = speciesConstructor(this, Promise);
    if (!isCallable(onFinally)) { return invokeThen(this, onFinally, onFinally); }
    var thenFinally = initFn((value) => { if (new.target !== undefined) { throw new TypeError("not a constructor"); } var p = promiseResolve(C, onFinally()); return invokeThenOne(p, initFn(() => { if (new.target !== undefined) { throw new TypeError("not a constructor"); } return value; }, "", 0)); }, "", 1);
    var catchFinally = initFn((reason) => { if (new.target !== undefined) { throw new TypeError("not a constructor"); } var p = promiseResolve(C, onFinally()); return invokeThenOne(p, initFn(() => { if (new.target !== undefined) { throw new TypeError("not a constructor"); } throw reason; }, "", 0)); }, "", 1);
    return invokeThen(this, thenFinally, catchFinally);
  }, 1);
  function promiseResolve(C, value) {
    if (isPromiseRecord(value) && safeGet(value, "constructor") === C) { return value; }
    var cap = newPromiseCapability(C); callArgs(cap.resolve, [value]); return cap.promise;
  }
  function getPromiseResolve(C) { var resolve = safeGet(C, "resolve"); if (!isCallable(resolve)) { throw new TypeError("Promise resolve is not callable"); } return resolve; }
  function rejectCapability(cap, reason) { callArgs(cap.reject, [reason]); return cap.promise; }
  function getIterator(iterable) {
    if (iterable === null || iterable === undefined) { throw new TypeError("value is not iterable"); }
    var method = safeGet(iterable, Symbol.iterator);
    if (method === undefined || method === null) { throw new TypeError("value is not iterable"); }
    if (!isCallable(method)) { throw new TypeError("iterator method is not callable"); }
    var iterator = callMethod(method, iterable, []);
    if (!isObject(iterator)) { throw new TypeError("iterator is not an object"); }
    var next = safeGet(iterator, "next");
    if (!isCallable(next)) { throw new TypeError("iterator next is not callable"); }
    return {iterator: iterator, next: next, done: false};
  }
  function stepIterator(record) {
    try {
      var result = callMethod(record.next, record.iterator, []);
      if (!isObject(result)) { throw new TypeError("iterator result is not an object"); }
      if (safeGet(result, "done")) { record.done = true; return null; }
      var value;
      try { value = safeGet(result, "value"); }
      catch (error) { record.done = true; throw error; }
      return {value: value};
    } catch (error) { record.done = true; throw error; }
  }
  function closeIteratorAbrupt(record) {
    if (record.done) { return; }
    record.done = true;
    var ret;
    try { ret = safeGet(record.iterator, "return"); } catch (error) { return; }
    if (ret === undefined || ret === null || !isCallable(ret)) { return; }
    try { callMethod(ret, record.iterator, []); } catch (error) {}
  }
  function makeResolveElement(index, values, cap, remaining, mapKey) {
    var alreadyCalled = false;
    return initFn((value) => {
      if (new.target !== undefined) { throw new TypeError("not a constructor"); }
      if (alreadyCalled) { return; }
      alreadyCalled = true;
      putDataProperty(values, index, mapKey ? {key: mapKey.key, value: value} : value);
      remaining.n = remaining.n - 1;
      if (remaining.n === 0) {
        callArgs(cap.resolve, [mapKey ? createKeyedResult(values) : values]);
      }
    }, "", 1);
  }
  function createKeyedResult(entries) {
    var result = Object.create(null);
    for (var i = 0; i < entries.length; i++) {
      Object.defineProperty(result, entries[i].key, {value: entries[i].value, writable: true, enumerable: true, configurable: true});
    }
    return result;
  }
  function makeSettledElement(index, values, cap, remaining) {
    var done = false;
    function finish(fulfilled, value) {
      if (done) { return; }
      done = true;
      putDataProperty(values, index, fulfilled ? {status: "fulfilled", value: value} : {status: "rejected", reason: value});
      remaining.n = remaining.n - 1;
      if (remaining.n === 0) { callArgs(cap.resolve, [values]); }
    }
    return [initFn((v) => { if (new.target !== undefined) { throw new TypeError("not a constructor"); } finish(true, v); }, "", 1), initFn((r) => { if (new.target !== undefined) { throw new TypeError("not a constructor"); } finish(false, r); }, "", 1)];
  }
  function makeAnyReject(index, values, cap, remaining) {
    var done = false;
    return initFn((reason) => {
      if (new.target !== undefined) { throw new TypeError("not a constructor"); }
      if (done) { return; }
      done = true;
      putDataProperty(values, index, reason);
      remaining.n = remaining.n - 1;
      if (remaining.n === 0) {
        var Agg = typeof AggregateError === "function" ? AggregateError : Error;
        var err = new Agg(values, "All promises were rejected");
        err.errors = values;
        callArgs(cap.reject, [err]);
      }
    }, "", 1);
  }
  function makeKeyedSettled(index, key, values, cap, remaining) {
    var done = false;
    function finish(fulfilled, value) {
      if (done) { return; }
      done = true;
      putDataProperty(values, index, {key: key, value: fulfilled ? {status: "fulfilled", value: value} : {status: "rejected", reason: value}});
      remaining.n = remaining.n - 1;
      if (remaining.n === 0) { callArgs(cap.resolve, [createKeyedResult(values)]); }
    }
    return [initFn((v) => { if (new.target !== undefined) { throw new TypeError("not a constructor"); } finish(true, v); }, "", 1), initFn((r) => { if (new.target !== undefined) { throw new TypeError("not a constructor"); } finish(false, r); }, "", 1)];
  }
  function combinator(variant) {
    return function(iterable) {
      if (new.target !== undefined) { throw new TypeError("not a constructor"); }
      var C = this;
      if (!isObject(C)) { throw new TypeError("Promise combinator called on non-object"); }
      var cap = newPromiseCapability(C);
      var promiseResolve;
      try { promiseResolve = getPromiseResolve(C); } catch (error) { return rejectCapability(cap, error); }
      var record;
      try { record = getIterator(iterable); } catch (error) { return rejectCapability(cap, error); }
      var values = []; var remaining = {n: 1}; var index = 0;
      try {
        while (true) {
          var step = stepIterator(record);
          if (step === null) { break; }
          var nextPromise = callMethod(promiseResolve, C, [step.value]);
          var then = safeGet(nextPromise, "then");
          if (!isCallable(then)) { throw new TypeError("then is not callable"); }
          var itemIndex = index; index = index + 1; remaining.n = remaining.n + 1;
          if (variant === 1) {
            callMethod(then, nextPromise, [makeResolveElement(itemIndex, values, cap, remaining, null), cap.reject]);
          } else if (variant === 2) {
            var pair = makeSettledElement(itemIndex, values, cap, remaining);
            callMethod(then, nextPromise, [pair[0], pair[1]]);
          } else if (variant === 3) {
            putDataProperty(values, itemIndex, undefined);
            callMethod(then, nextPromise, [initFn((v) => { if (new.target !== undefined) { throw new TypeError("not a constructor"); } callArgs(cap.resolve, [v]); }, "", 1), makeAnyReject(itemIndex, values, cap, remaining)]);
          } else {
            callMethod(then, nextPromise, [cap.resolve, cap.reject]);
          }
        }
      } catch (error) { closeIteratorAbrupt(record); return rejectCapability(cap, error); }
      remaining.n = remaining.n - 1;
      if (remaining.n === 0 && variant !== 4) {
        try {
          if (variant === 3) {
            var Agg2 = typeof AggregateError === "function" ? AggregateError : Error;
            var empty = new Agg2(values, "All promises were rejected");
            empty.errors = values;
            callArgs(cap.reject, [empty]);
          } else { callArgs(cap.resolve, [values]); }
        } catch (error) { return rejectCapability(cap, error); }
      }
      return cap.promise;
    };
  }
  defMethod(Promise, "resolve", function(value) {
    if (new.target !== undefined) { throw new TypeError("not a constructor"); }
    if (!isObject(this)) { throw new TypeError("Promise.resolve called on non-object"); }
    return promiseResolve(this, value);
  }, 1);
  defMethod(Promise, "reject", function(reason) {
    if (new.target !== undefined) { throw new TypeError("not a constructor"); }
    if (!isObject(this)) { throw new TypeError("Promise.reject called on non-object"); }
    var cap = newPromiseCapability(this);
    callArgs(cap.reject, [reason]);
    return cap.promise;
  }, 1);
  defMethod(Promise, "all", combinator(1), 1);
  defMethod(Promise, "allSettled", combinator(2), 1);
  defMethod(Promise, "any", combinator(3), 1);
  defMethod(Promise, "race", combinator(4), 1);
  defMethod(Promise, "withResolvers", function() {
    if (new.target !== undefined) { throw new TypeError("not a constructor"); }
    if (!isObject(this)) { throw new TypeError("Promise.withResolvers called on non-object"); }
    var cap = newPromiseCapability(this);
    return {promise: cap.promise, resolve: cap.resolve, reject: cap.reject};
  }, 0);
  defMethod(Promise, "try", function(callback) {
    if (new.target !== undefined) { throw new TypeError("not a constructor"); }
    var C = this;
    if (!isObject(C)) { throw new TypeError("Promise.try called on non-object"); }
    if (!isCallable(callback)) { throw new TypeError("Promise.try callback is not callable"); }
    var args = [];
    for (var i = 1; i < arguments.length; i++) { putDataProperty(args, i - 1, arguments[i]); }
    var threw = false; var value; var error;
    try { value = callArgs(callback, args); } catch (e) { threw = true; error = e; }
    if (!threw && isPromiseRecord(value) && safeGet(value, "constructor") === C) { return value; }
    var cap = newPromiseCapability(C);
    if (threw) { callArgs(cap.reject, [error]); } else { callArgs(cap.resolve, [value]); }
    return cap.promise;
  }, 1);
  function keyedCombinator(settled) {
    return function(promises) {
      if (new.target !== undefined) { throw new TypeError("not a constructor"); }
      var C = this;
      if (!isObject(C)) { throw new TypeError("Promise keyed combinator called on non-object"); }
      var cap = newPromiseCapability(C);
      var promiseResolve;
      try { promiseResolve = getPromiseResolve(C); } catch (error) { return rejectCapability(cap, error); }
      if (!isObject(promises)) { return rejectCapability(cap, new TypeError("promises is not an object")); }
      var allKeys;
      try { allKeys = Reflect.ownKeys(promises); } catch (error) { return rejectCapability(cap, error); }
      var values = []; var remaining = {n: 1};
      try {
        for (var i = 0; i < allKeys.length; i++) {
          var key = allKeys[i];
          var desc = Object.getOwnPropertyDescriptor(promises, key);
          if (desc === undefined || !desc.enumerable) { continue; }
          var value = safeGet(promises, key);
          var index = values.length;
          putDataProperty(values, index, undefined);
          var nextPromise = callMethod(promiseResolve, C, [value]);
          var then = safeGet(nextPromise, "then");
          if (!isCallable(then)) { throw new TypeError("then is not callable"); }
          remaining.n = remaining.n + 1;
          if (!settled) {
            callMethod(then, nextPromise, [makeResolveElement(index, values, cap, remaining, {key: key}), cap.reject]);
          } else {
            var pair = makeKeyedSettled(index, key, values, cap, remaining);
            callMethod(then, nextPromise, [pair[0], pair[1]]);
          }
        }
      } catch (error) { return rejectCapability(cap, error); }
      remaining.n = remaining.n - 1;
      if (remaining.n === 0) {
        try { callArgs(cap.resolve, [createKeyedResult(values)]); } catch (error) { return rejectCapability(cap, error); }
      }
      return cap.promise;
    };
  }
  if (proposals) {
    defMethod(Promise, "allKeyed", keyedCombinator(false), 1);
    defMethod(Promise, "allSettledKeyed", keyedCombinator(true), 1);
  }
  Object.defineProperty(Promise, Symbol.species, {get: initFn(function() { "use strict"; if (new.target !== undefined) { throw new TypeError("not a constructor"); } return this; }, "get [Symbol.species]", 0), enumerable: false, configurable: true});
  Object.defineProperty(Promise.prototype, "constructor", {value: Promise, writable: true, enumerable: false, configurable: true});
  Object.defineProperty(Promise.prototype, Symbol.toStringTag, {value: "Promise", writable: false, enumerable: false, configurable: true});
  Object.defineProperty(Promise, "prototype", {value: Promise.prototype, writable: false, enumerable: false, configurable: false});
  if (Array.prototype.constructor !== Array) {
    Object.defineProperty(Array.prototype, "constructor", {value: Array, writable: true, enumerable: false, configurable: true});
  }
  if (typeof String === "function" && String.prototype.constructor !== String) {
    Object.defineProperty(String.prototype, "constructor", {value: String, writable: true, enumerable: false, configurable: true});
  }
  function intrinsicResolve(value) { return promiseResolve(Promise, value); }
  function intrinsicCapability() { return newPromiseCapability(Promise); }
  function intrinsicReact(promise, onFulfilled, onRejected, cap) { performThen(promise, onFulfilled, onRejected, cap); }
  initFn(Promise, "Promise", 1);
  return {promise: Promise, init: initPromise, awaitReaction: awaitReaction, resolveIntrinsic: intrinsicResolve, capabilityIntrinsic: intrinsicCapability, reactIntrinsic: intrinsicReact};
})"#;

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
    pub fn drain_microtasks(
        &mut self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        max_steps: usize,
    ) -> R<usize> {
        with_roots(vm, |vm| {
            for &job in self.jobs.iter() {
                vm.root_temp(job);
            }
            let mut count = 0usize;
            while count < max_steps {
                let Some(job) = self.jobs.pop_front() else {
                    break;
                };
                run_job(vm, host, job)?;
                count += 1;
            }
            Ok(count)
        })
    }
}

fn is_callable(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    matches!(header.kind, ObjectKind::Closure | ObjectKind::NativeFn)
        || (header.kind == ObjectKind::Host && header.flags & FLAG_CALLABLE != 0)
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
        let Some(job) = vm.microtasks.pop_front() else {
            break;
        };
        run_job(vm, host, job)?;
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
    if host.queue_microtask(vm, callback).is_none() {
        vm.microtasks.push_back(callback);
    }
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

// Resolving with a host promise finds this `then` on the shared prototype, so it has to
// subscribe through the host: that promise's state is not in the record the prelude reads.
fn host_promise_then(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let promise = arg(args, 0);
    let reactions = args.get(1..).unwrap_or(&[]);
    promise
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Host)
        .and_then(|_| host.host_call_builtin(vm, "Promise", "then", promise, reactions))
        .unwrap_or_else(|| {
            Err(err(
                ErrorKind::TypeError,
                "Promise.prototype.then called on non-promise",
            ))
        })
}

fn mark_promise_methods(vm: &mut Vm, promise: ObjectId, proto: ObjectId) {
    let prototype_atom = crate::atom::Atom::PROTOTYPE;
    for id in [promise, proto] {
        for key in own_keys(vm, id) {
            let KeyKind::Atom(atom) = key else { continue };
            let Some(entry) = own_entry(vm, id, atom) else {
                continue;
            };
            if entry.value.as_object() == Some(promise) {
                continue;
            }
            for value in [entry.value, entry.setter] {
                let Some(fid) = value.as_object() else {
                    continue;
                };
                if vm.heap.header(fid).kind != ObjectKind::Closure {
                    continue;
                }
                let mut header = vm.heap.header(fid);
                header.flags |= FLAG_NON_CONSTRUCTIBLE;
                vm.heap.set_header(fid, &header);
                if own_entry(vm, fid, prototype_atom).is_some() {
                    crate::vm::property_cold::forget_own_property(vm, fid, prototype_atom);
                }
            }
        }
    }
}

fn promise_controller(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    if !super::number::is_construct_call(vm, this, promise_controller) {
        return Err(err(ErrorKind::TypeError, "Promise requires new"));
    }
    if !super::object::is_callable(vm, arg(args, 0)) {
        return Err(err(ErrorKind::TypeError, "executor is not a function"));
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let atom = vm.atoms.intern(JS_CTOR_KEY);
        let init = vm
            .global_binding(atom)
            .filter(|binding| binding.defined)
            .map_or(Value::UNDEFINED, |binding| binding.value);
        if init.as_object().is_none() {
            return Err(err(ErrorKind::InternalError, "missing Promise initializer"));
        }
        vm.root_temp(init);
        let proto_atom = crate::atom::Atom::PROTOTYPE;
        let proto = get_property(vm, host, this, proto_atom)?;
        vm.root_temp(proto);
        let proto_id = proto
            .as_object()
            .ok_or_else(|| err(ErrorKind::InternalError, "missing Promise prototype"))?;
        vm.call_value(init, Value::from_object(proto_id), args, host)
    })
}

/// Installs `Promise`, its statics and prototype, and `queueMicrotask`.
pub fn install_promise_builtins(vm: &mut Vm) {
    let mut host = crate::DefaultHost;
    let base = vm.enter_roots();
    global_fn(vm, "queueMicrotask", queue_microtask);
    let report_atom = vm.atoms.intern("__ks_promise_report");
    let report_fn = vm.register_native(report_atom, report_promise);
    vm.declare_global(report_atom, report_fn, true);
    let factory = vm
        .eval_source(PROMISE_PRELUDE, &mut host)
        .expect("promise prelude compiles");
    vm.root_temp(factory);
    let then_atom = vm.atoms.intern("then");
    let host_then = vm.register_native(then_atom, host_promise_then);
    let proposals = if vm.proposals { TRUE } else { FALSE };
    let result = vm
        .call_value(
            factory,
            Value::UNDEFINED,
            &[host_then, proposals],
            &mut host,
        )
        .expect("promise prelude runs");
    vm.root_temp(result);
    let promise_key = vm.atoms.intern("promise");
    let promise = get_property(vm, &mut host, result, promise_key).expect("promise constructor");
    vm.root_temp(promise);
    let promise_id = promise.as_object().expect("promise constructor object");
    let prototype_atom = crate::atom::Atom::PROTOTYPE;
    let prototype = get_property(vm, &mut host, promise, prototype_atom).expect("prototype");
    vm.root_temp(prototype);
    let proto_id = prototype.as_object().expect("promise prototype object");
    mark_promise_methods(vm, promise_id, proto_id);
    let init_key = vm.atoms.intern("init");
    let init = get_property(vm, &mut host, result, init_key).expect("promise initializer");
    vm.root_temp(init);
    let ctor_key = vm.atoms.intern(JS_CTOR_KEY);
    vm.declare_hidden(ctor_key, init);
    let await_key = vm.atoms.intern("awaitReaction");
    let await_reaction = get_property(vm, &mut host, result, await_key).expect("await reaction");
    vm.root_temp(await_reaction);
    let await_atom = vm.atoms.intern("__ks_promise_await_reaction");
    vm.declare_global(await_atom, await_reaction, true);
    let helpers = [
        ("resolveIntrinsic", "__ks_promise_resolve"),
        ("capabilityIntrinsic", "__ks_promise_capability"),
        ("reactIntrinsic", "__ks_promise_then"),
    ];
    for (key, name) in helpers {
        let key_atom = vm.atoms.intern(key);
        let helper = get_property(vm, &mut host, result, key_atom).expect("promise helper");
        vm.root_temp(helper);
        let atom = vm.atoms.intern(name);
        vm.declare_global(atom, helper, true);
    }
    let promise_atom = vm.atoms.intern("Promise");
    let native = vm.register_native(promise_atom, promise_controller);
    let native_id = native.as_object().expect("native promise constructor");
    let native_index = vm.heap.header(native_id).aux_u32;
    if let Some(pos) = vm
        .native_objects
        .iter()
        .position(|value| value.as_object() == Some(native_id))
    {
        vm.native_objects.swap_remove(pos);
    }
    let mut header = vm.heap.header(promise_id);
    header.kind = ObjectKind::NativeFn;
    header.aux_u32 = native_index;
    header.payload = 0;
    header.flags = (header.flags & !FLAG_NON_CONSTRUCTIBLE) | FLAG_CALLABLE | FLAG_CTOR;
    vm.heap.set_header(promise_id, &header);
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
    pub(super) struct RecordingHost {
        events: Vec<(ObjectId, RejectionOp)>,
    }

    impl HostHooks<Vm> for RecordingHost {
        fn on_promise_rejection(&mut self, _vm: &mut Vm, promise: ObjectId, op: RejectionOp) {
            self.events.push((promise, op));
        }
    }

    pub(super) fn make_realm() -> Realm {
        let mut realm =
            Realm::with_options(crate::realm::RealmOptions { proposals: true }).expect("realm");
        let mut vm = std::mem::take(&mut realm.vm);
        vm.installing_builtins = true;
        crate::builtins::generator::install_iterator_builtins(&mut vm);
        install_promise_builtins(&mut vm);
        vm.chunks.mark_builtins();
        vm.installing_builtins = false;
        realm.vm = vm;
        realm
    }

    fn eval_value(realm: &mut Realm, host: &mut RecordingHost, src: &str) -> R<Value> {
        realm.vm.eval_source(src, host)
    }

    pub(super) fn eval_drain(realm: &mut Realm, host: &mut RecordingHost, src: &str) -> R<String> {
        let value = eval_value(realm, host, src)?;
        let text = ops::to_string_value_with_host(&mut realm.vm, host, value)?;
        let id = text
            .as_string()
            .ok_or_else(|| err(ErrorKind::TypeError, "no string"))?;
        let result = realm.vm.heap.strings.to_rust_string_lossy(id);
        drain_microtasks(&mut realm.vm, host, 1024)?;
        Ok(result)
    }

    #[test]
    fn pending_jobs_survive_promise_replacement_and_collection() {
        let mut realm = make_realm();
        let mut host = RecordingHost::default();
        let source = "var log = []; \
            Promise.resolve(1).then(n => log.push(n)); \
            Promise = null; \
            queueMicrotask(() => { log.push(2); queueMicrotask(() => log.push(4)); }); \
            queueMicrotask(() => log.push(3));";
        eval_value(&mut realm, &mut host, source).expect("queue");
        realm.vm.collect_garbage(&mut host);
        let first = drain_microtasks(&mut realm.vm, &mut host, 2);
        assert_eq!(first.expect("first"), 2);
        realm.vm.collect_garbage(&mut host);
        let rest = drain_microtasks(&mut realm.vm, &mut host, 10);
        assert_eq!(rest.expect("rest"), 2);
        let log = eval_drain(&mut realm, &mut host, "log.join()");
        assert_eq!(log.expect("log"), "1,2,3,4");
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
    fn keyed_combinators_build_null_prototype_results() {
        let mut realm = make_realm();
        let mut host = RecordingHost::default();
        let setup = r#"
            Promise.allKeyed({ a: Promise.resolve(1), b: 2 }).then(function(v) {
              keyedAll = [Object.getPrototypeOf(v) === null, v.a, v.b].join("|");
            });
            Promise.allSettledKeyed({ a: Promise.resolve(1), b: Promise.reject(3) }).then(function(v) {
              keyedSettled = [
                Object.getPrototypeOf(v) === null,
                v.a.status, v.a.value, v.b.status, v.b.reason
              ].join("|");
            });
            "ok";
        "#;
        assert_eq!(
            eval_drain(&mut realm, &mut host, setup).expect("setup"),
            "ok"
        );
        assert_eq!(
            eval_drain(&mut realm, &mut host, "keyedAll").expect("allKeyed"),
            "true|1|2"
        );
        assert_eq!(
            eval_drain(&mut realm, &mut host, "keyedSettled").expect("allSettledKeyed"),
            "true|fulfilled|1|rejected|3"
        );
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
        let report_atom = realm.vm.atoms.intern("__ks_promise_report");
        let report = realm
            .vm
            .global_binding(report_atom)
            .expect("report helper")
            .value;
        let alias_atom = realm.vm.atoms.intern("testReportPromise");
        realm.vm.declare_global(alias_atom, report, true);
        let setup = r#"
            var seq = [];
            var fns = [
              function() { seq.push(1); },
              function() { seq.push(2); },
              function() { seq.push(3); testReportPromise(Promise.resolve(3), true); }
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
        let first = queue.drain_microtasks(&mut realm.vm, &mut host, 1);
        assert_eq!(first.expect("step"), 1);
        assert_eq!(
            eval_drain(&mut realm, &mut host, "seq.join(',')").expect("seq"),
            "1"
        );
        assert_eq!(queue.len(), 2);
        let rest = queue.drain_microtasks(&mut realm.vm, &mut host, 10);
        assert_eq!(rest.expect("rest"), 2);
        assert!(queue.is_empty());
        assert_eq!(host.events.len(), 1);
        assert_eq!(
            eval_drain(&mut realm, &mut host, "seq.join(',')").expect("seq"),
            "1,2,3"
        );
        let mut fresh = MicrotaskQueue::new();
        let empty = fresh.drain_microtasks(&mut realm.vm, &mut host, 5);
        assert_eq!(empty.expect("empty"), 0);
    }
}

#[cfg(test)]
#[path = "promise_await_tests.rs"]
mod await_tests;
