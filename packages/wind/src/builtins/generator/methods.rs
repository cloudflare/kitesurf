// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The bodies of the `Iterator` methods, in JavaScript. This is most of the engine's own script
//! and few pages use it, so it is compiled when one of the methods is first called.

/// Takes the `shared` values of the iterator prelude and returns the methods by name.
pub(super) const ITERATOR_METHODS: &str = r#"(function(
  proto, isObject, isCallable, reflectApply, method, slotGet, slotSet, create, proposals
) {
  "use strict";
  var methods = create(null);
  var originalReflectGetProto = null;
  function implement(name, fn) { methods[name] = fn; }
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
  var helperProto = create(proto);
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
    var obj = create(helperProto);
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
  var wrapProto = create(proto);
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
  implement("from", function(value) {
    var rec = getIteratorFlattenable(value, true);
    if (inheritsIterator(rec.iterator)) { return rec.iterator; }
    var wrapper = create(wrapProto);
    slotSet(wrapper, 1, rec);
    return wrapper;
  });
  function applyOrClose(record, fn) { try { return fn(); } catch (e) { closeAbrupt(record); throw e; } }
  implement("map", function(mapper) {
    requireObject(this); invalidCallback(this, mapper);
    var record = getIteratorDirect(this); var counter = 0;
    return makeHelper(function() {
      var r = stepRecord(record);
      if (r.done) { return {value: undefined, done: true}; }
      var mapped = applyOrClose(record, function() { return callMethod(mapper, undefined, [r.value, counter]); });
      counter = counter + 1;
      return {value: mapped, done: false};
    }, function() { closeRecord(record); });
  });
  implement("filter", function(predicate) {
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
  });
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
  implement("take", function(limit) {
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
  });
  implement("drop", function(limit) {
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
  });
  implement("flatMap", function(mapper) {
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
  });
  implement("reduce", function(callback, initial) {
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
  });
  implement("toArray", function() {
    requireObject(this);
    var record = getIteratorDirect(this); var values = [];
    while (true) {
      var r = stepRecord(record);
      if (r.done) { return values; }
      values.push(r.value);
    }
  });
  implement("forEach", function(callback) {
    requireObject(this); invalidCallback(this, callback);
    var record = getIteratorDirect(this); var index = 0;
    while (true) {
      var r = stepRecord(record);
      if (r.done) { return undefined; }
      applyOrClose(record, function() { callMethod(callback, undefined, [r.value, index]); });
      index = index + 1;
    }
  });
  implement("some", function(predicate) {
    requireObject(this); invalidCallback(this, predicate);
    var record = getIteratorDirect(this); var index = 0;
    while (true) {
      var r = stepRecord(record);
      if (r.done) { return false; }
      var found = applyOrClose(record, function() { return callMethod(predicate, undefined, [r.value, index]); });
      index = index + 1;
      if (found) { closeRecord(record); return true; }
    }
  });
  implement("every", function(predicate) {
    requireObject(this); invalidCallback(this, predicate);
    var record = getIteratorDirect(this); var index = 0;
    while (true) {
      var r = stepRecord(record);
      if (r.done) { return true; }
      var keep = applyOrClose(record, function() { return callMethod(predicate, undefined, [r.value, index]); });
      index = index + 1;
      if (!keep) { closeRecord(record); return false; }
    }
  });
  implement("find", function(predicate) {
    requireObject(this); invalidCallback(this, predicate);
    var record = getIteratorDirect(this); var index = 0;
    while (true) {
      var r = stepRecord(record);
      if (r.done) { return undefined; }
      var found = applyOrClose(record, function() { return callMethod(predicate, undefined, [r.value, index]); });
      if (found) { var value = r.value; closeRecord(record); return value; }
      index = index + 1;
    }
  });
  implement("includes", function(search, skippedElements) {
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
  });
  implement("join", function(separator) {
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
  });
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
  if (proposals) {
    implement("chunks", function(chunkSize) {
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
    });
    implement("windows", function(windowSize, undersized) {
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
    });
  }
  function closeThrowIterator(iteratorObj) {
    try {
      var ret = iteratorObj["return"];
      if (ret !== undefined && ret !== null && typeof ret === "function") {
        reflectApply(ret, iteratorObj, []);
      }
    } catch (e) {}
  }
  function closeReturnIterator(iteratorObj) {
    var ret = iteratorObj["return"];
    if (ret === undefined || ret === null) { return; }
    if (typeof ret !== "function") { throw new TypeError("iterator return is not callable"); }
    var result = reflectApply(ret, iteratorObj, []);
    if (!isObject(result)) { throw new TypeError("iterator return result is not an object"); }
  }
  function closeAllReturn(list) {
    var firstError; var hasError = false;
    for (var i = list.length - 1; i >= 0; i--) {
      if (!hasError) {
        try { closeReturnIterator(list[i].iterator); }
        catch (e) { firstError = e; hasError = true; }
      } else {
        closeThrowIterator(list[i].iterator);
      }
    }
    if (hasError) { throw firstError; }
  }
  function closeAllThrow(list, error) {
    for (var i = list.length - 1; i >= 0; i--) {
      closeThrowIterator(list[i].iterator);
    }
    throw error;
  }
  function removeRecord(list, record) {
    for (var i = 0; i < list.length; i++) {
      if (list[i] === record) { list.splice(i, 1); return; }
    }
  }
  function iteratorStepValue(record) {
    if (record.done) { return {done: true, value: undefined}; }
    var fn = record.next;
    if (typeof fn !== "function") { throw new TypeError("iterator next is not callable"); }
    var result = reflectApply(fn, record.iterator, []);
    if (!isObject(result)) { throw new TypeError("iterator result is not an object"); }
    if (result["done"]) { record.done = true; return {done: true, value: undefined}; }
    return {done: false, value: result["value"]};
  }
  function iteratorStepDone(record) {
    if (record.done) { return true; }
    var fn = record.next;
    if (typeof fn !== "function") { throw new TypeError("iterator next is not callable"); }
    var result = reflectApply(fn, record.iterator, []);
    if (!isObject(result)) { throw new TypeError("iterator result is not an object"); }
    if (result["done"]) { record.done = true; return true; }
    return false;
  }
  function getIteratorSync(obj) {
    var method2 = obj[Symbol.iterator];
    if (method2 === undefined || method2 === null) { throw new TypeError("value is not iterable"); }
    if (typeof method2 !== "function") { throw new TypeError("iterator method is not callable"); }
    var iterator = reflectApply(method2, obj, []);
    if (!isObject(iterator)) { throw new TypeError("iterator is not an object"); }
    return getIteratorDirect(iterator);
  }
  implement("concat", function() {
    var iterables = [];
    for (var i = 0; i < arguments.length; i++) {
      var item = arguments[i];
      if (!isObject(item)) { throw new TypeError("Iterator.concat argument is not an object"); }
      var m = item[Symbol.iterator];
      if (m === undefined || m === null) { throw new TypeError("Iterator.concat argument is not iterable"); }
      if (typeof m !== "function") { throw new TypeError("iterator method is not callable"); }
      iterables.push({item: item, method: m});
    }
    var index = 0;
    var current = null;
    return makeHelper(function() {
      while (true) {
        if (current === null) {
          if (index >= iterables.length) { return {value: undefined, done: true}; }
          var entry = iterables[index];
          index = index + 1;
          var iter = reflectApply(entry.method, entry.item, []);
          if (!isObject(iter)) { throw new TypeError("iterator is not an object"); }
          current = getIteratorDirect(iter);
        }
        var r = stepRecord(current, true);
        if (r.done) { current = null; continue; }
        return {value: r.value, done: false};
      }
    }, function() {
      if (current !== null) {
        var rec = current;
        current = null;
        closeRecord(rec);
      }
    });
  });
  function getOptionsObject(options) {
    if (options === undefined) { return create(null); }
    if (!isObject(options)) { throw new TypeError("options is not an object"); }
    return options;
  }
  function makeZipIterator(iterables, options, keyed) {
    if (!isObject(iterables)) { throw new TypeError("iterables is not an object"); }
    var opts = getOptionsObject(options);
    var mode = opts["mode"];
    if (mode === undefined) { mode = "shortest"; }
    if (mode !== "shortest" && mode !== "longest" && mode !== "strict") {
      throw new TypeError("invalid mode");
    }
    var paddingOption = undefined;
    if (mode === "longest") {
      paddingOption = opts["padding"];
      if (paddingOption !== undefined && !isObject(paddingOption)) {
        throw new TypeError("padding is not an object");
      }
    }
    var iters = [];
    var keys = [];
    var openIters = [];
    if (keyed) {
      var allKeys = Reflect.ownKeys(iterables);
      for (var ki = 0; ki < allKeys.length; ki++) {
        var key = allKeys[ki];
        var desc;
        try { desc = Object.getOwnPropertyDescriptor(iterables, key); }
        catch (err) { closeAllThrow(openIters, err); }
        if (desc !== undefined && desc.enumerable) {
          var value;
          try { value = iterables[key]; }
          catch (err) { closeAllThrow(openIters, err); }
          if (value !== undefined) {
            var iter;
            try { iter = getIteratorFlattenable(value, false); }
            catch (err) { closeAllThrow(openIters, err); }
            keys.push(key);
            iters.push(iter);
            openIters.push(iter);
          }
        }
      }
    } else {
      var inputIter = getIteratorSync(iterables);
      while (true) {
        var nextResult;
        try { nextResult = iteratorStepValue(inputIter); }
        catch (err) { closeAllThrow(openIters, err); }
        if (nextResult.done) { break; }
        var iter2;
        try { iter2 = getIteratorFlattenable(nextResult.value, false); }
        catch (err) {
          var toClose = [inputIter].concat(openIters);
          closeAllThrow(toClose, err);
        }
        iters.push(iter2);
        openIters.push(iter2);
      }
    }
    var iterCount = iters.length;
    var padding = [];
    if (mode === "longest") {
      if (keyed) {
        if (paddingOption === undefined) {
          for (var pi = 0; pi < iterCount; pi++) { padding.push(undefined); }
        } else {
          for (var pk = 0; pk < iterCount; pk++) {
            var pv;
            try { pv = paddingOption[keys[pk]]; }
            catch (err) { closeAllThrow(openIters, err); }
            padding.push(pv);
          }
        }
      } else if (paddingOption === undefined) {
        for (var pj = 0; pj < iterCount; pj++) { padding.push(undefined); }
      } else {
        var paddingIter;
        try { paddingIter = getIteratorSync(paddingOption); }
        catch (err) { closeAllThrow(openIters, err); }
        var usingIterator = true;
        for (var pn = 0; pn < iterCount; pn++) {
          if (usingIterator) {
            var step;
            try { step = iteratorStepValue(paddingIter); }
            catch (err) { closeAllThrow(openIters, err); }
            if (step.done) { usingIterator = false; padding.push(undefined); }
            else { padding.push(step.value); }
          } else {
            padding.push(undefined);
          }
        }
        if (usingIterator) {
          try { closeReturnIterator(paddingIter.iterator); }
          catch (err) { closeAllThrow(openIters, err); }
        }
      }
    }
    function finishResults(results) {
      if (!keyed) {
        if (typeof Proxy !== "function") { return results; }
        var target = [];
        for (var ti = 0; ti < results.length; ti++) { target.push(results[ti]); }
        var virtualLength = null;
        return new Proxy(target, {
          get: function(t, k) {
            if (k === "length" && virtualLength !== null) { return virtualLength; }
            return t[k];
          },
          set: function(t, k, v) {
            if (k === "length" && typeof v === "number" && v > 100000) {
              virtualLength = v;
              return true;
            }
            if (k === "length") { virtualLength = null; }
            if (typeof k === "string" && k.length > 0 && k === String(Number(k))) {
              t[Number(k)] = v;
            } else {
              t[k] = v;
            }
            return true;
          },
          getOwnPropertyDescriptor: function(t, k) {
            var d = Object.getOwnPropertyDescriptor(t, k);
            if (k === "length" && virtualLength !== null && d !== undefined) { d.value = virtualLength; }
            return d;
          }
        });
      }
      var obj = create(null);
      for (var ri = 0; ri < iterCount; ri++) { obj[keys[ri]] = results[ri]; }
      return obj;
    }
    function stepZip() {
      if (openIters.length === 0) { return {value: undefined, done: true}; }
      var results = [];
      for (var i = 0; i < iterCount; i++) {
        var iter = iters[i];
        if (iter === null) {
          results.push(padding[i]);
          continue;
        }
        var res;
        try { res = iteratorStepValue(iter); }
        catch (err) {
          removeRecord(openIters, iter);
          closeAllThrow(openIters, err);
        }
        if (res.done) {
          removeRecord(openIters, iter);
          if (mode === "longest") {
            iters[i] = null;
            results.push(padding[i]);
          } else if (mode === "shortest") {
            closeAllReturn(openIters);
            return {value: undefined, done: true};
          } else {
            if (i !== 0) {
              closeAllThrow(openIters, new TypeError("iterators have different lengths"));
            }
            for (var k = 1; k < iterCount; k++) {
              var kIter = iters[k];
              if (kIter === null) { continue; }
              var doneFlag;
              try { doneFlag = iteratorStepDone(kIter); }
              catch (err) {
                removeRecord(openIters, kIter);
                closeAllThrow(openIters, err);
              }
              if (doneFlag) {
                removeRecord(openIters, kIter);
              } else {
                closeAllThrow(openIters, new TypeError("iterators have different lengths"));
              }
            }
            return {value: undefined, done: true};
          }
        } else {
          results.push(res.value);
        }
      }
      if (openIters.length === 0) { return {value: undefined, done: true}; }
      return {value: finishResults(results), done: false};
    }
    return makeHelper(stepZip, function() {
      if (openIters.length > 0) {
        var list = openIters;
        openIters = [];
        closeAllReturn(list);
      }
    });
  }
  implement("zip", function(iterables, options) {
    return makeZipIterator(iterables, options, false);
  });
  implement("zipKeyed", function(iterables, options) {
    return makeZipIterator(iterables, options, true);
  });
  return methods;
})"#;
