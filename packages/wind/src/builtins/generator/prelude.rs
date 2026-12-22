// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! JS prelude for Iterator helpers, generator wrappers, and async generator shims.

pub(super) const ITERATOR_PRELUDE_CORE: &str = r#"
var __ks_generator_function_impl;
var __ks_async_generator_function_impl;
var __ks_set_iterator_ctor;
var __ks_async_func_proto;
(function() {
  "use strict";
  var functionApply = null;
  function reflectApply(fn, thisArg, args) {
    if (functionApply === null) { functionApply = Function.prototype.apply; }
    return functionApply.call(fn, thisArg, args);
  }
  function isObject(v) { return v !== null && (typeof v === "object" || typeof v === "function"); }
  function isCallable(v) { return typeof v === "function"; }
  var originalGetPrototypeOf = Object.getPrototypeOf;
  var isProxy = __ks_is_proxy;
  var setFunctionSource = __ks_set_function_source;
  var originalGetOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
  var originalDefineProperty = Object.defineProperty;
  var originalSetPrototypeOf = Object.setPrototypeOf;
  var originalReflectSet = null;
  var originalReflectDelete = null;
  var originalReflectGetProto = null;
  var originalToString = Object.prototype.toString;
  var globalEval = eval;
  var slotGet = __ks_slot_get;
  var slotSet = __ks_slot_set;
  var intrinsicsKind = 5;
  function objectTag(v) { return originalToString.call(v); }
  function meta(fn, name, length) {
    originalDefineProperty(fn, "name", {value: name, writable: false, enumerable: false, configurable: true});
    originalDefineProperty(fn, "length", {value: length, writable: false, enumerable: false, configurable: true});
    return fn;
  }
  function nonCtor(fn, name, length) {
    meta(fn, name, length);
    __ks_mark_non_constructible(fn);
    return fn;
  }
  function method(obj, name, fn, length) {
    nonCtor(fn, name, length);
    originalDefineProperty(obj, name, {value: fn, writable: true, enumerable: false, configurable: true});
    return fn;
  }
  function symbolMethod(obj, sym, fn, name, length) {
    nonCtor(fn, name, length);
    originalDefineProperty(obj, sym, {value: fn, writable: true, enumerable: false, configurable: true});
    return fn;
  }
  function Iterator() {
    if (new.target === undefined || (new.target === Iterator && arguments.length === 0)) {
      throw new TypeError("Iterator is not callable or constructible");
    }
  }
  var proto = {};
  Iterator.prototype = proto;
  originalDefineProperty(Iterator, "prototype", {value: proto, writable: false, enumerable: false, configurable: false});
  meta(Iterator, "Iterator", 0);
  function weirdSetter(home, key) {
    return function(value) {
      if (!isObject(this)) { throw new TypeError("Iterator prototype setter requires an object"); }
      if (this === home) { throw new TypeError("cannot set property on Iterator.prototype"); }
      var d = Object.getOwnPropertyDescriptor(this, key);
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
  symbolMethod(proto, Symbol.iterator, function() { return this; }, "[Symbol.iterator]", 0);
  symbolMethod(proto, Symbol.dispose, function() {
    var ret = this["return"];
    if (ret !== undefined && ret !== null) {
      if (typeof ret !== "function") { throw new TypeError("iterator return is not callable"); }
      reflectApply(ret, this, []);
    }
    return undefined;
  }, "[Symbol.dispose]", 0);
  function safeGet(obj, key) { return obj[key]; }
  function callMethod(fn, thisArg, args) { return reflectApply(fn, thisArg, args); }
  function getIteratorDirect(obj) { return {iterator: obj, next: obj["next"], done: false}; }
  function closeAbrupt(record) {
    if (record.done) { return; }
    record.done = true;
    try {
      var ret = record.iterator["return"];
      if (ret !== undefined && ret !== null && typeof ret === "function") {
        reflectApply(ret, record.iterator, []);
      }
    } catch (e) {}
  }
  function closeValidation(obj) {
    try {
      var ret = obj["return"];
      if (ret !== undefined && ret !== null && typeof ret === "function") {
        reflectApply(ret, obj, []);
      }
    } catch (e) {}
  }
  function closeRecord(record) {
    if (record.done) { return {value: undefined, done: true}; }
    record.done = true;
    var ret = record.iterator["return"];
    if (ret === undefined || ret === null) { return {value: undefined, done: true}; }
    if (typeof ret !== "function") { throw new TypeError("iterator return is not callable"); }
    var result = reflectApply(ret, record.iterator, []);
    if (!isObject(result)) { throw new TypeError("iterator return result is not an object"); }
    return {value: undefined, done: true};
  }
  function stepRecord(record) {
    if (record.done) { return {value: undefined, done: true}; }
    var fn = record.next;
    if (typeof fn !== "function") { throw new TypeError("iterator next is not callable"); }
    var r = reflectApply(fn, record.iterator, []);
    if (!isObject(r)) { throw new TypeError("iterator result is not an object"); }
    if (r["done"]) { record.done = true; return {value: undefined, done: true}; }
    return {value: r["value"], done: false};
  }
  function requireObject(value) { if (!isObject(value)) { throw new TypeError("Iterator helper requires an object receiver"); } }
  function invalidCallback(thisValue, callback) {
    if (!isCallable(callback)) {
      closeValidation(thisValue);
      throw new TypeError("Iterator helper callback is not callable");
    }
  }
  var helperProto = Object.create(proto);
  method(helperProto, "next", function() {
    var st = slotGet(this, 0);
    if (st === undefined) { throw new TypeError("Iterator helper method called on incompatible receiver"); }
    if (st.running) { throw new TypeError("Iterator helper is already running"); }
    if (st.done) { return {value: undefined, done: true}; }
    st.running = true;
    st.started = true;
    try {
      var r = st.step();
      if (r.done) { st.done = true; }
      return r;
    } catch (e) { st.done = true; throw e; }
    finally { st.running = false; }
  }, 0);
  method(helperProto, "return", function() {
    var st = slotGet(this, 0);
    if (st === undefined) { throw new TypeError("Iterator helper method called on incompatible receiver"); }
    if (st.running) { throw new TypeError("Iterator helper is already running"); }
    if (st.done) { return {value: undefined, done: true}; }
    if (!st.started) {
      st.done = true;
      st.close();
      return {value: undefined, done: true};
    }
    st.running = true;
    try { st.close(); }
    finally { st.done = true; st.running = false; }
    return {value: undefined, done: true};
  }, 0);
  function makeHelper(step, close) {
    var st = {running: false, started: false, done: false, step: step, close: close};
    var obj = Object.create(helperProto);
    slotSet(obj, 0, st);
    return obj;
  }
  function reflectGetProto(obj) {
    if (originalReflectGetProto === null) { originalReflectGetProto = Reflect.getPrototypeOf; }
    return originalReflectGetProto(obj);
  }
  function inheritsIterator(obj) {
    var current = reflectGetProto(obj);
    for (var steps = 0; current !== null && steps < 64; steps++) {
      if (current === proto) { return true; }
      current = reflectGetProto(current);
    }
    return false;
  }
  var wrapProto = Object.create(proto);
  method(wrapProto, "next", function() {
    var rec = slotGet(this, 1);
    if (rec === undefined) { throw new TypeError("Iterator wrapper method called on incompatible receiver"); }
    return reflectApply(rec.next, rec.iterator, []);
  }, 0);
  method(wrapProto, "return", function() {
    var rec = slotGet(this, 1);
    if (rec === undefined) { throw new TypeError("Iterator wrapper method called on incompatible receiver"); }
    var ret = rec.iterator["return"];
    if (ret === undefined || ret === null) { return {value: undefined, done: true}; }
    if (typeof ret !== "function") { throw new TypeError("iterator return is not callable"); }
    return reflectApply(ret, rec.iterator, []);
  }, 0);
  function getIteratorFlattenable(value, allowString) {
    if (!isObject(value)) {
      if (!allowString || typeof value !== "string") { throw new TypeError("value is not an object"); }
    }
    var m = value[Symbol.iterator];
    if (m === undefined || m === null) {
      return getIteratorDirect(value);
    }
    if (!isCallable(m)) { throw new TypeError("iterator method is not callable"); }
    var iterator = reflectApply(m, value, []);
    if (!isObject(iterator)) { throw new TypeError("iterator is not an object"); }
    return getIteratorDirect(iterator);
  }
  method(Iterator, "from", function(value) {
    var rec = getIteratorFlattenable(value, true);
    if (inheritsIterator(rec.iterator)) { return rec.iterator; }
    var wrapper = Object.create(wrapProto);
    slotSet(wrapper, 1, rec);
    return wrapper;
  }, 1);
  function applyOrClose(record, fn) { try { return fn(); } catch (e) { closeAbrupt(record); throw e; } }
  method(proto, "map", function(mapper) {
    requireObject(this); invalidCallback(this, mapper);
    var record = getIteratorDirect(this); var counter = 0;
    return makeHelper(function() {
      var r = stepRecord(record);
      if (r.done) { return {value: undefined, done: true}; }
      var mapped = applyOrClose(record, function() { return callMethod(mapper, undefined, [r.value, counter]); });
      counter = counter + 1;
      return {value: mapped, done: false};
    }, function() { closeRecord(record); });
  }, 1);
  method(proto, "filter", function(predicate) {
    requireObject(this); invalidCallback(this, predicate);
    var record = getIteratorDirect(this); var counter = 0;
    return makeHelper(function() {
      while (true) {
        var r = stepRecord(record);
        if (r.done) { return {value: undefined, done: true}; }
        var keep = applyOrClose(record, function() { return callMethod(predicate, undefined, [r.value, counter]); });
        counter = counter + 1;
        if (keep) { return {value: r.value, done: false}; }
      }
    }, function() { closeRecord(record); });
  }, 1);
  function readLimit(value, receiverObj) {
    var num;
    try {
      if (typeof value === "bigint") { throw new TypeError("Cannot convert a BigInt value to a number"); }
      num = Number(value);
    }
    catch (e) { closeValidation(receiverObj); throw e; }
    if (num === Infinity) { return num; }
    var integer = num === 0 ? 0 : (num < 0 ? Math.ceil(num) : Math.floor(num));
    if (num !== num || integer < 0 || num > 9007199254740991) {
      closeValidation(receiverObj);
      throw new RangeError("Iterator limit is out of range");
    }
    return integer;
  }
  method(proto, "take", function(limit) {
    requireObject(this);
    var remaining = readLimit(limit, this);
    var record = getIteratorDirect(this);
    return makeHelper(function() {
      if (remaining === 0) { closeRecord(record); return {value: undefined, done: true}; }
      var r = stepRecord(record);
      if (r.done) { return {value: undefined, done: true}; }
      remaining = remaining - 1;
      return {value: r.value, done: false};
    }, function() { closeRecord(record); });
  }, 1);
  method(proto, "drop", function(limit) {
    requireObject(this);
    var remaining = readLimit(limit, this);
    var record = getIteratorDirect(this);
    return makeHelper(function() {
      while (remaining > 0) {
        var skipped = stepRecord(record);
        if (skipped.done) { return {value: undefined, done: true}; }
        if (remaining !== Infinity) { remaining = remaining - 1; }
      }
      var r = stepRecord(record);
      if (r.done) { return {value: undefined, done: true}; }
      return {value: r.value, done: false};
    }, function() { closeRecord(record); });
  }, 1);
  method(proto, "flatMap", function(mapper) {
    requireObject(this); invalidCallback(this, mapper);
    var record = getIteratorDirect(this); var counter = 0; var inner = null;
    return makeHelper(function() {
      while (true) {
        if (inner !== null) {
          var ir = applyOrClose(record, function() { return stepRecord(inner); });
          if (!ir.done) { return {value: ir.value, done: false}; }
          inner = null;
        }
        var r = stepRecord(record);
        if (r.done) { return {value: undefined, done: true}; }
        var mapped = applyOrClose(record, function() { return callMethod(mapper, undefined, [r.value, counter]); });
        counter = counter + 1;
        inner = applyOrClose(record, function() { return getIteratorFlattenable(mapped, false); });
      }
    }, function() {
      if (inner !== null) {
        try { closeRecord(inner); } catch (e) {}
        inner = null;
      }
      closeRecord(record);
    });
  }, 1);
  method(proto, "reduce", function(callback, initial) {
    requireObject(this); invalidCallback(this, callback);
    var record = getIteratorDirect(this); var index = 0; var accumulator;
    if (arguments.length > 1) { accumulator = initial; }
    else {
      var first = stepRecord(record);
      if (first.done) { throw new TypeError("Reduce of empty iterator with no initial value"); }
      accumulator = first.value; index = 1;
    }
    while (true) {
      var r = stepRecord(record);
      if (r.done) { return accumulator; }
      accumulator = applyOrClose(record, function() { return callMethod(callback, undefined, [accumulator, r.value, index]); });
      index = index + 1;
    }
  }, 1);
  method(proto, "toArray", function() {
    requireObject(this);
    var record = getIteratorDirect(this); var values = [];
    while (true) {
      var r = stepRecord(record);
      if (r.done) { return values; }
      values.push(r.value);
    }
  }, 0);
  method(proto, "forEach", function(callback) {
    requireObject(this); invalidCallback(this, callback);
    var record = getIteratorDirect(this); var index = 0;
    while (true) {
      var r = stepRecord(record);
      if (r.done) { return undefined; }
      applyOrClose(record, function() { callMethod(callback, undefined, [r.value, index]); });
      index = index + 1;
    }
  }, 1);
  method(proto, "some", function(predicate) {
    requireObject(this); invalidCallback(this, predicate);
    var record = getIteratorDirect(this); var index = 0;
    while (true) {
      var r = stepRecord(record);
      if (r.done) { return false; }
      var found = applyOrClose(record, function() { return callMethod(predicate, undefined, [r.value, index]); });
      index = index + 1;
      if (found) { closeRecord(record); return true; }
    }
  }, 1);
  method(proto, "every", function(predicate) {
    requireObject(this); invalidCallback(this, predicate);
    var record = getIteratorDirect(this); var index = 0;
    while (true) {
      var r = stepRecord(record);
      if (r.done) { return true; }
      var keep = applyOrClose(record, function() { return callMethod(predicate, undefined, [r.value, index]); });
      index = index + 1;
      if (!keep) { closeRecord(record); return false; }
    }
  }, 1);
  method(proto, "find", function(predicate) {
    requireObject(this); invalidCallback(this, predicate);
    var record = getIteratorDirect(this); var index = 0;
    while (true) {
      var r = stepRecord(record);
      if (r.done) { return undefined; }
      var found = applyOrClose(record, function() { return callMethod(predicate, undefined, [r.value, index]); });
      if (found) { var value = r.value; closeRecord(record); return value; }
      index = index + 1;
    }
  }, 1);
  method(proto, "includes", function(search, skippedElements) {
    requireObject(this);
    var skip = 0;
    if (arguments.length > 1 && skippedElements !== undefined) {
      if (typeof skippedElements !== "number" || skippedElements !== skippedElements ||
          (skippedElements !== Infinity && skippedElements !== -Infinity && Math.floor(skippedElements) !== skippedElements)) {
        closeValidation(this); throw new TypeError("skippedElements must be an integral number");
      }
      if (skippedElements < 0) { closeValidation(this); throw new RangeError("skippedElements out of range"); }
      if (skippedElements !== Infinity && skippedElements > 9007199254740991) {
        closeValidation(this); throw new RangeError("skippedElements out of range");
      }
      skip = skippedElements;
    }
    var record = getIteratorDirect(this);
    while (skip > 0) {
      var s = stepRecord(record);
      if (s.done) { return false; }
      if (skip !== Infinity) { skip = skip - 1; }
    }
    while (true) {
      var r = stepRecord(record);
      if (r.done) { return false; }
      if (r.value === search || (r.value !== r.value && search !== search)) {
        closeRecord(record); return true;
      }
    }
  }, 1);
  method(proto, "join", function(separator) {
    requireObject(this);
    var sep = ",";
    if (separator !== undefined) {
      try { sep = `${separator}`; } catch (e) { closeValidation(this); throw e; }
    }
    var record = getIteratorDirect(this); var out = ""; var first = true;
    while (true) {
      var r = stepRecord(record);
      if (r.done) { return out; }
      var text;
      try { text = (r.value === null || r.value === undefined) ? "" : `${r.value}`; }
      catch (e) { closeAbrupt(record); throw e; }
      if (!first) { out = out + sep; }
      first = false; out = out + text;
    }
  }, 1);
  function readSizeArgument(value, receiverObj, name) {
    if (typeof value !== "number" || value !== value ||
        value === Infinity || value === -Infinity || Math.floor(value) !== value) {
      closeValidation(receiverObj);
      throw new TypeError(name + " must be an integral number");
    }
    if (value < 1 || value > 4294967295) {
      closeValidation(receiverObj);
      throw new RangeError(name + " is out of range");
    }
    return value;
  }
  if (__ks_proposals) {
    method(proto, "chunks", function(chunkSize) {
      requireObject(this);
      var size = readSizeArgument(chunkSize, this, "chunkSize");
      var record = getIteratorDirect(this);
      var buffer = [];
      return makeHelper(function() {
        while (true) {
          var r = stepRecord(record);
          if (r.done) {
            if (buffer.length > 0) {
              var last = buffer; buffer = [];
              return {value: last, done: false};
            }
            return {value: undefined, done: true};
          }
          buffer.push(r.value);
          if (buffer.length === size) {
            var out = buffer; buffer = [];
            return {value: out, done: false};
          }
        }
      }, function() { closeRecord(record); });
    }, 1);
    method(proto, "windows", function(windowSize, undersized) {
      requireObject(this);
      var size = readSizeArgument(windowSize, this, "windowSize");
      if (undersized === undefined) { undersized = "only-full"; }
      else if (undersized !== "only-full" && undersized !== "allow-partial") {
        closeValidation(this);
        throw new TypeError("undersized must be 'only-full' or 'allow-partial'");
      }
      var allowPartial = undersized === "allow-partial";
      var record = getIteratorDirect(this);
      var buffer = [];
      return makeHelper(function() {
        while (true) {
          var r = stepRecord(record);
          if (r.done) {
            if (allowPartial && buffer.length > 0 && buffer.length < size) {
              var partial = buffer; buffer = [];
              return {value: partial, done: false};
            }
            return {value: undefined, done: true};
          }
          if (buffer.length === size) { buffer.shift(); }
          buffer.push(r.value);
          if (buffer.length === size) {
            return {value: buffer.slice(), done: false};
          }
        }
      }, function() { closeRecord(record); });
    }, 1);
  }
  var generatorProto = Object.create(proto);
  function unpack(pair) { if (!pair[0]) { throw pair[1]; } return pair[1]; }
  method(generatorProto, "next", function(value) { return unpack(__ksGeneratorNext(this, value)); }, 1);
  method(generatorProto, "return", function(value) { return unpack(__ksGeneratorReturn(this, value)); }, 1);
  method(generatorProto, "throw", function(value) { return unpack(__ksGeneratorThrow(this, value)); }, 1);
  originalDefineProperty(generatorProto, Symbol.toStringTag, {value: "Generator", writable: false, enumerable: false, configurable: true});
  function tryCall(fn, thisArg, args) { try { return [true, reflectApply(fn, thisArg, args)]; } catch (e) { return [false, e]; } }
  function tryGet(obj, key) { try { return [true, obj[key]]; } catch (e) { return [false, e]; } }
  function generatorKindTag(v) {
    if (typeof v !== "function") { return 0; }
    var t = objectTag(v);
    if (t === "[object GeneratorFunction]") { return 1; }
    if (t === "[object AsyncGeneratorFunction]") { return 2; }
    if (t === "[object AsyncFunction]") { return 3; }
    if (t !== "[object Function]") { return 0; }
    var d = originalGetOwnPropertyDescriptor(v, "prototype");
    if (d !== undefined && isObject(d.value)) {
      var cd = originalGetOwnPropertyDescriptor(d.value, "constructor");
      if (cd !== undefined && typeof cd.value === "function") {
        var ct = objectTag(cd.value);
        if (ct === "[object GeneratorFunction]") { return 1; }
        if (ct === "[object AsyncGeneratorFunction]") { return 2; }
        if (ct === "[object AsyncFunction]") { return 3; }
      }
    }
    return 0;
  }
  var generatorFuncProto = Object.create(Function.prototype);
  function GeneratorFunction() {
    return buildDynamicGeneratorFunction(1, arguments, new.target);
  }
  meta(GeneratorFunction, "GeneratorFunction", 1);
  originalDefineProperty(GeneratorFunction, "prototype", {value: generatorFuncProto, writable: false, enumerable: false, configurable: false});
  originalDefineProperty(generatorFuncProto, "constructor", {value: GeneratorFunction, writable: false, enumerable: false, configurable: true});
  originalDefineProperty(generatorFuncProto, "prototype", {value: generatorProto, writable: false, enumerable: false, configurable: true});
  originalDefineProperty(generatorFuncProto, Symbol.toStringTag, {value: "GeneratorFunction", writable: false, enumerable: false, configurable: true});
  originalDefineProperty(generatorProto, "constructor", {value: generatorFuncProto, writable: false, enumerable: false, configurable: true});
  var asyncIterProto = {};
  symbolMethod(asyncIterProto, Symbol.asyncIterator, function() { return this; }, "[Symbol.asyncIterator]", 0);
  symbolMethod(asyncIterProto, Symbol.asyncDispose, function() {
    var owner = this;
    return new Promise(function(resolve, reject) {
      var method;
      try { method = owner["return"]; } catch (e) { reject(e); return; }
      if (method === undefined || method === null) { resolve(undefined); return; }
      if (typeof method !== "function") { reject(new TypeError("iterator return is not callable")); return; }
      var result;
      try { result = reflectApply(method, owner, []); } catch (e) { reject(e); return; }
      var wrapped;
      try { wrapped = Promise.resolve(result); } catch (e) { reject(e); return; }
      wrapped.then(function() { resolve(undefined); }, reject);
    });
  }, "[Symbol.asyncDispose]", 0);
  var asyncGenProto = Object.create(asyncIterProto);
  var asyncReturnSentinel = {};
  var arrayIsArray = Array.isArray;
  function asyncResolve(value) {
    try { return __ks_promise_resolve(value); }
    catch (e) { var cap = __ks_promise_capability(); cap.reject(e); return cap.promise; }
  }
  function awaitReaction(value, onFulfilled, onRejected) {
    __ks_promise_await_reaction(value, onFulfilled, onRejected);
  }
  function asyncIsAwait(result) {
    return arrayIsArray(result);
  }
  function asyncComplete(st, req, result) {
    req.resolve(result);
    st.busy = false;
    asyncDrain(st);
  }
  function asyncFail(st, req, error) {
    req.reject(error);
    st.busy = false;
    asyncDrain(st);
  }
  function asyncReject(st, req, err) {
    if (err === asyncReturnSentinel) {
      var value = st.returnValue;
      st.sentinelActive = false;
      st.returnValue = undefined;
      st.state = "completed";
      asyncComplete(st, req, {value: value, done: true});
      return;
    }
    st.sentinelActive = false;
    st.returnValue = undefined;
    st.state = "completed";
    asyncFail(st, req, err);
  }
  function asyncResumeThrow(st, req, err) {
    var result;
    try { result = st.sync.throw(err); }
    catch (e) { asyncReject(st, req, e); return; }
    asyncResumeStep(st, req, result);
  }
  function asyncResumeStep(st, req, result) {
    if (asyncIsAwait(result)) {
      awaitReaction(result[0], function(v) {
        var next;
        try { next = st.sync.next(v); }
        catch (e) { asyncReject(st, req, e); return; }
        asyncResumeStep(st, req, next);
      }, function(e) {
        asyncResumeThrow(st, req, e);
      });
      return;
    }
    if (result.done) {
      st.sentinelActive = false;
      st.returnValue = undefined;
      st.state = "completed";
      asyncComplete(st, req, {value: result.value, done: true});
      return;
    }
    st.state = "suspendedYield";
    if (slotGet(result, 4) === true) {
      st.delegateYield = true;
      asyncComplete(st, req, {value: result.value, done: false});
      return;
    }
    st.delegateYield = false;
    asyncResolve(result.value).then(function(v) {
      asyncComplete(st, req, {value: v, done: false});
    }, function(err) {
      asyncResumeThrow(st, req, err);
    });
  }
  function asyncInjectReturn(st, req, value) {
    var result;
    try { result = st.sync.return(value); }
    catch (e) { asyncReject(st, req, e); return; }
    asyncResumeStep(st, req, result);
  }
  function asyncRunRequest(st, req) {
    if (req.kind === "next") {
      if (st.state === "completed") {
        asyncComplete(st, req, {value: undefined, done: true});
        return;
      }
      var result;
      try { result = st.sync.next(req.value); }
      catch (e) { asyncReject(st, req, e); return; }
      asyncResumeStep(st, req, result);
      return;
    }
    if (req.kind === "return") {
      if (st.state === "completed" || st.state === "suspendedStart") {
        st.state = "awaitingReturn";
        try {
          awaitReaction(req.value, function(v) {
            st.state = "completed";
            asyncComplete(st, req, {value: v, done: true});
          }, function(err) {
            st.state = "completed";
            asyncFail(st, req, err);
          });
        } catch (e) { st.state = "completed"; asyncFail(st, req, e); }
        return;
      }
      if (st.state === "suspendedYield") {
        try {
          var onReturn = function() {
            try {
              awaitReaction(req.value, function(v) {
                asyncInjectReturn(st, req, v);
              }, function(err) {
                asyncResumeThrow(st, req, err);
              });
            } catch (e) { asyncResumeThrow(st, req, e); }
          };
          if (st.delegateYield) {
            awaitReaction(undefined, onReturn, function(err) { asyncResumeThrow(st, req, err); });
          } else {
            onReturn();
          }
        } catch (e) { asyncResumeThrow(st, req, e); }
        return;
      }
      asyncFail(st, req, new TypeError("AsyncGenerator is in an invalid state"));
      return;
    }
    if (st.state === "completed" || st.state === "suspendedStart") {
      st.state = "completed";
      asyncFail(st, req, req.value);
      return;
    }
    if (st.state === "suspendedYield") {
      asyncResumeThrow(st, req, req.value);
      return;
    }
    asyncFail(st, req, new TypeError("AsyncGenerator is in an invalid state"));
  }
  function asyncDrain(st) {
    if (st.busy || st.queue.length === 0) { return; }
    st.busy = true;
    var req = st.queue.shift();
    try { asyncRunRequest(st, req); }
    catch (e) { asyncFail(st, req, e); }
  }
  function asyncStep(target, op, arg) {
    var st = slotGet(target, 2);
    if (st === undefined) {
      return new Promise(function(resolve, reject) {
        reject(new TypeError("AsyncGenerator method called on incompatible receiver"));
      });
    }
    return new Promise(function(resolve, reject) {
      st.queue.push({kind: op, value: arg, resolve: resolve, reject: reject});
      asyncDrain(st);
    });
  }
  method(asyncGenProto, "next", function(value) { return asyncStep(this, "next", value); }, 1);
  method(asyncGenProto, "return", function(value) { return asyncStep(this, "return", value); }, 1);
  method(asyncGenProto, "throw", function(value) { return asyncStep(this, "throw", value); }, 1);
  originalDefineProperty(asyncGenProto, Symbol.toStringTag, {value: "AsyncGenerator", writable: false, enumerable: false, configurable: true});
  var asyncGenFuncProto = Object.create(Function.prototype);
  function AsyncGeneratorFunction() {
    return buildDynamicGeneratorFunction(2, arguments, new.target);
  }
  meta(AsyncGeneratorFunction, "AsyncGeneratorFunction", 1);
  originalDefineProperty(AsyncGeneratorFunction, "prototype", {value: asyncGenFuncProto, writable: false, enumerable: false, configurable: false});
  originalDefineProperty(asyncGenFuncProto, "constructor", {value: AsyncGeneratorFunction, writable: false, enumerable: false, configurable: true});
  originalDefineProperty(asyncGenFuncProto, "prototype", {value: asyncGenProto, writable: false, enumerable: false, configurable: true});
  originalDefineProperty(asyncGenFuncProto, Symbol.toStringTag, {value: "AsyncGeneratorFunction", writable: false, enumerable: false, configurable: true});
  originalDefineProperty(asyncGenProto, "constructor", {value: asyncGenFuncProto, writable: false, enumerable: false, configurable: true});
  var asyncFuncProto = Object.create(Function.prototype);
  function AsyncFunction() {
    return buildDynamicGeneratorFunction(3, arguments, new.target);
  }
  meta(AsyncFunction, "AsyncFunction", 1);
  originalSetPrototypeOf(AsyncFunction, Function);
  originalDefineProperty(AsyncFunction, "prototype", {value: asyncFuncProto, writable: false, enumerable: false, configurable: false});
  originalDefineProperty(asyncFuncProto, "constructor", {value: AsyncFunction, writable: false, enumerable: false, configurable: true});
  originalDefineProperty(asyncFuncProto, Symbol.toStringTag, {value: "AsyncFunction", writable: false, enumerable: false, configurable: true});
  __ks_async_func_proto = asyncFuncProto;
  var asyncFromSyncProto = Object.create(asyncIterProto);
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
    try { valueWrapper = __ks_promise_resolve(value); }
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
    __ks_promise_then(valueWrapper, onFulfilled, onRejected, cap);
  }
  function afsStep(target, op, arg, hasArg) {
    var rec = slotGet(target, 3);
    if (rec === undefined) {
      var bad = __ks_promise_capability();
      bad.reject(new TypeError("AsyncFromSyncIterator method called on incompatible receiver"));
      return bad.promise;
    }
    var cap = __ks_promise_capability();
    var method;
    if (op === "next") {
      method = rec.next;
      if (typeof method !== "function") {
        cap.reject(new TypeError("iterator next is not callable"));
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
            cap.reject(new TypeError("iterator return is not callable"));
            return cap.promise;
          }
          var closeResult;
          try { closeResult = reflectApply(close, rec.iterator, []); }
          catch (e) { cap.reject(e); return cap.promise; }
          if (!isObject(closeResult)) {
            cap.reject(new TypeError("iterator return result is not an object"));
            return cap.promise;
          }
        }
        cap.reject(new TypeError("iterator throw is not callable"));
        return cap.promise;
      }
      if (typeof method !== "function") {
        cap.reject(new TypeError("iterator method is not callable"));
        return cap.promise;
      }
    }
    var result;
    try { result = reflectApply(method, rec.iterator, hasArg ? [arg] : []); }
    catch (e) { cap.reject(e); return cap.promise; }
    if (!isObject(result)) { cap.reject(new TypeError("iterator result is not an object")); return cap.promise; }
    afsContinuation(rec, result, cap, op !== "return");
    return cap.promise;
  }
  function createAsyncFromSyncIterator(iterator, next) {
    var wrapper = Object.create(asyncFromSyncProto);
    slotSet(wrapper, 3, {iterator: iterator, next: next, done: false});
    return wrapper;
  }
  method(asyncFromSyncProto, "next", function() { return afsStep(this, "next", arguments[0], arguments.length > 0); }, 1);
  method(asyncFromSyncProto, "return", function() { return afsStep(this, "return", arguments[0], arguments.length > 0); }, 1);
  method(asyncFromSyncProto, "throw", function() { return afsStep(this, "throw", arguments[0], arguments.length > 0); }, 1);
  function wrapAsyncGen(syncGen, proto) {
    var target = isObject(proto) ? proto : asyncGenProto;
    var ag = Object.create(target);
    var st = {sync: syncGen, queue: [], busy: false, state: "suspendedStart", sentinelActive: false, returnValue: undefined, delegateYield: false};
    slotSet(ag, 2, st);
    return ag;
  }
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
  function realmRecordFor(value) {
    var proto = originalGetPrototypeOf(value);
    while (proto !== null && proto !== undefined) {
      var rec = slotGet(proto, intrinsicsKind);
      if (rec !== undefined) { return rec; }
      proto = originalGetPrototypeOf(proto);
    }
    return currentRecord;
  }
  function prototypeCtorKind(value) {
    if (!isObject(value) || typeof value === "function") { return null; }
    var d = originalGetOwnPropertyDescriptor(value, "constructor");
    if (d === undefined || typeof d.value !== "function") { return null; }
    var kind = generatorKindTag(d.value);
    if (kind === 0) { return null; }
    return {ctor: d.value, kind: kind};
  }
  function reflectSetValue(target, key, value) {
    if (originalReflectSet === null) { originalReflectSet = Reflect.set; }
    return originalReflectSet(target, key, value);
  }
  function reflectDeleteKey(target, key) {
    if (originalReflectDelete === null) { originalReflectDelete = Reflect.deleteProperty; }
    return originalReflectDelete(target, key);
  }
  function makeDescriptorProxy(target) {
    var deletedName = false;
    var deletedLength = false;
    function isKey(k) { return k === "name" || k === "length"; }
    function hidden(k) { return (k === "name" && deletedName) || (k === "length" && deletedLength); }
    return new Proxy(target, {
      get: function(t, k) {
        if (k === "caller" || k === "arguments") { throw new TypeError("restricted function property access"); }
        return t[k];
      },
      getOwnPropertyDescriptor: function(t, k) {
        if (isKey(k) && hidden(k)) { return undefined; }
        return originalGetOwnPropertyDescriptor(t, k);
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
        if (k === "caller" || k === "arguments") { throw new TypeError("restricted function property access"); }
        if (isKey(k)) { return false; }
        return reflectSetValue(t, k, v);
      }
    });
  }
  function buildDynamicGeneratorFunction(kind, args, newTarget) {
    var body = "";
    var params = "";
    var count = args.length;
    if (count > 0) {
      body = String(args[count - 1]);
      var parts = [];
      for (var i = 0; i < count - 1; i++) { parts.push(String(args[i])); }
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
    originalSetPrototypeOf(fn, genFuncProto);
    setFunctionSource(fn, source);
    if (kind !== 3 && isObject(fn.prototype)) { originalSetPrototypeOf(fn.prototype, genProto); }
    var paramLength = 0;
    if (params !== "") {
      var probe = globalEval("(function(" + params + "\n){})");
      var desc = originalGetOwnPropertyDescriptor(probe, "length");
      if (desc !== undefined) { paramLength = desc.value; }
    }
    originalDefineProperty(fn, "name", {value: "anonymous", writable: false, enumerable: false, configurable: true});
    originalDefineProperty(fn, "length", {value: paramLength, writable: false, enumerable: false, configurable: true});
    var wrapped = makeDescriptorProxy(fn);
    return wrapped;
  }
  __ks_generator_function_impl = function() { return buildDynamicGeneratorFunction(1, arguments); };
  __ks_async_generator_function_impl = function() { return buildDynamicGeneratorFunction(2, arguments); };
  __ks_set_iterator_ctor = function(ctor) { Iterator = ctor; };
  try {
    var arrayIter = Object.getPrototypeOf([][Symbol.iterator]());
    if (Object.getPrototypeOf(arrayIter) !== proto) { Object.setPrototypeOf(arrayIter, proto); }
  } catch (e) {}
  try {
    var originalGetPrototypeOfRef = originalGetPrototypeOf;
    var patchedGetPrototypeOf = function getPrototypeOf(value) {
      if (isProxy(value)) { return originalGetPrototypeOfRef(value); }
      if (typeof value === "function") {
        var kind = generatorKindTag(value);
        if (kind !== 0) {
          var actual = originalGetPrototypeOfRef(value);
          if (actual !== null && actual !== undefined) {
            var rec = slotGet(actual, intrinsicsKind);
            if (rec !== undefined) {
              return kind === 2 ? rec.asyncGenFuncProto : kind === 3 ? rec.asyncFuncProto : rec.generatorFuncProto;
            }
          }
          return actual;
        }
      } else if (isObject(value)) {
        var info = prototypeCtorKind(value);
        if (info !== null) {
          var rec2 = realmRecordFor(info.ctor);
          var actualProto = originalGetPrototypeOfRef(value);
          if (actualProto === rec2.objectProto) {
            return info.kind === 2 ? rec2.asyncGenProto : rec2.generatorProto;
          }
          return actualProto;
        }
      }
      return originalGetPrototypeOfRef(value);
    };
    nonCtor(patchedGetPrototypeOf, "getPrototypeOf", 1);
    originalDefineProperty(Object, "getPrototypeOf", {value: patchedGetPrototypeOf, writable: true, enumerable: false, configurable: true});
  } catch (e) {}
"#;
