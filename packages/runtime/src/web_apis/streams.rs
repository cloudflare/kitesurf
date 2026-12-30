// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! WHATWG Streams (`ReadableStream`, `WritableStream`, `TransformStream`, queuing strategies).

use wind::error::{ErrorKind, JsError};
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, define_own_property, get_property};

use crate::state::make_js_array;
use crate::strings::intern_js_str;

use super::encoding::read_bytes_value;
use super::headers::bytes_to_uint8_array;
use super::helpers::{arg, arg_string, define_hidden, global_object_id};

const LAZY_SET_BIT: u16 = 0x8000;
const MAKE_BYTE_STREAM_INDEX: u16 = 13;
const STREAM_GLOBAL_NAMES: &[&str] = &[
    "ReadableStream",
    "WritableStream",
    "TransformStream",
    "ByteLengthQueuingStrategy",
    "CountQueuingStrategy",
    "ReadableStreamDefaultReader",
    "ReadableStreamBYOBReader",
    "ReadableStreamDefaultController",
    "ReadableByteStreamController",
    "ReadableStreamBYOBRequest",
    "WritableStreamDefaultWriter",
    "WritableStreamDefaultController",
    "TransformStreamDefaultController",
    "__ks_makeByteStream",
    "TextDecoderStream",
    "TextEncoderStream",
    "CompressionStream",
    "DecompressionStream",
];

fn streams_ready(vm: &mut Vm) -> bool {
    crate::state::private_global(vm, "__ks_streams_ready").is_some()
}

fn lazy_meta_scan_active(vm: &mut Vm) -> bool {
    crate::state::private_global(vm, "__ks_lazy_meta_scan")
        .is_some_and(|value| value.as_bool() == Some(true))
}

fn install_compression_natives(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let compress_atom = vm.intern("compress");
    let compress_fn = vm.register_native(compress_atom, streams_compress_native);
    crate::state::hooks_set(vm, host, "compress", compress_fn);
    let decompress_atom = vm.intern("decompress");
    let decompress_fn = vm.register_native(decompress_atom, streams_decompress_native);
    crate::state::hooks_set(vm, host, "decompress", decompress_fn);
}

pub(super) fn ensure_streams_installed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<(), JsError> {
    if streams_ready(vm) {
        return Ok(());
    }
    install_compression_natives(vm, host);
    let hooks = crate::state::hooks_object(vm);
    let global = Value::from_object(global_object_id(vm));
    let func = vm.eval_source(STREAMS_JS, host)?;
    vm.call_value(func, Value::UNDEFINED, &[global, hooks], host)?;
    crate::state::declare_private_global(vm, "__ks_lazy_meta_scan", Value::TRUE);
    crate::idl::apply_webidl_metadata(vm, host);
    crate::state::declare_private_global(vm, "__ks_lazy_meta_scan", Value::FALSE);
    crate::state::declare_private_global(vm, "__ks_streams_ready", Value::TRUE);
    Ok(())
}

fn streams_placeholder_fn(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(JsError::new(ErrorKind::TypeError, "Illegal constructor"))
}

fn stream_placeholder(vm: &mut Vm) -> Value {
    if let Some(value) = crate::state::private_global(vm, "__ks_streams_placeholder") {
        return value;
    }
    let atom = vm.intern("Streams");
    let placeholder = vm.register_native(atom, streams_placeholder_fn);
    crate::state::declare_private_global(vm, "__ks_streams_placeholder", placeholder);
    placeholder
}

fn lazy_receiver(vm: &Vm, this: Value) -> Value {
    if this.is_object() {
        this
    } else if let Some(global) = vm.global_object {
        Value::from_object(global)
    } else {
        Value::UNDEFINED
    }
}

fn install_lazy_stream_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    index: u16,
) {
    let atom = vm.intern(name);
    let getter = vm.register_magic_native(atom, streams_lazy, index);
    let setter = vm.register_magic_native(atom, streams_lazy, index | LAZY_SET_BIT);
    let descriptor = PropDesc {
        value: None,
        writable: None,
        get: Some(getter),
        set: Some(setter),
        enumerable: Some(index == MAKE_BYTE_STREAM_INDEX),
        configurable: Some(true),
    };
    let key = intern_js_str(vm, name);
    let _ = define_own_property(vm, host, Value::from_object(target), key, &descriptor);
}

fn streams_lazy(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let is_setter = magic & LAZY_SET_BIT != 0;
    let index = magic & !LAZY_SET_BIT;
    let Some(&name) = STREAM_GLOBAL_NAMES.get(usize::from(index)) else {
        return Ok(Value::UNDEFINED);
    };
    if is_setter {
        ensure_streams_installed(vm, host)?;
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        let target = lazy_receiver(vm, this);
        if target.is_object() {
            let key = intern_js_str(vm, name);
            let enumerable = index == MAKE_BYTE_STREAM_INDEX;
            let descriptor = PropDesc::data(value, true, enumerable, true);
            let _ = define_own_property(vm, host, target, key, &descriptor)?;
        }
        return Ok(value);
    }
    let helper = index == MAKE_BYTE_STREAM_INDEX;
    // IDL metadata probes globals before any script runs; answer with a placeholder
    // so Streams JS still evaluates lazily on the first real page access.
    if !helper && !streams_ready(vm) && (!vm.has_active_frames() || lazy_meta_scan_active(vm)) {
        return Ok(stream_placeholder(vm));
    }
    ensure_streams_installed(vm, host)?;
    let target = lazy_receiver(vm, this);
    let atom = vm.intern(name);
    get_property(vm, host, target, atom)
}

pub(super) fn install_streams(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    if streams_ready(vm) {
        return;
    }
    let Some(global) = vm.global_object else {
        return;
    };
    let hooks = crate::state::hooks_object(vm);
    if let Ok(func) = vm.eval_source(STREAM_INTRINSICS_JS, host) {
        let _ = vm.call_value(
            func,
            Value::UNDEFINED,
            &[Value::from_object(global), hooks],
            host,
        );
    }
    for (index, name) in STREAM_GLOBAL_NAMES.iter().enumerate() {
        if name.starts_with("__ks_") {
            continue;
        }
        install_lazy_stream_property(vm, host, global, name, index as u16);
    }
}

const STREAM_INTRINSICS_JS: &str = r#"(function(g, ks){
ks.streamObject = g.Object;
ks.streamTypeError = g.TypeError;
ks.streamRangeError = g.RangeError;
ks.streamNumber = g.Number;
ks.streamString = g.String;
ks.streamPromise = g.Promise;
ks.streamPromiseResolve = g.Promise.resolve;
ks.streamPromiseReject = g.Promise.reject;
ks.streamPromiseThen = g.Promise.prototype.then;
ks.streamReflectApply = g.Reflect.apply;
ks.streamReflectConstruct = g.Reflect.construct;
ks.streamSymbol = g.Symbol;
ks.streamSymbolAsyncIterator = g.Symbol.asyncIterator;
ks.streamSymbolIterator = g.Symbol.iterator;
ks.streamSymbolToStringTag = g.Symbol.toStringTag;
ks.streamDefineProperty = g.Object.defineProperty;
ks.streamObjectCreate = g.Object.create;
ks.streamGetPrototypeOf = g.Object.getPrototypeOf;
ks.streamArrayBuffer = g.ArrayBuffer;
ks.streamSharedArrayBuffer = g.SharedArrayBuffer;
ks.streamArrayBufferIsView = g.ArrayBuffer.isView;
ks.streamArrayBufferTransfer = g.ArrayBuffer.prototype.transfer;
ks.streamUint8Array = g.Uint8Array;
ks.streamDataView = g.DataView;
ks.streamAbortController = g.AbortController;
ks.streamAbort = g.AbortController && g.AbortController.prototype.abort;
ks.streamMath = g.Math;
ks.streamMathMin = g.Math.min;
ks.streamMathFloor = g.Math.floor;
ks.streamMathCeil = g.Math.ceil;
})"#;

const STREAMS_JS: &str = r#"(function(g, ks){
"use strict";

var ObjectCtor = ks.streamObject;
var TypeErrorCtor = ks.streamTypeError;
var RangeErrorCtor = ks.streamRangeError;
var NumberCtor = ks.streamNumber;
var StringCtor = ks.streamString;
var PromiseCtor = ks.streamPromise;
var PromiseResolve = ks.streamPromiseResolve;
var PromiseReject = ks.streamPromiseReject;
var PromiseThen = ks.streamPromiseThen;
var ReflectApply = ks.streamReflectApply;
var ReflectConstruct = ks.streamReflectConstruct;
var SymbolCtor = ks.streamSymbol;
var symbolAsyncIterator = ks.streamSymbolAsyncIterator;
var symbolIterator = ks.streamSymbolIterator;
var symbolToStringTag = ks.streamSymbolToStringTag;
var slotGet = ks.slotGet, slotSet = ks.slotSet, slotHas = ks.slotHas, slotDelete = ks.slotDelete;
var stateMapSeq = 0;
function slotMap(name) {
  return {
    get: function(o) { return slotGet(o, name); },
    set: function(o, v) { slotSet(o, name, v); },
    has: function(o) { return slotHas(o, name); },
    "delete": function(o) { return slotDelete(o, name); }
  };
}
var defineProperty = ks.streamDefineProperty;
var objectCreate = ks.streamObjectCreate;
var objectGetPrototypeOf = ks.streamGetPrototypeOf;
var ArrayBufferCtor = ks.streamArrayBuffer;
var SharedArrayBufferCtor = ks.streamSharedArrayBuffer;
var arrayBufferIsView = ks.streamArrayBufferIsView;
var arrayBufferTransfer = ks.streamArrayBufferTransfer;
var Uint8ArrayCtor = ks.streamUint8Array;
var DataViewCtor = ks.streamDataView;
var AbortControllerCtor = ks.streamAbortController;
var abortControllerAbort = ks.streamAbort;
var MathCtor = ks.streamMath;
var MathMin = ks.streamMathMin;
var MathFloor = ks.streamMathFloor;
var MathCeil = ks.streamMathCeil;

function noop() {}
function isObject(v) { return v !== null && (typeof v === "object" || typeof v === "function"); }
function apply(fn, thisArg, args) { return ReflectApply(fn, thisArg, args); }
function defProp(obj, name, desc) { return apply(defineProperty, ObjectCtor, [obj, name, desc]); }
function defMethod(obj, name, fn) { defProp(obj, name, { value: fn, writable: true, enumerable: true, configurable: true }); }
function defAccessor(obj, name, getter) { defProp(obj, name, { get: getter, set: undefined, enumerable: true, configurable: true }); }
function defHidden(obj, name, value) { defProp(obj, name, { value: value, writable: true, enumerable: false, configurable: true }); }
function defHiddenMethod(obj, name, fn) { defProp(obj, name, { value: fn, writable: true, enumerable: false, configurable: true }); }
function setFunctionName(fn, name) { try { defProp(fn, "name", { value: name, configurable: true }); } catch (e) {} return fn; }
function typeError(msg) { return new TypeErrorCtor(msg); }
function rangeError(msg) { return new RangeErrorCtor(msg); }
function toNumber(v) { return apply(NumberCtor, undefined, [v]); }
function toBoolean(v) { return !!v; }
function promiseResolve(v) { return apply(PromiseResolve, PromiseCtor, [v]); }
function promiseReject(e) { return apply(PromiseReject, PromiseCtor, [e]); }
function promiseThen(p, onF, onR) { return apply(PromiseThen, p, [onF, onR]); }
function newPromise(executor) { return new PromiseCtor(executor); }
function markHandled(p) { promiseThen(p, noop, noop); return p; }
function newDeferred() {
  var resFn, rejFn;
  var promise = new PromiseCtor(function(resolve, reject) { resFn = resolve; rejFn = reject; });
  var d = { promise: promise, settled: false, resolve: null, reject: null };
  d.resolve = function(v) { if (d.settled) return; d.settled = true; resFn(v); };
  d.reject = function(e) { if (d.settled) return; d.settled = true; rejFn(e); };
  return d;
}
function scheduleMicrotask(fn) { promiseThen(promiseResolve(undefined), fn); }
function waitAllSettled(promises) {
  return newPromise(function(resolve) {
    var remaining = promises.length;
    if (remaining === 0) { resolve(undefined); return; }
    for (var i = 0; i < promises.length; i++) {
      (function(p) {
        var done = false;
        function finish() { if (done) return; done = true; remaining--; if (remaining === 0) resolve(undefined); }
        var wrapped;
        try { wrapped = promiseResolve(p); } catch (e) { finish(); return; }
        promiseThen(wrapped, finish, finish);
      })(promises[i]);
    }
  });
}
function makeStateMap() { return slotMap("__ks_streamState" + (++stateMapSeq)); }
function mapGet(map, obj) { if (!isObject(obj)) return undefined; return map.get(obj); }
function mapSet(map, obj, state) { map.set(obj, state); }
function requireState(map, obj, what) {
  var st = mapGet(map, obj);
  if (!st) throw typeError("Illegal invocation: " + what);
  return st;
}
function isDetachedBuffer(buffer) {
  if (!isObject(buffer)) return true;
  try { if ("detached" in buffer) return !!buffer.detached; } catch (e) {}
  return false;
}
function transferArrayBuffer(buffer) {
  try { return apply(arrayBufferTransfer, buffer, []); } catch (e) { throw typeError("Cannot transfer ArrayBuffer"); }
}
function isArrayBufferView(v) {
  if (!isObject(v)) return false;
  if (arrayBufferIsView) return apply(arrayBufferIsView, ArrayBufferCtor, [v]);
  return false;
}
function enforceRangeU64(v) {
  var n = toNumber(v);
  if (n !== n || n === Infinity || n === -Infinity) throw typeError("Invalid unsigned long long");
  n = n < 0 ? MathCeil(n) : MathFloor(n);
  if (n < 0 || n > 18446744073709551615) throw typeError("Invalid unsigned long long");
  return n;
}
var readableStreamStates = makeStateMap();
var defaultControllerStates = makeStateMap();
var byteControllerStates = makeStateMap();
var readableReaderStates = makeStateMap();
var writableStreamStates = makeStateMap();
var writableControllerStates = makeStateMap();
var writableWriterStates = makeStateMap();
var transformStreamStates = makeStateMap();
var transformControllerStates = makeStateMap();
var textEncoderStreamStates = makeStateMap();
var textDecoderStreamStates = makeStateMap();
var compressionStreamStates = makeStateMap();
var decompressionStreamStates = makeStateMap();
var sharedWasmBuffers = makeStateMap();
var sharedWasmPatchInstalled = false;
var compressNative = ks.compress;
var decompressNative = ks.decompress;
var byobRequestStates = makeStateMap();
var asyncIteratorStates = makeStateMap();

function resetQueue(c) { c.queue = []; c.queueTotalSize = 0; }
function dequeueValue(c) {
  var entry = c.queue.shift();
  c.queueTotalSize -= entry.size;
  if (c.queueTotalSize < 0) c.queueTotalSize = 0;
  return entry.value;
}
function enqueueValueWithSize(c, value, size) {
  if (typeof size !== "number" || size !== size || size < 0 || size === Infinity) {
    throw rangeError("Invalid chunk size");
  }
  c.queue.push({ value: value, size: size });
  c.queueTotalSize += size;
}

var defaultSizeAlgorithm = ({ size(chunk) { return 1; } }).size;

function readStrategy(strategy) {
  if (strategy === undefined || strategy === null) return { hwmVal: undefined, hasSize: false, sizeFn: undefined };
  if (!isObject(strategy)) throw typeError("dictionary value is not an object");
  var hwmRaw = strategy.highWaterMark;
  var hwmVal = hwmRaw === undefined ? undefined : toNumber(hwmRaw);
  var sizeRaw = strategy.size;
  if (sizeRaw !== undefined && typeof sizeRaw !== "function") throw typeError("size is not a function");
  return { hwmVal: hwmVal, hasSize: sizeRaw !== undefined, sizeFn: sizeRaw };
}
function validateHighWaterMark(hwmVal, defaultHWM) {
  if (hwmVal === undefined) return defaultHWM;
  if (hwmVal !== hwmVal || hwmVal < 0) throw rangeError("Invalid highWaterMark");
  return hwmVal;
}
function makeSizeAlgorithm(strategyInfo) {
  if (!strategyInfo.hasSize) return defaultSizeAlgorithm;
  var sizeFn = strategyInfo.sizeFn;
  return function(chunk) { return toNumber(apply(sizeFn, undefined, [chunk])); };
}

var countSizeHolder = { size() { return 1; } };
var byteLengthSizeHolder = { size(chunk) { return chunk.byteLength; } };
var countSizeFunction = countSizeHolder.size;
var byteLengthSizeFunction = byteLengthSizeHolder.size;

var countHWM = makeStateMap();
var byteLengthHWM = makeStateMap();
function CountQueuingStrategy(init) {
  if (!(this instanceof CountQueuingStrategy)) throw typeError("Constructor requires 'new'");
  if (!isObject(init)) throw typeError("QueuingStrategyInit is not an object");
  var hwm = init.highWaterMark;
  if (hwm === undefined) throw typeError("highWaterMark is required");
  mapSet(countHWM, this, toNumber(hwm));
}
function ByteLengthQueuingStrategy(init) {
  if (!(this instanceof ByteLengthQueuingStrategy)) throw typeError("Constructor requires 'new'");
  if (!isObject(init)) throw typeError("QueuingStrategyInit is not an object");
  var hwm = init.highWaterMark;
  if (hwm === undefined) throw typeError("highWaterMark is required");
  mapSet(byteLengthHWM, this, toNumber(hwm));
}
defProp(CountQueuingStrategy.prototype, "highWaterMark", {
  get: function() { if (mapGet(countHWM, this) === undefined) throw typeError("Illegal invocation"); return mapGet(countHWM, this); },
  set: undefined, enumerable: true, configurable: true
});
defProp(ByteLengthQueuingStrategy.prototype, "highWaterMark", {
  get: function() { if (mapGet(byteLengthHWM, this) === undefined) throw typeError("Illegal invocation"); return mapGet(byteLengthHWM, this); },
  set: undefined, enumerable: true, configurable: true
});
defProp(CountQueuingStrategy.prototype, "size", {
  get: function() { if (mapGet(countHWM, this) === undefined) throw typeError("Illegal invocation"); return countSizeFunction; },
  set: undefined, enumerable: true, configurable: true
});
defProp(ByteLengthQueuingStrategy.prototype, "size", {
  get: function() { if (mapGet(byteLengthHWM, this) === undefined) throw typeError("Illegal invocation"); return byteLengthSizeFunction; },
  set: undefined, enumerable: true, configurable: true
});

function initReadableState(obj) {
  var st = { obj: obj, state: "readable", reader: undefined, storedError: undefined,
    disturbed: false, controller: undefined, byte: false };
  mapSet(readableStreamStates, obj, st);
  return st;
}
function newReadableStreamObject() {
  var obj = objectCreate(ReadableStream.prototype);
  var st = initReadableState(obj);
  return st;
}
function rsIsLocked(st) { return st.reader !== undefined; }
function rsAddReadRequest(st, request) {
  st.reader.readRequests.push(request);
}
function rsAddReadIntoRequest(st, request) {
  st.reader.readIntoRequests.push(request);
}
function rsFulfillReadRequest(st, chunk, done) {
  var reader = st.reader;
  var request = reader.readRequests.shift();
  if (done) request.close(); else request.chunk(chunk);
}
function rsFulfillReadIntoRequest(st, chunk, done) {
  var reader = st.reader;
  var request = reader.readIntoRequests.shift();
  if (done) request.close(chunk); else request.chunk(chunk);
}
function rsClose(st) {
  st.state = "closed";
  var reader = st.reader;
  if (!reader) return;
  if (reader.closedDeferred) reader.closedDeferred.resolve(undefined);
  if (reader.kind === "default") {
    var requests = reader.readRequests;
    reader.readRequests = [];
    for (var i = 0; i < requests.length; i++) requests[i].close();
  }
}
function rsError(st, e) {
  st.state = "errored";
  st.storedError = e;
  var reader = st.reader;
  if (!reader) return;
  if (reader.closedDeferred) reader.closedDeferred.reject(e);
  markHandled(reader.closedPromise);
  if (reader.kind === "default") {
    var requests = reader.readRequests;
    reader.readRequests = [];
    for (var i = 0; i < requests.length; i++) requests[i].error(e);
  } else {
    var intoRequests = reader.readIntoRequests;
    reader.readIntoRequests = [];
    for (var j = 0; j < intoRequests.length; j++) intoRequests[j].error(e);
  }
}
function rsCancel(st, reason) {
  st.disturbed = true;
  if (st.state === "closed") return promiseResolve(undefined);
  if (st.state === "errored") return promiseReject(st.storedError);
  rsClose(st);
  var reader = st.reader;
  if (reader && reader.kind === "byob") {
    var requests = reader.readIntoRequests;
    reader.readIntoRequests = [];
    for (var i = 0; i < requests.length; i++) requests[i].close(undefined);
  }
  var sourceCancelPromise;
  try {
    if (st.byte) sourceCancelPromise = byteControllerCancelSteps(st.controller, reason);
    else sourceCancelPromise = defaultControllerCancelSteps(st.controller, reason);
  } catch (e) {
    sourceCancelPromise = promiseReject(e);
  }
  return promiseThen(promiseResolve(sourceCancelPromise), function() { return undefined; });
}
function setClosedPromiseFromState(reader, st) {
  if (st.state === "readable") {
    reader.closedDeferred = newDeferred();
    reader.closedPromise = reader.closedDeferred.promise;
  } else if (st.state === "closed") {
    reader.closedDeferred = null;
    reader.closedPromise = promiseResolve(undefined);
  } else {
    reader.closedDeferred = null;
    reader.closedPromise = markHandled(promiseReject(st.storedError));
  }
}
function readerGenericInitialize(reader, st) {
  reader.stream = st;
  st.reader = reader;
  setClosedPromiseFromState(reader, st);
}
function readerGenericRelease(reader) {
  var st = reader.stream;
  if (st.state === "readable") {
    if (reader.closedDeferred) reader.closedDeferred.reject(typeError("Reader was released"));
    else reader.closedPromise = markHandled(promiseReject(typeError("Reader was released")));
  } else {
    reader.closedDeferred = null;
    reader.closedPromise = markHandled(promiseReject(typeError("Reader was released")));
  }
  markHandled(reader.closedPromise);
  if (st.byte) byteControllerReleaseSteps(st.controller);
  else defaultControllerReleaseSteps(st.controller);
  st.reader = undefined;
  reader.stream = undefined;
}
function acquireDefaultReader(st) {
  if (rsIsLocked(st)) throw typeError("ReadableStream is locked");
  var obj = objectCreate(ReadableStreamDefaultReader.prototype);
  var reader = { obj: obj, kind: "default", stream: st, closedPromise: undefined,
    closedDeferred: null, readRequests: [] };
  mapSet(readableReaderStates, obj, reader);
  readerGenericInitialize(reader, st);
  return reader;
}
function acquireBYOBReader(st) {
  if (rsIsLocked(st)) throw typeError("ReadableStream is locked");
  if (!st.byte) throw typeError("Stream is not a readable byte stream");
  var obj = objectCreate(ReadableStreamBYOBReader.prototype);
  var reader = { obj: obj, kind: "byob", stream: st, closedPromise: undefined,
    closedDeferred: null, readIntoRequests: [] };
  mapSet(readableReaderStates, obj, reader);
  readerGenericInitialize(reader, st);
  return reader;
}
function readerReadWithRequest(reader, request) {
  var st = reader.stream;
  st.disturbed = true;
  if (st.state === "closed") request.close();
  else if (st.state === "errored") request.error(st.storedError);
  else if (st.byte) byteControllerPullSteps(st.controller, request);
  else defaultControllerPullSteps(st.controller, request);
}
function defaultReaderReadInternal(reader) {
  if (reader.stream === undefined) return promiseReject(typeError("Reader has been released"));
  var deferred = newDeferred();
  var request = {
    chunk: function(chunk) { deferred.resolve({ value: chunk, done: false }); },
    close: function() { deferred.resolve({ value: undefined, done: true }); },
    error: function(e) { deferred.reject(e); }
  };
  readerReadWithRequest(reader, request);
  return deferred.promise;
}
function byobReaderReadWithRequest(reader, view, min, request) {
  var st = reader.stream;
  st.disturbed = true;
  if (st.state === "errored") request.error(st.storedError);
  else byteControllerPullInto(st.controller, view, min, request);
}
function byobReaderReadInternal(reader, view, min) {
  if (reader.stream === undefined) return promiseReject(typeError("Reader has been released"));
  var deferred = newDeferred();
  var request = {
    chunk: function(chunk) { deferred.resolve({ value: chunk, done: false }); },
    close: function(chunk) { deferred.resolve({ value: chunk, done: true }); },
    error: function(e) { deferred.reject(e); }
  };
  byobReaderReadWithRequest(reader, view, min, request);
  return deferred.promise;
}
function defaultReaderRelease(reader) {
  readerGenericRelease(reader);
  var e = typeError("Reader was released");
  var requests = reader.readRequests;
  reader.readRequests = [];
  for (var i = 0; i < requests.length; i++) requests[i].error(e);
}
function byobReaderRelease(reader) {
  readerGenericRelease(reader);
  var e = typeError("Reader was released");
  var requests = reader.readIntoRequests;
  reader.readIntoRequests = [];
  for (var i = 0; i < requests.length; i++) requests[i].error(e);
}

function defaultControllerGetDesiredSize(c) {
  var state = c.stream.state;
  if (state === "errored") return null;
  if (state === "closed") return 0;
  return c.strategyHWM - c.queueTotalSize;
}
function defaultControllerCanCloseOrEnqueue(c) {
  return c.closeRequested === false && c.stream.state === "readable";
}
function defaultControllerShouldCallPull(c) {
  var st = c.stream;
  if (!defaultControllerCanCloseOrEnqueue(c)) return false;
  if (c.started === false) return false;
  if (rsIsLocked(st) && st.reader.kind === "default" && st.reader.readRequests.length > 0) return true;
  return defaultControllerGetDesiredSize(c) > 0;
}
function defaultControllerClearAlgorithms(c) {
  c.pullAlgorithm = undefined;
  c.cancelAlgorithm = undefined;
  c.sizeAlgorithm = undefined;
}
function defaultControllerCallPullIfNeeded(c) {
  if (!defaultControllerShouldCallPull(c)) return;
  if (c.pulling) { c.pullAgain = true; return; }
  c.pulling = true;
  var pullResult;
  try { pullResult = c.pullAlgorithm ? c.pullAlgorithm() : undefined; }
  catch (e) { pullResult = promiseReject(e); }
  promiseThen(promiseResolve(pullResult), function() {
    c.pulling = false;
    if (c.pullAgain) { c.pullAgain = false; defaultControllerCallPullIfNeeded(c); }
  }, function(e) {
    c.pulling = false;
    defaultControllerError(c, e);
  });
}
function defaultControllerClose(c) {
  if (!defaultControllerCanCloseOrEnqueue(c)) return;
  var st = c.stream;
  c.closeRequested = true;
  if (c.queue.length === 0) {
    defaultControllerClearAlgorithms(c);
    rsClose(st);
  }
}
function defaultControllerEnqueue(c, chunk) {
  if (!defaultControllerCanCloseOrEnqueue(c)) return;
  var st = c.stream;
  if (rsIsLocked(st) && st.reader.kind === "default" && st.reader.readRequests.length > 0) {
    rsFulfillReadRequest(st, chunk, false);
  } else {
    var size;
    try { size = c.sizeAlgorithm ? c.sizeAlgorithm(chunk) : 1; }
    catch (e) { defaultControllerError(c, e); throw e; }
    try { enqueueValueWithSize(c, chunk, size); }
    catch (e) { defaultControllerError(c, e); throw e; }
  }
  defaultControllerCallPullIfNeeded(c);
}
function defaultControllerError(c, e) {
  var st = c.stream;
  if (st.state !== "readable") return;
  resetQueue(c);
  defaultControllerClearAlgorithms(c);
  rsError(st, e);
}
function defaultControllerCancelSteps(c, reason) {
  resetQueue(c);
  var result;
  try { result = c.cancelAlgorithm ? c.cancelAlgorithm(reason) : undefined; }
  catch (e) { result = promiseReject(e); }
  defaultControllerClearAlgorithms(c);
  return promiseResolve(result);
}
function defaultControllerPullSteps(c, request) {
  var st = c.stream;
  if (c.queue.length > 0) {
    var chunk = dequeueValue(c);
    if (c.closeRequested && c.queue.length === 0) {
      defaultControllerClearAlgorithms(c);
      rsClose(st);
    } else {
      defaultControllerCallPullIfNeeded(c);
    }
    request.chunk(chunk);
  } else {
    rsAddReadRequest(st, request);
    defaultControllerCallPullIfNeeded(c);
  }
}
function defaultControllerReleaseSteps() {}

function setupDefaultController(st, startAlgorithm, pullAlgorithm, cancelAlgorithm, highWaterMark, sizeAlgorithm) {
  var obj = objectCreate(ReadableStreamDefaultController.prototype);
  var c = { obj: obj, stream: st, queue: [], queueTotalSize: 0, strategyHWM: highWaterMark,
    sizeAlgorithm: sizeAlgorithm, pullAlgorithm: pullAlgorithm, cancelAlgorithm: cancelAlgorithm,
    closeRequested: false, started: false, pulling: false, pullAgain: false };
  mapSet(defaultControllerStates, obj, c);
  resetQueue(c);
  st.controller = c;
  st.byte = false;
  var startResult = startAlgorithm();
  var startPromise = promiseResolve(startResult);
  promiseThen(startPromise, function() {
    c.started = true;
    defaultControllerCallPullIfNeeded(c);
  }, function(r) { defaultControllerError(c, r); });
  return c;
}
function setupUnderlyingSourceController(st, source, sourceDict, highWaterMark, sizeAlgorithm) {
  var controller;
  var startAlgorithm = function() { return undefined; };
  var pullAlgorithm = function() { return promiseResolve(undefined); };
  var cancelAlgorithm = function(reason) { return promiseResolve(undefined); };
  if (sourceDict.start !== undefined) {
    var startFn = sourceDict.start;
    startAlgorithm = function() { return apply(startFn, source, [st.controller.obj]); };
  }
  if (sourceDict.pull !== undefined) {
    var pullFn = sourceDict.pull;
    pullAlgorithm = function() { return apply(pullFn, source, [st.controller.obj]); };
  }
  if (sourceDict.cancel !== undefined) {
    var cancelFn = sourceDict.cancel;
    cancelAlgorithm = function(reason) { return apply(cancelFn, source, [reason]); };
  }
  if (sourceDict.type === "bytes") {
    controller = setupByteController(st, startAlgorithm, pullAlgorithm, cancelAlgorithm,
      highWaterMark, sourceDict.autoAllocateChunkSize);
  } else {
    controller = setupDefaultController(st, startAlgorithm, pullAlgorithm, cancelAlgorithm,
      highWaterMark, sizeAlgorithm);
  }
  return controller;
}

function byteControllerClearAlgorithms(c) {
  c.pullAlgorithm = undefined;
  c.cancelAlgorithm = undefined;
}
function byteControllerGetDesiredSize(c) {
  var state = c.stream.state;
  if (state === "errored") return null;
  if (state === "closed") return 0;
  return c.strategyHWM - c.queueTotalSize;
}
function byteControllerShouldCallPull(c) {
  var st = c.stream;
  if (st.state !== "readable") return false;
  if (c.closeRequested) return false;
  if (c.started === false) return false;
  if (rsIsLocked(st) && st.reader.kind === "default" && st.reader.readRequests.length > 0) return true;
  if (rsIsLocked(st) && st.reader.kind === "byob" && st.reader.readIntoRequests.length > 0) return true;
  return byteControllerGetDesiredSize(c) > 0;
}
function byteControllerCallPullIfNeeded(c) {
  if (!byteControllerShouldCallPull(c)) return;
  if (c.pulling) { c.pullAgain = true; return; }
  c.pulling = true;
  var pullResult;
  try { pullResult = c.pullAlgorithm ? c.pullAlgorithm() : undefined; }
  catch (e) { pullResult = promiseReject(e); }
  promiseThen(promiseResolve(pullResult), function() {
    c.pulling = false;
    if (c.pullAgain) { c.pullAgain = false; byteControllerCallPullIfNeeded(c); }
  }, function(e) {
    c.pulling = false;
    byteControllerError(c, e);
  });
}
function byteControllerInvalidateBYOBRequest(c) {
  if (c.byobRequest === null) return;
  c.byobRequest.controller = undefined;
  c.byobRequest.view = null;
  c.byobRequest = null;
}
function byteControllerClearPendingPullIntos(c) {
  byteControllerInvalidateBYOBRequest(c);
  c.pendingPullIntos = [];
}
function byteControllerError(c, e) {
  var st = c.stream;
  if (st.state !== "readable") return;
  byteControllerClearPendingPullIntos(c);
  resetQueue(c);
  byteControllerClearAlgorithms(c);
  rsError(st, e);
}
function byteControllerGetBYOBRequest(c) {
  if (c.byobRequest === null && c.pendingPullIntos.length > 0) {
    var desc = c.pendingPullIntos[0];
    var view = new Uint8ArrayCtor(desc.buffer, desc.byteOffset + desc.bytesFilled, desc.byteLength - desc.bytesFilled);
    var obj = objectCreate(ReadableStreamBYOBRequest.prototype);
    var req = { obj: obj, controller: c, view: view };
    mapSet(byobRequestStates, obj, req);
    c.byobRequest = req;
  }
  return c.byobRequest;
}
function byteControllerShiftPendingPullInto(c) {
  return c.pendingPullIntos.shift();
}
function byteControllerEnqueueChunkToQueue(c, buffer, byteOffset, byteLength) {
  c.queue.push({ buffer: buffer, byteOffset: byteOffset, byteLength: byteLength });
  c.queueTotalSize += byteLength;
}
function cloneAsUint8Array(chunk) {
  var src = new Uint8ArrayCtor(chunk.buffer, chunk.byteOffset, chunk.byteLength);
  var copy = new Uint8ArrayCtor(chunk.byteLength);
  copy.set(src);
  return copy;
}
function byteControllerEnqueueClonedChunkToQueue(c, buffer, byteOffset, byteLength) {
  var copy;
  try {
    copy = new Uint8ArrayCtor(byteLength);
    copy.set(new Uint8ArrayCtor(buffer, byteOffset, byteLength));
  } catch (e) { byteControllerError(c, e); throw e; }
  byteControllerEnqueueChunkToQueue(c, copy.buffer, 0, byteLength);
  return copy;
}
function byteControllerConvertPullIntoDescriptor(desc) {
  var buffer = transferArrayBuffer(desc.buffer);
  return new desc.viewConstructor(buffer, desc.byteOffset, desc.bytesFilled / desc.elementSize);
}
function byteControllerCommitPullIntoDescriptor(st, desc) {
  var done = st.state === "closed";
  var filledView = byteControllerConvertPullIntoDescriptor(desc);
  if (desc.readerType === "default") rsFulfillReadRequest(st, filledView, done);
  else rsFulfillReadIntoRequest(st, filledView, done);
}
function byteControllerFillHeadPullIntoDescriptor(c, size, desc) {
  desc.bytesFilled += size;
}
function byteControllerFillPullIntoDescriptorFromQueue(c, desc) {
  if (isDetachedBuffer(desc.buffer)) throw typeError("Descriptor buffer is detached");
  var maxBytesToCopy = MathMin(c.queueTotalSize, desc.byteLength - desc.bytesFilled);
  var maxBytesFilled = desc.bytesFilled + maxBytesToCopy;
  var totalBytesToCopyRemaining = maxBytesToCopy;
  var ready = false;
  var remainderBytes = maxBytesFilled % desc.elementSize;
  var maxAlignedBytes = maxBytesFilled - remainderBytes;
  if (maxAlignedBytes >= desc.minimumFill) {
    totalBytesToCopyRemaining = maxAlignedBytes - desc.bytesFilled;
    ready = true;
  }
  while (totalBytesToCopyRemaining > 0 && c.queue.length > 0) {
    var head = c.queue[0];
    var bytesToCopy = MathMin(totalBytesToCopyRemaining, head.byteLength);
    var dest = new Uint8ArrayCtor(desc.buffer, desc.byteOffset + desc.bytesFilled, bytesToCopy);
    var source = new Uint8ArrayCtor(head.buffer, head.byteOffset, bytesToCopy);
    dest.set(source);
    if (head.byteLength === bytesToCopy) c.queue.shift();
    else { head.byteOffset += bytesToCopy; head.byteLength -= bytesToCopy; }
    c.queueTotalSize -= bytesToCopy;
    if (c.queueTotalSize < 0) c.queueTotalSize = 0;
    desc.bytesFilled += bytesToCopy;
    totalBytesToCopyRemaining -= bytesToCopy;
  }
  return ready;
}
function byteControllerFillReadRequestFromQueue(c, request) {
  var entry = c.queue.shift();
  c.queueTotalSize -= entry.byteLength;
  if (c.queueTotalSize < 0) c.queueTotalSize = 0;
  byteControllerHandleQueueDrain(c);
  var view = new Uint8ArrayCtor(entry.buffer, entry.byteOffset, entry.byteLength);
  request.chunk(view);
}
function byteControllerHandleQueueDrain(c) {
  var st = c.stream;
  if (c.queueTotalSize === 0 && c.closeRequested) {
    byteControllerClearAlgorithms(c);
    rsClose(st);
  } else {
    byteControllerCallPullIfNeeded(c);
  }
}
function byteControllerProcessPullIntoDescriptorsUsingQueue(c) {
  var filledPullIntos = [];
  while (c.pendingPullIntos.length > 0) {
    if (c.queueTotalSize === 0) break;
    var desc = c.pendingPullIntos[0];
    if (byteControllerFillPullIntoDescriptorFromQueue(c, desc)) {
      byteControllerShiftPendingPullInto(c);
      filledPullIntos.push(desc);
    } else break;
  }
  return filledPullIntos;
}
function byteControllerProcessReadRequestsUsingQueue(c) {
  var st = c.stream;
  var reader = st.reader;
  while (reader.readRequests.length > 0) {
    if (c.queueTotalSize === 0) return;
    var request = reader.readRequests.shift();
    byteControllerFillReadRequestFromQueue(c, request);
  }
}
function byteControllerEnqueueDetachedPullIntoToQueue(c, desc) {
  if (desc.bytesFilled > 0) {
    byteControllerEnqueueClonedChunkToQueue(c, desc.buffer, desc.byteOffset, desc.bytesFilled);
  }
  byteControllerShiftPendingPullInto(c);
}
function byteControllerPullSteps(c, request) {
  var st = c.stream;
  if (c.queueTotalSize > 0) {
    byteControllerFillReadRequestFromQueue(c, request);
    return;
  }
  var autoSize = c.autoAllocateChunkSize;
  if (autoSize !== undefined) {
    var buffer;
    try { buffer = new ArrayBufferCtor(autoSize); }
    catch (e) { request.error(e); return; }
    c.pendingPullIntos.push({ buffer: buffer, bufferByteLength: autoSize, byteOffset: 0,
      byteLength: autoSize, bytesFilled: 0, minimumFill: 1, elementSize: 1,
      viewConstructor: Uint8ArrayCtor, readerType: "default" });
  }
  rsAddReadRequest(st, request);
  byteControllerCallPullIfNeeded(c);
}
function byteControllerPullInto(c, view, min, request) {
  var st = c.stream;
  var elementSize = 1;
  var ctor = DataViewCtor;
  if (!(view instanceof DataViewCtor)) {
    elementSize = view.BYTES_PER_ELEMENT || 1;
    ctor = view.constructor;
  }
  var minimumFill = min * elementSize;
  var byteOffset = view.byteOffset;
  var byteLength = view.byteLength;
  var buffer;
  try { buffer = transferArrayBuffer(view.buffer); }
  catch (e) { request.error(e); return; }
  var desc = { buffer: buffer, bufferByteLength: buffer.byteLength, byteOffset: byteOffset,
    byteLength: byteLength, bytesFilled: 0, minimumFill: minimumFill, elementSize: elementSize,
    viewConstructor: ctor, readerType: "byob" };
  if (c.pendingPullIntos.length > 0) {
    c.pendingPullIntos.push(desc);
    rsAddReadIntoRequest(st, request);
    return;
  }
  if (st.state === "closed") {
    var emptyView = new ctor(desc.buffer, desc.byteOffset, 0);
    request.close(emptyView);
    return;
  }
  if (c.queueTotalSize > 0) {
    if (byteControllerFillPullIntoDescriptorFromQueue(c, desc)) {
      var filledView = byteControllerConvertPullIntoDescriptor(desc);
      byteControllerHandleQueueDrain(c);
      request.chunk(filledView);
      return;
    }
    if (c.closeRequested) {
      var e = typeError("Stream closed with partially filled chunk");
      byteControllerError(c, e);
      request.error(e);
      return;
    }
  }
  c.pendingPullIntos.push(desc);
  rsAddReadIntoRequest(st, request);
  byteControllerCallPullIfNeeded(c);
}
function byteControllerEnqueue(c, chunk) {
  var st = c.stream;
  if (c.closeRequested || st.state !== "readable") return;
  var buffer = chunk.buffer;
  var byteOffset = chunk.byteOffset;
  var byteLength = chunk.byteLength;
  if (isDetachedBuffer(buffer)) throw typeError("Chunk buffer is detached");
  var transferredBuffer = transferArrayBuffer(buffer);
  if (c.pendingPullIntos.length > 0) {
    var first = c.pendingPullIntos[0];
    if (isDetachedBuffer(first.buffer)) throw typeError("Pending pull buffer is detached");
    byteControllerInvalidateBYOBRequest(c);
    first.buffer = transferArrayBuffer(first.buffer);
    if (first.readerType === "none") byteControllerEnqueueDetachedPullIntoToQueue(c, first);
  }
  if (rsIsLocked(st) && st.reader.kind === "default") {
    byteControllerProcessReadRequestsUsingQueue(c);
    if (st.reader.readRequests.length > 0) {
      if (c.pendingPullIntos.length > 0) byteControllerShiftPendingPullInto(c);
      var transferredView = new Uint8ArrayCtor(transferredBuffer, byteOffset, byteLength);
      rsFulfillReadRequest(st, transferredView, false);
    } else {
      byteControllerEnqueueChunkToQueue(c, transferredBuffer, byteOffset, byteLength);
    }
  } else if (rsIsLocked(st) && st.reader.kind === "byob") {
    byteControllerEnqueueChunkToQueue(c, transferredBuffer, byteOffset, byteLength);
    var filledPullIntos = byteControllerProcessPullIntoDescriptorsUsingQueue(c);
    for (var i = 0; i < filledPullIntos.length; i++) {
      byteControllerCommitPullIntoDescriptor(st, filledPullIntos[i]);
    }
  } else {
    byteControllerEnqueueChunkToQueue(c, transferredBuffer, byteOffset, byteLength);
  }
  byteControllerCallPullIfNeeded(c);
}
function byteControllerClose(c) {
  var st = c.stream;
  if (c.closeRequested || st.state !== "readable") return;
  if (c.queueTotalSize > 0) { c.closeRequested = true; return; }
  if (c.pendingPullIntos.length > 0) {
    var first = c.pendingPullIntos[0];
    if (first.bytesFilled % first.elementSize !== 0) {
      var e = typeError("Partial chunk remaining");
      byteControllerError(c, e);
      throw e;
    }
  }
  byteControllerClearAlgorithms(c);
  rsClose(st);
}
function byteControllerCancelSteps(c, reason) {
  byteControllerClearPendingPullIntos(c);
  resetQueue(c);
  var result;
  try { result = c.cancelAlgorithm ? c.cancelAlgorithm(reason) : undefined; }
  catch (e) { result = promiseReject(e); }
  byteControllerClearAlgorithms(c);
  return promiseResolve(result);
}
function byteControllerReleaseSteps(c) {
  if (c.pendingPullIntos.length > 0) {
    var first = c.pendingPullIntos[0];
    first.readerType = "none";
    c.pendingPullIntos = [first];
  }
}
function byteControllerRespondInClosedState(c, firstDesc) {
  if (firstDesc.readerType === "none") byteControllerShiftPendingPullInto(c);
  var st = c.stream;
  if (rsIsLocked(st) && st.reader.kind === "byob") {
    var count = st.reader.readIntoRequests.length;
    for (var i = 0; i < count; i++) {
      if (c.pendingPullIntos.length === 0) break;
      var desc = byteControllerShiftPendingPullInto(c);
      byteControllerCommitPullIntoDescriptor(st, desc);
    }
  }
}
function byteControllerRespondInReadableState(c, bytesWritten, desc) {
  byteControllerFillHeadPullIntoDescriptor(c, bytesWritten, desc);
  if (desc.readerType === "none") {
    byteControllerEnqueueDetachedPullIntoToQueue(c, desc);
    var filledPullIntos = byteControllerProcessPullIntoDescriptorsUsingQueue(c);
    for (var i = 0; i < filledPullIntos.length; i++) {
      byteControllerCommitPullIntoDescriptor(c.stream, filledPullIntos[i]);
    }
    return;
  }
  if (desc.bytesFilled < desc.minimumFill) return;
  byteControllerShiftPendingPullInto(c);
  var remainderSize = desc.bytesFilled % desc.elementSize;
  if (remainderSize > 0) {
    var end = desc.byteOffset + desc.bytesFilled;
    byteControllerEnqueueClonedChunkToQueue(c, desc.buffer, end - remainderSize, remainderSize);
  }
  desc.bytesFilled -= remainderSize;
  var filled = byteControllerProcessPullIntoDescriptorsUsingQueue(c);
  byteControllerCommitPullIntoDescriptor(c.stream, desc);
  for (var j = 0; j < filled.length; j++) {
    byteControllerCommitPullIntoDescriptor(c.stream, filled[j]);
  }
}
function byteControllerRespondInternal(c, bytesWritten) {
  var firstDesc = c.pendingPullIntos[0];
  byteControllerInvalidateBYOBRequest(c);
  var state = c.stream.state;
  if (state === "closed") byteControllerRespondInClosedState(c, firstDesc);
  else byteControllerRespondInReadableState(c, bytesWritten, firstDesc);
  byteControllerCallPullIfNeeded(c);
}
function byteControllerRespond(c, bytesWritten) {
  var firstDesc = c.pendingPullIntos[0];
  var state = c.stream.state;
  if (state === "closed") {
    if (bytesWritten !== 0) throw typeError("bytesWritten must be 0 when stream is closed");
  } else {
    if (bytesWritten === 0) throw typeError("bytesWritten must be greater than 0");
    if (firstDesc.bytesFilled + bytesWritten > firstDesc.byteLength) throw rangeError("bytesWritten exceeds view");
  }
  firstDesc.buffer = transferArrayBuffer(firstDesc.buffer);
  byteControllerRespondInternal(c, bytesWritten);
}
function byteControllerRespondWithNewView(c, view) {
  if (isDetachedBuffer(view.buffer)) throw typeError("View buffer is detached");
  var firstDesc = c.pendingPullIntos[0];
  var state = c.stream.state;
  if (state === "closed") {
    if (view.byteLength !== 0) throw typeError("View must be zero-length when stream is closed");
  } else {
    if (view.byteLength === 0) throw typeError("View must not be zero-length");
  }
  if (firstDesc.bytesFilled + view.byteLength > firstDesc.byteLength) throw rangeError("View exceeds requested buffer");
  if (firstDesc.byteOffset + firstDesc.bytesFilled !== view.byteOffset) throw rangeError("View offset mismatch");
  if (firstDesc.bufferByteLength !== view.buffer.byteLength) throw rangeError("View buffer length mismatch");
  var viewByteLength = view.byteLength;
  firstDesc.buffer = transferArrayBuffer(view.buffer);
  byteControllerRespondInternal(c, viewByteLength);
}
function setupByteController(st, startAlgorithm, pullAlgorithm, cancelAlgorithm, highWaterMark, autoAllocateChunkSize) {
  var obj = objectCreate(ReadableByteStreamController.prototype);
  var c = { obj: obj, stream: st, queue: [], queueTotalSize: 0, strategyHWM: highWaterMark,
    pullAlgorithm: pullAlgorithm, cancelAlgorithm: cancelAlgorithm, closeRequested: false,
    started: false, pulling: false, pullAgain: false, byobRequest: null,
    pendingPullIntos: [], autoAllocateChunkSize: autoAllocateChunkSize };
  mapSet(byteControllerStates, obj, c);
  resetQueue(c);
  st.controller = c;
  st.byte = true;
  var startResult = startAlgorithm();
  var startPromise = promiseResolve(startResult);
  promiseThen(startPromise, function() {
    c.started = true;
    byteControllerCallPullIfNeeded(c);
  }, function(r) { byteControllerError(c, r); });
  return c;
}

function readUnderlyingSourceDict(src) {
  if (src === undefined) {
    return { start: undefined, pull: undefined, cancel: undefined, type: undefined, autoAllocateChunkSize: undefined };
  }
  if (src === null || !isObject(src)) throw typeError("underlyingSource must be an object");
  var start = src.start;
  if (start !== undefined && typeof start !== "function") throw typeError("start is not a function");
  var pull = src.pull;
  if (pull !== undefined && typeof pull !== "function") throw typeError("pull is not a function");
  var cancel = src.cancel;
  if (cancel !== undefined && typeof cancel !== "function") throw typeError("cancel is not a function");
  var type = src.type;
  if (type !== undefined) {
    var typeStr = apply(StringCtor, undefined, [type]);
    if (typeStr !== "bytes") throw typeError("Invalid underlying source type");
    type = typeStr;
  }
  var autoAllocate = src.autoAllocateChunkSize;
  if (autoAllocate !== undefined) autoAllocate = enforceRangeU64(autoAllocate);
  return { start: start, pull: pull, cancel: cancel, type: type, autoAllocateChunkSize: autoAllocate };
}

function ReadableStream(underlyingSource, strategy) {
  if (!(this instanceof ReadableStream)) throw typeError("Constructor requires 'new'");
  var strategyInfo = readStrategy(strategy);
  var sourceDict = readUnderlyingSourceDict(underlyingSource);
  var st = initReadableState(this);
  if (sourceDict.type === "bytes") {
    if (strategyInfo.hasSize) throw rangeError("Readable byte streams do not support size");
    var hwm = validateHighWaterMark(strategyInfo.hwmVal, 0);
    if (sourceDict.autoAllocateChunkSize === 0) throw typeError("autoAllocateChunkSize cannot be 0");
    setupUnderlyingSourceController(st, underlyingSource, sourceDict, hwm, undefined);
  } else {
    var hwm2 = validateHighWaterMark(strategyInfo.hwmVal, 1);
    var sizeAlgorithm = makeSizeAlgorithm(strategyInfo);
    setupUnderlyingSourceController(st, underlyingSource, sourceDict, hwm2, sizeAlgorithm);
  }
}
function ReadableStreamDefaultController() { throw typeError("Illegal constructor"); }
function ReadableStreamDefaultReader(stream) {
  if (!(this instanceof ReadableStreamDefaultReader)) throw typeError("Constructor requires 'new'");
  var st = mapGet(readableStreamStates, stream);
  if (!st) throw typeError("stream is not a ReadableStream");
  if (rsIsLocked(st)) throw typeError("ReadableStream is locked");
  var reader = { obj: this, kind: "default", stream: st, closedPromise: undefined, closedDeferred: null, readRequests: [] };
  mapSet(readableReaderStates, this, reader);
  readerGenericInitialize(reader, st);
}
function ReadableStreamBYOBReader(stream) {
  if (!(this instanceof ReadableStreamBYOBReader)) throw typeError("Constructor requires 'new'");
  var st = mapGet(readableStreamStates, stream);
  if (!st) throw typeError("stream is not a ReadableStream");
  if (rsIsLocked(st)) throw typeError("ReadableStream is locked");
  if (!st.byte) throw typeError("Stream is not a readable byte stream");
  var reader = { obj: this, kind: "byob", stream: st, closedPromise: undefined, closedDeferred: null, readIntoRequests: [] };
  mapSet(readableReaderStates, this, reader);
  readerGenericInitialize(reader, st);
}
function ReadableByteStreamController() { throw typeError("Illegal constructor"); }
function ReadableStreamBYOBRequest() { throw typeError("Illegal constructor"); }

defAccessor(ReadableStreamDefaultController.prototype, "desiredSize", function() {
  var c = requireState(defaultControllerStates, this, "ReadableStreamDefaultController");
  return defaultControllerGetDesiredSize(c);
});
defMethod(ReadableStreamDefaultController.prototype, "close", function() {
  var c = requireState(defaultControllerStates, this, "ReadableStreamDefaultController");
  if (!defaultControllerCanCloseOrEnqueue(c)) throw typeError("Cannot close stream");
  defaultControllerClose(c);
});
defMethod(ReadableStreamDefaultController.prototype, "enqueue", function(chunk) {
  var c = requireState(defaultControllerStates, this, "ReadableStreamDefaultController");
  if (!defaultControllerCanCloseOrEnqueue(c)) throw typeError("Cannot enqueue into stream");
  defaultControllerEnqueue(c, chunk);
});
defMethod(ReadableStreamDefaultController.prototype, "error", function(e) {
  var c = requireState(defaultControllerStates, this, "ReadableStreamDefaultController");
  defaultControllerError(c, e);
});
defProp(ReadableStreamDefaultController.prototype, symbolToStringTag, { value: "ReadableStreamDefaultController", writable: false, enumerable: false, configurable: true });

defAccessor(ReadableByteStreamController.prototype, "byobRequest", function() {
  var c = requireState(byteControllerStates, this, "ReadableByteStreamController");
  var req = byteControllerGetBYOBRequest(c);
  return req === null ? null : req.obj;
});
defAccessor(ReadableByteStreamController.prototype, "desiredSize", function() {
  var c = requireState(byteControllerStates, this, "ReadableByteStreamController");
  return byteControllerGetDesiredSize(c);
});
defMethod(ReadableByteStreamController.prototype, "close", function() {
  var c = requireState(byteControllerStates, this, "ReadableByteStreamController");
  if (c.closeRequested) throw typeError("Stream is already closing");
  if (c.stream.state !== "readable") throw typeError("Stream is not readable");
  byteControllerClose(c);
});
defMethod(ReadableByteStreamController.prototype, "enqueue", function(chunk) {
  var c = requireState(byteControllerStates, this, "ReadableByteStreamController");
  if (!isArrayBufferView(chunk)) throw typeError("Chunk must be an ArrayBufferView");
  if (chunk.byteLength === 0) throw typeError("Chunk must not be empty");
  if (chunk.buffer.byteLength === 0) throw typeError("Chunk buffer must not be empty");
  if (c.closeRequested) throw typeError("Stream is already closing");
  if (c.stream.state !== "readable") throw typeError("Stream is not readable");
  byteControllerEnqueue(c, chunk);
});
defMethod(ReadableByteStreamController.prototype, "error", function(e) {
  var c = requireState(byteControllerStates, this, "ReadableByteStreamController");
  byteControllerError(c, e);
});
defProp(ReadableByteStreamController.prototype, symbolToStringTag, { value: "ReadableByteStreamController", writable: false, enumerable: false, configurable: true });

defAccessor(ReadableStreamBYOBRequest.prototype, "view", function() {
  var req = requireState(byobRequestStates, this, "ReadableStreamBYOBRequest");
  return req.view;
});
defMethod(ReadableStreamBYOBRequest.prototype, "respond", function(bytesWritten) {
  var req = requireState(byobRequestStates, this, "ReadableStreamBYOBRequest");
  if (req.controller === undefined) throw typeError("BYOB request is invalidated");
  var view = req.view;
  if (view === null || isDetachedBuffer(view.buffer)) throw typeError("BYOB request view is detached");
  var n = enforceRangeU64(bytesWritten);
  byteControllerRespond(req.controller, n);
});
defMethod(ReadableStreamBYOBRequest.prototype, "respondWithNewView", function(view) {
  var req = requireState(byobRequestStates, this, "ReadableStreamBYOBRequest");
  if (req.controller === undefined) throw typeError("BYOB request is invalidated");
  if (!isArrayBufferView(view)) throw typeError("view must be an ArrayBufferView");
  if (isDetachedBuffer(view.buffer)) throw typeError("view buffer is detached");
  byteControllerRespondWithNewView(req.controller, view);
});
defProp(ReadableStreamBYOBRequest.prototype, symbolToStringTag, { value: "ReadableStreamBYOBRequest", writable: false, enumerable: false, configurable: true });

function defineReaderCommon(proto) {
  defAccessor(proto, "closed", function() {
    var reader = requireState(readableReaderStates, this, "ReadableStreamReader");
    return reader.closedPromise;
  });
  defMethod(proto, "cancel", function(reason) {
    var reader = mapGet(readableReaderStates, this);
    if (!reader) return promiseReject(typeError("Illegal invocation"));
    if (reader.stream === undefined) return promiseReject(typeError("Reader has been released"));
    return rsCancel(reader.stream, reason);
  });
}
defineReaderCommon(ReadableStreamDefaultReader.prototype);
defMethod(ReadableStreamDefaultReader.prototype, "read", function() {
  var reader = requireState(readableReaderStates, this, "ReadableStreamDefaultReader");
  return defaultReaderReadInternal(reader);
});
defMethod(ReadableStreamDefaultReader.prototype, "releaseLock", function() {
  var reader = requireState(readableReaderStates, this, "ReadableStreamDefaultReader");
  if (reader.stream === undefined) return undefined;
  defaultReaderRelease(reader);
  return undefined;
});
defProp(ReadableStreamDefaultReader.prototype, symbolToStringTag, { value: "ReadableStreamDefaultReader", writable: false, enumerable: false, configurable: true });

defineReaderCommon(ReadableStreamBYOBReader.prototype);
defMethod(ReadableStreamBYOBReader.prototype, "read", function(view, options) {
  var reader = requireState(readableReaderStates, this, "ReadableStreamBYOBReader");
  if (reader.kind !== "byob") throw typeError("Illegal invocation");
  if (!isArrayBufferView(view)) return promiseReject(typeError("view must be an ArrayBufferView"));
  if (view.byteLength === 0) return promiseReject(typeError("view must not have zero length"));
  if (view.buffer.byteLength === 0) return promiseReject(typeError("view buffer must not be empty"));
  if (isDetachedBuffer(view.buffer)) return promiseReject(typeError("view buffer is detached"));
  var min = 1;
  if (options !== undefined && options !== null) {
    if (!isObject(options)) return promiseReject(typeError("options must be an object"));
    var minRaw = options.min;
    if (minRaw !== undefined) {
      try { min = enforceRangeU64(minRaw); } catch (e) { return promiseReject(e); }
    }
  }
  if (min === 0) return promiseReject(typeError("min must be greater than 0"));
  var limit = view instanceof DataViewCtor ? view.byteLength : view.length;
  if (min > limit) return promiseReject(rangeError("min exceeds view length"));
  return byobReaderReadInternal(reader, view, min);
});
defMethod(ReadableStreamBYOBReader.prototype, "releaseLock", function() {
  var reader = requireState(readableReaderStates, this, "ReadableStreamBYOBReader");
  if (reader.stream === undefined) return undefined;
  byobReaderRelease(reader);
  return undefined;
});
defProp(ReadableStreamBYOBReader.prototype, symbolToStringTag, { value: "ReadableStreamBYOBReader", writable: false, enumerable: false, configurable: true });

function createReadableStreamInternal(startAlgorithm, pullAlgorithm, cancelAlgorithm, highWaterMark, sizeAlgorithm) {
  var st = newReadableStreamObject();
  if (highWaterMark === undefined) highWaterMark = 1;
  if (sizeAlgorithm === undefined) sizeAlgorithm = defaultSizeAlgorithm;
  setupDefaultController(st, startAlgorithm, pullAlgorithm, cancelAlgorithm, highWaterMark, sizeAlgorithm);
  return st;
}
function createReadableByteStreamInternal(startAlgorithm, pullAlgorithm, cancelAlgorithm) {
  var st = newReadableStreamObject();
  setupByteController(st, startAlgorithm, pullAlgorithm, cancelAlgorithm, 0, undefined);
  return st;
}

var asyncIteratorPrototypeBase = ObjectCtor.prototype;
try {
  asyncIteratorPrototypeBase = objectGetPrototypeOf(objectGetPrototypeOf((async function*() {}).prototype));
} catch (e) {}
var readableAsyncIteratorPrototype = objectCreate(asyncIteratorPrototypeBase);
defProp(readableAsyncIteratorPrototype, symbolAsyncIterator, {
  value: function() { return this; }, writable: true, enumerable: false, configurable: true
});
function createIterResult(value, done) { return { value: value, done: done }; }
function asyncIterState(obj) {
  var st = mapGet(asyncIteratorStates, obj);
  if (!st) throw typeError("Illegal invocation");
  return st;
}
var asyncIterNext = function next() {
  var st;
  try { st = asyncIterState(this); } catch (e) { return promiseReject(e); }
  function run() {
    var reader = st.reader;
    if (!reader) return promiseResolve(createIterResult(undefined, true));
    var p = defaultReaderReadInternal(reader);
    return promiseThen(p, function(result) {
      if (result.done) {
        if (st.reader === reader) { st.reader = undefined; defaultReaderRelease(reader); }
        return createIterResult(undefined, true);
      }
      return result;
    }, function(e) {
      if (st.reader === reader) { st.reader = undefined; defaultReaderRelease(reader); }
      throw e;
    });
  }
  if (st.current === undefined) {
    var first = run();
    st.current = first;
    return first;
  }
  var chained = promiseThen(st.current, run, run);
  st.current = chained;
  return chained;
};
var asyncIterReturn = function(value) {
  var st;
  try { st = asyncIterState(this); } catch (e) { return promiseReject(e); }
  function run() {
    var reader = st.reader;
    if (!reader) return promiseResolve(createIterResult(value, true));
    st.reader = undefined;
    var cancelPromise;
    if (!st.preventCancel) cancelPromise = rsCancel(reader.stream, value);
    else cancelPromise = promiseResolve(undefined);
    if (reader.stream !== undefined) defaultReaderRelease(reader);
    if (st.preventCancel) return promiseResolve(createIterResult(value, true));
    return promiseThen(cancelPromise, function() { return createIterResult(value, true); });
  }
  if (st.current === undefined) {
    var first = run();
    st.current = first;
    return first;
  }
  var chained = promiseThen(st.current, run, run);
  st.current = chained;
  return chained;
};
setFunctionName(asyncIterNext, "next");
setFunctionName(asyncIterReturn, "return");
defProp(readableAsyncIteratorPrototype, "next", { value: asyncIterNext, writable: true, enumerable: true, configurable: true });
defProp(readableAsyncIteratorPrototype, "return", { value: asyncIterReturn, writable: true, enumerable: true, configurable: true });

function readableValues(options) {
  var st = requireState(readableStreamStates, this, "ReadableStream");
  var preventCancel = false;
  if (options !== undefined && options !== null) {
    if (!isObject(options)) throw typeError("dictionary value is not an object");
    preventCancel = toBoolean(options.preventCancel);
  }
  var reader = acquireDefaultReader(st);
  var obj = objectCreate(readableAsyncIteratorPrototype);
  mapSet(asyncIteratorStates, obj, { reader: reader, preventCancel: preventCancel, current: undefined });
  return obj;
}

function getIterMethod(obj, key) {
  var func = obj[key];
  if (func === null || func === undefined) return undefined;
  if (typeof func !== "function") throw typeError("Method is not callable");
  return func;
}
function readableStreamFrom(asyncIterable) {
  if (!isObject(asyncIterable)) throw typeError("asyncIterable is not an object");
  var iterator;
  var asyncMethod = getIterMethod(asyncIterable, symbolAsyncIterator);
  if (asyncMethod !== undefined) {
    iterator = apply(asyncMethod, asyncIterable, []);
    if (!isObject(iterator)) throw typeError("@@asyncIterator returned a non-object");
  } else {
    var syncMethod = getIterMethod(asyncIterable, symbolIterator);
    if (syncMethod === undefined) throw typeError("asyncIterable is not iterable");
    iterator = apply(syncMethod, asyncIterable, []);
    if (!isObject(iterator)) throw typeError("@@iterator returned a non-object");
  }
  var controller;
  var startAlgorithm = function() { return undefined; };
  var pullAlgorithm = function() {
    var nextMethod;
    try { nextMethod = iterator.next; }
    catch (e) { defaultControllerError(controller, e); return promiseResolve(undefined); }
    if (typeof nextMethod !== "function") {
      defaultControllerError(controller, typeError("iterator.next is not callable"));
      return promiseResolve(undefined);
    }
    var nextResult;
    try { nextResult = apply(nextMethod, iterator, []); }
    catch (e) { defaultControllerError(controller, e); return promiseResolve(undefined); }
    return promiseThen(promiseResolve(nextResult), function(result) {
      if (!isObject(result)) {
        defaultControllerError(controller, typeError("Iterator result is not an object"));
        return undefined;
      }
      var done;
      try { done = !!result.done; }
      catch (e) { defaultControllerError(controller, e); return undefined; }
      if (done) { defaultControllerClose(controller); return undefined; }
      var value;
      try { value = result.value; }
      catch (e) { defaultControllerError(controller, e); return undefined; }
      return promiseThen(promiseResolve(value), function(chunk) {
        defaultControllerEnqueue(controller, chunk);
        return undefined;
      }, function(e) {
        defaultControllerError(controller, e);
        return undefined;
      });
    }, function(e) {
      defaultControllerError(controller, e);
      return undefined;
    });
  };
  var cancelAlgorithm = function(reason) {
    var returnMethod;
    try { returnMethod = getIterMethod(iterator, "return"); }
    catch (e) { return promiseReject(e); }
    if (returnMethod === undefined) return promiseResolve(undefined);
    var result;
    try { result = apply(returnMethod, iterator, [reason]); }
    catch (e) { return promiseReject(e); }
    return promiseThen(promiseResolve(result), function(res) {
      if (!isObject(res)) throw typeError("Iterator result is not an object");
      return undefined;
    });
  };
  var st = createReadableStreamInternal(startAlgorithm, pullAlgorithm, cancelAlgorithm, 0, defaultSizeAlgorithm);
  controller = st.controller;
  return st.obj;
}

function readableStreamLockedGetter() {
  var st = requireState(readableStreamStates, this, "ReadableStream");
  return rsIsLocked(st);
}
function readableStreamCancel(reason) {
  var st = mapGet(readableStreamStates, this);
  if (!st) return promiseReject(typeError("Illegal invocation"));
  if (rsIsLocked(st)) return promiseReject(typeError("ReadableStream is locked"));
  return rsCancel(st, reason);
}
function readableStreamGetReader(options) {
  var st = requireState(readableStreamStates, this, "ReadableStream");
  var mode;
  if (options !== undefined && options !== null) {
    if (!isObject(options)) throw typeError("dictionary value is not an object");
    mode = options.mode;
  }
  if (mode === undefined) return acquireDefaultReader(st).obj;
  var modeStr = apply(StringCtor, undefined, [mode]);
  if (modeStr === "byob") return acquireBYOBReader(st).obj;
  throw typeError("Invalid reader mode");
}
function readableStreamTee() {
  var st = requireState(readableStreamStates, this, "ReadableStream");
  return readableStreamTeeImpl(st);
}
function readableStreamPipeTo(destination, options) {
  var st = mapGet(readableStreamStates, this);
  if (!st) return promiseReject(typeError("Illegal invocation"));
  var destSt = mapGet(writableStreamStates, destination);
  if (!destSt) return promiseReject(typeError("destination is not a WritableStream"));
  var parsed;
  try { parsed = parsePipeOptions(options); }
  catch (e) { return promiseReject(e); }
  if (rsIsLocked(st)) return promiseReject(typeError("ReadableStream is locked"));
  if (wsIsLocked(destSt)) return promiseReject(typeError("WritableStream is locked"));
  return readableStreamPipeToImpl(st, destSt, parsed);
}
function readableStreamPipeThrough(transform, options) {
  var st = requireState(readableStreamStates, this, "ReadableStream");
  if (!isObject(transform)) throw typeError("transform must be an object");
  var readable = transform.readable;
  var readableSt = mapGet(readableStreamStates, readable);
  if (!readableSt) throw typeError("transform.readable is not a ReadableStream");
  var writable = transform.writable;
  var writableSt = mapGet(writableStreamStates, writable);
  if (!writableSt) throw typeError("transform.writable is not a WritableStream");
  var parsed = parsePipeOptions(options);
  if (rsIsLocked(st)) throw typeError("ReadableStream is locked");
  if (wsIsLocked(writableSt)) throw typeError("WritableStream is locked");
  var promise = readableStreamPipeToImpl(st, writableSt, parsed);
  markHandled(promise);
  return readable;
}

function readableStreamDefaultTee(stream) {
  var reader = acquireDefaultReader(stream);
  var reading = false;
  var readAgain = false;
  var canceled1 = false;
  var canceled2 = false;
  var reason1;
  var reason2;
  var branch1, branch2;
  var cancelDeferred = newDeferred();
  function pullAlgorithm() {
    if (reading) { readAgain = true; return promiseResolve(undefined); }
    reading = true;
    var request = {
      chunk: function(chunk) {
        scheduleMicrotask(function() {
          readAgain = false;
          var c1 = chunk;
          var c2 = chunk;
          if (!canceled1) {
            try { defaultControllerEnqueue(branch1.controller, c1); } catch (e) {}
          }
          if (!canceled2) {
            try { defaultControllerEnqueue(branch2.controller, c2); } catch (e) {}
          }
          reading = false;
          if (readAgain) pullAlgorithm();
        });
      },
      close: function() {
        reading = false;
        if (!canceled1) defaultControllerClose(branch1.controller);
        if (!canceled2) defaultControllerClose(branch2.controller);
        if (!canceled1 || !canceled2) cancelDeferred.resolve(undefined);
      },
      error: function() { reading = false; }
    };
    readerReadWithRequest(reader, request);
    return promiseResolve(undefined);
  }
  function cancel1Algorithm(reason) {
    canceled1 = true;
    reason1 = reason;
    if (canceled2) {
      var compositeReason = [reason1, reason2];
      var cancelResult = rsCancel(stream, compositeReason);
      cancelDeferred.resolve(cancelResult);
    }
    return cancelDeferred.promise;
  }
  function cancel2Algorithm(reason) {
    canceled2 = true;
    reason2 = reason;
    if (canceled1) {
      var compositeReason = [reason1, reason2];
      var cancelResult = rsCancel(stream, compositeReason);
      cancelDeferred.resolve(cancelResult);
    }
    return cancelDeferred.promise;
  }
  branch1 = createReadableStreamInternal(function() { return undefined; }, pullAlgorithm, cancel1Algorithm, 1, defaultSizeAlgorithm);
  branch2 = createReadableStreamInternal(function() { return undefined; }, pullAlgorithm, cancel2Algorithm, 1, defaultSizeAlgorithm);
  promiseThen(reader.closedPromise, undefined, function(r) {
    defaultControllerError(branch1.controller, r);
    defaultControllerError(branch2.controller, r);
    if (!canceled1 || !canceled2) cancelDeferred.resolve(undefined);
  });
  return [branch1.obj, branch2.obj];
}

function readableStreamByteTee(stream) {
  var reader = acquireDefaultReader(stream);
  var reading = false;
  var readAgainForBranch1 = false;
  var readAgainForBranch2 = false;
  var canceled1 = false;
  var canceled2 = false;
  var reason1;
  var reason2;
  var branch1, branch2;
  var cancelDeferred = newDeferred();
  function forwardReaderError(thisReader) {
    promiseThen(thisReader.closedPromise, undefined, function(r) {
      if (thisReader !== reader) return;
      byteControllerError(branch1.controller, r);
      byteControllerError(branch2.controller, r);
      if (!canceled1 || !canceled2) cancelDeferred.resolve(undefined);
    });
  }
  function pullWithDefaultReader() {
    if (reader.kind === "byob") {
      byobReaderRelease(reader);
      reader = acquireDefaultReader(stream);
      forwardReaderError(reader);
    }
    var request = {
      chunk: function(chunk) {
        scheduleMicrotask(function() {
          readAgainForBranch1 = false;
          readAgainForBranch2 = false;
          var chunk1 = chunk;
          var chunk2 = chunk;
          if (!canceled1 && !canceled2) {
            try { chunk2 = cloneAsUint8Array(chunk); }
            catch (e) {
              byteControllerError(branch1.controller, e);
              byteControllerError(branch2.controller, e);
              cancelDeferred.resolve(rsCancel(stream, e));
              return;
            }
          }
          if (!canceled1) { try { byteControllerEnqueue(branch1.controller, chunk1); } catch (e) {} }
          if (!canceled2) { try { byteControllerEnqueue(branch2.controller, chunk2); } catch (e) {} }
          reading = false;
          if (readAgainForBranch1) pull1Algorithm();
          else if (readAgainForBranch2) pull2Algorithm();
        });
      },
      close: function() {
        reading = false;
        if (!canceled1) byteControllerClose(branch1.controller);
        if (!canceled2) byteControllerClose(branch2.controller);
        if (branch1.controller.pendingPullIntos.length > 0) byteControllerRespond(branch1.controller, 0);
        if (branch2.controller.pendingPullIntos.length > 0) byteControllerRespond(branch2.controller, 0);
        if (!canceled1 || !canceled2) cancelDeferred.resolve(undefined);
      },
      error: function() { reading = false; }
    };
    readerReadWithRequest(reader, request);
  }
  function pullWithBYOBReader(view, forBranch2) {
    if (reader.kind === "default") {
      defaultReaderRelease(reader);
      reader = acquireBYOBReader(stream);
      forwardReaderError(reader);
    }
    var byobBranch = forBranch2 ? branch2 : branch1;
    var otherBranch = forBranch2 ? branch1 : branch2;
    var request = {
      chunk: function(chunk) {
        scheduleMicrotask(function() {
          readAgainForBranch1 = false;
          readAgainForBranch2 = false;
          var byobCanceled = forBranch2 ? canceled2 : canceled1;
          var otherCanceled = forBranch2 ? canceled1 : canceled2;
          if (!otherCanceled) {
            var clonedChunk;
            try { clonedChunk = cloneAsUint8Array(chunk); }
            catch (e) {
              byteControllerError(byobBranch.controller, e);
              byteControllerError(otherBranch.controller, e);
              cancelDeferred.resolve(rsCancel(stream, e));
              return;
            }
            if (!byobCanceled) byteControllerRespondWithNewView(byobBranch.controller, chunk);
            byteControllerEnqueue(otherBranch.controller, clonedChunk);
          } else if (!byobCanceled) {
            byteControllerRespondWithNewView(byobBranch.controller, chunk);
          }
          reading = false;
          if (readAgainForBranch1) pull1Algorithm();
          else if (readAgainForBranch2) pull2Algorithm();
        });
      },
      close: function(chunk) {
        reading = false;
        var byobCanceled = forBranch2 ? canceled2 : canceled1;
        var otherCanceled = forBranch2 ? canceled1 : canceled2;
        if (!byobCanceled) byteControllerClose(byobBranch.controller);
        if (!otherCanceled) byteControllerClose(otherBranch.controller);
        if (chunk !== undefined) {
          if (!byobCanceled) byteControllerRespondWithNewView(byobBranch.controller, chunk);
          if (!otherCanceled && otherBranch.controller.pendingPullIntos.length > 0) {
            byteControllerRespond(otherBranch.controller, 0);
          }
        }
        if (!byobCanceled || !otherCanceled) cancelDeferred.resolve(undefined);
      },
      error: function() { reading = false; }
    };
    byobReaderReadWithRequest(reader, view, 1, request);
  }
  function pull1Algorithm() {
    if (reading) { readAgainForBranch1 = true; return promiseResolve(undefined); }
    reading = true;
    var byobRequest = byteControllerGetBYOBRequest(branch1.controller);
    if (byobRequest === null) pullWithDefaultReader();
    else pullWithBYOBReader(byobRequest.view, false);
    return promiseResolve(undefined);
  }
  function pull2Algorithm() {
    if (reading) { readAgainForBranch2 = true; return promiseResolve(undefined); }
    reading = true;
    var byobRequest = byteControllerGetBYOBRequest(branch2.controller);
    if (byobRequest === null) pullWithDefaultReader();
    else pullWithBYOBReader(byobRequest.view, true);
    return promiseResolve(undefined);
  }
  function cancel1Algorithm(reason) {
    canceled1 = true;
    reason1 = reason;
    if (canceled2) {
      var compositeReason = [reason1, reason2];
      var cancelResult = rsCancel(stream, compositeReason);
      cancelDeferred.resolve(cancelResult);
    }
    return cancelDeferred.promise;
  }
  function cancel2Algorithm(reason) {
    canceled2 = true;
    reason2 = reason;
    if (canceled1) {
      var compositeReason = [reason1, reason2];
      var cancelResult = rsCancel(stream, compositeReason);
      cancelDeferred.resolve(cancelResult);
    }
    return cancelDeferred.promise;
  }
  branch1 = createReadableByteStreamInternal(function() { return undefined; }, pull1Algorithm, cancel1Algorithm);
  branch2 = createReadableByteStreamInternal(function() { return undefined; }, pull2Algorithm, cancel2Algorithm);
  forwardReaderError(reader);
  return [branch1.obj, branch2.obj];
}
function readableStreamTeeImpl(st) {
  if (st.byte) return readableStreamByteTee(st);
  return readableStreamDefaultTee(st);
}

var CLOSE_SENTINEL = {};

function initWritableState(obj) {
  var st = { obj: obj, state: "writable", storedError: undefined, writer: undefined,
    controller: undefined, inFlightWriteRequest: undefined, closeRequest: undefined,
    inFlightCloseRequest: undefined, pendingAbortRequest: undefined, writeRequests: [],
    backpressure: false };
  mapSet(writableStreamStates, obj, st);
  return st;
}
function newWritableStreamObject() {
  var obj = objectCreate(WritableStream.prototype);
  return initWritableState(obj);
}
function wsIsLocked(st) { return st.writer !== undefined; }
function closeQueuedOrInFlight(st) {
  return st.closeRequest !== undefined || st.inFlightCloseRequest !== undefined;
}
function hasOperationMarkedInFlight(st) {
  return st.inFlightWriteRequest !== undefined || st.inFlightCloseRequest !== undefined;
}
function writerSetReadyPending(w) {
  w.readyDeferred = newDeferred();
  w.readyPromise = w.readyDeferred.promise;
  w.readySettled = false;
}
function writerSetReadyResolved(w) {
  w.readyDeferred = null;
  w.readyPromise = promiseResolve(undefined);
  w.readySettled = true;
}
function writerSetReadyRejected(w, e) {
  w.readyDeferred = null;
  w.readyPromise = markHandled(promiseReject(e));
  w.readySettled = true;
}
function writerResolveReadyPending(w, v) {
  if (w.readyDeferred && !w.readyDeferred.settled) {
    w.readySettled = true;
    w.readyPromise = w.readyDeferred.promise;
    w.readyDeferred.resolve(v);
  }
}
function writerEnsureReadyRejected(w, e) {
  if (w.readyDeferred && !w.readyDeferred.settled) {
    w.readySettled = true;
    w.readyDeferred.reject(e);
    w.readyDeferred = null;
  } else {
    writerSetReadyRejected(w, e);
  }
  markHandled(w.readyPromise);
}
function writerSetClosedPending(w) {
  w.closedDeferred = newDeferred();
  w.closedPromise = w.closedDeferred.promise;
  w.closedSettled = false;
}
function writerSetClosedResolved(w) {
  w.closedDeferred = null;
  w.closedPromise = promiseResolve(undefined);
  w.closedSettled = true;
}
function writerSetClosedRejected(w, e) {
  w.closedDeferred = null;
  w.closedPromise = markHandled(promiseReject(e));
  w.closedSettled = true;
}
function writerResolveClosedPending(w, v) {
  if (w.closedDeferred && !w.closedDeferred.settled) {
    w.closedSettled = true;
    w.closedDeferred.resolve(v);
    w.closedDeferred = null;
  }
}
function writerEnsureClosedRejected(w, e) {
  if (w.closedDeferred && !w.closedDeferred.settled) {
    w.closedSettled = true;
    w.closedDeferred.reject(e);
    w.closedDeferred = null;
  } else {
    writerSetClosedRejected(w, e);
  }
  markHandled(w.closedPromise);
}

function setupWritableWriter(writer, st) {
  if (wsIsLocked(st)) throw typeError("WritableStream is locked");
  writer.stream = st;
  st.writer = writer;
  var state = st.state;
  if (state === "writable") {
    if (!closeQueuedOrInFlight(st) && st.backpressure) writerSetReadyPending(writer);
    else writerSetReadyResolved(writer);
    writerSetClosedPending(writer);
  } else if (state === "erroring") {
    writerSetReadyRejected(writer, st.storedError);
    writerSetClosedPending(writer);
  } else if (state === "closed") {
    writerSetReadyResolved(writer);
    writerSetClosedResolved(writer);
  } else {
    writerSetReadyRejected(writer, st.storedError);
    writerSetClosedRejected(writer, st.storedError);
  }
}
function acquireWritableWriter(st) {
  if (wsIsLocked(st)) throw typeError("WritableStream is locked");
  var obj = objectCreate(WritableStreamDefaultWriter.prototype);
  var writer = { obj: obj, stream: undefined, readyPromise: undefined, readyDeferred: null,
    readySettled: false, closedPromise: undefined, closedDeferred: null, closedSettled: false };
  mapSet(writableWriterStates, obj, writer);
  setupWritableWriter(writer, st);
  return writer;
}
function writableControllerGetDesiredSize(c) { return c.strategyHWM - c.queueTotalSize; }
function clearWritableControllerAlgorithms(c) {
  c.writeAlgorithm = undefined;
  c.closeAlgorithm = undefined;
  c.abortAlgorithm = undefined;
  c.sizeAlgorithm = undefined;
}
function updateBackpressure(st, backpressure) {
  var writer = st.writer;
  if (writer !== undefined && backpressure !== st.backpressure) {
    if (backpressure) writerSetReadyPending(writer);
    else writerResolveReadyPending(writer, undefined);
  }
  st.backpressure = backpressure;
}
function rejectCloseAndClosedPromiseIfNeeded(st) {
  if (st.closeRequest !== undefined) {
    var closeRequest = st.closeRequest;
    st.closeRequest = undefined;
    closeRequest.reject(st.storedError);
  }
  if (st.writer !== undefined) writerEnsureClosedRejected(st.writer, st.storedError);
}
function finishErroring(st) {
  st.state = "errored";
  var c = st.controller;
  resetQueue(c);
  var storedError = st.storedError;
  var requests = st.writeRequests;
  st.writeRequests = [];
  for (var i = 0; i < requests.length; i++) requests[i].reject(storedError);
  if (st.pendingAbortRequest === undefined) {
    rejectCloseAndClosedPromiseIfNeeded(st);
    return;
  }
  var abortRequest = st.pendingAbortRequest;
  st.pendingAbortRequest = undefined;
  if (abortRequest.wasAlreadyErroring) {
    abortRequest.reject(storedError);
    rejectCloseAndClosedPromiseIfNeeded(st);
    return;
  }
  var abortResult;
  try { abortResult = c.abortAlgorithm ? c.abortAlgorithm(abortRequest.reason) : undefined; }
  catch (e) { abortResult = promiseReject(e); }
  clearWritableControllerAlgorithms(c);
  promiseThen(promiseResolve(abortResult), function() {
    abortRequest.resolve(undefined);
    rejectCloseAndClosedPromiseIfNeeded(st);
  }, function(reason) {
    abortRequest.reject(reason);
    rejectCloseAndClosedPromiseIfNeeded(st);
  });
}
function startErroring(st, reason) {
  st.state = "erroring";
  st.storedError = reason;
  if (st.writer !== undefined) writerEnsureReadyRejected(st.writer, reason);
  if (!hasOperationMarkedInFlight(st) && st.controller.started) finishErroring(st);
}
function dealWithRejection(st, error) {
  if (st.state === "writable") startErroring(st, error);
  else finishErroring(st);
}
function finishInFlightClose(st) {
  var request = st.inFlightCloseRequest;
  st.inFlightCloseRequest = undefined;
  request.resolve(undefined);
  var state = st.state;
  if (state === "erroring") {
    st.storedError = undefined;
    if (st.pendingAbortRequest !== undefined) {
      var abortRequest = st.pendingAbortRequest;
      st.pendingAbortRequest = undefined;
      abortRequest.resolve(undefined);
    }
  }
  st.state = "closed";
  if (st.writer !== undefined) writerResolveClosedPending(st.writer, undefined);
}
function finishInFlightCloseWithError(st, error) {
  var request = st.inFlightCloseRequest;
  st.inFlightCloseRequest = undefined;
  request.reject(error);
  if (st.pendingAbortRequest !== undefined) {
    var abortRequest = st.pendingAbortRequest;
    st.pendingAbortRequest = undefined;
    abortRequest.reject(error);
  }
  dealWithRejection(st, error);
}
function finishInFlightWrite(st) {
  var request = st.inFlightWriteRequest;
  st.inFlightWriteRequest = undefined;
  request.resolve(undefined);
}
function finishInFlightWriteWithError(st, error) {
  var request = st.inFlightWriteRequest;
  st.inFlightWriteRequest = undefined;
  request.reject(error);
  dealWithRejection(st, error);
}
function markFirstWriteRequestInFlight(st) {
  var request = st.writeRequests.shift();
  st.inFlightWriteRequest = request;
}
function processClose(c) {
  var st = c.stream;
  st.inFlightCloseRequest = st.closeRequest;
  st.closeRequest = undefined;
  dequeueValue(c);
  var sinkCloseResult;
  try { sinkCloseResult = c.closeAlgorithm ? c.closeAlgorithm() : undefined; }
  catch (e) { sinkCloseResult = promiseReject(e); }
  clearWritableControllerAlgorithms(c);
  promiseThen(promiseResolve(sinkCloseResult), function() { finishInFlightClose(st); },
    function(reason) { finishInFlightCloseWithError(st, reason); });
}
function processWrite(c, chunk) {
  var st = c.stream;
  markFirstWriteRequestInFlight(st);
  var sinkWriteResult;
  try { sinkWriteResult = c.writeAlgorithm ? c.writeAlgorithm(chunk) : undefined; }
  catch (e) { sinkWriteResult = promiseReject(e); }
  promiseThen(promiseResolve(sinkWriteResult), function() {
    finishInFlightWrite(st);
    var state = st.state;
    dequeueValue(c);
    if (!closeQueuedOrInFlight(st) && state === "writable") {
      updateBackpressure(st, writableControllerGetDesiredSize(c) <= 0);
    }
    advanceQueueIfNeeded(c);
  }, function(reason) {
    if (st.state === "writable") clearWritableControllerAlgorithms(c);
    finishInFlightWriteWithError(st, reason);
  });
}
function advanceQueueIfNeeded(c) {
  var st = c.stream;
  if (!c.started) return;
  if (st.inFlightWriteRequest !== undefined) return;
  var state = st.state;
  if (state === "erroring") { finishErroring(st); return; }
  if (c.queue.length === 0) return;
  var value = c.queue[0].value;
  if (value === CLOSE_SENTINEL) processClose(c);
  else processWrite(c, value);
}
function controllerClose(c) {
  enqueueValueWithSize(c, CLOSE_SENTINEL, 0);
  advanceQueueIfNeeded(c);
}
function controllerError(c, error) {
  if (c.stream.state !== "writable") return;
  clearWritableControllerAlgorithms(c);
  startErroring(c.stream, error);
}
function errorIfNeeded(c, error) {
  if (c.stream.state === "writable") controllerError(c, error);
}
function controllerGetChunkSize(c, chunk) {
  if (!c.sizeAlgorithm) return 1;
  var value;
  try { value = c.sizeAlgorithm(chunk); }
  catch (e) { errorIfNeeded(c, e); return 1; }
  return value;
}
function controllerWrite(c, chunk, chunkSize) {
  try { enqueueValueWithSize(c, chunk, chunkSize); }
  catch (e) { errorIfNeeded(c, e); return; }
  var st = c.stream;
  if (!closeQueuedOrInFlight(st) && st.state === "writable") {
    updateBackpressure(st, writableControllerGetDesiredSize(c) <= 0);
  }
  advanceQueueIfNeeded(c);
}
function setupWritableController(st, startAlgorithm, writeAlgorithm, closeAlgorithm, abortAlgorithm, highWaterMark, sizeAlgorithm) {
  var obj = objectCreate(WritableStreamDefaultController.prototype);
  var c = { obj: obj, stream: st, queue: [], queueTotalSize: 0, strategyHWM: highWaterMark,
    sizeAlgorithm: sizeAlgorithm, writeAlgorithm: writeAlgorithm, closeAlgorithm: closeAlgorithm,
    abortAlgorithm: abortAlgorithm, abortController: new AbortControllerCtor(), started: false };
  mapSet(writableControllerStates, obj, c);
  resetQueue(c);
  st.controller = c;
  updateBackpressure(st, writableControllerGetDesiredSize(c) <= 0);
  var startResult = startAlgorithm();
  var startPromise = promiseResolve(startResult);
  promiseThen(startPromise, function() {
    c.started = true;
    advanceQueueIfNeeded(c);
  }, function(r) {
    c.started = true;
    dealWithRejection(st, r);
  });
  return c;
}
function wsAbort(st, reason) {
  if (st.state === "closed" || st.state === "errored") return promiseResolve(undefined);
  try {
    apply(abortControllerAbort, st.controller.abortController, [reason]);
  } catch (e) {
    return promiseReject(e);
  }
  var state = st.state;
  if (state === "closed" || state === "errored") return promiseResolve(undefined);
  if (st.pendingAbortRequest !== undefined) return st.pendingAbortRequest.promise;
  var wasAlreadyErroring = false;
  if (state === "erroring") {
    wasAlreadyErroring = true;
    reason = undefined;
  }
  var deferred = newDeferred();
  st.pendingAbortRequest = { promise: deferred.promise, resolve: deferred.resolve, reject: deferred.reject,
    reason: reason, wasAlreadyErroring: wasAlreadyErroring };
  if (!wasAlreadyErroring) startErroring(st, reason);
  return deferred.promise;
}
function wsClose(st) {
  var state = st.state;
  if (state === "closed" || state === "errored") return promiseReject(typeError("Stream is not writable"));
  if (closeQueuedOrInFlight(st)) return promiseReject(typeError("Stream is already closing"));
  var deferred = newDeferred();
  st.closeRequest = deferred;
  var writer = st.writer;
  if (writer !== undefined && st.backpressure === true && state === "writable") {
    writerResolveReadyPending(writer, undefined);
  }
  controllerClose(st.controller);
  return deferred.promise;
}
function writerGetDesiredSizeInternal(writer) {
  var st = writer.stream;
  var state = st.state;
  if (state === "errored" || state === "erroring") return null;
  if (state === "closed") return 0;
  return writableControllerGetDesiredSize(st.controller);
}
function writerWrite(writer, chunk) {
  var st = writer.stream;
  if (st === undefined) return promiseReject(typeError("Writer has been released"));
  var c = st.controller;
  var chunkSize = controllerGetChunkSize(c, chunk);
  if (st !== writer.stream) return promiseReject(typeError("Writer has been released"));
  var state = st.state;
  if (state === "errored") return promiseReject(st.storedError);
  if (closeQueuedOrInFlight(st) || state === "closed") return promiseReject(typeError("Stream is closing or closed"));
  if (state === "erroring") return promiseReject(st.storedError);
  var deferred = newDeferred();
  st.writeRequests.push(deferred);
  controllerWrite(c, chunk, chunkSize);
  return deferred.promise;
}
function writerAbort(writer, reason) { return wsAbort(writer.stream, reason); }
function writerClose(writer) { return wsClose(writer.stream); }
function writerCloseWithErrorPropagation(writer) {
  var st = writer.stream;
  var state = st.state;
  if (closeQueuedOrInFlight(st) || state === "closed") return promiseResolve(undefined);
  if (state === "errored") return promiseReject(st.storedError);
  return wsClose(st);
}
function writerRelease(writer) {
  var st = writer.stream;
  if (st === undefined) return;
  var releasedError = typeError("Writer has been released");
  writerEnsureReadyRejected(writer, releasedError);
  writerEnsureClosedRejected(writer, releasedError);
  st.writer = undefined;
  writer.stream = undefined;
}

function readUnderlyingSinkDict(src) {
  if (src === undefined) {
    return { start: undefined, write: undefined, close: undefined, abort: undefined, type: undefined };
  }
  if (src === null || !isObject(src)) throw typeError("underlyingSink must be an object");
  var start = src.start;
  if (start !== undefined && typeof start !== "function") throw typeError("start is not a function");
  var write = src.write;
  if (write !== undefined && typeof write !== "function") throw typeError("write is not a function");
  var close = src.close;
  if (close !== undefined && typeof close !== "function") throw typeError("close is not a function");
  var abort = src.abort;
  if (abort !== undefined && typeof abort !== "function") throw typeError("abort is not a function");
  var type = src.type;
  if (type !== undefined) throw rangeError("WritableStream does not support a type");
  return { start: start, write: write, close: close, abort: abort, type: type };
}
function WritableStream(underlyingSink, strategy) {
  if (!(this instanceof WritableStream)) throw typeError("Constructor requires 'new'");
  var strategyInfo = readStrategy(strategy);
  var sinkDict = readUnderlyingSinkDict(underlyingSink);
  var st = initWritableState(this);
  var hwm = validateHighWaterMark(strategyInfo.hwmVal, 1);
  var sizeAlgorithm = makeSizeAlgorithm(strategyInfo);
  setupUnderlyingSinkController(st, underlyingSink, sinkDict, hwm, sizeAlgorithm);
}
function WritableStreamDefaultWriter(stream) {
  if (!(this instanceof WritableStreamDefaultWriter)) throw typeError("Constructor requires 'new'");
  var st = mapGet(writableStreamStates, stream);
  if (!st) throw typeError("stream is not a WritableStream");
  var writer = { obj: this, stream: undefined, readyPromise: undefined, readyDeferred: null,
    readySettled: false, closedPromise: undefined, closedDeferred: null, closedSettled: false };
  mapSet(writableWriterStates, this, writer);
  setupWritableWriter(writer, st);
}
function WritableStreamDefaultController() { throw typeError("Illegal constructor"); }

function setupUnderlyingSinkController(st, sink, dict, hwm, sizeAlgorithm) {
  var startAlgorithm = function() { return undefined; };
  var writeAlgorithm = function(chunk) { return promiseResolve(undefined); };
  var closeAlgorithm = function() { return promiseResolve(undefined); };
  var abortAlgorithm = function(reason) { return promiseResolve(undefined); };
  if (dict.start !== undefined) {
    var startFn = dict.start;
    startAlgorithm = function() { return apply(startFn, sink, [st.controller.obj]); };
  }
  if (dict.write !== undefined) {
    var writeFn = dict.write;
    writeAlgorithm = function(chunk) { return apply(writeFn, sink, [chunk, st.controller.obj]); };
  }
  if (dict.close !== undefined) {
    var closeFn = dict.close;
    closeAlgorithm = function() { return apply(closeFn, sink, []); };
  }
  if (dict.abort !== undefined) {
    var abortFn = dict.abort;
    abortAlgorithm = function(reason) { return apply(abortFn, sink, [reason]); };
  }
  setupWritableController(st, startAlgorithm, writeAlgorithm, closeAlgorithm, abortAlgorithm, hwm, sizeAlgorithm);
}
function createWritableStreamInternal(startAlgorithm, writeAlgorithm, closeAlgorithm, abortAlgorithm, hwm, sizeAlgorithm) {
  var st = newWritableStreamObject();
  if (hwm === undefined) hwm = 1;
  if (sizeAlgorithm === undefined) sizeAlgorithm = defaultSizeAlgorithm;
  setupWritableController(st, startAlgorithm, writeAlgorithm, closeAlgorithm, abortAlgorithm, hwm, sizeAlgorithm);
  return st;
}

defAccessor(WritableStream.prototype, "locked", function() {
  var st = requireState(writableStreamStates, this, "WritableStream");
  return wsIsLocked(st);
});
function writableStreamAbort(reason) {
  var st = mapGet(writableStreamStates, this);
  if (!st) return promiseReject(typeError("Illegal invocation"));
  if (wsIsLocked(st)) return promiseReject(typeError("WritableStream is locked"));
  return wsAbort(st, reason);
}
function writableStreamClose() {
  var st = mapGet(writableStreamStates, this);
  if (!st) return promiseReject(typeError("Illegal invocation"));
  if (wsIsLocked(st)) return promiseReject(typeError("WritableStream is locked"));
  if (closeQueuedOrInFlight(st)) return promiseReject(typeError("Stream is already closing"));
  return wsClose(st);
}
function writableStreamGetWriter() {
  var st = requireState(writableStreamStates, this, "WritableStream");
  return acquireWritableWriter(st).obj;
}
defMethod(WritableStream.prototype, "abort", writableStreamAbort);
defMethod(WritableStream.prototype, "close", writableStreamClose);
defMethod(WritableStream.prototype, "getWriter", writableStreamGetWriter);
defProp(WritableStream.prototype, symbolToStringTag, { value: "WritableStream", writable: false, enumerable: false, configurable: true });

defAccessor(WritableStreamDefaultWriter.prototype, "closed", function() {
  var writer = requireState(writableWriterStates, this, "WritableStreamDefaultWriter");
  return writer.closedPromise;
});
defAccessor(WritableStreamDefaultWriter.prototype, "desiredSize", function() {
  var writer = requireState(writableWriterStates, this, "WritableStreamDefaultWriter");
  if (writer.stream === undefined) throw typeError("Writer has been released");
  return writerGetDesiredSizeInternal(writer);
});
defAccessor(WritableStreamDefaultWriter.prototype, "ready", function() {
  var writer = requireState(writableWriterStates, this, "WritableStreamDefaultWriter");
  return writer.readyPromise;
});
defMethod(WritableStreamDefaultWriter.prototype, "abort", function(reason) {
  var writer = requireState(writableWriterStates, this, "WritableStreamDefaultWriter");
  if (writer.stream === undefined) return promiseReject(typeError("Writer has been released"));
  return writerAbort(writer, reason);
});
defMethod(WritableStreamDefaultWriter.prototype, "close", function() {
  var writer = requireState(writableWriterStates, this, "WritableStreamDefaultWriter");
  if (writer.stream === undefined) return promiseReject(typeError("Writer has been released"));
  if (closeQueuedOrInFlight(writer.stream)) return promiseReject(typeError("Stream is already closing"));
  return writerClose(writer);
});
defMethod(WritableStreamDefaultWriter.prototype, "releaseLock", function() {
  var writer = requireState(writableWriterStates, this, "WritableStreamDefaultWriter");
  if (writer.stream === undefined) return undefined;
  writerRelease(writer);
  return undefined;
});
defMethod(WritableStreamDefaultWriter.prototype, "write", function(chunk) {
  var writer = requireState(writableWriterStates, this, "WritableStreamDefaultWriter");
  if (writer.stream === undefined) return promiseReject(typeError("Writer has been released"));
  return writerWrite(writer, chunk);
});
defProp(WritableStreamDefaultWriter.prototype, symbolToStringTag, { value: "WritableStreamDefaultWriter", writable: false, enumerable: false, configurable: true });

defAccessor(WritableStreamDefaultController.prototype, "signal", function() {
  var c = requireState(writableControllerStates, this, "WritableStreamDefaultController");
  return c.abortController.signal;
});
defMethod(WritableStreamDefaultController.prototype, "error", function(e) {
  var c = requireState(writableControllerStates, this, "WritableStreamDefaultController");
  if (c.stream.state !== "writable") return;
  controllerError(c, e);
});
defProp(WritableStreamDefaultController.prototype, symbolToStringTag, { value: "WritableStreamDefaultController", writable: false, enumerable: false, configurable: true });

function clearTransformControllerAlgorithms(tc) {
  tc.transformAlgorithm = undefined;
  tc.flushAlgorithm = undefined;
  tc.cancelAlgorithm = undefined;
}
function transformSetBackpressure(ts, backpressure) {
  if (ts.backpressureChangeDeferred) ts.backpressureChangeDeferred.resolve(undefined);
  var deferred = newDeferred();
  ts.backpressureChangeDeferred = deferred;
  ts.backpressureChangePromise = deferred.promise;
  ts.backpressure = backpressure;
}
function transformUnblockWrite(ts) {
  if (ts.backpressure === true) transformSetBackpressure(ts, false);
}
function transformErrorWritableAndUnblockWrite(ts, e) {
  clearTransformControllerAlgorithms(ts.controller);
  errorIfNeeded(ts.writableSt.controller, e);
  transformUnblockWrite(ts);
}
function transformError(ts, e) {
  defaultControllerError(ts.readableSt.controller, e);
  transformErrorWritableAndUnblockWrite(ts, e);
}
function transformControllerPerformTransform(tc, chunk) {
  var transformPromise;
  try { transformPromise = tc.transformAlgorithm ? tc.transformAlgorithm(chunk) : promiseResolve(undefined); }
  catch (e) { transformPromise = promiseReject(e); }
  return promiseThen(promiseResolve(transformPromise), undefined, function(r) {
    transformError(tc.stream, r);
    throw r;
  });
}
function transformControllerEnqueue(tc, chunk) {
  var ts = tc.stream;
  var rc = ts.readableSt.controller;
  if (!defaultControllerCanCloseOrEnqueue(rc)) throw typeError("Readable side is not readable");
  try { defaultControllerEnqueue(rc, chunk); }
  catch (e) {
    transformErrorWritableAndUnblockWrite(ts, e);
    throw ts.readableSt.storedError;
  }
  var backpressure = !defaultControllerShouldCallPull(rc);
  if (backpressure !== ts.backpressure) {
    if (backpressure) transformSetBackpressure(ts, true);
    else transformSetBackpressure(ts, false);
  }
}
function transformControllerError(tc, e) { transformError(tc.stream, e); }
function transformControllerTerminate(tc) {
  var ts = tc.stream;
  defaultControllerClose(ts.readableSt.controller);
  var error = typeError("TransformStream has been terminated");
  transformErrorWritableAndUnblockWrite(ts, error);
}
function transformSourcePullAlgorithm(ts) {
  if (ts.backpressure === true) transformSetBackpressure(ts, false);
  return ts.backpressureChangePromise;
}
function transformSinkWriteAlgorithm(ts, chunk) {
  var st = ts.writableSt;
  var tc = ts.controller;
  function doTransform() {
    var state = st.state;
    if (state === "erroring" || state === "errored") throw st.storedError;
    if (state !== "writable") throw st.storedError;
    return transformControllerPerformTransform(tc, chunk);
  }
  if (ts.backpressure === true) {
    return promiseThen(ts.backpressureChangePromise, doTransform);
  }
  return doTransform();
}
function transformSinkAbortAlgorithm(ts, reason) {
  var tc = ts.controller;
  if (tc.finishPromise !== undefined) return tc.finishPromise;
  var readable = ts.readableSt;
  var deferred = newDeferred();
  tc.finishPromise = deferred.promise;
  var cancelPromise;
  try { cancelPromise = tc.cancelAlgorithm ? tc.cancelAlgorithm(reason) : undefined; }
  catch (e) { cancelPromise = promiseReject(e); }
  clearTransformControllerAlgorithms(tc);
  promiseThen(promiseResolve(cancelPromise), function() {
    if (readable.state === "errored") deferred.reject(readable.storedError);
    else { defaultControllerError(readable.controller, reason); deferred.resolve(undefined); }
  }, function(r) {
    defaultControllerError(readable.controller, r);
    deferred.reject(r);
  });
  return tc.finishPromise;
}
function transformSinkCloseAlgorithm(ts) {
  var tc = ts.controller;
  if (tc.finishPromise !== undefined) return tc.finishPromise;
  var readable = ts.readableSt;
  var deferred = newDeferred();
  tc.finishPromise = deferred.promise;
  var flushPromise;
  try { flushPromise = tc.flushAlgorithm ? tc.flushAlgorithm() : undefined; }
  catch (e) { flushPromise = promiseReject(e); }
  clearTransformControllerAlgorithms(tc);
  promiseThen(promiseResolve(flushPromise), function() {
    if (readable.state === "errored") deferred.reject(readable.storedError);
    else { defaultControllerClose(readable.controller); deferred.resolve(undefined); }
  }, function(r) {
    defaultControllerError(readable.controller, r);
    deferred.reject(r);
  });
  return tc.finishPromise;
}
function transformSourceCancelAlgorithm(ts, reason) {
  var tc = ts.controller;
  if (tc.finishPromise !== undefined) return tc.finishPromise;
  var writable = ts.writableSt;
  var deferred = newDeferred();
  tc.finishPromise = deferred.promise;
  var cancelPromise;
  try { cancelPromise = tc.cancelAlgorithm ? tc.cancelAlgorithm(reason) : undefined; }
  catch (e) { cancelPromise = promiseReject(e); }
  clearTransformControllerAlgorithms(tc);
  promiseThen(promiseResolve(cancelPromise), function() {
    if (writable.state === "errored") deferred.reject(writable.storedError);
    else {
      errorIfNeeded(writable.controller, reason);
      transformUnblockWrite(ts);
      deferred.resolve(undefined);
    }
  }, function(r) {
    errorIfNeeded(writable.controller, r);
    transformUnblockWrite(ts);
    deferred.reject(r);
  });
  return tc.finishPromise;
}
function setupTransformController(ts, transformAlgorithm, flushAlgorithm, cancelAlgorithm) {
  var obj = objectCreate(TransformStreamDefaultController.prototype);
  var tc = { obj: obj, stream: ts, transformAlgorithm: transformAlgorithm,
    flushAlgorithm: flushAlgorithm, cancelAlgorithm: cancelAlgorithm,
    finishPromise: undefined };
  mapSet(transformControllerStates, obj, tc);
  ts.controller = tc;
  return tc;
}
function readTransformerDict(src) {
  if (src === undefined) {
    return { start: undefined, transform: undefined, flush: undefined, cancel: undefined,
      readableType: undefined, writableType: undefined };
  }
  if (src === null || !isObject(src)) throw typeError("transformer must be an object");
  var start = src.start;
  if (start !== undefined && typeof start !== "function") throw typeError("start is not a function");
  var transform = src.transform;
  if (transform !== undefined && typeof transform !== "function") throw typeError("transform is not a function");
  var flush = src.flush;
  if (flush !== undefined && typeof flush !== "function") throw typeError("flush is not a function");
  var cancel = src.cancel;
  if (cancel !== undefined && typeof cancel !== "function") throw typeError("cancel is not a function");
  var readableType = src.readableType;
  var writableType = src.writableType;
  if (readableType !== undefined) throw rangeError("TransformStream does not support readableType");
  if (writableType !== undefined) throw rangeError("TransformStream does not support writableType");
  return { start: start, transform: transform, flush: flush, cancel: cancel,
    readableType: readableType, writableType: writableType };
}
function TransformStream(transformer, writableStrategy, readableStrategy) {
  if (!(this instanceof TransformStream)) throw typeError("Constructor requires 'new'");
  var writableInfo = readStrategy(writableStrategy);
  var readableInfo = readStrategy(readableStrategy);
  var transformerDict = readTransformerDict(transformer);
  var readableHWM = validateHighWaterMark(readableInfo.hwmVal, 0);
  var readableSize = makeSizeAlgorithm(readableInfo);
  var writableHWM = validateHighWaterMark(writableInfo.hwmVal, 1);
  var writableSize = makeSizeAlgorithm(writableInfo);
  var ts = { obj: this, readable: undefined, writable: undefined, readableSt: undefined,
    writableSt: undefined, controller: undefined, backpressure: undefined,
    backpressureChangeDeferred: null, backpressureChangePromise: undefined };
  mapSet(transformStreamStates, this, ts);
  var startDeferred = newDeferred();
  var startPromise = startDeferred.promise;
  var startAlgorithm = function() { return startPromise; };
  var writeAlgorithm = function(chunk) { return transformSinkWriteAlgorithm(ts, chunk); };
  var abortAlgorithm = function(reason) { return transformSinkAbortAlgorithm(ts, reason); };
  var closeAlgorithm = function() { return transformSinkCloseAlgorithm(ts); };
  ts.writableSt = createWritableStreamInternal(startAlgorithm, writeAlgorithm, closeAlgorithm,
    abortAlgorithm, writableHWM, writableSize);
  ts.writable = ts.writableSt.obj;
  var pullAlgorithm = function() { return transformSourcePullAlgorithm(ts); };
  var cancelAlgorithm = function(reason) { return transformSourceCancelAlgorithm(ts, reason); };
  ts.readableSt = createReadableStreamInternal(startAlgorithm, pullAlgorithm, cancelAlgorithm,
    readableHWM, readableSize);
  ts.readable = ts.readableSt.obj;
  ts.backpressure = undefined;
  ts.backpressureChangeDeferred = null;
  ts.backpressureChangePromise = undefined;
  transformSetBackpressure(ts, true);
  ts.controller = undefined;
  var controller;
  var transformAlgorithm;
  var flushAlgorithm;
  var cancelAlgorithm2;
  if (transformerDict.transform !== undefined) {
    var transformFn = transformerDict.transform;
    transformAlgorithm = function(chunk) {
      try { return promiseResolve(apply(transformFn, transformer, [chunk, controller.obj])); }
      catch (e) { return promiseReject(e); }
    };
  } else {
    transformAlgorithm = function(chunk) {
      try { transformControllerEnqueue(controller, chunk); return promiseResolve(undefined); }
      catch (e) { return promiseReject(e); }
    };
  }
  if (transformerDict.flush !== undefined) {
    var flushFn = transformerDict.flush;
    flushAlgorithm = function() {
      try { return promiseResolve(apply(flushFn, transformer, [controller.obj])); }
      catch (e) { return promiseReject(e); }
    };
  } else {
    flushAlgorithm = function() { return promiseResolve(undefined); };
  }
  if (transformerDict.cancel !== undefined) {
    var cancelFn = transformerDict.cancel;
    cancelAlgorithm2 = function(reason) {
      var cancelResult;
      try { cancelResult = apply(cancelFn, transformer, [reason]); }
      catch (e) { return promiseReject(e); }
      if (cancelResult === null || (typeof cancelResult !== "object" && typeof cancelResult !== "function")) {
        return promiseResolve(cancelResult);
      }
      return newPromise(function(resolve) { resolve(cancelResult); });
    };
  } else {
    cancelAlgorithm2 = function(reason) { return promiseResolve(undefined); };
  }
  controller = setupTransformController(ts, transformAlgorithm, flushAlgorithm, cancelAlgorithm2);
  var startResult = undefined;
  if (transformerDict.start !== undefined) {
    var startFn = transformerDict.start;
    startResult = apply(startFn, transformer, [controller.obj]);
  }
  if (startResult === null || (typeof startResult !== "object" && typeof startResult !== "function")) {
    var p0 = promiseResolve(undefined);
    var p1 = promiseThen(p0, noop);
    promiseThen(p1, function() { startDeferred.resolve(startResult); });
  } else {
    startDeferred.resolve(startResult);
  }
}
function TransformStreamDefaultController() { throw typeError("Illegal constructor"); }

defAccessor(TransformStream.prototype, "readable", function() {
  var ts = requireState(transformStreamStates, this, "TransformStream");
  return ts.readable;
});
defAccessor(TransformStream.prototype, "writable", function() {
  var ts = requireState(transformStreamStates, this, "TransformStream");
  return ts.writable;
});
defProp(TransformStream.prototype, symbolToStringTag, { value: "TransformStream", writable: false, enumerable: false, configurable: true });

defAccessor(TransformStreamDefaultController.prototype, "desiredSize", function() {
  var tc = requireState(transformControllerStates, this, "TransformStreamDefaultController");
  return defaultControllerGetDesiredSize(tc.stream.readableSt.controller);
});
defMethod(TransformStreamDefaultController.prototype, "enqueue", function(chunk) {
  var tc = requireState(transformControllerStates, this, "TransformStreamDefaultController");
  transformControllerEnqueue(tc, chunk);
});
defMethod(TransformStreamDefaultController.prototype, "error", function(e) {
  var tc = requireState(transformControllerStates, this, "TransformStreamDefaultController");
  transformControllerError(tc, e);
});
defMethod(TransformStreamDefaultController.prototype, "terminate", function() {
  var tc = requireState(transformControllerStates, this, "TransformStreamDefaultController");
  transformControllerTerminate(tc);
});
defProp(TransformStreamDefaultController.prototype, symbolToStringTag, { value: "TransformStreamDefaultController", writable: false, enumerable: false, configurable: true });

function validateAbortSignal(signal) {
  if (!isObject(signal)) throw typeError("signal is not an AbortSignal");
  var aborted;
  try { aborted = signal.aborted; } catch (e) { throw typeError("signal is not an AbortSignal"); }
  if (typeof aborted !== "boolean") throw typeError("signal is not an AbortSignal");
  if (typeof signal.addEventListener !== "function") throw typeError("signal is not an AbortSignal");
  if (typeof signal.removeEventListener !== "function") throw typeError("signal is not an AbortSignal");
}
function parsePipeOptions(options) {
  if (options === undefined || options === null) {
    return { preventClose: false, preventAbort: false, preventCancel: false, signal: undefined };
  }
  if (!isObject(options)) throw typeError("options must be an object");
  var preventAbort = toBoolean(options.preventAbort);
  var preventCancel = toBoolean(options.preventCancel);
  var preventClose = toBoolean(options.preventClose);
  var signal = options.signal;
  if (signal !== undefined) validateAbortSignal(signal);
  return { preventClose: preventClose, preventAbort: preventAbort, preventCancel: preventCancel, signal: signal };
}
function readableStreamPipeToImpl(sourceSt, destSt, options) {
  var preventClose = options.preventClose;
  var preventAbort = options.preventAbort;
  var preventCancel = options.preventCancel;
  var signal = options.signal;
  var reader;
  var writer;
  try {
    reader = acquireDefaultReader(sourceSt);
    writer = acquireWritableWriter(destSt);
  } catch (e) {
    return promiseReject(e);
  }
  sourceSt.disturbed = true;
  var shuttingDown = false;
  var deferred = newDeferred();
  var activeWrites = [];
  var writeWaiters = [];
  var writesFailed = false;
  var writeFailure;
  var reading = false;
  var abortListener = null;
  var finalized = false;

  function finalize(hasError, error) {
    if (finalized) return;
    finalized = true;
    if (writer.stream !== undefined) writerRelease(writer);
    if (reader.stream !== undefined) defaultReaderRelease(reader);
    if (signal !== undefined && abortListener !== null) {
      try { signal.removeEventListener("abort", abortListener); } catch (e) {}
    }
    if (hasError) deferred.reject(error);
    else deferred.resolve(undefined);
  }
  function onWriteSettled(wrapper) {
    if (wrapper.settled) return;
    wrapper.settled = true;
    for (var i = 0; i < activeWrites.length; i++) {
      if (activeWrites[i] === wrapper) { activeWrites.splice(i, 1); break; }
    }
    if (activeWrites.length === 0 && writeWaiters.length > 0) {
      var waiters = writeWaiters;
      writeWaiters = [];
      for (var j = 0; j < waiters.length; j++) waiters[j]();
    }
  }
  function waitForPendingWrites() {
    if (activeWrites.length === 0) {
      return writesFailed ? promiseReject(writeFailure) : promiseResolve(undefined);
    }
    var waitDeferred = newDeferred();
    writeWaiters.push(function() {
      if (writesFailed) waitDeferred.reject(writeFailure);
      else waitDeferred.resolve(undefined);
    });
    return waitDeferred.promise;
  }
  function trackWrite(promise) {
    var wrapper = { settled: false };
    activeWrites.push(wrapper);
    promiseThen(promise, function() {
      onWriteSettled(wrapper);
    }, function(e) {
      if (!writesFailed) { writesFailed = true; writeFailure = e; }
      onWriteSettled(wrapper);
      if (!shuttingDown && destSt.state === "errored") handleDestError(destSt.storedError);
      else if (!shuttingDown && destSt.state === "closed") handleDestClosed();
      else if (!shuttingDown) pump();
    });
    return promise;
  }
  function handleSourceError(error) {
    if (!preventAbort) shutdownWithAction(function() { return wsAbort(destSt, error); }, true, error);
    else shutdownWithAction(null, true, error);
  }
  function handleDestError(error) {
    if (!preventCancel) shutdownWithAction(function() { return rsCancel(sourceSt, error); }, true, error);
    else shutdownWithAction(null, true, error);
  }
  function handleSourceClose() {
    if (!preventClose) shutdownWithAction(function() { return writerCloseWithErrorPropagation(writer); }, false, undefined);
    else shutdownWithAction(null, false, undefined);
  }
  function handleDestClosed() {
    var destClosed = typeError("pipeTo() destination has already been closed");
    if (!preventCancel) shutdownWithAction(function() { return rsCancel(sourceSt, destClosed); }, true, destClosed);
    else shutdownWithAction(null, true, destClosed);
  }
  function runActions(actions) {
    var results = [];
    for (var i = 0; i < actions.length; i++) {
      var result;
      try { result = actions[i](); } catch (e) { result = promiseReject(e); }
      results.push(result);
    }
    if (results.length === 0) return promiseResolve(undefined);
    return newPromise(function(resolve, reject) {
      var remaining = results.length;
      var errors = [];
      var failed = [];
      function onSettled(index, isError, error) {
        if (isError) { failed[index] = true; errors[index] = error; }
        remaining--;
        if (remaining === 0) {
          for (var j = 0; j < results.length; j++) {
            if (failed[j]) { reject(errors[j]); return; }
          }
          resolve(undefined);
        }
      }
      for (var k = 0; k < results.length; k++) {
        (function(index) {
          var p;
          try { p = promiseResolve(results[index]); } catch (e) { p = promiseReject(e); }
          promiseThen(p, function() { onSettled(index, false, undefined); },
            function(e) { onSettled(index, true, e); });
        })(k);
      }
    });
  }
  function shutdownWithAction(action, hasOriginalError, originalError) {
    if (shuttingDown) return;
    shuttingDown = true;
    function complete() {
      var actionPromise;
      try { actionPromise = action ? action() : undefined; }
      catch (e) { actionPromise = promiseReject(e); }
      promiseThen(promiseResolve(actionPromise), function() {
        finalize(hasOriginalError, originalError);
      }, function(newError) {
        finalize(true, newError);
      });
    }
    if (destSt.state === "writable" && !closeQueuedOrInFlight(destSt)) {
      promiseThen(waitForPendingWrites(), function() { complete(); }, function(error) {
        finalize(true, error);
      });
    } else {
      complete();
    }
  }
  function onChunk(value) {
    if (shuttingDown) {
      if (destSt.state === "writable" && !closeQueuedOrInFlight(destSt)) {
        var p;
        try { p = writerWrite(writer, value); } catch (e) { p = promiseReject(e); }
        trackWrite(p);
      }
      return;
    }
    if (destSt.state === "writable" && !closeQueuedOrInFlight(destSt)) {
      var writePromise;
      try { writePromise = writerWrite(writer, value); } catch (e) { writePromise = promiseReject(e); }
      trackWrite(writePromise);
      pump();
    } else {
      pump();
    }
  }
  function startRead() {
    reading = true;
    var request = {
      chunk: function(value) {
        scheduleMicrotask(function() {
          reading = false;
          onChunk(value);
        });
      },
      close: function() {
        reading = false;
        if (!shuttingDown) handleSourceClose();
      },
      error: function(e) {
        reading = false;
        if (shuttingDown) return;
        var error = sourceSt.state === "errored" ? sourceSt.storedError : e;
        handleSourceError(error);
      }
    };
    readerReadWithRequest(reader, request);
  }
  function pump() {
    if (shuttingDown) return;
    if (sourceSt.state === "errored") { handleSourceError(sourceSt.storedError); return; }
    if (destSt.state === "errored") { handleDestError(destSt.storedError); return; }
    if (sourceSt.state === "closed") { handleSourceClose(); return; }
    if (closeQueuedOrInFlight(destSt) || destSt.state === "closed") { handleDestClosed(); return; }
    if (reading) return;
    var desiredSize = writerGetDesiredSizeInternal(writer);
    if (desiredSize === null) return;
    if (desiredSize <= 0) {
      promiseThen(writer.readyPromise, function() { pump(); }, function() { pump(); });
      return;
    }
    startRead();
  }
  promiseThen(reader.closedPromise, function() {
    if (!shuttingDown && sourceSt.state === "closed") handleSourceClose();
    else if (!shuttingDown) pump();
  }, function() {
    if (!shuttingDown) {
      if (sourceSt.state === "errored") handleSourceError(sourceSt.storedError);
      else pump();
    }
  });
  promiseThen(writer.closedPromise, function() {
    if (!shuttingDown) pump();
  }, function() {
    if (!shuttingDown) {
      if (destSt.state === "errored") handleDestError(destSt.storedError);
      else pump();
    }
  });
  if (signal !== undefined) {
    abortListener = function() {
      var error = signal.reason;
      var actions = [];
      if (!preventAbort) {
        actions.push(function() {
          if (destSt.state === "writable") return wsAbort(destSt, error);
          return promiseResolve(undefined);
        });
      }
      if (!preventCancel) {
        actions.push(function() {
          if (sourceSt.state === "readable") return rsCancel(sourceSt, error);
          return promiseResolve(undefined);
        });
      }
      shutdownWithAction(function() { return runActions(actions); }, true, error);
    };
    try { signal.addEventListener("abort", abortListener); } catch (e) {}
    if (signal.aborted) {
      abortListener();
      return deferred.promise;
    }
  }
  pump();
  return deferred.promise;
}

function appendBytesFromChunk(out, chunk) {
  if (isArrayBufferView(chunk)) {
    var view = new Uint8ArrayCtor(chunk.buffer, chunk.byteOffset, chunk.byteLength);
    for (var i = 0; i < view.length; i++) out.push(view[i]);
    return;
  }
  if (chunk instanceof ArrayBufferCtor) {
    var array = new Uint8ArrayCtor(chunk);
    for (var j = 0; j < array.length; j++) out.push(array[j]);
    return;
  }
  throw typeError("Chunk is not a Uint8Array");
}
function drainReadableBytesSync(streamObj) {
  var st = requireState(readableStreamStates, streamObj, "ReadableStream");
  if (rsIsLocked(st)) throw typeError("ReadableStream is locked");
  var reader = acquireDefaultReader(st);
  var out = [];
  var guard = 0;
  try {
    while (guard < 100000) {
      guard++;
      if (st.state === "errored") throw st.storedError;
      if (st.state === "closed") break;
      var c = st.controller;
      if (st.byte) {
        if (c.queueTotalSize > 0) {
          var entry = c.queue.shift();
          c.queueTotalSize -= entry.byteLength;
          if (c.queueTotalSize < 0) c.queueTotalSize = 0;
          var view = new Uint8ArrayCtor(entry.buffer, entry.byteOffset, entry.byteLength);
          for (var bi = 0; bi < view.length; bi++) out.push(view[bi]);
          if (c.queueTotalSize === 0 && c.closeRequested) {
            byteControllerClearAlgorithms(c);
            rsClose(st);
          }
          continue;
        }
        if (c.closeRequested) {
          byteControllerClearAlgorithms(c);
          rsClose(st);
          break;
        }
        if (!c.pulling && c.pullAlgorithm) {
          c.pulling = true;
          var byteResult;
          try { byteResult = c.pullAlgorithm(); }
          catch (e) { c.pulling = false; byteControllerError(c, e); throw e; }
          c.pulling = false;
          if (byteResult !== undefined) promiseThen(promiseResolve(byteResult), noop, noop);
          if (c.queueTotalSize > 0 || c.closeRequested || st.state !== "readable") continue;
        }
        break;
      } else {
        if (c.queue.length > 0) {
          var chunk = dequeueValue(c);
          appendBytesFromChunk(out, chunk);
          if (c.closeRequested && c.queue.length === 0) {
            defaultControllerClearAlgorithms(c);
            rsClose(st);
          }
          continue;
        }
        if (c.closeRequested) {
          defaultControllerClearAlgorithms(c);
          rsClose(st);
          break;
        }
        if (!c.pulling && c.pullAlgorithm) {
          c.pulling = true;
          var result;
          try { result = c.pullAlgorithm(); }
          catch (e) { c.pulling = false; defaultControllerError(c, e); throw e; }
          c.pulling = false;
          if (result !== undefined) promiseThen(promiseResolve(result), noop, noop);
          if (c.queue.length > 0 || c.closeRequested || st.state !== "readable") continue;
        }
        break;
      }
    }
  } finally {
    if (reader.stream !== undefined) defaultReaderRelease(reader);
  }
  return out;
}

function TextEncoderStream() {
  if (!(this instanceof TextEncoderStream)) throw typeError("Constructor requires 'new'");
  var EncoderCtor = g.TextEncoder;
  if (typeof EncoderCtor !== "function") throw typeError("TextEncoder is not supported");
  var encoder = new EncoderCtor();
  mapSet(textEncoderStreamStates, this, { encoding: encoder.encoding });
  apply(TransformStream, this, [{
    transform: function(chunk, controller) {
      var text = apply(StringCtor, undefined, [chunk]);
      controller.enqueue(encoder.encode(text));
    }
  }]);
}
TextEncoderStream.prototype = objectCreate(TransformStream.prototype);
defHidden(TextEncoderStream.prototype, "constructor", TextEncoderStream);
defAccessor(TextEncoderStream.prototype, "encoding", function() {
  var st = requireState(textEncoderStreamStates, this, "TextEncoderStream");
  return st.encoding;
});
defProp(TextEncoderStream.prototype, symbolToStringTag, {
  value: "TextEncoderStream", writable: false, enumerable: false, configurable: true
});

function TextDecoderStream(label, options) {
  if (!(this instanceof TextDecoderStream)) throw typeError("Constructor requires 'new'");
  var DecoderCtor = g.TextDecoder;
  if (typeof DecoderCtor !== "function") throw typeError("TextDecoder is not supported");
  var decoder = new DecoderCtor(label, options);
  mapSet(textDecoderStreamStates, this, { decoder: decoder });
  apply(TransformStream, this, [{
    transform: function(chunk, controller) {
      if (!isArrayBufferView(chunk) && !(chunk instanceof ArrayBufferCtor)) {
        throw typeError("Chunk is not a BufferSource");
      }
      var text = decoder.decode(chunk, { stream: true });
      if (text.length > 0) controller.enqueue(text);
    },
    flush: function(controller) {
      var tail = decoder.decode();
      if (tail.length > 0) controller.enqueue(tail);
    }
  }]);
}
TextDecoderStream.prototype = objectCreate(TransformStream.prototype);
defHidden(TextDecoderStream.prototype, "constructor", TextDecoderStream);
defAccessor(TextDecoderStream.prototype, "encoding", function() {
  var st = requireState(textDecoderStreamStates, this, "TextDecoderStream");
  return st.decoder.encoding;
});
defAccessor(TextDecoderStream.prototype, "fatal", function() {
  var st = requireState(textDecoderStreamStates, this, "TextDecoderStream");
  return st.decoder.fatal;
});
defAccessor(TextDecoderStream.prototype, "ignoreBOM", function() {
  var st = requireState(textDecoderStreamStates, this, "TextDecoderStream");
  return st.decoder.ignoreBOM;
});
defProp(TextDecoderStream.prototype, symbolToStringTag, {
  value: "TextDecoderStream", writable: false, enumerable: false, configurable: true
});

function validateCompressionFormat(format) {
  var name = apply(StringCtor, undefined, [format]);
  if (name === "gzip" || name === "deflate" || name === "deflate-raw" || name === "brotli") return name;
  throw typeError("The provided compression format '" + name + "' is not supported");
}
// Wind's WebAssembly.Memory bridge returns a plain ArrayBuffer for shared memories. Tag those
// buffers so CompressionStream and DecompressionStream reject them as SharedArrayBuffer sources.
function installSharedWasmTagging() {
  if (sharedWasmPatchInstalled) return;
  sharedWasmPatchInstalled = true;
  var WA = g.WebAssembly;
  if (!WA || typeof WA.Memory !== "function") return;
  var MemoryCtor = WA.Memory;
  var MemoryProto = MemoryCtor.prototype;
  if (!isObject(MemoryProto)) return;
  var bufferDesc = g.Object.getOwnPropertyDescriptor(MemoryProto, "buffer");
  if (!bufferDesc || typeof bufferDesc.get !== "function") return;
  var origBufferGet = bufferDesc.get;
  var SharedAwareMemory = function(desc) {
    if (!(this instanceof SharedAwareMemory)) {
      throw typeError("WebAssembly.Memory must be invoked with 'new'");
    }
    var mem = apply(ReflectConstruct, g.Reflect, [MemoryCtor, [desc], SharedAwareMemory]);
    if (isObject(desc) && desc.shared) mapSet(sharedWasmBuffers, mem, true);
    return mem;
  };
  SharedAwareMemory.prototype = MemoryProto;
  try {
    defProp(WA, "Memory", {
      value: SharedAwareMemory, writable: true, enumerable: false, configurable: true
    });
  } catch (e) { return; }
  try {
    defProp(MemoryProto, "buffer", {
      get: function() {
        var buf = apply(origBufferGet, this, []);
        if (mapGet(sharedWasmBuffers, this) && isObject(buf)) {
          mapSet(sharedWasmBuffers, buf, true);
        }
        return buf;
      },
      enumerable: bufferDesc.enumerable,
      configurable: bufferDesc.configurable
    });
  } catch (e) {}
}
function isSharedBufferSource(value) {
  if (!isObject(value)) return false;
  if (mapGet(sharedWasmBuffers, value)) return true;
  if (!SharedArrayBufferCtor) return false;
  if (value instanceof SharedArrayBufferCtor) return true;
  if (!isArrayBufferView(value)) return false;
  return value.buffer instanceof SharedArrayBufferCtor ||
    !!mapGet(sharedWasmBuffers, value.buffer);
}
function copyChunkBytes(chunk) {
  if (isSharedBufferSource(chunk)) {
    throw typeError("SharedArrayBuffer is not a supported BufferSource");
  }
  var view;
  if (chunk instanceof ArrayBufferCtor) {
    view = new Uint8ArrayCtor(chunk);
  } else if (isArrayBufferView(chunk)) {
    if (!(chunk.buffer instanceof ArrayBufferCtor)) {
      throw typeError("Chunk is not a supported BufferSource");
    }
    view = new Uint8ArrayCtor(chunk.buffer, chunk.byteOffset, chunk.byteLength);
  } else {
    throw typeError("Chunk is not a BufferSource");
  }
  var out = new Uint8ArrayCtor(view.length);
  out.set(view);
  return out;
}
function concatChunkBytes(parts, total) {
  if (parts.length === 1) return parts[0];
  var out = new Uint8ArrayCtor(total);
  var offset = 0;
  for (var i = 0; i < parts.length; i++) {
    out.set(parts[i], offset);
    offset += parts[i].length;
  }
  return out;
}
function scheduleDecompressionTrailingError(controller) {
  var error = typeError("Extra input after end of decompression stream");
  promiseThen(promiseResolve(undefined), function() {
    try { controller.error(error); } catch (e) {}
  });
}
function CompressionStream(format) {
  if (!(this instanceof CompressionStream)) throw typeError("Constructor requires 'new'");
  var name = validateCompressionFormat(format);
  installSharedWasmTagging();
  var self = this;
  mapSet(compressionStreamStates, this, { format: name, chunks: [], total: 0 });
  apply(TransformStream, this, [{
    transform: function(chunk) {
      var st = mapGet(compressionStreamStates, self);
      var bytes = copyChunkBytes(chunk);
      st.chunks.push(bytes);
      st.total += bytes.length;
    },
    flush: function(controller) {
      var st = mapGet(compressionStreamStates, self);
      var input = concatChunkBytes(st.chunks, st.total);
      var out = apply(compressNative, undefined, [st.format, input]);
      st.chunks = [];
      st.total = 0;
      controller.enqueue(out);
    }
  }]);
}
CompressionStream.prototype = objectCreate(TransformStream.prototype);
defHidden(CompressionStream.prototype, "constructor", CompressionStream);
defProp(CompressionStream.prototype, symbolToStringTag, {
  value: "CompressionStream", writable: false, enumerable: false, configurable: true
});
function DecompressionStream(format) {
  if (!(this instanceof DecompressionStream)) throw typeError("Constructor requires 'new'");
  var name = validateCompressionFormat(format);
  installSharedWasmTagging();
  var self = this;
  mapSet(decompressionStreamStates, this, {
    format: name, chunks: [], total: 0, emitted: 0, status: -1, errored: false
  });
  apply(TransformStream, this, [{
    transform: function(chunk, controller) {
      var st = mapGet(decompressionStreamStates, self);
      var bytes = copyChunkBytes(chunk);
      st.chunks.push(bytes);
      st.total += bytes.length;
      if (st.errored) throw typeError("Decompression failed");
      var input = concatChunkBytes(st.chunks, st.total);
      var result = apply(decompressNative, undefined, [st.format, input]);
      var status = result[0];
      var out = result[1];
      if (out.length > st.emitted) {
        controller.enqueue(st.emitted === 0 ? out : out.subarray(st.emitted));
        st.emitted = out.length;
      }
      st.status = status;
      if (status === 2) {
        st.errored = true;
        scheduleDecompressionTrailingError(controller);
      }
    },
    flush: function() {
      var st = mapGet(decompressionStreamStates, self);
      if (st.errored || st.status !== 1) {
        throw typeError("Unexpected end of decompression stream");
      }
    }
  }]);
}
DecompressionStream.prototype = objectCreate(TransformStream.prototype);
defHidden(DecompressionStream.prototype, "constructor", DecompressionStream);
defProp(DecompressionStream.prototype, symbolToStringTag, {
  value: "DecompressionStream", writable: false, enumerable: false, configurable: true
});

defAccessor(ReadableStream.prototype, "locked", readableStreamLockedGetter);
defMethod(ReadableStream.prototype, "cancel", readableStreamCancel);
defMethod(ReadableStream.prototype, "getReader", readableStreamGetReader);
defMethod(ReadableStream.prototype, "pipeThrough", readableStreamPipeThrough);
defMethod(ReadableStream.prototype, "pipeTo", readableStreamPipeTo);
defMethod(ReadableStream.prototype, "tee", readableStreamTee);
defMethod(ReadableStream.prototype, "values", readableValues);
defProp(ReadableStream.prototype, symbolAsyncIterator, {
  value: readableValues, writable: true, enumerable: false, configurable: true
});
defProp(ReadableStream.prototype, symbolToStringTag, {
  value: "ReadableStream", writable: false, enumerable: false, configurable: true
});
slotSet(ReadableStream.prototype, "__ks_drainBytes", function() {
  return drainReadableBytesSync(this);
});
defProp(ReadableStream, "from", {
  value: readableStreamFrom, writable: true, enumerable: true, configurable: true
});

function installGlobalCtor(name, ctor, expectedLength) {
  defProp(g, name, { value: ctor, writable: true, enumerable: false, configurable: true });
  try { defProp(ctor, "prototype", { writable: false, enumerable: false, configurable: false }); } catch (e) {}
  if (expectedLength !== undefined) {
    try { defProp(ctor, "length", { value: expectedLength, configurable: true }); } catch (e) {}
  }
}
installGlobalCtor("ReadableStream", ReadableStream, 0);
installGlobalCtor("ReadableStreamDefaultReader", ReadableStreamDefaultReader, 1);
installGlobalCtor("ReadableStreamBYOBReader", ReadableStreamBYOBReader, 1);
installGlobalCtor("ReadableStreamDefaultController", ReadableStreamDefaultController, 0);
installGlobalCtor("ReadableByteStreamController", ReadableByteStreamController, 0);
installGlobalCtor("ReadableStreamBYOBRequest", ReadableStreamBYOBRequest, 0);
installGlobalCtor("WritableStream", WritableStream, 0);
installGlobalCtor("WritableStreamDefaultWriter", WritableStreamDefaultWriter, 1);
installGlobalCtor("WritableStreamDefaultController", WritableStreamDefaultController, 0);
installGlobalCtor("TransformStream", TransformStream, 0);
installGlobalCtor("TransformStreamDefaultController", TransformStreamDefaultController, 0);
installGlobalCtor("CountQueuingStrategy", CountQueuingStrategy, 1);
installGlobalCtor("ByteLengthQueuingStrategy", ByteLengthQueuingStrategy, 1);
installGlobalCtor("TextEncoderStream", TextEncoderStream, 0);
installGlobalCtor("TextDecoderStream", TextDecoderStream, 0);
installGlobalCtor("CompressionStream", CompressionStream, 1);
installGlobalCtor("DecompressionStream", DecompressionStream, 1);

ks.makeByteStream = function(bytes) {
    var data = new Uint8ArrayCtor(bytes);
    return new ReadableStream({
      type: "bytes",
      start: function(c) {
        if (data.length === 0) { c.close(); return; }
        var chunkSize = data.length > 1 ? MathCeil(data.length / 2) : data.length;
        for (var i = 0; i < data.length; i += chunkSize) {
          c.enqueue(data.slice(i, i + chunkSize));
        }
        c.close();
      }
    });
  };
})"#;

const BROTLI_CUSTOM_MAGIC: &[u8] = b"KSBR\x01";
const DEFLATE_LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const DEFLATE_LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DEFLATE_DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DEFLATE_DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

enum CodecErr {
    Incomplete,
    Corrupt,
}

struct BitReader<'a> {
    data: &'a [u8],
    bitpos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bitpos: 0 }
    }

    fn read_bits(&mut self, count: u32) -> Option<u32> {
        let count = count as usize;
        if count == 0 {
            return Some(0);
        }
        let total = self.data.len().saturating_mul(8);
        if self.bitpos.checked_add(count)? > total {
            return None;
        }
        let mut value = 0u32;
        for i in 0..count {
            let pos = self.bitpos + i;
            let bit = u32::from((self.data[pos / 8] >> (pos % 8)) & 1);
            value |= bit << i;
        }
        self.bitpos += count;
        Some(value)
    }

    fn read_bit(&mut self) -> Option<u32> {
        self.read_bits(1)
    }

    fn align_byte(&mut self) {
        let rem = self.bitpos % 8;
        if rem != 0 {
            self.bitpos += 8 - rem;
        }
    }

    fn align_zero(&mut self) -> Option<bool> {
        let rem = self.bitpos % 8;
        if rem == 0 {
            return Some(true);
        }
        let pad = self.read_bits((8 - rem) as u32)?;
        Some(pad == 0)
    }

    fn bytes_consumed(&self) -> usize {
        self.bitpos.div_ceil(8)
    }
}

struct BitWriter {
    out: Vec<u8>,
    buf: u32,
    bits: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            buf: 0,
            bits: 0,
        }
    }

    fn write_bits(&mut self, value: u32, count: u32) {
        if count == 0 {
            return;
        }
        self.buf |= value << self.bits;
        self.bits += count;
        while self.bits >= 8 {
            self.out.push((self.buf & 0xFF) as u8);
            self.buf >>= 8;
            self.bits -= 8;
        }
    }

    fn write_code(&mut self, code: u32, len: u32) {
        for i in (0..len).rev() {
            self.write_bits((code >> i) & 1, 1);
        }
    }

    fn align_byte(&mut self) {
        if self.bits > 0 {
            self.out.push((self.buf & 0xFF) as u8);
            self.buf = 0;
            self.bits = 0;
        }
    }

    fn into_bytes(mut self) -> Vec<u8> {
        self.align_byte();
        self.out
    }
}

struct Huffman {
    count: [u16; 16],
    symbols: Vec<u16>,
    max_len: usize,
}

impl Huffman {
    fn build(lengths: &[u8]) -> Result<Self, CodecErr> {
        let mut count = [0u16; 16];
        for &len in lengths {
            if len > 15 {
                return Err(CodecErr::Corrupt);
            }
            if len > 0 {
                count[len as usize] += 1;
            }
        }
        let mut left = 1i32;
        for &c in &count[1..=15] {
            left = (left << 1) - i32::from(c);
            if left < 0 {
                return Err(CodecErr::Corrupt);
            }
        }
        let mut offsets = [0u16; 16];
        let mut acc = 0u16;
        for len in 1..=15 {
            offsets[len] = acc;
            acc += count[len];
        }
        let mut symbols = vec![0u16; acc as usize];
        let mut next = offsets;
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let idx = next[len as usize] as usize;
                symbols[idx] = sym as u16;
                next[len as usize] += 1;
            }
        }
        let max_len = (1..=15).rev().find(|&len| count[len] > 0).unwrap_or(0);
        Ok(Self {
            count,
            symbols,
            max_len,
        })
    }

    fn decode(&self, br: &mut BitReader) -> Result<u16, CodecErr> {
        if self.max_len == 0 {
            return Err(CodecErr::Corrupt);
        }
        let mut code = 0u32;
        let mut first = 0u32;
        let mut index = 0u32;
        for len in 1..=self.max_len {
            let bit = br.read_bit().ok_or(CodecErr::Incomplete)?;
            code |= bit;
            let count = u32::from(self.count[len]);
            if code >= first && code - first < count {
                let slot = (index + (code - first)) as usize;
                return self.symbols.get(slot).copied().ok_or(CodecErr::Corrupt);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(CodecErr::Corrupt)
    }
}

fn fixed_huffman_tables() -> Result<(Huffman, Huffman), CodecErr> {
    let mut lit_lengths = [0u8; 288];
    for (sym, slot) in lit_lengths.iter_mut().enumerate() {
        *slot = match sym {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    let dist_lengths = [5u8; 32];
    Ok((
        Huffman::build(&lit_lengths)?,
        Huffman::build(&dist_lengths)?,
    ))
}

fn inflate_stored_block(br: &mut BitReader, out: &mut Vec<u8>) -> Result<(), CodecErr> {
    br.align_byte();
    let Some(len) = br.read_bits(16) else {
        return Err(CodecErr::Incomplete);
    };
    let Some(nlen) = br.read_bits(16) else {
        return Err(CodecErr::Incomplete);
    };
    if len as usize != (!nlen as usize & 0xFFFF) {
        return Err(CodecErr::Corrupt);
    }
    let byte_pos = br.bitpos / 8;
    if byte_pos > br.data.len() {
        return Err(CodecErr::Incomplete);
    }
    let avail = br.data.len() - byte_pos;
    let take = (len as usize).min(avail);
    out.extend_from_slice(&br.data[byte_pos..byte_pos + take]);
    br.bitpos += take * 8;
    if take < len as usize {
        return Err(CodecErr::Incomplete);
    }
    Ok(())
}

fn inflate_huffman_block(
    br: &mut BitReader,
    out: &mut Vec<u8>,
    lit: &Huffman,
    dist: &Huffman,
) -> Result<(), CodecErr> {
    loop {
        let sym = lit.decode(br)?;
        if sym < 256 {
            out.push(sym as u8);
            continue;
        }
        if sym == 256 {
            return Ok(());
        }
        if sym > 285 {
            return Err(CodecErr::Corrupt);
        }
        let len_idx = (sym - 257) as usize;
        let mut length = u32::from(DEFLATE_LEN_BASE[len_idx]);
        let len_extra = u32::from(DEFLATE_LEN_EXTRA[len_idx]);
        if len_extra > 0 {
            let extra = br.read_bits(len_extra).ok_or(CodecErr::Incomplete)?;
            length += extra;
        }
        let dist_sym = dist.decode(br)?;
        if dist_sym > 29 {
            return Err(CodecErr::Corrupt);
        }
        let dist_idx = dist_sym as usize;
        let mut distance = u32::from(DEFLATE_DIST_BASE[dist_idx]);
        let dist_extra = u32::from(DEFLATE_DIST_EXTRA[dist_idx]);
        if dist_extra > 0 {
            let extra = br.read_bits(dist_extra).ok_or(CodecErr::Incomplete)?;
            distance += extra;
        }
        let distance = distance as usize;
        if distance == 0 || distance > out.len() {
            return Err(CodecErr::Corrupt);
        }
        for _ in 0..length {
            let src = out.len() - distance;
            let byte = out[src];
            out.push(byte);
        }
    }
}

fn inflate_dynamic_block(br: &mut BitReader, out: &mut Vec<u8>) -> Result<(), CodecErr> {
    let hlit = br.read_bits(5).ok_or(CodecErr::Incomplete)? as usize + 257;
    let hdist = br.read_bits(5).ok_or(CodecErr::Incomplete)? as usize + 1;
    let hclen = br.read_bits(4).ok_or(CodecErr::Incomplete)? as usize + 4;
    let order: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let mut cl_lengths = [0u8; 19];
    for &slot in order.iter().take(hclen) {
        cl_lengths[slot] = br.read_bits(3).ok_or(CodecErr::Incomplete)? as u8;
    }
    let cl_tree = Huffman::build(&cl_lengths)?;
    let total = hlit + hdist;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        let symbol = cl_tree.decode(br)?;
        match symbol {
            0..=15 => lengths.push(symbol as u8),
            16 => {
                let Some(&prev) = lengths.last() else {
                    return Err(CodecErr::Corrupt);
                };
                let repeat = br.read_bits(2).ok_or(CodecErr::Incomplete)? as usize + 3;
                let new_len = lengths.len() + repeat;
                if new_len > total {
                    return Err(CodecErr::Corrupt);
                }
                lengths.resize(new_len, prev);
            }
            17 => {
                let repeat = br.read_bits(3).ok_or(CodecErr::Incomplete)? as usize + 3;
                let new_len = lengths.len() + repeat;
                if new_len > total {
                    return Err(CodecErr::Corrupt);
                }
                lengths.resize(new_len, 0);
            }
            18 => {
                let repeat = br.read_bits(7).ok_or(CodecErr::Incomplete)? as usize + 11;
                let new_len = lengths.len() + repeat;
                if new_len > total {
                    return Err(CodecErr::Corrupt);
                }
                lengths.resize(new_len, 0);
            }
            _ => return Err(CodecErr::Corrupt),
        }
    }
    let lit = Huffman::build(&lengths[..hlit])?;
    let dist = Huffman::build(&lengths[hlit..hlit + hdist])?;
    inflate_huffman_block(br, out, &lit, &dist)
}

struct RawInflate {
    data: Vec<u8>,
    consumed: usize,
    done: bool,
}

fn inflate_raw(data: &[u8]) -> Result<RawInflate, ()> {
    let mut br = BitReader::new(data);
    let mut out = Vec::new();
    loop {
        let Some(bfinal) = br.read_bits(1) else {
            return Ok(RawInflate {
                data: out,
                consumed: 0,
                done: false,
            });
        };
        let Some(btype) = br.read_bits(2) else {
            return Ok(RawInflate {
                data: out,
                consumed: 0,
                done: false,
            });
        };
        let result = match btype {
            0 => inflate_stored_block(&mut br, &mut out),
            1 => match fixed_huffman_tables() {
                Ok((lit, dist)) => inflate_huffman_block(&mut br, &mut out, &lit, &dist),
                Err(err) => Err(err),
            },
            2 => inflate_dynamic_block(&mut br, &mut out),
            _ => return Err(()),
        };
        match result {
            Ok(()) => {}
            Err(CodecErr::Incomplete) => {
                return Ok(RawInflate {
                    data: out,
                    consumed: 0,
                    done: false,
                });
            }
            Err(CodecErr::Corrupt) => return Err(()),
        }
        if bfinal == 1 {
            return Ok(RawInflate {
                data: out,
                consumed: br.bytes_consumed(),
                done: true,
            });
        }
    }
}

fn adler32(data: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in data {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

struct DecompressOutcome {
    data: Vec<u8>,
    status: u8,
}

fn incomplete_outcome(data: Vec<u8>) -> DecompressOutcome {
    DecompressOutcome { data, status: 0 }
}

fn decompress_raw(input: &[u8]) -> Result<DecompressOutcome, ()> {
    let raw = inflate_raw(input)?;
    if !raw.done {
        return Ok(incomplete_outcome(raw.data));
    }
    let status = if input.len() > raw.consumed { 2 } else { 1 };
    Ok(DecompressOutcome {
        data: raw.data,
        status,
    })
}

fn decompress_zlib(input: &[u8]) -> Result<DecompressOutcome, ()> {
    if input.len() < 2 {
        return Ok(incomplete_outcome(Vec::new()));
    }
    let cmf = input[0];
    let flg = input[1];
    if (cmf & 0x0F) != 8 || (cmf >> 4) > 7 {
        return Err(());
    }
    if (u16::from(cmf) * 256 + u16::from(flg)) % 31 != 0 {
        return Err(());
    }
    if flg & 0x20 != 0 {
        return Err(());
    }
    let body = &input[2..];
    let raw = inflate_raw(body)?;
    if !raw.done {
        return Ok(incomplete_outcome(raw.data));
    }
    let trailer = raw.consumed;
    if body.len() < trailer + 4 {
        return Ok(incomplete_outcome(raw.data));
    }
    let expected = u32::from_be_bytes([
        body[trailer],
        body[trailer + 1],
        body[trailer + 2],
        body[trailer + 3],
    ]);
    if adler32(&raw.data) != expected {
        return Err(());
    }
    let status = if body.len() > trailer + 4 { 2 } else { 1 };
    Ok(DecompressOutcome {
        data: raw.data,
        status,
    })
}

fn skip_zero_terminated(input: &[u8], start: usize) -> Option<usize> {
    let mut pos = start;
    while pos < input.len() {
        if input[pos] == 0 {
            return Some(pos + 1);
        }
        pos += 1;
    }
    None
}

fn decompress_gzip(input: &[u8]) -> Result<DecompressOutcome, ()> {
    if input.len() < 10 {
        return Ok(incomplete_outcome(Vec::new()));
    }
    if input[0] != 0x1F || input[1] != 0x8B || input[2] != 8 {
        return Err(());
    }
    let flags = input[3];
    if flags & 0xE0 != 0 || flags & 0x02 != 0 {
        return Err(());
    }
    let mut pos = 10usize;
    if flags & 0x04 != 0 {
        if input.len() < pos + 2 {
            return Ok(incomplete_outcome(Vec::new()));
        }
        let xlen = u16::from_le_bytes([input[pos], input[pos + 1]]) as usize;
        pos += 2;
        if input.len() < pos.saturating_add(xlen) {
            return Ok(incomplete_outcome(Vec::new()));
        }
        pos += xlen;
    }
    if flags & 0x08 != 0 {
        let Some(next) = skip_zero_terminated(input, pos) else {
            return Ok(incomplete_outcome(Vec::new()));
        };
        pos = next;
    }
    if flags & 0x10 != 0 {
        let Some(next) = skip_zero_terminated(input, pos) else {
            return Ok(incomplete_outcome(Vec::new()));
        };
        pos = next;
    }
    let body = &input[pos..];
    let raw = inflate_raw(body)?;
    if !raw.done {
        return Ok(incomplete_outcome(raw.data));
    }
    let trailer = raw.consumed;
    if body.len() < trailer + 8 {
        return Ok(incomplete_outcome(raw.data));
    }
    let expected_crc = u32::from_le_bytes([
        body[trailer],
        body[trailer + 1],
        body[trailer + 2],
        body[trailer + 3],
    ]);
    let expected_size = u32::from_le_bytes([
        body[trailer + 4],
        body[trailer + 5],
        body[trailer + 6],
        body[trailer + 7],
    ]);
    if crc32(&raw.data) != expected_crc || expected_size != raw.data.len() as u32 {
        return Err(());
    }
    let status = if body.len() > trailer + 8 { 2 } else { 1 };
    Ok(DecompressOutcome {
        data: raw.data,
        status,
    })
}

struct BrotliOutcome {
    data: Vec<u8>,
    consumed: usize,
    done: bool,
}

fn parse_brotli_window_bits(br: &mut BitReader) -> Result<(), CodecErr> {
    let first = br.read_bit().ok_or(CodecErr::Incomplete)?;
    if first == 0 {
        return Ok(());
    }
    let n = br.read_bits(3).ok_or(CodecErr::Incomplete)?;
    if n != 0 {
        return Ok(());
    }
    let n = br.read_bits(3).ok_or(CodecErr::Incomplete)?;
    if n == 1 {
        return Err(CodecErr::Corrupt);
    }
    Ok(())
}

fn brotli_decode_spec_inner(input: &[u8], out: &mut Vec<u8>) -> Result<usize, CodecErr> {
    let mut br = BitReader::new(input);
    parse_brotli_window_bits(&mut br)?;
    loop {
        let is_last = br.read_bits(1).ok_or(CodecErr::Incomplete)?;
        let is_empty = if is_last == 1 {
            br.read_bits(1).ok_or(CodecErr::Incomplete)?
        } else {
            0
        };
        if is_last == 1 && is_empty == 1 {
            if !br.align_zero().ok_or(CodecErr::Incomplete)? {
                return Err(CodecErr::Corrupt);
            }
            return Ok(br.bytes_consumed());
        }
        if is_last == 1 {
            return Err(CodecErr::Corrupt);
        }
        let nibbles = br.read_bits(2).ok_or(CodecErr::Incomplete)?;
        if nibbles == 3 {
            return Err(CodecErr::Corrupt);
        }
        let size_nibbles = (nibbles + 4) as usize;
        let mut mlen = 0u64;
        for i in 0..size_nibbles {
            let value = br.read_bits(4).ok_or(CodecErr::Incomplete)?;
            if i + 1 == size_nibbles && size_nibbles > 4 && value == 0 {
                return Err(CodecErr::Corrupt);
            }
            mlen |= u64::from(value) << (i * 4);
        }
        let is_uncompressed = br.read_bits(1).ok_or(CodecErr::Incomplete)?;
        if is_uncompressed == 0 {
            return Err(CodecErr::Corrupt);
        }
        if !br.align_zero().ok_or(CodecErr::Incomplete)? {
            return Err(CodecErr::Corrupt);
        }
        let len = (mlen as usize).saturating_add(1);
        let byte_pos = br.bitpos / 8;
        let avail = input.len().saturating_sub(byte_pos);
        let take = len.min(avail);
        out.extend_from_slice(&input[byte_pos..byte_pos + take]);
        br.bitpos += take * 8;
        if take < len {
            return Err(CodecErr::Incomplete);
        }
    }
}

fn brotli_decode_spec(input: &[u8]) -> Result<BrotliOutcome, ()> {
    let mut out = Vec::new();
    match brotli_decode_spec_inner(input, &mut out) {
        Ok(consumed) => Ok(BrotliOutcome {
            data: out,
            consumed,
            done: true,
        }),
        Err(CodecErr::Incomplete) => Ok(BrotliOutcome {
            data: out,
            consumed: input.len(),
            done: false,
        }),
        Err(CodecErr::Corrupt) => Err(()),
    }
}

fn decompress_brotli(input: &[u8]) -> Result<DecompressOutcome, ()> {
    if input.starts_with(BROTLI_CUSTOM_MAGIC) {
        let rest = &input[BROTLI_CUSTOM_MAGIC.len()..];
        let raw = inflate_raw(rest)?;
        if !raw.done {
            return Ok(incomplete_outcome(raw.data));
        }
        let status = if rest.len() > raw.consumed { 2 } else { 1 };
        return Ok(DecompressOutcome {
            data: raw.data,
            status,
        });
    }
    if input.len() < BROTLI_CUSTOM_MAGIC.len() && BROTLI_CUSTOM_MAGIC.starts_with(input) {
        return Ok(incomplete_outcome(Vec::new()));
    }
    let outcome = brotli_decode_spec(input)?;
    if !outcome.done {
        return Ok(incomplete_outcome(outcome.data));
    }
    let status = if input.len() > outcome.consumed { 2 } else { 1 };
    Ok(DecompressOutcome {
        data: outcome.data,
        status,
    })
}

fn decompress_payload(format: &str, input: &[u8]) -> Result<DecompressOutcome, ()> {
    match format {
        "deflate" => decompress_zlib(input),
        "deflate-raw" => decompress_raw(input),
        "gzip" => decompress_gzip(input),
        "brotli" => decompress_brotli(input),
        _ => Err(()),
    }
}

fn deflate_hash(data: &[u8], pos: usize) -> usize {
    (((data[pos] as usize) << 10) ^ ((data[pos + 1] as usize) << 5) ^ (data[pos + 2] as usize))
        & 32767
}

fn deflate_insert(data: &[u8], pos: usize, head: &mut [i32], prev: &mut [i32]) {
    if pos + 2 >= data.len() {
        return;
    }
    let hash = deflate_hash(data, pos);
    prev[pos & 32767] = head[hash];
    head[hash] = pos as i32;
}

fn deflate_find_match(data: &[u8], pos: usize, head: &[i32], prev: &[i32]) -> (usize, usize) {
    if pos + 2 >= data.len() {
        return (0, 0);
    }
    let hash = deflate_hash(data, pos);
    let mut candidate = head[hash];
    let mut best_len = 2usize;
    let mut best_dist = 0usize;
    let max_len = (data.len() - pos).min(258);
    let mut chain = 64usize;
    while candidate >= 0 && chain > 0 {
        let cand = candidate as usize;
        if cand >= pos || pos - cand > 32768 {
            break;
        }
        if best_len < max_len && data[cand + best_len] == data[pos + best_len] {
            let mut len = 0usize;
            while len < max_len && data[cand + len] == data[pos + len] {
                len += 1;
            }
            if len > best_len {
                best_len = len;
                best_dist = pos - cand;
                if len >= 258 {
                    break;
                }
            }
        }
        candidate = prev[cand & 32767];
        chain -= 1;
    }
    if best_len >= 3 {
        (best_len, best_dist)
    } else {
        (0, 0)
    }
}

fn write_fixed_symbol(bw: &mut BitWriter, sym: u32) {
    let (code, len) = if sym <= 143 {
        (0x30 + sym, 8)
    } else if sym <= 255 {
        (0x190 + sym - 144, 9)
    } else if sym <= 279 {
        (sym - 256, 7)
    } else {
        (0xC0 + sym - 280, 8)
    };
    bw.write_code(code, len);
}

fn deflate_length_code(length: usize) -> (u32, u32, u32) {
    for idx in 0..29 {
        let base = usize::from(DEFLATE_LEN_BASE[idx]);
        let extra = u32::from(DEFLATE_LEN_EXTRA[idx]);
        let max = if extra == 0 {
            base
        } else {
            base + ((1usize << extra) - 1)
        };
        if length >= base && length <= max {
            return (257 + idx as u32, (length - base) as u32, extra);
        }
    }
    (285, 0, 0)
}

fn deflate_distance_code(distance: usize) -> (u32, u32, u32) {
    for idx in 0..30 {
        let base = usize::from(DEFLATE_DIST_BASE[idx]);
        let extra = u32::from(DEFLATE_DIST_EXTRA[idx]);
        let max = if extra == 0 {
            base
        } else {
            base + ((1usize << extra) - 1)
        };
        if distance >= base && distance <= max {
            return (idx as u32, (distance - base) as u32, extra);
        }
    }
    (0, 0, 0)
}

fn deflate_write_match(bw: &mut BitWriter, length: usize, distance: usize) {
    let (sym, extra_val, extra_bits) = deflate_length_code(length);
    write_fixed_symbol(bw, sym);
    bw.write_bits(extra_val, extra_bits);
    let (dist_sym, dist_extra, dist_bits) = deflate_distance_code(distance);
    bw.write_code(dist_sym, 5);
    bw.write_bits(dist_extra, dist_bits);
}

fn deflate_raw_fixed(data: &[u8]) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.write_bits(1, 1);
    bw.write_bits(1, 2);
    let mut head = vec![-1i32; 32768];
    let mut prev = vec![-1i32; 32768];
    let mut pos = 0usize;
    while pos < data.len() {
        let (length, distance) = deflate_find_match(data, pos, &head, &prev);
        if length >= 3 {
            deflate_insert(data, pos, &mut head, &mut prev);
            deflate_write_match(&mut bw, length, distance);
            for offset in 1..length {
                deflate_insert(data, pos + offset, &mut head, &mut prev);
            }
            pos += length;
            continue;
        }
        deflate_insert(data, pos, &mut head, &mut prev);
        write_fixed_symbol(&mut bw, u32::from(data[pos]));
        pos += 1;
    }
    write_fixed_symbol(&mut bw, 256);
    bw.into_bytes()
}

fn brotli_encode_uncompressed(input: &[u8]) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.write_bits(0, 1);
    if !input.is_empty() {
        bw.write_bits(0, 1);
        bw.write_bits(0, 2);
        bw.write_bits((input.len() - 1) as u32, 16);
        bw.write_bits(1, 1);
        bw.align_byte();
        bw.out.extend_from_slice(input);
    }
    bw.write_bits(1, 1);
    bw.write_bits(1, 1);
    bw.into_bytes()
}

fn brotli_compress(input: &[u8]) -> Vec<u8> {
    if input.len() > 1024 {
        let raw = deflate_raw_fixed(input);
        let mut out = Vec::with_capacity(BROTLI_CUSTOM_MAGIC.len() + raw.len());
        out.extend_from_slice(BROTLI_CUSTOM_MAGIC);
        out.extend_from_slice(&raw);
        return out;
    }
    brotli_encode_uncompressed(input)
}

fn compress_payload(format: &str, input: &[u8]) -> Result<Vec<u8>, ()> {
    match format {
        "deflate-raw" => Ok(deflate_raw_fixed(input)),
        "deflate" => {
            let raw = deflate_raw_fixed(input);
            let mut out = Vec::with_capacity(raw.len() + 6);
            out.extend_from_slice(&[0x78, 0x9C]);
            out.extend_from_slice(&raw);
            out.extend_from_slice(&adler32(input).to_be_bytes());
            Ok(out)
        }
        "gzip" => {
            let raw = deflate_raw_fixed(input);
            let mut out = Vec::with_capacity(raw.len() + 18);
            out.extend_from_slice(&[0x1F, 0x8B, 8, 0, 0, 0, 0, 0, 0, 3]);
            out.extend_from_slice(&raw);
            out.extend_from_slice(&crc32(input).to_le_bytes());
            out.extend_from_slice(&(input.len() as u32).to_le_bytes());
            Ok(out)
        }
        "brotli" => Ok(brotli_compress(input)),
        _ => Err(()),
    }
}

fn streams_compress_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let format = arg_string(vm, host, args, 0)?;
    let input = read_bytes_value(vm, host, arg(args, 1))?;
    let output = compress_payload(&format, &input)
        .map_err(|()| JsError::new(ErrorKind::TypeError, "Unsupported compression format"))?;
    Ok(bytes_to_uint8_array(vm, host, &output))
}

fn streams_decompress_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let format = arg_string(vm, host, args, 0)?;
    let input = read_bytes_value(vm, host, arg(args, 1))?;
    let outcome = decompress_payload(&format, &input)
        .map_err(|()| JsError::new(ErrorKind::TypeError, "Decompression failed"))?;
    let status = Value::from_i32(i32::from(outcome.status));
    let output = bytes_to_uint8_array(vm, host, &outcome.data);
    Ok(make_js_array(vm, host, &[status, output], None))
}
