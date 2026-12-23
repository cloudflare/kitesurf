// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! JS prelude for the Iterator constructor, generator prototypes, and async generator shims.

pub(super) const ITERATOR_PRELUDE: &str = r#"
var __ks_set_iterator_ctor;
var __ks_async_func_proto;
(function() {
  "use strict";
  var functionApply = Function.prototype.apply;
  function reflectApply(fn, thisArg, args) {
    return functionApply.call(fn, thisArg, args);
  }
  function isObject(v) { return v !== null && (typeof v === "object" || typeof v === "function"); }
  function isCallable(v) { return typeof v === "function"; }
  var markNonConstructible = __ks_mark_non_constructible;
  var originalGetOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
  var originalDefineProperty = Object.defineProperty;
  var originalSetPrototypeOf = Object.setPrototypeOf;
  var TypeErrorCtor = TypeError;
  var slotGet = __ks_slot_get;
  var slotSet = __ks_slot_set;
  var intrinsicsKind = 3;
  function meta(fn, name, length) {
    originalDefineProperty(fn, "name", {value: name, writable: false, enumerable: false, configurable: true});
    originalDefineProperty(fn, "length", {value: length, writable: false, enumerable: false, configurable: true});
    return fn;
  }
  function nonCtor(fn, name, length) {
    meta(fn, name, length);
    markNonConstructible(fn);
    return fn;
  }
  function method(obj, name, fn, length) {
    nonCtor(fn, name, length);
    originalDefineProperty(obj, name, {value: fn, writable: true, enumerable: false, configurable: true});
    return fn;
  }
  function Iterator() {
    if (new.target === undefined || (new.target === Iterator && arguments.length === 0)) {
      throw new TypeErrorCtor("Iterator is not callable or constructible");
    }
  }
  var proto = {};
  Iterator.prototype = proto;
  originalDefineProperty(Iterator, "prototype", {value: proto, writable: false, enumerable: false, configurable: false});
  meta(Iterator, "Iterator", 0);
  function weirdSetter(home, key) {
    return function(value) {
      if (!isObject(this)) { throw new TypeErrorCtor("Iterator prototype setter requires an object"); }
      if (this === home) { throw new TypeErrorCtor("cannot set property on Iterator.prototype"); }
      var d = originalGetOwnPropertyDescriptor(this, key);
      if (d === undefined) {
        originalDefineProperty(this, key, {value: value, writable: true, enumerable: true, configurable: true});
      } else { this[key] = value; }
    };
  }
  originalDefineProperty(proto, "constructor", {
    get: nonCtor(function() { return Iterator; }, "get constructor", 0),
    set: nonCtor(weirdSetter(proto, "constructor"), "set constructor", 1),
    enumerable: false, configurable: true
  });
  originalDefineProperty(proto, Symbol.toStringTag, {
    get: nonCtor(function() { return "Iterator"; }, "get [Symbol.toStringTag]", 0),
    set: nonCtor(weirdSetter(proto, Symbol.toStringTag), "set [Symbol.toStringTag]", 1),
    enumerable: false, configurable: true
  });
  var generatorProto = Object.create(proto);
  originalDefineProperty(generatorProto, Symbol.toStringTag, {value: "Generator", writable: false, enumerable: false, configurable: true});
  function tryGet(obj, key) { try { return [true, obj[key]]; } catch (e) { return [false, e]; } }
  var generatorFuncProto = Object.create(Function.prototype);
  function GeneratorFunction() {
    return __ks_build_dynamic_generator_function(1, arguments, new.target);
  }
  meta(GeneratorFunction, "GeneratorFunction", 1);
  originalDefineProperty(GeneratorFunction, "prototype", {value: generatorFuncProto, writable: false, enumerable: false, configurable: false});
  originalDefineProperty(generatorFuncProto, "constructor", {value: GeneratorFunction, writable: false, enumerable: false, configurable: true});
  originalDefineProperty(generatorFuncProto, "prototype", {value: generatorProto, writable: false, enumerable: false, configurable: true});
  originalDefineProperty(generatorFuncProto, Symbol.toStringTag, {value: "GeneratorFunction", writable: false, enumerable: false, configurable: true});
  originalDefineProperty(generatorProto, "constructor", {value: generatorFuncProto, writable: false, enumerable: false, configurable: true});
  var asyncIterProto = {};
  var asyncGenProto = Object.create(asyncIterProto);
  originalDefineProperty(asyncGenProto, Symbol.toStringTag, {value: "AsyncGenerator", writable: false, enumerable: false, configurable: true});
  var asyncGenFuncProto = Object.create(Function.prototype);
  function AsyncGeneratorFunction() {
    return __ks_build_dynamic_generator_function(2, arguments, new.target);
  }
  meta(AsyncGeneratorFunction, "AsyncGeneratorFunction", 1);
  originalDefineProperty(AsyncGeneratorFunction, "prototype", {value: asyncGenFuncProto, writable: false, enumerable: false, configurable: false});
  originalDefineProperty(asyncGenFuncProto, "constructor", {value: AsyncGeneratorFunction, writable: false, enumerable: false, configurable: true});
  originalDefineProperty(asyncGenFuncProto, "prototype", {value: asyncGenProto, writable: false, enumerable: false, configurable: true});
  originalDefineProperty(asyncGenFuncProto, Symbol.toStringTag, {value: "AsyncGeneratorFunction", writable: false, enumerable: false, configurable: true});
  originalDefineProperty(asyncGenProto, "constructor", {value: asyncGenFuncProto, writable: false, enumerable: false, configurable: true});
  var asyncFuncProto = Object.create(Function.prototype);
  function AsyncFunction() {
    return __ks_build_dynamic_generator_function(3, arguments, new.target);
  }
  meta(AsyncFunction, "AsyncFunction", 1);
  originalSetPrototypeOf(AsyncFunction, Function);
  originalDefineProperty(AsyncFunction, "prototype", {value: asyncFuncProto, writable: false, enumerable: false, configurable: false});
  originalDefineProperty(asyncFuncProto, "constructor", {value: AsyncFunction, writable: false, enumerable: false, configurable: true});
  originalDefineProperty(asyncFuncProto, Symbol.toStringTag, {value: "AsyncFunction", writable: false, enumerable: false, configurable: true});
  __ks_async_func_proto = asyncFuncProto;
  var asyncFromSyncProto = Object.create(asyncIterProto);
  var currentRecord = {
    objectProto: Object.prototype,
    functionProto: Function.prototype,
    iteratorProto: proto,
    generatorProto: generatorProto,
    generatorFuncProto: generatorFuncProto,
    asyncIterProto: asyncIterProto,
    asyncGenProto: asyncGenProto,
    asyncGenFuncProto: asyncGenFuncProto,
    asyncFuncProto: asyncFuncProto
  };
  slotSet(Function.prototype, intrinsicsKind, currentRecord);
  __ks_set_iterator_ctor = function(ctor) { Iterator = ctor; };
  try {
    var arrayIter = Object.getPrototypeOf([][Symbol.iterator]());
    if (Object.getPrototypeOf(arrayIter) !== proto) { Object.setPrototypeOf(arrayIter, proto); }
  } catch (e) {}
  var shared = [proto, isObject, isCallable, reflectApply, method, slotGet, slotSet, Object.create, __ks_proposals];
  return [Iterator, proto, generatorProto, asyncGenProto, asyncFromSyncProto, AsyncGeneratorFunction, tryGet, meta, currentRecord, shared];
})()"#;

/// The helper bodies of the iterator prelude, compiled when one of them is first called.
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
    var value;
    try { value = result["value"]; }
    catch (e) {
      if (done === false && closeOnRejection) { afsClose(rec.iterator); }
      cap.reject(e);
      return;
    }
    var valueWrapper;
    try { valueWrapper = promiseResolve(value); }
    catch (e) {
      if (done === false && closeOnRejection) { afsClose(rec.iterator); }
      cap.reject(e);
      return;
    }
    var onFulfilled = function(v) { return {value: v, done: done}; };
    var onRejected = function(e) {
      if (done === false && closeOnRejection) { afsClose(rec.iterator); }
      throw e;
    };
    promiseThen(valueWrapper, onFulfilled, onRejected, cap);
  }
  function afsStep(target, op, arg, hasArg) {
    var rec = slotGet(target, 2);
    if (rec === undefined) {
      var bad = promiseCapability();
      bad.reject(new TypeErrorCtor("AsyncFromSyncIterator method called on incompatible receiver"));
      return bad.promise;
    }
    var cap = promiseCapability();
    var method;
    if (op === "next") {
      method = rec.next;
      if (typeof method !== "function") {
        cap.reject(new TypeErrorCtor("iterator next is not callable"));
        return cap.promise;
      }
    } else {
      try { method = rec.iterator[op]; }
      catch (e) { cap.reject(e); return cap.promise; }
      if (method === undefined || method === null) {
        if (op === "return") {
          cap.resolve({value: arg, done: true});
          return cap.promise;
        }
        var close;
        try { close = rec.iterator["return"]; }
        catch (e) { cap.reject(e); return cap.promise; }
        if (close !== undefined && close !== null) {
          if (typeof close !== "function") {
            cap.reject(new TypeErrorCtor("iterator return is not callable"));
            return cap.promise;
          }
          var closeResult;
          try { closeResult = reflectApply(close, rec.iterator, []); }
          catch (e) { cap.reject(e); return cap.promise; }
          if (!isObject(closeResult)) {
            cap.reject(new TypeErrorCtor("iterator return result is not an object"));
            return cap.promise;
          }
        }
        cap.reject(new TypeErrorCtor("iterator throw is not callable"));
        return cap.promise;
      }
      if (typeof method !== "function") {
        cap.reject(new TypeErrorCtor("iterator method is not callable"));
        return cap.promise;
      }
    }
    var result;
    try { result = reflectApply(method, rec.iterator, hasArg ? [arg] : []); }
    catch (e) { cap.reject(e); return cap.promise; }
    if (!isObject(result)) { cap.reject(new TypeErrorCtor("iterator result is not an object")); return cap.promise; }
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
  function reflectSetValue(target, key, value) {
    return reflectSet(target, key, value);
  }
  function reflectDeleteKey(target, key) {
    return reflectDelete(target, key);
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
        return reflectDeleteKey(t, k);
      },
      has: function(t, k) {
        if (isKey(k) && hidden(k)) { return false; }
        return k in t;
      },
      set: function(t, k, v) {
        if (k === "caller" || k === "arguments") { throw new TypeErrorCtor("restricted function property access"); }
        if (isKey(k)) { return false; }
        return reflectSetValue(t, k, v);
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
    var genFuncProto = kind === 2 ? currentRecord.asyncGenFuncProto : kind === 1 ? currentRecord.generatorFuncProto : currentRecord.asyncFuncProto;
    if (newTarget !== undefined) {
      var candidate = newTarget.prototype;
      if (isObject(candidate)) {
        genFuncProto = candidate;
      } else {
        var record = realmRecordFor(newTarget);
        genFuncProto = kind === 2 ? record.asyncGenFuncProto : kind === 1 ? record.generatorFuncProto : record.asyncFuncProto;
      }
    }
    var genProto = kind === 2 ? currentRecord.asyncGenProto : kind === 1 ? currentRecord.generatorProto : null;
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
    var wrapped = makeDescriptorProxy(fn);
    return wrapped;
  }
  function asyncFromSyncNext() { return afsStep(this, "next", arguments[0], arguments.length > 0); }
  function asyncFromSyncReturn() { return afsStep(this, "return", arguments[0], arguments.length > 0); }
  function asyncFromSyncThrow() { return afsStep(this, "throw", arguments[0], arguments.length > 0); }
  function symbolIterator() { return this; }
  function symbolDispose() {
    var ret = this["return"];
    if (ret !== undefined && ret !== null) {
      if (typeof ret !== "function") { throw new TypeErrorCtor("iterator return is not callable"); }
      reflectApply(ret, this, []);
    }
    return undefined;
  }
  function asyncIterIterator() { return this; }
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
  return [asyncFromSyncNext, asyncFromSyncReturn, asyncFromSyncThrow, symbolIterator, symbolDispose, asyncIterIterator, asyncIterDispose, generatorFunctionImpl, asyncGeneratorFunctionImpl, buildDynamicGeneratorFunction];
})"#;
