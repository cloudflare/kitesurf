// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! JS prelude for Iterator helpers, generator wrappers, and async generator shims.

pub(super) const ITERATOR_PRELUDE_CORE: &str = r#"(function() {
  "use strict";
  var functionApply = null;
  function reflectApply(fn, thisArg, args) {
    if (functionApply === null) { functionApply = Function.prototype.apply; }
    return functionApply.call(fn, thisArg, args);
  }
  function isObject(v) { return v !== null && (typeof v === "object" || typeof v === "function"); }
  function isCallable(v) { return typeof v === "function"; }
  function meta(fn, name, length) {
    Object.defineProperty(fn, "name", {value: name, writable: false, enumerable: false, configurable: true});
    Object.defineProperty(fn, "length", {value: length, writable: false, enumerable: false, configurable: true});
    return fn;
  }
  function method(obj, name, fn, length) {
    meta(fn, name, length);
    Object.defineProperty(obj, name, {value: fn, writable: true, enumerable: false, configurable: true});
    return fn;
  }
  function symbolMethod(obj, sym, fn, name, length) {
    meta(fn, name, length);
    Object.defineProperty(obj, sym, {value: fn, writable: true, enumerable: false, configurable: true});
    return fn;
  }
  function Iterator() {
    if (new.target === undefined || new.target === Iterator) {
      throw new TypeError("Iterator is not callable or constructible");
    }
  }
  var proto = {};
  Iterator.prototype = proto;
  Object.defineProperty(Iterator, "prototype", {value: proto, writable: false, enumerable: false, configurable: false});
  meta(Iterator, "Iterator", 0);
  function weirdSetter(home, key) {
    return function(value) {
      if (!isObject(this)) { throw new TypeError("Iterator prototype setter requires an object"); }
      if (this === home) { throw new TypeError("cannot set property on Iterator.prototype"); }
      var d = Object.getOwnPropertyDescriptor(this, key);
      if (d === undefined) {
        Object.defineProperty(this, key, {value: value, writable: true, enumerable: true, configurable: true});
      } else { this[key] = value; }
    };
  }
  Object.defineProperty(proto, "constructor", {
    get: meta(function() { return Iterator; }, "get constructor", 0),
    set: meta(weirdSetter(proto, "constructor"), "set constructor", 1),
    enumerable: false, configurable: true
  });
  Object.defineProperty(proto, Symbol.toStringTag, {
    get: meta(function() { return "Iterator"; }, "get [Symbol.toStringTag]", 0),
    set: meta(weirdSetter(proto, Symbol.toStringTag), "set [Symbol.toStringTag]", 1),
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
  function stepRecord(record, noClose) {
    if (record.done) { return {value: undefined, done: true}; }
    try {
      var fn = record.next;
      if (typeof fn !== "function") { throw new TypeError("iterator next is not callable"); }
      var r = reflectApply(fn, record.iterator, []);
      if (!isObject(r)) { throw new TypeError("iterator result is not an object"); }
      if (r["done"]) { record.done = true; return {value: undefined, done: true}; }
      return {value: r["value"], done: false};
    } catch (e) { if (!noClose) { closeAbrupt(record); } throw e; }
  }
  function requireObject(value) { if (!isObject(value)) { throw new TypeError("Iterator helper requires an object receiver"); } }
  function invalidCallback(thisValue, callback) {
    if (!isCallable(callback)) {
      closeValidation(thisValue);
      throw new TypeError("Iterator helper callback is not callable");
    }
  }
  function tableGet(keys, values, key) {
    for (var i = 0; i < keys.length; i++) { if (keys[i] === key) { return values[i]; } }
    return undefined;
  }
  function tableSet(keys, values, key, value) { keys.push(key); values.push(value); }
  var helperProto = Object.create(proto);
  var helperKeys = [];
  var helperValues = [];
  method(helperProto, "next", function() {
    var st = tableGet(helperKeys, helperValues, this);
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
    var st = tableGet(helperKeys, helperValues, this);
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
    tableSet(helperKeys, helperValues, obj, st);
    return obj;
  }
  function inheritsIterator(obj) {
    var current = Object.getPrototypeOf(obj);
    while (current !== null) { if (current === proto) { return true; } current = Object.getPrototypeOf(current); }
    return false;
  }
  var wrapProto = Object.create(proto);
  var wrapKeys = [];
  var wrapValues = [];
  method(wrapProto, "next", function() {
    var rec = tableGet(wrapKeys, wrapValues, this);
    if (rec === undefined) { throw new TypeError("Iterator wrapper method called on incompatible receiver"); }
    return reflectApply(rec.next, rec.iterator, []);
  }, 0);
  method(wrapProto, "return", function() {
    var rec = tableGet(wrapKeys, wrapValues, this);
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
    tableSet(wrapKeys, wrapValues, wrapper, rec);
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
    try { num = Number(value); }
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
          var ir = stepRecord(inner);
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
      try { sep = String(separator); } catch (e) { closeValidation(this); throw e; }
    }
    var record = getIteratorDirect(this); var out = ""; var first = true;
    while (true) {
      var r = stepRecord(record, true);
      if (r.done) { return out; }
      var text;
      try { text = (r.value === null || r.value === undefined) ? "" : String(r.value); }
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
  var generatorProto = Object.create(proto);
  function unpack(pair) { if (!pair[0]) { throw pair[1]; } return pair[1]; }
  method(generatorProto, "next", function(value) { return unpack(__ksGeneratorNext(this, value)); }, 1);
  method(generatorProto, "return", function(value) { return unpack(__ksGeneratorReturn(this, value)); }, 1);
  method(generatorProto, "throw", function(value) { return unpack(__ksGeneratorThrow(this, value)); }, 1);
  Object.defineProperty(generatorProto, Symbol.toStringTag, {value: "Generator", writable: false, enumerable: false, configurable: true});
  function tryCall(fn, thisArg, args) { try { return [true, reflectApply(fn, thisArg, args)]; } catch (e) { return [false, e]; } }
  function tryGet(obj, key) { try { return [true, obj[key]]; } catch (e) { return [false, e]; } }
  var asyncIterProto = {};
  symbolMethod(asyncIterProto, Symbol.asyncIterator, function() { return this; }, "[Symbol.asyncIterator]", 0);
  var asyncGenProto = Object.create(asyncIterProto);
  var asyncGenKeys = [];
  var asyncGenValues = [];
  var asyncReturnSentinel = {};
  function asyncResolve(value) {
    try { return Promise.resolve(value); }
    catch (e) { return Promise.reject(e); }
  }
  function asyncHandleThrown(st, err) {
    if (err === asyncReturnSentinel) {
      var value = st.returnValue;
      st.sentinelActive = false;
      st.returnValue = undefined;
      st.state = "completed";
      return asyncResolve(value).then(function(v) { return {value: v, done: true}; });
    }
    st.sentinelActive = false;
    st.returnValue = undefined;
    st.state = "completed";
    return Promise.reject(err);
  }
  function asyncSettleResult(st, result) {
    if (result.done) {
      st.sentinelActive = false;
      st.returnValue = undefined;
      st.state = "completed";
      return asyncResolve(result.value).then(function(v) { return {value: v, done: true}; });
    }
    st.state = "suspendedYield";
    return asyncResolve(result.value).then(function(v) {
      return {value: v, done: false};
    }, function(err) {
      return asyncResumeThrow(st, err);
    });
  }
  function asyncResumeThrow(st, err) {
    var result;
    try { result = st.sync.throw(err); }
    catch (e) { return asyncHandleThrown(st, e); }
    return asyncSettleResult(st, result);
  }
  function asyncInjectReturn(st, value) {
    st.sentinelActive = true;
    st.returnValue = value;
    return asyncResumeThrow(st, asyncReturnSentinel);
  }
  function asyncRunRequest(st, req) {
    if (req.kind === "next") {
      if (st.state === "completed") {
        return Promise.resolve({value: undefined, done: true});
      }
      var result;
      try { result = st.sync.next(req.value); }
      catch (e) { return asyncHandleThrown(st, e); }
      return asyncSettleResult(st, result);
    }
    if (req.kind === "return") {
      if (st.state === "completed" || st.state === "suspendedStart") {
        st.state = "awaitingReturn";
        var promise;
        try { promise = Promise.resolve(req.value); }
        catch (e) { st.state = "completed"; return Promise.reject(e); }
        return promise.then(function(v) {
          st.state = "completed";
          return {value: v, done: true};
        }, function(err) {
          st.state = "completed";
          throw err;
        });
      }
      if (st.state === "suspendedYield") {
        var rp;
        try { rp = Promise.resolve(req.value); }
        catch (e) { return asyncResumeThrow(st, e); }
        return rp.then(function(v) {
          return asyncInjectReturn(st, v);
        }, function(err) {
          return asyncResumeThrow(st, err);
        });
      }
      return Promise.reject(new TypeError("AsyncGenerator is in an invalid state"));
    }
    if (st.state === "completed" || st.state === "suspendedStart") {
      st.state = "completed";
      return Promise.reject(req.value);
    }
    if (st.state === "suspendedYield") {
      return asyncResumeThrow(st, req.value);
    }
    return Promise.reject(new TypeError("AsyncGenerator is in an invalid state"));
  }
  function asyncDrain(st) {
    if (st.busy || st.queue.length === 0) { return; }
    st.busy = true;
    var req = st.queue.shift();
    var settle = function(result) {
      req.resolve(result);
      st.busy = false;
      asyncDrain(st);
    };
    var fail = function(err) {
      req.reject(err);
      st.busy = false;
      asyncDrain(st);
    };
    var promise;
    try { promise = asyncRunRequest(st, req); }
    catch (e) { promise = Promise.reject(e); }
    promise.then(settle, fail);
  }
  function asyncStep(target, op, arg) {
    var st = tableGet(asyncGenKeys, asyncGenValues, target);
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
  Object.defineProperty(asyncGenProto, Symbol.toStringTag, {value: "AsyncGenerator", writable: false, enumerable: false, configurable: true});
  var asyncGenFuncProto = Object.create(Function.prototype);
  function AsyncGeneratorFunction() { throw new TypeError("AsyncGeneratorFunction is not directly callable"); }
  AsyncGeneratorFunction.prototype = asyncGenFuncProto;
  Object.defineProperty(AsyncGeneratorFunction, "prototype", {value: asyncGenFuncProto, writable: false, enumerable: false, configurable: false});
  asyncGenFuncProto.prototype = asyncGenProto;
  Object.defineProperty(asyncGenFuncProto, "prototype", {value: asyncGenProto, writable: false, enumerable: false, configurable: false});
  Object.defineProperty(asyncGenProto, "constructor", {value: asyncGenFuncProto, writable: false, enumerable: false, configurable: true});
  Object.defineProperty(asyncGenFuncProto, "constructor", {value: AsyncGeneratorFunction, writable: false, enumerable: false, configurable: true});
  Object.defineProperty(asyncGenFuncProto, Symbol.toStringTag, {value: "AsyncGeneratorFunction", writable: false, enumerable: false, configurable: true});
  meta(AsyncGeneratorFunction, "AsyncGeneratorFunction", 1);
  var asyncFromSyncProto = Object.create(asyncIterProto);
  var afsKeys = [];
  var afsValues = [];
  function afsStep(target, op, arg, hasArg) {
    var rec = tableGet(afsKeys, afsValues, target);
    if (rec === undefined) { return Promise.reject(new TypeError("AsyncFromSyncIterator method called on incompatible receiver")); }
    return new Promise(function(resolve, reject) {
      try {
        var method = rec.iterator[op];
        if (method === undefined || method === null) {
          if (op === "next") { reject(new TypeError("iterator next is not callable")); return; }
          resolve({value: arg, done: true}); return;
        }
        if (typeof method !== "function") { reject(new TypeError("iterator method is not callable")); return; }
        var result = reflectApply(method, rec.iterator, hasArg ? [arg] : []);
        Promise.resolve(result).then(function(r) {
          try {
            if (!isObject(r)) { reject(new TypeError("iterator result is not an object")); return; }
            var done = !!r["done"];
            var value = r["value"];
            Promise.resolve(value).then(function(v) { resolve({value: v, done: done}); }, reject);
          } catch (e) { reject(e); }
        }, reject);
      } catch (e) { reject(e); }
    });
  }
  method(asyncFromSyncProto, "next", function(value) { return afsStep(this, "next", value, true); }, 1);
  method(asyncFromSyncProto, "return", function(value) { return afsStep(this, "return", value, true); }, 1);
  method(asyncFromSyncProto, "throw", function(value) { return afsStep(this, "throw", value, true); }, 1);
  function wrapAsyncGen(syncGen, proto) {
    var target = isObject(proto) ? proto : asyncGenProto;
    var ag = Object.create(target);
    var st = {sync: syncGen, queue: [], busy: false, state: "suspendedStart", sentinelActive: false, returnValue: undefined};
    tableSet(asyncGenKeys, asyncGenValues, ag, st);
    return ag;
  }
  try {
    var arrayIter = Object.getPrototypeOf([][Symbol.iterator]());
    if (Object.getPrototypeOf(arrayIter) !== proto) { Object.setPrototypeOf(arrayIter, proto); }
  } catch (e) {}
  try {
    var originalGetPrototypeOf = Object.getPrototypeOf;
    var patchedGetPrototypeOf = function getPrototypeOf(value) {
      if (typeof value === "function" &&
          Object.prototype.toString.call(value) === "[object AsyncGeneratorFunction]") {
        return asyncGenFuncProto;
      }
      return originalGetPrototypeOf(value);
    };
    meta(patchedGetPrototypeOf, "getPrototypeOf", 1);
    Object.defineProperty(Object, "getPrototypeOf", {value: patchedGetPrototypeOf, writable: true, enumerable: false, configurable: true});
  } catch (e) {}
"#;
