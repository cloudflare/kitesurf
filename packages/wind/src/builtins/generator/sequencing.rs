// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! JS prelude for `Iterator.concat`, `Iterator.zip`, and `Iterator.zipKeyed`.

pub(super) const ITERATOR_PRELUDE_SEQUENCING: &str = r#"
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
  method(Iterator, "concat", function() {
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
  }, 0);
  function getOptionsObject(options) {
    if (options === undefined) { return Object.create(null); }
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
      var obj = Object.create(null);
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
  method(Iterator, "zip", function(iterables, options) {
    return makeZipIterator(iterables, options, false);
  }, 1);
  method(Iterator, "zipKeyed", function(iterables, options) {
    return makeZipIterator(iterables, options, true);
  }, 1);
  return [Iterator, proto, generatorProto, asyncGenProto, asyncFromSyncProto, AsyncGeneratorFunction, wrapAsyncGen, tryCall, tryGet, meta, asyncReturnSentinel, createAsyncFromSyncIterator];
})()"#;
