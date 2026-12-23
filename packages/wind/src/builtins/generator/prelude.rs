// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The helper bodies of the iterator prelude, compiled when one of them is first called.

pub(super) const ITERATOR_HELPERS: &str = r#"(function(
  shared, currentRecord, functionApply, getPrototypeOf, getOwnPropertyDescriptor,
  defineProperty, setPrototypeOf, PromiseCtor, promiseResolveIntrinsic, promiseThenIntrinsic,
  TypeErrorCtor, ProxyCtor, reflectConstruct, reflectSet, reflectDelete, StringCtor, globalEval,
  promiseResolve, promiseThen, promiseCapability, setFunctionSource
) {
  "use strict";
  var slotGet = shared[5];
  var intrinsicsKind = 3;
  function reflectApply(fn, thisArg, args) { return functionApply.call(fn, thisArg, args); }
  function isObject(v) { return v !== null && (typeof v === "object" || typeof v === "function"); }
  function reject(cap, error) { cap.reject(error); return cap.promise; }
  function afsClose(iterator) {
    try {
      var ret = iterator["return"];
      if (ret !== undefined && ret !== null && typeof ret === "function") {
        reflectApply(ret, iterator, []);
      }
    } catch (e) {}
  }
  function afsContinuation(rec, result, cap, closeOnRejection) {
    var done;
    try { done = !!result["done"]; }
    catch (e) { cap.reject(e); return; }
    var close = done === false && closeOnRejection;
    function fail(e) {
      if (close) { afsClose(rec.iterator); }
      cap.reject(e);
    }
    var value;
    try { value = result["value"]; }
    catch (e) { fail(e); return; }
    var valueWrapper;
    try { valueWrapper = promiseResolve(value); }
    catch (e) { fail(e); return; }
    var onRejected = function(e) {
      if (close) { afsClose(rec.iterator); }
      throw e;
    };
    promiseThen(valueWrapper, function(v) { return {value: v, done: done}; }, onRejected, cap);
  }
  function afsStep(target, op, arg, hasArg) {
    var rec = slotGet(target, 2);
    if (rec === undefined) {
      var bad = promiseCapability();
      return reject(bad, new TypeErrorCtor("AsyncFromSyncIterator method called on incompatible receiver"));
    }
    var cap = promiseCapability();
    var method;
    if (op === "next") {
      method = rec.next;
      if (typeof method !== "function") {
        return reject(cap, new TypeErrorCtor("iterator next is not callable"));
      }
    } else {
      try { method = rec.iterator[op]; }
      catch (e) { return reject(cap, e); }
      if (method === undefined || method === null) {
        if (op === "return") {
          cap.resolve({value: arg, done: true});
          return cap.promise;
        }
        var close;
        try { close = rec.iterator["return"]; }
        catch (e) { return reject(cap, e); }
        if (close !== undefined && close !== null) {
          if (typeof close !== "function") {
            return reject(cap, new TypeErrorCtor("iterator return is not callable"));
          }
          var closeResult;
          try { closeResult = reflectApply(close, rec.iterator, []); }
          catch (e) { return reject(cap, e); }
          if (!isObject(closeResult)) {
            return reject(cap, new TypeErrorCtor("iterator return result is not an object"));
          }
        }
        return reject(cap, new TypeErrorCtor("iterator throw is not callable"));
      }
      if (typeof method !== "function") {
        return reject(cap, new TypeErrorCtor("iterator method is not callable"));
      }
    }
    var result;
    try { result = reflectApply(method, rec.iterator, hasArg ? [arg] : []); }
    catch (e) { return reject(cap, e); }
    if (!isObject(result)) {
      return reject(cap, new TypeErrorCtor("iterator result is not an object"));
    }
    afsContinuation(rec, result, cap, op !== "return");
    return cap.promise;
  }
  function realmRecordFor(value) {
    var proto = getPrototypeOf(value);
    while (proto !== null && proto !== undefined) {
      var rec = slotGet(proto, intrinsicsKind);
      if (rec !== undefined) { return rec; }
      proto = getPrototypeOf(proto);
    }
    return currentRecord;
  }
  function DummyProxyCtor() {}
  function makeDescriptorProxy(target) {
    var deletedName = false;
    var deletedLength = false;
    function isKey(k) { return k === "name" || k === "length"; }
    function hidden(k) { return (k === "name" && deletedName) || (k === "length" && deletedLength); }
    return reflectConstruct(ProxyCtor, [target, {
      get: function(t, k) {
        if (k === "caller" || k === "arguments") { throw new TypeErrorCtor("restricted function property access"); }
        return t[k];
      },
      getOwnPropertyDescriptor: function(t, k) {
        if (isKey(k) && hidden(k)) { return undefined; }
        return getOwnPropertyDescriptor(t, k);
      },
      deleteProperty: function(t, k) {
        if (k === "name") { deletedName = true; return true; }
        if (k === "length") { deletedLength = true; return true; }
        return reflectDelete(t, k);
      },
      has: function(t, k) {
        if (isKey(k) && hidden(k)) { return false; }
        return k in t;
      },
      set: function(t, k, v) {
        if (k === "caller" || k === "arguments") { throw new TypeErrorCtor("restricted function property access"); }
        if (isKey(k)) { return false; }
        return reflectSet(t, k, v);
      }
    }], DummyProxyCtor);
  }
  function buildDynamicGeneratorFunction(kind, args, newTarget) {
    var body = "";
    var params = "";
    var count = args.length;
    if (count > 0) {
      body = StringCtor(args[count - 1]);
      var parts = [];
      for (var i = 0; i < count - 1; i++) { parts.push(StringCtor(args[i])); }
      params = parts.join(",");
    }
    var prefix = kind === 3 ? "async function anonymous(" : kind === 2 ? "async function* anonymous(" : "function* anonymous(";
    var source = prefix + params + "\n) {\n" + body + "\n}";
    var fn = globalEval("(" + source + ")");
    var funcField = kind === 2 ? "asyncGenFuncProto" : kind === 1 ? "generatorFuncProto" : "asyncFuncProto";
    var genFuncProto = currentRecord[funcField];
    if (newTarget !== undefined) {
      var candidate = newTarget.prototype;
      if (isObject(candidate)) { genFuncProto = candidate; }
      else { genFuncProto = realmRecordFor(newTarget)[funcField]; }
    }
    var genProto = kind === 3 ? null : currentRecord[kind === 2 ? "asyncGenProto" : "generatorProto"];
    setPrototypeOf(fn, genFuncProto);
    setFunctionSource(fn, source);
    if (kind !== 3 && isObject(fn.prototype)) { setPrototypeOf(fn.prototype, genProto); }
    var paramLength = 0;
    if (params !== "") {
      var probe = globalEval("(function(" + params + "\n){})");
      var desc = getOwnPropertyDescriptor(probe, "length");
      if (desc !== undefined) { paramLength = desc.value; }
    }
    defineProperty(fn, "name", {value: "anonymous", writable: false, enumerable: false, configurable: true});
    defineProperty(fn, "length", {value: paramLength, writable: false, enumerable: false, configurable: true});
    return makeDescriptorProxy(fn);
  }
  function asyncFromSyncNext() { return afsStep(this, "next", arguments[0], arguments.length > 0); }
  function asyncFromSyncReturn() { return afsStep(this, "return", arguments[0], arguments.length > 0); }
  function asyncFromSyncThrow() { return afsStep(this, "throw", arguments[0], arguments.length > 0); }
  function returnThis() { return this; }
  function symbolDispose() {
    var ret = this["return"];
    if (ret !== undefined && ret !== null) {
      if (typeof ret !== "function") { throw new TypeErrorCtor("iterator return is not callable"); }
      reflectApply(ret, this, []);
    }
  }

  function asyncIterDispose() {
    var owner = this;
    return new PromiseCtor(function(resolve, reject) {
      var method;
      try { method = owner["return"]; } catch (e) { reject(e); return; }
      if (method === undefined || method === null) { resolve(undefined); return; }
      if (typeof method !== "function") { reject(new TypeErrorCtor("iterator return is not callable")); return; }
      var result;
      try { result = reflectApply(method, owner, []); } catch (e) { reject(e); return; }
      var wrapped;
      try { wrapped = reflectApply(promiseResolveIntrinsic, PromiseCtor, [result]); } catch (e) { reject(e); return; }
      reflectApply(promiseThenIntrinsic, wrapped, [function() { resolve(undefined); }, reject]);
    });
  }
  function generatorFunctionImpl() { return buildDynamicGeneratorFunction(1, arguments); }
  function asyncGeneratorFunctionImpl() { return buildDynamicGeneratorFunction(2, arguments); }
  return [asyncFromSyncNext, asyncFromSyncReturn, asyncFromSyncThrow, returnThis, symbolDispose, returnThis, asyncIterDispose, generatorFunctionImpl, asyncGeneratorFunctionImpl, buildDynamicGeneratorFunction];
})"#;
