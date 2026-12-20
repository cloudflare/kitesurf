// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterator helpers, generator suspension records, and async generator states.

use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::value::Value;
use crate::vm::Vm;

use super::err;

pub use crate::heap::GeneratorState;

pub(crate) const GENERATOR_PROTO_GLOBAL: &str = "__ksGeneratorProto";

const ITERATOR_PRELUDE: &str = r#"(function() {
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
  function Iterator() { throw new TypeError("Iterator is an abstract constructor"); }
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
  symbolMethod(proto, Symbol.iterator, function() { "use strict"; return this; }, "[Symbol.iterator]", 0);
  symbolMethod(proto, Symbol.dispose, function() {
    var ret = safeGet(this, "return");
    if (ret !== undefined && ret !== null) {
      if (typeof ret !== "function") { throw new TypeError("iterator return is not callable"); }
      callMethod(ret, this, []);
    }
    return undefined;
  }, "[Symbol.dispose]", 0);
  function getIteratorDirect(obj) { return {iterator: obj, next: safeGet(obj, "next"), done: false}; }
  function closeAbrupt(record, err) {
    if (record.done) { return; }
    record.done = true;
    var ret;
    try { ret = safeGet(record.iterator, "return"); } catch (e) { return; }
    if (ret === undefined || ret === null || typeof ret !== "function") { return; }
    try { callMethod(ret, record.iterator, []); } catch (e) {}
  }
  function closeRecord(record, value) {
    if (record.done) { return {value: value, done: true}; }
    record.done = true;
    var ret = safeGet(record.iterator, "return");
    if (ret === undefined || ret === null) { return {value: value, done: true}; }
    if (typeof ret !== "function") { throw new TypeError("iterator return is not callable"); }
    var result = callMethod(ret, record.iterator, []);
    if (!isObject(result)) { throw new TypeError("iterator return result is not an object"); }
    return result;
  }
  function closeValidation(obj) {
    try {
      var ret = safeGet(obj, "return");
      if (ret !== undefined && ret !== null && typeof ret === "function") { callMethod(ret, obj, []); }
    } catch (e) {}
  }
  function stepRecord(record, noClose) {
    if (record.done) { return {value: undefined, done: true}; }
    try {
      var fn = record.next;
      if (typeof fn !== "function") { throw new TypeError("iterator next is not callable"); }
      var r = callMethod(fn, record.iterator, []);
      if (!isObject(r)) { throw new TypeError("iterator result is not an object"); }
      if (safeGet(r, "done")) { record.done = true; return {value: undefined, done: true}; }
      return {value: safeGet(r, "value"), done: false};
    } catch (e) { if (!noClose) { closeAbrupt(record, e); } throw e; }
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
  var safeSym = Symbol();
  function callMethod(fn, thisArg, args) {
    if (!isObject(thisArg)) { return fn.apply(thisArg, args); }
    var d;
    try {
      d = Object.getOwnPropertyDescriptor(thisArg, safeSym);
      Object.defineProperty(thisArg, safeSym, {value: fn, writable: true, configurable: true});
    } catch (e) { return fn.apply(thisArg, args); }
    try {
      if (args.length === 0) { return thisArg[safeSym](); }
      if (args.length === 1) { return thisArg[safeSym](args[0]); }
      if (args.length === 2) { return thisArg[safeSym](args[0], args[1]); }
      return fn.apply(thisArg, args);
    } finally {
      if (d === undefined) { delete thisArg[safeSym]; }
      else { Object.defineProperty(thisArg, safeSym, d); }
    }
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
  var helperProto = Object.create(proto);
  var helperKeys = [];
  var helperValues = [];
  method(helperProto, "next", function() {
    var st = tableGet(helperKeys, helperValues, this);
    if (st === undefined) { throw new TypeError("Iterator helper method called on incompatible receiver"); }
    if (st.running) { throw new TypeError("Iterator helper is already running"); }
    if (st.done) { return {value: undefined, done: true}; }
    st.running = true;
    try {
      var r = st.step();
      if (r.done) { st.done = true; }
      return r;
    } catch (e) { st.done = true; throw e; }
    finally { st.running = false; }
  }, 0);
  method(helperProto, "return", function(value) {
    var st = tableGet(helperKeys, helperValues, this);
    if (st === undefined) { throw new TypeError("Iterator helper method called on incompatible receiver"); }
    if (st.running) { throw new TypeError("Iterator helper is already running"); }
    if (st.done) { return {value: value, done: true}; }
    st.done = true;
    return st.close(value);
  }, 0);
  function makeHelper(step, close) {
    var st = {running: false, done: false, step: step, close: close};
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
    return callMethod(rec.next, rec.iterator, []);
  }, 0);
  method(wrapProto, "return", function() {
    var rec = tableGet(wrapKeys, wrapValues, this);
    if (rec === undefined) { throw new TypeError("Iterator wrapper method called on incompatible receiver"); }
    var ret = safeGet(rec.iterator, "return");
    if (ret === undefined || ret === null) { return {value: undefined, done: true}; }
    if (typeof ret !== "function") { throw new TypeError("iterator return is not callable"); }
    return callMethod(ret, rec.iterator, []);
  }, 0);
  function getIteratorFlattenable(value) {
    if (typeof value !== "string" && !isObject(value)) { throw new TypeError("Iterator.from requires an object or string"); }
    var m = safeGet(value, Symbol.iterator);
    if (m === undefined || m === null) {
      if (!isObject(value)) { throw new TypeError("value is not iterable or an iterator"); }
      var directNext = safeGet(value, "next");
      if (!isCallable(directNext)) { throw new TypeError("iterator next is not callable"); }
      return {iterator: value, next: directNext, done: false};
    }
    if (!isCallable(m)) { throw new TypeError("iterator method is not callable"); }
    var iterator = callMethod(m, value, []);
    if (!isObject(iterator)) { throw new TypeError("iterator is not an object"); }
    var next = safeGet(iterator, "next");
    if (!isCallable(next)) { throw new TypeError("iterator next is not callable"); }
    return {iterator: iterator, next: next, done: false};
  }
  method(Iterator, "from", function(value) {
    var rec = getIteratorFlattenable(value);
    if (inheritsIterator(rec.iterator)) { return rec.iterator; }
    var wrapper = Object.create(wrapProto);
    tableSet(wrapKeys, wrapValues, wrapper, rec);
    return wrapper;
  }, 1);
  function closeValue(record, value) { return closeRecord(record, value); }
  function applyOrClose(record, fn) { try { return fn(); } catch (e) { closeAbrupt(record, e); throw e; } }
  method(proto, "map", function(mapper) {
    requireObject(this); invalidCallback(this, mapper);
    var record = getIteratorDirect(this); var counter = 0;
    return makeHelper(function() {
      var r = stepRecord(record);
      if (r.done) { return {value: undefined, done: true}; }
      var mapped = applyOrClose(record, function() { return mapper(r.value, counter); });
      counter = counter + 1;
      return {value: mapped, done: false};
    }, function(value) { return closeValue(record, value); });
  }, 1);
  method(proto, "filter", function(predicate) {
    requireObject(this); invalidCallback(this, predicate);
    var record = getIteratorDirect(this); var counter = 0;
    return makeHelper(function() {
      while (true) {
        var r = stepRecord(record);
        if (r.done) { return {value: undefined, done: true}; }
        var keep = applyOrClose(record, function() { return predicate(r.value, counter); });
        counter = counter + 1;
        if (keep) { return {value: r.value, done: false}; }
      }
    }, function(value) { return closeValue(record, value); });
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
      if (remaining === 0) { closeRecord(record, undefined); return {value: undefined, done: true}; }
      var r = stepRecord(record);
      if (r.done) { return {value: undefined, done: true}; }
      remaining = remaining - 1;
      return {value: r.value, done: false};
    }, function(value) { return closeValue(record, value); });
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
    }, function(value) { return closeValue(record, value); });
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
        var mapped = applyOrClose(record, function() { return mapper(r.value, counter); });
        counter = counter + 1;
        inner = applyOrClose(record, function() { return getIteratorFlattenable(mapped); });
      }
    }, function(value) {
      if (inner !== null) {
        try { closeRecord(inner, value); } catch (e) {}
        inner = null;
      }
      return closeValue(record, value);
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
      accumulator = applyOrClose(record, function() { return callback(accumulator, r.value, index); });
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
      applyOrClose(record, function() { callback(r.value, index); });
      index = index + 1;
    }
  }, 1);
  method(proto, "some", function(predicate) {
    requireObject(this); invalidCallback(this, predicate);
    var record = getIteratorDirect(this); var index = 0;
    while (true) {
      var r = stepRecord(record);
      if (r.done) { return false; }
      var found = applyOrClose(record, function() { return predicate(r.value, index); });
      index = index + 1;
      if (found) { closeRecord(record, undefined); return true; }
    }
  }, 1);
  method(proto, "every", function(predicate) {
    requireObject(this); invalidCallback(this, predicate);
    var record = getIteratorDirect(this); var index = 0;
    while (true) {
      var r = stepRecord(record);
      if (r.done) { return true; }
      var keep = applyOrClose(record, function() { return predicate(r.value, index); });
      index = index + 1;
      if (!keep) { closeRecord(record, undefined); return false; }
    }
  }, 1);
  method(proto, "find", function(predicate) {
    requireObject(this); invalidCallback(this, predicate);
    var record = getIteratorDirect(this); var index = 0;
    while (true) {
      var r = stepRecord(record);
      if (r.done) { return undefined; }
      var found = applyOrClose(record, function() { return predicate(r.value, index); });
      if (found) { var value = r.value; closeRecord(record, undefined); return value; }
      index = index + 1;
    }
  }, 1);
  method(proto, "includes", function(search, skippedElements) {
    requireObject(this);
    var skip = 0;
    if (arguments.length > 1 && skippedElements !== undefined) {
      if (typeof skippedElements !== "number") { closeValidation(this); throw new TypeError("skippedElements must be a number"); }
      if (skippedElements !== skippedElements || (skippedElements !== Infinity && skippedElements !== -Infinity && Math.floor(skippedElements) !== skippedElements)) {
        closeValidation(this); throw new TypeError("skippedElements must be integral");
      }
      if (skippedElements < 0 || skippedElements > 9007199254740991) { closeValidation(this); throw new RangeError("skippedElements out of range"); }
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
        closeRecord(record, undefined); return true;
      }
    }
  }, 2);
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
      catch (e) { closeAbrupt(record, e); throw e; }
      if (!first) { out = out + sep; }
      first = false; out = out + text;
    }
  }, 1);
  var generatorProto = Object.create(proto);
  function unpack(pair) { if (!pair[0]) { throw pair[1]; } return pair[1]; }
  method(generatorProto, "next", function(value) { return unpack(__ksGeneratorNext(this, value)); }, 1);
  method(generatorProto, "return", function(value) { return unpack(__ksGeneratorReturn(this, value)); }, 1);
  method(generatorProto, "throw", function(value) { return unpack(__ksGeneratorThrow(this, value)); }, 1);
  Object.defineProperty(generatorProto, Symbol.toStringTag, {value: "Generator", writable: false, enumerable: false, configurable: true});
  function tryCall(fn, thisArg, args) { try { return [true, fn.apply(thisArg, args)]; } catch (e) { return [false, e]; } }
  function tryGet(obj, key) { try { return [true, safeGet(obj, key)]; } catch (e) { return [false, e]; } }
  var asyncIterProto = {};
  symbolMethod(asyncIterProto, Symbol.asyncIterator, function() { return this; }, "[Symbol.asyncIterator]", 0);
  var asyncGenProto = Object.create(asyncIterProto);
  var asyncGenKeys = [];
  var asyncGenValues = [];
  function asyncStep(target, op, arg) {
    var syncGen = tableGet(asyncGenKeys, asyncGenValues, target);
    if (syncGen === undefined) {
      return new Promise(function(resolve, reject) {
        reject(new TypeError("AsyncGenerator method called on incompatible receiver"));
      });
    }
    return new Promise(function(resolve, reject) {
      try { resolve(syncGen[op](arg)); } catch (e) { reject(e); }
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
  Object.defineProperty(asyncGenProto, "constructor", {value: AsyncGeneratorFunction, writable: false, enumerable: false, configurable: true});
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
        var method = safeGet(rec.iterator, op);
        if (method === undefined || method === null) {
          if (op === "next") { reject(new TypeError("iterator next is not callable")); return; }
          resolve({value: arg, done: true}); return;
        }
        if (typeof method !== "function") { reject(new TypeError("iterator method is not callable")); return; }
        var result = callMethod(method, rec.iterator, hasArg ? [arg] : []);
        Promise.resolve(result).then(function(r) {
          try {
            if (!isObject(r)) { reject(new TypeError("iterator result is not an object")); return; }
            var done = !!safeGet(r, "done");
            var value = safeGet(r, "value");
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
    tableSet(asyncGenKeys, asyncGenValues, ag, syncGen);
    return ag;
  }
  try {
    var arrayIter = Object.getPrototypeOf([][Symbol.iterator]());
    if (Object.getPrototypeOf(arrayIter) !== proto) { Object.setPrototypeOf(arrayIter, proto); }
  } catch (e) {}
  return [Iterator, proto, generatorProto, asyncGenProto, asyncFromSyncProto, AsyncGeneratorFunction, wrapAsyncGen, tryCall, tryGet];
})()"#;

/// Async generator suspension state.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum AsyncGeneratorState {
    #[default]
    SuspendedStart,
    SuspendedYield,
    Executing,
    Completed,
}

/// Outcome requested from the VM by a generator resume helper.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GeneratorAction {
    Run,
    Done(Value),
    Raise(Value),
}

macro_rules! suspension_record {
    ($name:ident, $state:ident, $label:literal) => {
        #[derive(Clone, Debug, Default)]
        pub struct $name {
            pub state: $state,
            pub saved: Vec<Value>,
            pub awaiting: Option<Value>,
        }
        impl $name {
            pub fn new() -> Self {
                Self::default()
            }
            pub fn is_done(&self) -> bool {
                self.state == $state::Completed
            }
            pub fn next(&mut self, sent: Value) -> Result<GeneratorAction, JsError> {
                match self.state {
                    $state::Completed => Ok(GeneratorAction::Done(Value::UNDEFINED)),
                    $state::Executing => Err(err(
                        ErrorKind::TypeError,
                        concat!($label, " is already running"),
                    )),
                    $state::SuspendedStart | $state::SuspendedYield => {
                        self.state = $state::Executing;
                        self.saved.push(sent);
                        Ok(GeneratorAction::Run)
                    }
                }
            }
            pub fn r#return(&mut self, value: Value) -> Result<GeneratorAction, JsError> {
                if self.state == $state::Executing {
                    return Err(err(
                        ErrorKind::TypeError,
                        concat!($label, " is already running"),
                    ));
                }
                self.state = $state::Completed;
                Ok(GeneratorAction::Done(value))
            }
            pub fn throw(&mut self, error: Value) -> Result<GeneratorAction, JsError> {
                match self.state {
                    $state::Executing => Err(err(
                        ErrorKind::TypeError,
                        concat!($label, " is already running"),
                    )),
                    $state::SuspendedStart | $state::Completed => {
                        self.state = $state::Completed;
                        Ok(GeneratorAction::Raise(error))
                    }
                    $state::SuspendedYield => {
                        self.state = $state::Executing;
                        self.saved.push(error);
                        Ok(GeneratorAction::Raise(error))
                    }
                }
            }
            pub fn yield_value(&mut self, value: Value) -> Result<Value, JsError> {
                if self.state != $state::Executing {
                    return Err(err(
                        ErrorKind::TypeError,
                        concat!($label, " is not executing"),
                    ));
                }
                self.state = $state::SuspendedYield;
                self.saved.push(value);
                Ok(value)
            }
            pub fn complete(&mut self, value: Value) -> GeneratorAction {
                self.state = $state::Completed;
                GeneratorAction::Done(value)
            }
        }
    };
}

suspension_record!(GeneratorRecord, GeneratorState, "Generator");
suspension_record!(AsyncGeneratorRecord, AsyncGeneratorState, "AsyncGenerator");

fn prelude_entry(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    result: Value,
    index: i32,
    name: &'static str,
) -> Value {
    let value = crate::vm::get_element(vm, host, result, Value::from_i32(index))
        .unwrap_or_else(|_| panic!("iterator prelude entry {name}"));
    vm.root_temp(value);
    value
}

/// Installs `Iterator`, `Iterator.from`, and ES2025 iterator helpers.
pub fn install_iterator_builtins(vm: &mut Vm, _realm: &mut Realm) {
    let mut host = crate::DefaultHost;
    let base = vm.enter_roots();
    let result = vm
        .eval_source(ITERATOR_PRELUDE, &mut host)
        .expect("iterator prelude compiles");
    vm.root_temp(result);
    let iterator = prelude_entry(vm, &mut host, result, 0, "Iterator");
    let generator_proto = prelude_entry(vm, &mut host, result, 2, "generator proto");
    let async_gen_proto = prelude_entry(vm, &mut host, result, 3, "async generator proto");
    let async_from_sync_proto = prelude_entry(vm, &mut host, result, 4, "async from sync proto");
    let async_gen_ctor = prelude_entry(vm, &mut host, result, 5, "AsyncGeneratorFunction");
    let wrap_async_gen = prelude_entry(vm, &mut host, result, 6, "async wrap helper");
    let try_call = prelude_entry(vm, &mut host, result, 7, "try call helper");
    let try_get = prelude_entry(vm, &mut host, result, 8, "try get helper");
    let iterator_atom = vm.atoms.intern("Iterator");
    vm.declare_global(iterator_atom, iterator, true);
    let async_ctor_atom = vm.atoms.intern("AsyncGeneratorFunction");
    vm.declare_global(async_ctor_atom, async_gen_ctor, true);
    let hidden = [
        (GENERATOR_PROTO_GLOBAL, generator_proto),
        ("__ks_async_gen_proto", async_gen_proto),
        ("__ks_async_from_sync_proto", async_from_sync_proto),
        ("__ks_async_gen_wrap", wrap_async_gen),
        ("__ks_try_call", try_call),
        ("__ks_try_get", try_get),
    ];
    for (name, value) in hidden {
        let atom = vm.atoms.intern(name);
        vm.declare_global(atom, value, true);
    }
    vm.install_generator_methods(&mut host, generator_proto)
        .expect("generator prototype methods");
    vm.exit_roots(base);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins::R;
    use crate::realm::Realm;
    use crate::vm::ops;

    fn make_realm() -> Realm {
        let mut realm = Realm::new().expect("realm");
        let mut vm = std::mem::take(&mut realm.vm);
        install_iterator_builtins(&mut vm, &mut realm);
        realm.vm = vm;
        realm
    }

    fn eval_js(realm: &mut Realm, src: &str) -> R<String> {
        let mut host = crate::DefaultHost;
        let value = realm.vm.eval_source(src, &mut host)?;
        let text = ops::to_string_value(&mut realm.vm, value)?;
        let id = text
            .as_string()
            .ok_or_else(|| err(ErrorKind::TypeError, "no string"))?;
        Ok(realm.vm.heap.strings.to_rust_string_lossy(id))
    }

    #[test]
    fn iterator_helpers_transform_and_terminate_arrays() {
        let mut realm = make_realm();
        let src = r#"
            Iterator.from([1, 2, 3, 4])
              .filter(function(x) { return x % 2 === 0; })
              .map(function(x, i) { return x * 10 + i; })
              .take(1)
              .toArray()
              .join(",");
        "#;
        assert_eq!(eval_js(&mut realm, src).expect("map"), "20");
        let pipeline = r#"
            Iterator.from([1, 2, 3, 4, 5])
              .drop(2)
              .take(2)
              .toArray()
              .join(",");
        "#;
        assert_eq!(eval_js(&mut realm, pipeline).expect("drop"), "3,4");
        let flat = r#"
            Iterator.from([1, 2])
              .flatMap(function(x) { return [x, x * 10]; })
              .toArray()
              .join(",");
        "#;
        assert_eq!(eval_js(&mut realm, flat).expect("flatMap"), "1,10,2,20");
        let reduce = r#"
            Iterator.from([1, 2, 3]).reduce(function(acc, x, i) {
              return acc + x * (i + 1);
            }, 0);
        "#;
        assert_eq!(eval_js(&mut realm, reduce).expect("reduce"), "14");
        let string_iter = r#"
            Iterator.from("abc").map(function(ch) { return ch + "!"; }).toArray().join("");
        "#;
        assert_eq!(eval_js(&mut realm, string_iter).expect("string"), "a!b!c!");
    }

    #[test]
    fn iterator_predicates_short_circuit_and_close_sources() {
        let mut realm = make_realm();
        let src = r#"
            var closed = false;
            var source = {
              i: 0,
              next: function() { this.i = this.i + 1; return { value: this.i, done: this.i > 5 }; },
              return: function() { closed = true; return { value: undefined, done: true }; }
            };
            var found = Iterator.from(source).find(function(x) { return x > 2; });
            [found, closed].join(",");
        "#;
        assert_eq!(eval_js(&mut realm, src).expect("find"), "3,true");
        let checks = r#"
            var seen = [];
            var some = Iterator.from([1, 2, 3, 4]).some(function(x) {
              seen.push(x); return x === 2;
            });
            var every = Iterator.from([2, 4, 5, 6]).every(function(x) {
              return x % 2 === 0;
            });
            var forEachCount = 0;
            Iterator.from([1, 2, 3]).forEach(function(x, i) {
              forEachCount = forEachCount + x + i;
            });
            [some, seen.join(""), every, forEachCount].join(",");
        "#;
        assert_eq!(
            eval_js(&mut realm, checks).expect("checks"),
            "true,12,false,9"
        );
        let neg = r#"
            var bad = false;
            try { Iterator.from(42); } catch (e) { bad = e.name === "TypeError"; }
            bad;
        "#;
        assert_eq!(eval_js(&mut realm, neg).expect("neg"), "true");
    }

    #[test]
    fn generators_start_suspended_and_inherit_iterator_helpers() {
        let mut realm = make_realm();
        let empty = r#"
            var ran = false;
            function* g() { ran = true; }
            var it = g();
            var ranBeforeNext = ran;
            var result = it.next();
            [
              ranBeforeNext === false,
              ran === true,
              result.value === undefined,
              result.done,
              typeof it.next,
              Object.getOwnPropertyNames(it).length,
              it.hasOwnProperty("next"),
              Object.getPrototypeOf(it) === g.prototype,
              Object.getPrototypeOf(Object.getPrototypeOf(Object.getPrototypeOf(it))) === Iterator.prototype
            ].join("|");
        "#;
        assert_eq!(
            eval_js(&mut realm, empty).expect("empty generator"),
            "true|true|true|true|function|0|false|true|true"
        );
        let helpers = r#"
            function* nums() { yield 1; yield 2; yield 3; }
            var taken = nums().take(2).toArray().join(",");
            var mapped = nums().map(function(x) { return x * 10; }).toArray().join(",");
            taken + "|" + mapped;
        "#;
        assert_eq!(
            eval_js(&mut realm, helpers).expect("iterator helpers"),
            "1,2|10,20,30"
        );
        let resume = r#"
            function* ids(a, b) {
              var x = yield a;
              yield x + b;
              return 9;
            }
            var gen = ids(1, 2);
            var first = gen.next();
            var second = gen.next(10);
            var third = gen.next();
            [first.value, first.done, second.value, second.done, third.value, third.done].join(":");
        "#;
        assert_eq!(
            eval_js(&mut realm, resume).expect("resume"),
            "1:false:12:false:9:true"
        );
    }

    #[test]
    fn generator_array_iterator_override_does_not_recurse() {
        let mut realm = make_realm();
        let src = r#"
            var original = Array.prototype[Symbol.iterator];
            Array.prototype[Symbol.iterator] = function*() { yield 1; };
            var [a] = [1];
            Array.prototype[Symbol.iterator] = original;
            a;
        "#;
        assert_eq!(eval_js(&mut realm, src).expect("array override"), "1");
    }

    #[test]
    fn callable_proxy_routes_through_apply_trap() {
        let mut realm = make_realm();
        let src = r#"
            var seen = [];
            var target = function(x) { return x + 1; };
            var proxy = new Proxy(target, {
              apply: function(t, thisArg, args) {
                seen.push(t === target);
                seen.push(args[0]);
                return 40 + args[0];
              }
            });
            var direct = proxy(2);
            var fallbackProxy = new Proxy(function(x) { return x * 2; }, {});
            var fallback = fallbackProxy(21);
            [direct, fallback, seen.join(":")].join("|");
        "#;
        assert_eq!(
            eval_js(&mut realm, src).expect("proxy apply"),
            "42|42|true:2"
        );
    }

    #[test]
    fn generator_suspension_records_track_state_transitions() {
        let sent = Value::from_i32(5);
        let mut record = GeneratorRecord::new();
        assert!(!record.is_done());
        assert_eq!(record.state, GeneratorState::SuspendedStart);
        assert_eq!(record.next(sent).expect("start"), GeneratorAction::Run);
        assert_eq!(record.state, GeneratorState::Executing);
        assert_eq!(record.yield_value(sent).expect("yield"), sent);
        assert_eq!(record.state, GeneratorState::SuspendedYield);
        assert_eq!(
            record.next(Value::UNDEFINED).expect("resume"),
            GeneratorAction::Run
        );
        assert_eq!(record.complete(sent), GeneratorAction::Done(sent));
        assert!(record.is_done());
        assert_eq!(
            record.next(sent).expect("done"),
            GeneratorAction::Done(Value::UNDEFINED)
        );
        assert_eq!(
            record.throw(sent).expect("throw-done"),
            GeneratorAction::Raise(sent)
        );
        let executing = GeneratorRecord {
            state: GeneratorState::Executing,
            saved: Vec::new(),
            awaiting: None,
        };
        let mut running = executing;
        assert_eq!(
            running.next(sent).expect_err("running").kind,
            ErrorKind::TypeError
        );
        let mut fresh = GeneratorRecord::new();
        assert_eq!(
            fresh.r#return(sent).expect("return"),
            GeneratorAction::Done(sent)
        );
        assert_eq!(fresh.state, GeneratorState::Completed);
        let mut yielded = GeneratorRecord::new();
        yielded.next(sent).expect("start");
        yielded.yield_value(sent).expect("yield");
        assert_eq!(
            yielded.throw(sent).expect("throw"),
            GeneratorAction::Raise(sent)
        );
        assert_eq!(yielded.state, GeneratorState::Executing);
    }

    #[test]
    fn yield_star_delegates_lazily_and_closes_on_return() {
        let mut realm = make_realm();
        let src = r#"
            var log = [];
            var inner = {
              i: 0,
              next: function() {
                log.push("next");
                return { value: ++this.i, done: false };
              },
              return: function(v) {
                log.push("return:" + v);
                return { value: v, done: true };
              }
            };
            inner[Symbol.iterator] = function() { return inner; };
            function* g() { yield* inner; }
            var it = g();
            var a = it.next();
            var b = it.next();
            var c = it.return(9);
            var d = it.next();
            [a.value, b.value, c.value, c.done, d.done, log.join("|")].join(",");
        "#;
        assert_eq!(
            eval_js(&mut realm, src).expect("lazy yield*"),
            "1,2,9,true,true,next|next|return:9"
        );
        let missing_throw = r#"
            function* g() {
              try {
                var iter = {
                  next: function() { return { value: 1, done: false }; }
                };
                iter[Symbol.iterator] = function() { return iter; };
                yield* iter;
              } catch (e) { return e.name; }
            }
            var it = g();
            it.next();
            var r = it.throw(new Error("x"));
            r.value + "," + r.done;
        "#;
        assert_eq!(
            eval_js(&mut realm, missing_throw).expect("yield* throw"),
            "TypeError,true"
        );
    }

    #[test]
    fn async_generator_records_match_suspension_transitions() {
        let sent = Value::from_i32(9);
        let mut record = AsyncGeneratorRecord::new();
        assert_eq!(record.state, AsyncGeneratorState::SuspendedStart);
        assert_eq!(record.next(sent).expect("start"), GeneratorAction::Run);
        assert_eq!(record.yield_value(sent).expect("yield"), sent);
        assert_eq!(record.state, AsyncGeneratorState::SuspendedYield);
        assert_eq!(
            record.r#return(sent).expect("return"),
            GeneratorAction::Done(sent)
        );
        assert!(record.is_done());
        let mut throwing = AsyncGeneratorRecord {
            state: AsyncGeneratorState::SuspendedStart,
            saved: Vec::new(),
            awaiting: Some(sent),
        };
        assert_eq!(
            throwing.throw(sent).expect("throw"),
            GeneratorAction::Raise(sent)
        );
        assert_eq!(throwing.state, AsyncGeneratorState::Completed);
        let mut yielding = AsyncGeneratorRecord::new();
        yielding.next(sent).expect("start");
        yielding.yield_value(sent).expect("yield");
        assert_eq!(
            yielding.next(Value::UNDEFINED).expect("resume"),
            GeneratorAction::Run
        );
        assert_eq!(yielding.complete(sent), GeneratorAction::Done(sent));
    }
}
