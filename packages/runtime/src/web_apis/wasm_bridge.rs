// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Host-bridged `WebAssembly` JS/Web API backed by workerd's native V8 `WebAssembly` engine
//! through a single synchronous `env.rt_wasm_host_call` Wasm import.

use std::cell::Cell;
#[cfg(all(not(target_arch = "wasm32"), test))]
use std::cell::RefCell;
#[cfg(all(not(target_arch = "wasm32"), test))]
use std::rc::Rc;

use wind::builtins::typed_array::view::{buffer_byte_len, view_parts, write_view_bytes};
use wind::builtins::typed_array_ops::TypedArrayKind;
use wind::error::{ErrorKind, JsError};
use wind::heap::ObjectKind;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::{Vm, is_callable};

use super::headers::value_to_bytes;
use super::helpers::{arg, arg_string, global_object_id, str_value, value_to_number};

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn rt_wasm_host_call(
        req_ptr: *const u8,
        req_len: u32,
        bin_ptr: *mut u8,
        bin_len: u32,
        out_pair: *mut u32,
    ) -> u32;
    fn rt_wasm_call_num(
        fn_id: u32,
        argc: u32,
        a0: f64,
        a1: f64,
        a2: f64,
        a3: f64,
        out_f64: *mut f64,
    ) -> u32;
}

// Active VM/host pointers while inside a synchronous `rt_wasm_host_call`, enabling re-entrant
// JS-imported callbacks from Wasm via `rt_wasm_invoke_cb` without aliasing the engine RefCell.
#[derive(Clone, Copy)]
struct ActiveCall {
    vm: *mut Vm,
    host: *mut (dyn HostHooks<Vm> + 'static),
}

thread_local! {
    static ACTIVE_CALL: Cell<Option<ActiveCall>> = const { Cell::new(None) };
}

struct ActiveCallGuard {
    prev: Option<ActiveCall>,
}

impl ActiveCallGuard {
    fn enter(vm: *mut Vm, host: *mut (dyn HostHooks<Vm> + 'static)) -> Self {
        let prev = ACTIVE_CALL.with(|cell| cell.replace(Some(ActiveCall { vm, host })));
        Self { prev }
    }
}

impl Drop for ActiveCallGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        ACTIVE_CALL.with(|cell| cell.set(prev));
    }
}

struct RestoreActive(ActiveCall);

impl Drop for RestoreActive {
    fn drop(&mut self) {
        ACTIVE_CALL.with(|cell| cell.set(Some(self.0)));
    }
}

/// Hands VM access to a host call and takes it back, so no second `&mut Vm` exists.
fn hand_over<'a, R>(
    vm: &'a mut Vm,
    host: &'a mut dyn HostHooks<Vm>,
    f: impl FnOnce() -> R,
) -> (R, &'a mut Vm, &'a mut dyn HostHooks<Vm>) {
    let vm_ptr = std::ptr::from_mut(vm);
    let host_raw = std::ptr::from_mut(host);
    let host_ptr: *mut (dyn HostHooks<Vm> + 'static) =
        unsafe { std::mem::transmute::<*mut dyn HostHooks<Vm>, _>(host_raw) };
    let guard = ActiveCallGuard::enter(vm_ptr, host_ptr);
    let out = f();
    drop(guard);
    let vm = unsafe { &mut *vm_ptr };
    let host: &'a mut dyn HostHooks<Vm> = unsafe { &mut *host_ptr };
    (out, vm, host)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn invoke_host_raw(req: &str, bin: &mut [u8]) -> Option<String> {
    let mut out_pair = [0u32; 2];
    let ok = unsafe {
        rt_wasm_host_call(
            req.as_ptr(),
            req.len() as u32,
            bin.as_mut_ptr(),
            bin.len() as u32,
            out_pair.as_mut_ptr(),
        )
    };
    if ok == 0 {
        return None;
    }
    let ptr = out_pair[0] as *mut u8;
    let len = out_pair[1] as usize;
    if ptr.is_null() || len == 0 {
        return Some(String::new());
    }
    let slice = unsafe { crate::ffi::bytes(ptr, len) };
    let text = String::from_utf8_lossy(slice).into_owned();
    unsafe { crate::rt_dealloc(ptr, len) };
    Some(text)
}

#[cfg(all(not(target_arch = "wasm32"), test))]
type TestHostRaw = Rc<dyn Fn(&str, &mut [u8]) -> Option<String>>;
#[cfg(all(not(target_arch = "wasm32"), test))]
type TestHostNum = Rc<dyn Fn(u32, u32, [f64; 4]) -> (u32, f64)>;

#[cfg(all(not(target_arch = "wasm32"), test))]
thread_local! {
    pub(crate) static TEST_HOST_RAW: RefCell<Option<TestHostRaw>> = const { RefCell::new(None) };
    static TEST_HOST_NUM: RefCell<Option<TestHostNum>> = const { RefCell::new(None) };
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn invoke_host_raw(req: &str, bin: &mut [u8]) -> Option<String> {
    #[cfg(test)]
    {
        let hook = TEST_HOST_RAW.with(|cell| cell.borrow().clone());
        if let Some(hook) = hook {
            return hook(req, bin);
        }
    }
    #[cfg(not(test))]
    let _ = (req, bin);
    None
}

#[cfg(target_arch = "wasm32")]
fn invoke_host_num(fn_id: u32, argc: u32, a: [f64; 4]) -> (u32, f64) {
    let mut out = 0.0f64;
    let status = unsafe { rt_wasm_call_num(fn_id, argc, a[0], a[1], a[2], a[3], &mut out) };
    (status, out)
}

#[cfg(not(target_arch = "wasm32"))]
fn invoke_host_num(fn_id: u32, argc: u32, a: [f64; 4]) -> (u32, f64) {
    #[cfg(test)]
    {
        let hook = TEST_HOST_NUM.with(|cell| cell.borrow().clone());
        if let Some(hook) = hook {
            return hook(fn_id, argc, a);
        }
    }
    #[cfg(not(test))]
    let _ = (fn_id, argc, a);
    (0, 0.0)
}

/// Fills `out` from the host CSPRNG; false when the host has no secure source.
#[cfg(target_arch = "wasm32")]
pub(crate) fn host_random_bytes(out: &mut [u8]) -> bool {
    if out.is_empty() {
        return true;
    }
    let req = "{\"op\":\"random_bytes\"}";
    invoke_host_raw(req, out).is_some_and(|resp| resp.starts_with("{\"ok\":true"))
}

/// Fills `out` from OS-seeded host entropy for native test hosts.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn host_random_bytes(out: &mut [u8]) -> bool {
    use core::hash::BuildHasher;
    let state = std::collections::hash_map::RandomState::new();
    for (index, chunk) in out.chunks_mut(8).enumerate() {
        let word = state.hash_one(index as u64).to_le_bytes();
        chunk.copy_from_slice(&word[..chunk.len()]);
    }
    true
}

fn wasm_call_num_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let fn_id = value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0) as u32;
    let argc = (args.len().saturating_sub(1)).min(4);
    let mut a = [0.0f64; 4];
    for (i, slot) in a.iter_mut().take(argc).enumerate() {
        let v = arg(args, i + 1);
        if let Some(n) = v.as_f64() {
            *slot = n;
        } else if let Some(n) = v.as_i32() {
            *slot = f64::from(n);
        } else if v.is_undefined() {
            *slot = f64::NAN;
        } else {
            return Ok(Value::NULL);
        }
    }
    let ((status, out), _vm, _host) =
        hand_over(vm, host, || invoke_host_num(fn_id, argc as u32, a));
    match status {
        1 => Ok(Value::from_number(out)),
        2 => Ok(Value::UNDEFINED),
        // Sentinel `false` tells JS wrapper to fall back to JSON path (throw/BigInt/object/array).
        _ => Ok(Value::FALSE),
    }
}

fn wasm_host_call_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let req = arg_string(vm, host, args, 0)?;
    let bin_arg = arg(args, 1);
    let mut bin = if bin_arg.is_object() {
        value_to_bytes(vm, host, bin_arg)?
    } else {
        Vec::new()
    };
    let (resp, vm, _host) = hand_over(vm, host, || invoke_host_raw(&req, &mut bin));
    match resp {
        Some(resp) => Ok(str_value(vm, &resp)),
        None => Ok(Value::NULL),
    }
}

fn wasm_mem_read_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0) as u32;
    let dst = arg(args, 1);
    let byte_len = value_to_number(vm, host, arg(args, 2))
        .unwrap_or(0.0)
        .max(0.0) as usize;
    if byte_len == 0 || !dst.is_object() {
        return Ok(Value::TRUE);
    }
    let dst_len = destination_byte_len(vm, dst).unwrap_or(0);
    let len_req = format!("{{\"op\":\"mem_len\",\"id\":{id}}}");
    let read_req = format!("{{\"op\":\"mem_read\",\"id\":{id}}}");
    let (read, vm, _host) = hand_over(vm, host, || {
        let len_text = invoke_host_raw(&len_req, &mut [])?;
        let mem_len = usize::try_from(json_u64_field(&len_text, "len")?).unwrap_or(usize::MAX);
        let want = byte_len.min(mem_len);
        let mut buf = vec![0u8; want.min(dst_len)];
        invoke_host_raw(&read_req, &mut buf).map(|_| (buf, want))
    });
    let Some((buf, want)) = read else {
        return Ok(Value::FALSE);
    };
    if want > dst_len || !write_view_bytes(vm, dst, 0, &buf) {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "Failed to write WebAssembly memory bytes into destination",
        ));
    }
    Ok(Value::TRUE)
}

fn destination_byte_len(vm: &Vm, dst: Value) -> Option<usize> {
    let id = dst.as_object()?;
    match vm.heap.kind_of(id) {
        ObjectKind::ArrayBuffer => Some(buffer_byte_len(vm, id)),
        ObjectKind::TypedArray => {
            let parts = view_parts(vm, id)?;
            match TypedArrayKind::from_code(parts.kind) {
                Some(kind) => (parts.length as usize).checked_mul(kind.elem_size() as usize),
                None if parts.kind == 0xFF => Some(parts.length as usize),
                None => None,
            }
        }
        _ => None,
    }
}

fn json_u64_field(text: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\":");
    let start = text.find(&needle)? + needle.len();
    let rest = text[start..].trim_start();
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// Re-entry point invoked by `worker.js` when a host Wasm module calls a JS-imported function.
/// Writes a UTF-8 JSON result via `rt_alloc` into `out_pair[0..2]` and returns `1` on success.
pub(crate) fn handle_wasm_invoke_cb(
    cb_id: u32,
    args_ptr: *const u8,
    args_len: u32,
    out_pair: *mut u32,
) -> u32 {
    let Some(active) = ACTIVE_CALL.with(|cell| cell.replace(None)) else {
        return 0;
    };
    let _restore = RestoreActive(active);
    let args_json = if args_ptr.is_null() || args_len == 0 {
        "[]"
    } else {
        let bytes = unsafe { crate::ffi::bytes(args_ptr, args_len as usize) };
        std::str::from_utf8(bytes).unwrap_or("[]")
    };
    let (vm, host) = unsafe { (&mut *active.vm, &mut *active.host) };
    let atom = vm.intern("__ksWasmInvokeCb");
    let cb_fn = vm.hidden_global(atom).unwrap_or(Value::UNDEFINED);
    let result_json = if is_callable(vm, cb_fn) {
        let id_val = Value::from_u32(cb_id);
        let args_val = str_value(vm, args_json);
        match vm.call_value(cb_fn, Value::UNDEFINED, &[id_val, args_val], host) {
            Ok(val) => match val.as_string() {
                Some(sid) => vm.heap.string_lossy(sid).unwrap_or_default(),
                None => "{\"ok\":true,\"v\":{\"t\":\"u\"}}".to_owned(),
            },
            Err(err) => {
                let msg = format!("{err:?}")
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"");
                format!("{{\"ok\":false,\"errKind\":\"Error\",\"message\":\"{msg}\"}}")
            }
        }
    } else {
        "{\"ok\":false,\"errKind\":\"TypeError\",\"message\":\"callback dispatcher missing\"}"
            .to_owned()
    };
    let bytes = result_json.as_bytes();
    let ptr = crate::rt_alloc(bytes.len());
    if ptr.is_null() && !bytes.is_empty() {
        return 0;
    }
    if !bytes.is_empty() {
        unsafe { crate::ffi::bytes_mut(ptr, bytes.len()) }.copy_from_slice(bytes);
    }
    if let Some(pair) = unsafe { crate::ffi::pair_mut(out_pair) } {
        pair[0] = ptr as u32;
        pair[1] = bytes.len() as u32;
    }
    1
}

/// Installs the bridge with its natives and dispatcher kept off the page's globals.
pub(super) fn install_webassembly(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let host_call_atom = vm.intern("wasmHostCall");
    let host_call = vm.register_native(host_call_atom, wasm_host_call_native);
    let host_num_atom = vm.intern("wasmCallNum");
    let host_call_num = vm.register_native(host_num_atom, wasm_call_num_native);
    let host_mem_atom = vm.intern("wasmMemRead");
    let host_mem_read = vm.register_native(host_mem_atom, wasm_mem_read_native);
    let Ok(factory) = vm.eval_source(WEBASSEMBLY_JS, host) else {
        return;
    };
    let global = Value::from_object(global_object_id(vm));
    let args = [global, host_call, host_call_num, host_mem_read];
    let Ok(invoke_cb) = vm.call_value(factory, Value::UNDEFINED, &args, host) else {
        return;
    };
    let invoke_atom = vm.intern("__ksWasmInvokeCb");
    vm.declare_hidden(invoke_atom, invoke_cb);
}

#[cfg(test)]
mod tests;

const WEBASSEMBLY_JS: &str = r##"(function(g, hostCall, hostCallNum, hostMemRead){
"use strict";
// Originals captured before page script; bridge internals stay in this closure.
var globalObj = g;
var jsonStringify = g.JSON.stringify;
var jsonParse = g.JSON.parse;
var arrayBufferIsView = g.ArrayBuffer.isView;
var promiseResolve = g.Promise.resolve;
var promiseThen = g.Promise.prototype.then;
var reflectApply = g.Reflect.apply;
var arrayBufferTransfer = g.ArrayBuffer.prototype.transfer;
g = {
  Object: g.Object,
  Symbol: g.Symbol,
  Float64Array: g.Float64Array,
  Uint32Array: g.Uint32Array,
  WeakMap: g.WeakMap,
  BigInt: g.BigInt,
  Number: g.Number,
  Math: g.Math,
  TypeError: g.TypeError,
  RangeError: g.RangeError,
  Error: g.Error,
  Array: g.Array,
  ArrayBuffer: g.ArrayBuffer,
  Uint8Array: g.Uint8Array,
  SharedArrayBuffer: g.SharedArrayBuffer,
  Promise: g.Promise,
  atob: g.atob,
};

var defProp = g.Object.defineProperty;
var setProto = g.Object.setPrototypeOf;
var symTag = g.Symbol && g.Symbol.toStringTag;
var objectCreate = g.Object.create;
var objectFreeze = g.Object.freeze;
var objectIs = g.Object.is;
var weakGet = g.WeakMap.prototype.get;
var weakSet = g.WeakMap.prototype.set;
var arrayPush = g.Array.prototype.push;
var hasOwn = g.Object.prototype.hasOwnProperty;
function own(o, k) { return reflectApply(hasOwn, o, [k]); }
function field(o, k) { return own(o, k) ? o[k] : undefined; }
function need(res, k) {
  if (!own(res, k)) throw new CompileError("WebAssembly host bridge reply is missing " + k);
  return res[k];
}
function hid(o) {
  if (!own(o, "_id")) throw new g.TypeError("Illegal invocation");
  return o._id;
}
function obj() {
  var o = objectCreate(null);
  for (var i = 0; i < arguments.length; i += 2) o[arguments[i]] = arguments[i + 1];
  return o;
}
function push(list, value) { reflectApply(arrayPush, list, [value]); }
function wmGet(map, key) { return reflectApply(weakGet, map, [key]); }
function wmSet(map, key, value) { reflectApply(weakSet, map, [key, value]); }
function nullArray(n) { var a = new g.Array(n); setProto(a, null); return a; }

function detachBuffer(buf) {
  if (!buf || typeof arrayBufferTransfer !== "function") return;
  try { reflectApply(arrayBufferTransfer, buf, [0]); } catch (e) {}
}
function resolvedPromise(value) {
  return reflectApply(promiseResolve, g.Promise, [value]);
}
function thenPromise(promise, fn) {
  return reflectApply(promiseThen, promise, [fn]);
}

function setFnInfo(fn, name, length) {
  try {
    defProp(fn, "name", { value: name, writable: false, enumerable: false, configurable: true });
    if (typeof length === "number") {
      defProp(fn, "length", { value: length, writable: false, enumerable: false, configurable: true });
    }
  } catch (e) {}
}

// Reusable IEEE-754 float64 bit-packing scratch for exact NaN / -0 / Infinity round-trips.
var f64Scratch = new g.Float64Array(1);
var u32Scratch = new g.Uint32Array(f64Scratch.buffer);

// Handle <-> wrapper caches and JS callback/externref identity tables.
var handleToObj = objectCreate(null);
var objToHandle = new g.WeakMap();
var cbList = [null];
var cbToId = new g.WeakMap();
var refList = [null];
var refToId = new g.WeakMap();
var trackedMemories = [];

function registerCallback(fn) {
  var id = wmGet(cbToId, fn);
  if (id) return id;
  id = cbList.length;
  push(cbList, fn);
  wmSet(cbToId, fn, id);
  return id;
}

function registerExternRef(obj) {
  var id = wmGet(refToId, obj);
  if (id) return id;
  id = refList.length;
  push(refList, obj);
  wmSet(refToId, obj, id);
  return id;
}

function isObjectOrFn(v) {
  return (v !== null && typeof v === "object") || typeof v === "function";
}

function toWasmBigInt(v) {
  if (typeof v === "bigint") return v;
  var prim = v;
  if (isObjectOrFn(v)) {
    var fn = v.valueOf;
    if (typeof fn === "function") {
      var r = reflectApply(fn, v, []);
      if (!isObjectOrFn(r)) prim = r;
    }
    if (isObjectOrFn(prim)) {
      fn = v.toString;
      if (typeof fn === "function") {
        var r2 = reflectApply(fn, v, []);
        if (!isObjectOrFn(r2)) prim = r2;
      }
    }
    if (isObjectOrFn(prim)) {
      throw new g.TypeError("Cannot convert object to primitive value");
    }
  }
  if (typeof prim === "bigint") return prim;
  if (typeof prim === "boolean") return prim ? g.BigInt(1) : g.BigInt(0);
  if (typeof prim === "string") return g.BigInt(prim);
  throw new g.TypeError("Cannot convert value to a BigInt");
}

function toWasmGlobalValue(v, type) {
  if (type === "i64") return toWasmBigInt(v);
  if (type === "externref" || type === "funcref" || type === "anyfunc" || type === "exnref") {
    return v;
  }
  if (typeof v === "bigint") {
    throw new g.TypeError("Cannot convert a BigInt value to a number");
  }
  return +v;
}

function toEnforceRangeUint32(v) {
  if (typeof v === "bigint") {
    throw new g.TypeError("Cannot convert a BigInt value to a number");
  }
  var n = +v;
  if (g.Number.isNaN(n) || !g.Number.isFinite(n) || n < 0 || n > 4294967295) {
    throw new g.TypeError("Value is outside the range of unsigned long");
  }
  return n < 0 ? g.Math.ceil(n) : g.Math.floor(n);
}

function callHost(req, bin) {
  var raw = hostCall(jsonStringify(req), bin || null);
  if (raw === null || raw === undefined) {
    throw new CompileError("WebAssembly host bridge is unavailable");
  }
  var res = jsonParse(raw);
  if (!res || typeof res !== "object" || !own(res, "ok")) {
    throw new CompileError("WebAssembly host bridge reply is invalid");
  }
  if (res.ok !== true) {
    throw makeHostError(res);
  }
  return res;
}

function syncAllToHost() {
  for (var i = 0; i < trackedMemories.length; i++) {
    var m = trackedMemories[i];
    if (!m || !m._buf) continue;
    var view = new g.Uint8Array(m._buf);
    if (view.byteLength > 0) {
      hostCall(jsonStringify(obj("op", "mem_write", "id", hid(m))), view);
    }
  }
}

function syncAllFromHost() {
  for (var i = 0; i < trackedMemories.length; i++) {
    var m = trackedMemories[i];
    if (!m || !m._buf) continue;
    var info = callHost(obj("op", "mem_len", "id", hid(m)));
    var len = need(info, "len");
    if (len !== m._buf.byteLength) {
      var old = m._buf;
      m._buf = new g.ArrayBuffer(len);
      detachBuffer(old);
    }
    if (len > 0) {
      var view = new g.Uint8Array(m._buf);
      hostMemRead(hid(m), view, len);
    }
  }
}

function encodeVal(v) {
  if (v === undefined) return obj("t", "u");
  if (v === null) return obj("t", "nl");
  var ty = typeof v;
  if (ty === "boolean") return obj("t", "b", "v", v);
  if (ty === "bigint") return obj("t", "bi", "v", v.toString());
  if (ty === "string") return obj("t", "s", "v", v);
  if (ty === "number") {
    if (g.Number.isNaN(v) || !g.Number.isFinite(v) || objectIs(v, -0)) {
      f64Scratch[0] = v;
      return obj("t", "nb", "lo", u32Scratch[0], "hi", u32Scratch[1]);
    }
    return obj("t", "n", "v", v);
  }
  var h = wmGet(objToHandle, v);
  if (h) return obj("t", "h", "id", h);
  if (ty === "function") return obj("t", "cb", "id", registerCallback(v));
  return obj("t", "ref", "id", registerExternRef(v));
}

function decodeVal(d) {
  if (!d || typeof d !== "object" || !own(d, "t")) return undefined;
  switch (d.t) {
    case "u": return undefined;
    case "nl": return null;
    case "b": return !!field(d, "v");
    case "n": return field(d, "v");
    case "nb":
      u32Scratch[0] = field(d, "lo") >>> 0;
      u32Scratch[1] = field(d, "hi") >>> 0;
      return f64Scratch[0];
    case "bi": return g.BigInt(field(d, "v"));
    case "s": return field(d, "v");
    case "cb": return cbList[field(d, "id")];
    case "ref": return refList[field(d, "id")];
    case "arr": {
      var items = field(d, "v");
      if (!items || typeof items !== "object") return undefined;
      var out = new g.Array(items.length);
      for (var i = 0; i < items.length; i++) out[i] = decodeVal(items[i]);
      return out;
    }
    case "h": return wrapHandle(field(d, "id"), field(d, "kind"), field(d, "meta"));
    default: return undefined;
  }
}

function hasAnyTouchedMemory() {
  for (var i = 0; i < trackedMemories.length; i++) {
    if (trackedMemories[i] && trackedMemories[i]._buf) return true;
  }
  return false;
}

function wrapWasmFunction(id, meta) {
  var fn = function() {
    var argc = arguments.length;
    if (argc <= 4 && typeof hostCallNum === "function") {
      var allNum = true;
      for (var k = 0; k < argc; k++) {
        if (typeof arguments[k] !== "number") { allNum = false; break; }
      }
      if (allNum) {
        var syncMem = hasAnyTouchedMemory();
        if (syncMem) syncAllToHost();
        var fast = argc === 0 ? hostCallNum(id)
          : argc === 1 ? hostCallNum(id, arguments[0])
          : argc === 2 ? hostCallNum(id, arguments[0], arguments[1])
          : argc === 3 ? hostCallNum(id, arguments[0], arguments[1], arguments[2])
          : hostCallNum(id, arguments[0], arguments[1], arguments[2], arguments[3]);
        if (fast !== false) {
          if (syncMem) syncAllFromHost();
          return fast;
        }
        try {
          var fallback = callHost(obj("op", "take_last_call"));
          if (syncMem) syncAllFromHost();
          return decodeVal(need(fallback, "v"));
        } catch (e) {
          if (syncMem) syncAllFromHost();
          throw e;
        }
      }
    }
    var args = nullArray(argc);
    for (var i = 0; i < argc; i++) args[i] = encodeVal(arguments[i]);
    syncAllToHost();
    try {
      var res = callHost(obj("op", "call_fn", "id", id, "args", args));
      syncAllFromHost();
      return decodeVal(need(res, "v"));
    } catch (e) {
      syncAllFromHost();
      throw e;
    }
  };
  if (meta && typeof meta.length === "number") {
    try { defProp(fn, "length", { value: meta.length, configurable: true }); } catch (e) {}
  }
  if (meta && typeof meta.name === "string") {
    try { defProp(fn, "name", { value: meta.name, configurable: true }); } catch (e) {}
  }
  handleToObj[id] = fn;
  wmSet(objToHandle, fn, id);
  return fn;
}

function wrapHandle(id, kind, meta) {
  var existing = handleToObj[id];
  if (existing) return existing;
  if (kind === "function") return wrapWasmFunction(id, meta);
  var proto =
    kind === "module" ? Module.prototype :
    kind === "instance" ? Instance.prototype :
    kind === "memory" ? Memory.prototype :
    kind === "table" ? Table.prototype :
    kind === "global" ? Global.prototype :
    kind === "tag" ? Tag.prototype :
    kind === "exception" ? WasmException.prototype :
    g.Object.prototype;
  var obj = objectCreate(proto);
  defProp(obj, "_id", { value: id, writable: false, enumerable: false, configurable: false });
  if (kind === "memory") {
    defProp(obj, "_buf", { value: null, writable: true, enumerable: false, configurable: true });
    push(trackedMemories, obj);
  }
  handleToObj[id] = obj;
  wmSet(objToHandle, obj, id);
  return obj;
}

function makeSubError(name) {
  var ctor = function(message) {
    if (!(this instanceof ctor)) {
      return new ctor(message);
    }
    var err = new g.Error(message === undefined ? "" : String(message));
    setProto(err, ctor.prototype);
    if (message !== undefined) {
      defProp(err, "message", { value: String(message), writable: true, enumerable: false, configurable: true });
    }
    return err;
  };
  ctor.prototype = objectCreate(g.Error.prototype);
  defProp(ctor.prototype, "constructor", { value: ctor, writable: true, enumerable: false, configurable: true });
  defProp(ctor.prototype, "name", { value: name, writable: true, enumerable: false, configurable: true });
  defProp(ctor.prototype, "message", { value: "", writable: true, enumerable: false, configurable: true });
  setProto(ctor, g.Error);
  try { defProp(ctor, "name", { value: name, configurable: true }); } catch (e) {}
  try { defProp(ctor, "length", { value: 1, configurable: true }); } catch (e) {}
  return ctor;
}

var CompileError = makeSubError("CompileError");
var LinkError = makeSubError("LinkError");
var RuntimeError = makeSubError("RuntimeError");

function makeHostError(res) {
  var k = field(res, "errKind");
  if (k === "Exception" && own(res, "handleId")) {
    return wrapHandle(res.handleId, "exception", null);
  }
  var msg = field(res, "message");
  if (k === "CompileError") return new CompileError(msg);
  if (k === "LinkError") return new LinkError(msg);
  if (k === "RuntimeError") return new RuntimeError(msg);
  if (k === "TypeError") return new g.TypeError(msg);
  if (k === "RangeError") return new g.RangeError(msg);
  if (k === "cb_ref" && own(res, "refId")) return refList[res.refId];
  return new g.Error(msg || "WebAssembly error");
}

var invokeCb = function(cbId, argsJson) {
  var fn = cbList[cbId];
  if (typeof fn !== "function") {
    return jsonStringify(obj("ok", false, "errKind", "TypeError", "message", "imported function missing"));
  }
  try {
    syncAllFromHost();
    var rawArgs = jsonParse(argsJson);
    var jsArgs = new g.Array(rawArgs.length);
    for (var i = 0; i < rawArgs.length; i++) jsArgs[i] = decodeVal(rawArgs[i]);
    var ret = reflectApply(fn, undefined, jsArgs);
    syncAllToHost();
    return jsonStringify(obj("ok", true, "v", encodeVal(ret)));
  } catch (e) {
    syncAllToHost();
    if (e instanceof WasmException) {
      return jsonStringify(obj("ok", false, "errKind", "Exception", "handleId", hid(e)));
    }
    var kind =
      e instanceof CompileError ? "CompileError" :
      e instanceof LinkError ? "LinkError" :
      e instanceof RuntimeError ? "RuntimeError" :
      e instanceof g.TypeError ? "TypeError" :
      e instanceof g.RangeError ? "RangeError" : "cb_ref";
    if (kind === "cb_ref" && isObjectOrFn(e)) {
      return jsonStringify(obj("ok", false, "errKind", "cb_ref", "refId", registerExternRef(e), "message", String(e)));
    }
    return jsonStringify(obj("ok", false, "errKind", kind, "message", e && e.message !== undefined ? String(e.message) : String(e)));
  }
};

function toBytes(source) {
  if (source instanceof g.ArrayBuffer) {
    return new g.Uint8Array(source);
  }
  if (typeof g.SharedArrayBuffer === "function" && source instanceof g.SharedArrayBuffer) {
    throw new g.TypeError("WebAssembly buffer source cannot be a SharedArrayBuffer");
  }
  if (arrayBufferIsView(source)) {
    if (typeof g.SharedArrayBuffer === "function" && source.buffer instanceof g.SharedArrayBuffer) {
      throw new g.TypeError("WebAssembly buffer source cannot be a SharedArrayBuffer");
    }
    return new g.Uint8Array(source.buffer, source.byteOffset, source.byteLength);
  }
  throw new g.TypeError("Argument must be a BufferSource");
}

function encodeDescriptor(desc, keys) {
  if (!desc || (typeof desc !== "object" && typeof desc !== "function")) {
    throw new g.TypeError("Descriptor must be an object");
  }
  var out = objectCreate(null);
  for (var i = 0; i < keys.length; i++) {
    var k = keys[i];
    var v = desc[k];
    if (v === undefined) continue;
    if (k === "initial" || k === "maximum") {
      out[k] = typeof v === "bigint" ? encodeVal(v) : encodeVal(g.Number(v));
    } else if (k === "shared" || k === "mutable") {
      out[k] = encodeVal(!!v);
    } else if (k === "parameters") {
      if (v && typeof v[g.Symbol.iterator] === "function") {
        var arr = nullArray(0);
        var it = v[g.Symbol.iterator]();
        for (;;) {
          var step = it.next();
          if (step.done) break;
          push(arr, encodeVal(String(step.value)));
        }
        out[k] = obj("t", "arr", "v", arr);
      } else {
        throw new g.TypeError("parameters must be iterable");
      }
    } else {
      out[k] = encodeVal(String(v));
    }
  }
  return out;
}

function resolveImports(mod, importObject) {
  if (importObject !== undefined && (importObject === null || typeof importObject !== "object")) {
    throw new g.TypeError("Imports argument must be present and must be an object");
  }
  var impInfo = mod._imports || need(callHost(obj("op", "mod_imports", "id", hid(mod))), "imports");
  if (!impInfo || impInfo.length === 0) return nullArray(0);
  if (importObject === undefined) {
    throw new g.TypeError("Imports argument must be present and must be an object");
  }
  var resolved = nullArray(0);
  for (var i = 0; i < impInfo.length; i++) {
    var imp = impInfo[i];
    var modObj = importObject[imp.module];
    if (modObj === null || (typeof modObj !== "object" && typeof modObj !== "function")) {
      throw new g.TypeError("Import module '" + imp.module + "' is not an object");
    }
    var val = modObj[imp.name];
    push(resolved, obj("module", imp.module, "name", imp.name, "kind", imp.kind, "val", encodeVal(val)));
  }
  return resolved;
}

function Module(bytes) {
  if (!(this instanceof Module)) throw new g.TypeError("WebAssembly.Module must be invoked with 'new'");
  var u8 = toBytes(bytes);
  var gate = callHost(obj("op", "script_gate", "kind", "wasm-unsafe-eval"));
  if (!own(gate, "allowed") || gate.allowed !== true) {
    throw new CompileError(own(gate, "message") ? gate.message : "Refused to execute script.");
  }
  var res = callHost(obj("op", "new_module"), u8);
  var id = need(res, "id");
  defProp(this, "_id", { value: id, writable: false, enumerable: false, configurable: false });
  defProp(this, "_imports", { value: field(res, "imports") || null, writable: false, enumerable: false, configurable: false });
  handleToObj[id] = this;
  wmSet(objToHandle, this, id);
}
Module.exports = function(mod) {
  if (!(mod instanceof Module)) throw new g.TypeError("Argument 0 must be a WebAssembly.Module");
  return need(callHost(obj("op", "mod_exports", "id", hid(mod))), "exports");
};
Module.imports = function(mod) {
  if (!(mod instanceof Module)) throw new g.TypeError("Argument 0 must be a WebAssembly.Module");
  return need(callHost(obj("op", "mod_imports", "id", hid(mod))), "imports");
};
Module.customSections = function(mod, name) {
  if (!(mod instanceof Module)) throw new g.TypeError("Argument 0 must be a WebAssembly.Module");
  var res = callHost(obj("op", "mod_custom_sections", "id", hid(mod), "name", String(name)));
  var sections = need(res, "sections");
  var out = [];
  for (var i = 0; i < sections.length; i++) {
    var raw = g.atob(sections[i]);
    var buf = new g.ArrayBuffer(raw.length);
    var u8 = new g.Uint8Array(buf);
    for (var j = 0; j < raw.length; j++) u8[j] = raw.charCodeAt(j);
    push(out, buf);
  }
  return out;
};
setFnInfo(Module.exports, "exports", 1);
setFnInfo(Module.imports, "imports", 1);
setFnInfo(Module.customSections, "customSections", 2);

function buildExportsObject(instId, list) {
  var exportsObj = objectCreate(null);
  for (var i = 0; i < list.length; i++) {
    var e = list[i];
    exportsObj[e.name] = wrapHandle(e.id, e.kind, e.meta);
  }
  return objectFreeze(exportsObj);
}

function Instance(mod, importObject) {
  if (!(this instanceof Instance)) throw new g.TypeError("WebAssembly.Instance must be invoked with 'new'");
  if (!(mod instanceof Module)) throw new g.TypeError("Argument 0 must be a WebAssembly.Module");
  var modId = hid(mod);
  var resolved = resolveImports(mod, importObject);
  syncAllToHost();
  var res = callHost(obj("op", "new_instance", "modId", modId, "imports", resolved));
  syncAllFromHost();
  var id = need(res, "id");
  defProp(this, "_id", { value: id, writable: false, enumerable: false, configurable: false });
  defProp(this, "_exports", { value: buildExportsObject(id, need(res, "exports")), writable: false, enumerable: false, configurable: false });
  handleToObj[id] = this;
  wmSet(objToHandle, this, id);
}
var instanceExportsGet = function() {
  if (!(this instanceof Instance)) throw new g.TypeError("Illegal invocation");
  return this._exports;
};
setFnInfo(instanceExportsGet, "get exports", 0);
defProp(Instance.prototype, "exports", {
  get: instanceExportsGet,
  enumerable: true,
  configurable: true,
});

function Memory(desc) {
  if (!(this instanceof Memory)) throw new g.TypeError("WebAssembly.Memory must be invoked with 'new'");
  var res = callHost(obj("op", "new_memory", "desc", encodeDescriptor(desc, ["address", "initial", "maximum", "shared"])));
  var id = need(res, "id");
  defProp(this, "_id", { value: id, writable: false, enumerable: false, configurable: false });
  defProp(this, "_buf", { value: null, writable: true, enumerable: false, configurable: true });
  handleToObj[id] = this;
  wmSet(objToHandle, this, id);
  push(trackedMemories, this);
}
var memoryBufferGet = function() {
  if (!(this instanceof Memory)) throw new g.TypeError("Illegal invocation");
  var id = hid(this);
  var info = callHost(obj("op", "mem_len", "id", id));
  var len = need(info, "len");
  if (!this._buf || this._buf.byteLength !== len) {
    var old = this._buf;
    this._buf = new g.ArrayBuffer(len);
    detachBuffer(old);
    if (len > 0) {
      hostMemRead(id, new g.Uint8Array(this._buf), len);
    }
  }
  return this._buf;
};
setFnInfo(memoryBufferGet, "get buffer", 0);
defProp(Memory.prototype, "buffer", {
  get: memoryBufferGet,
  enumerable: true,
  configurable: true,
});
Memory.prototype.grow = function(delta) {
  if (!(this instanceof Memory)) throw new g.TypeError("Illegal invocation");
  if (arguments.length < 1) {
    throw new g.TypeError("Failed to execute 'grow' on 'WebAssembly.Memory': 1 argument required, but only 0 present.");
  }
  var d = toEnforceRangeUint32(delta);
  syncAllToHost();
  var oldBuf = this._buf;
  var res = callHost(obj("op", "mem_grow", "id", hid(this), "delta", encodeVal(d)));
  detachBuffer(oldBuf);
  this._buf = null;
  return decodeVal(need(res, "v"));
};
setFnInfo(Memory.prototype.grow, "grow", 1);
Memory.prototype.toFixedLengthBuffer = function() {
  if (!(this instanceof Memory)) throw new g.TypeError("Illegal invocation");
  syncAllToHost();
  callHost(obj("op", "mem_to_fixed", "id", hid(this)));
  this._buf = null;
  return this.buffer;
};
Memory.prototype.toResizableBuffer = function() {
  if (!(this instanceof Memory)) throw new g.TypeError("Illegal invocation");
  syncAllToHost();
  callHost(obj("op", "mem_to_resizable", "id", hid(this)));
  this._buf = null;
  return this.buffer;
};

function Table(desc) {
  if (!(this instanceof Table)) throw new g.TypeError("WebAssembly.Table must be invoked with 'new'");
  var req = obj("op", "new_table", "desc", encodeDescriptor(desc, ["address", "element", "initial", "maximum"]), "hasValue", arguments.length >= 2);
  if (arguments.length >= 2) req.value = encodeVal(arguments[1]);
  var res = callHost(req);
  var id = need(res, "id");
  defProp(this, "_id", { value: id, writable: false, enumerable: false, configurable: false });
  handleToObj[id] = this;
  wmSet(objToHandle, this, id);
}
var tableLengthGet = function() {
  if (!(this instanceof Table)) throw new g.TypeError("Illegal invocation");
  return decodeVal(need(callHost(obj("op", "table_len", "id", hid(this))), "v"));
};
setFnInfo(tableLengthGet, "get length", 0);
defProp(Table.prototype, "length", {
  get: tableLengthGet,
  enumerable: true,
  configurable: true,
});
Table.prototype.get = function(index) {
  if (!(this instanceof Table)) throw new g.TypeError("Illegal invocation");
  return decodeVal(need(callHost(obj("op", "table_get", "id", hid(this), "index", encodeVal(index))), "v"));
};
Table.prototype.set = function(index, value) {
  if (!(this instanceof Table)) throw new g.TypeError("Illegal invocation");
  var req = obj("op", "table_set", "id", hid(this), "index", encodeVal(index), "hasValue", arguments.length >= 2);
  if (arguments.length >= 2) req.value = encodeVal(value);
  callHost(req);
};
Table.prototype.grow = function(delta, value) {
  if (!(this instanceof Table)) throw new g.TypeError("Illegal invocation");
  var req = obj("op", "table_grow", "id", hid(this), "delta", encodeVal(delta), "hasValue", arguments.length >= 2);
  if (arguments.length >= 2) req.value = encodeVal(value);
  return decodeVal(need(callHost(req), "v"));
};
setFnInfo(Table.prototype.get, "get", 1);
setFnInfo(Table.prototype.set, "set", 1);
setFnInfo(Table.prototype.grow, "grow", 1);

function Global(desc) {
  if (!(this instanceof Global)) throw new g.TypeError("WebAssembly.Global must be invoked with 'new'");
  if (!desc || (typeof desc !== "object" && typeof desc !== "function")) {
    throw new g.TypeError("Descriptor must be an object");
  }
  var mutable = !!desc.mutable;
  var valueType = String(desc.value);
  var hasValue = arguments.length >= 2 && arguments[1] !== undefined;
  var converted;
  if (hasValue) converted = toWasmGlobalValue(arguments[1], valueType);
  var req = obj("op", "new_global", "desc", obj("value", encodeVal(valueType), "mutable", encodeVal(mutable)), "hasValue", hasValue);
  if (hasValue) req.value = encodeVal(converted);
  var res = callHost(req);
  var id = need(res, "id");
  defProp(this, "_id", { value: id, writable: false, enumerable: false, configurable: false });
  defProp(this, "_immutable", { value: !mutable, writable: false, enumerable: false, configurable: false });
  defProp(this, "_type", { value: valueType, writable: false, enumerable: false, configurable: false });
  handleToObj[id] = this;
  wmSet(objToHandle, this, id);
}
var globalValueGet = function() {
  if (!(this instanceof Global)) throw new g.TypeError("Illegal invocation");
  return decodeVal(need(callHost(obj("op", "global_get", "id", hid(this))), "v"));
};
setFnInfo(globalValueGet, "get value", 0);
var globalValueSet = function(v) {
  if (!(this instanceof Global)) throw new g.TypeError("Illegal invocation");
  var id = hid(this);
  if (this._immutable) throw new g.TypeError("The global is immutable");
  var converted = toWasmGlobalValue(v, this._type);
  callHost(obj("op", "global_set", "id", id, "value", encodeVal(converted)));
};
setFnInfo(globalValueSet, "set value", 1);
defProp(Global.prototype, "value", {
  get: globalValueGet,
  set: globalValueSet,
  enumerable: true,
  configurable: true,
});
Global.prototype.valueOf = function() {
  if (!(this instanceof Global)) throw new g.TypeError("Illegal invocation");
  return this.value;
};
setFnInfo(Global.prototype.valueOf, "valueOf", 0);

function Tag(desc) {
  if (!(this instanceof Tag)) throw new g.TypeError("WebAssembly.Tag must be invoked with 'new'");
  var res = callHost(obj("op", "new_tag", "desc", encodeDescriptor(desc, ["parameters"])));
  var id = need(res, "id");
  defProp(this, "_id", { value: id, writable: false, enumerable: false, configurable: false });
  handleToObj[id] = this;
  wmSet(objToHandle, this, id);
}

function Exception(tag, payload) {
  if (!(this instanceof Exception)) throw new g.TypeError("WebAssembly.Exception must be invoked with 'new'");
  if (!(tag instanceof Tag)) throw new g.TypeError("Argument 0 must be a WebAssembly.Tag");
  var options = arguments[2];
  var arr = nullArray(0);
  if (payload && typeof payload[g.Symbol.iterator] === "function") {
    var it = payload[g.Symbol.iterator]();
    for (;;) {
      var step = it.next();
      if (step.done) break;
      push(arr, encodeVal(step.value));
    }
  } else {
    throw new g.TypeError("Argument 1 must be iterable");
  }
  var traceStack = !!(options && options.traceStack);
  var res = callHost(obj("op", "new_exception", "tagId", hid(tag), "payload", arr, "traceStack", traceStack));
  var id = need(res, "id");
  defProp(this, "_id", { value: id, writable: false, enumerable: false, configurable: false });
  handleToObj[id] = this;
  wmSet(objToHandle, this, id);
}
var WasmException = Exception;
WasmException.prototype.is = function(tag) {
  if (!(this instanceof WasmException)) throw new g.TypeError("Illegal invocation");
  if (!(tag instanceof Tag)) throw new g.TypeError("Argument 0 must be a WebAssembly.Tag");
  return !!need(callHost(obj("op", "exc_is", "id", hid(this), "tagId", hid(tag))), "v");
};
WasmException.prototype.getArg = function(tag, index) {
  if (!(this instanceof WasmException)) throw new g.TypeError("Illegal invocation");
  if (!(tag instanceof Tag)) throw new g.TypeError("Argument 0 must be a WebAssembly.Tag");
  return decodeVal(need(callHost(obj("op", "exc_get_arg", "id", hid(this), "tagId", hid(tag), "index", index >>> 0)), "v"));
};
defProp(WasmException.prototype, "stack", {
  get: function() {
    if (!(this instanceof WasmException)) throw new g.TypeError("Illegal invocation");
    var r = callHost(obj("op", "exc_stack", "id", hid(this)));
    return need(r, "v") === null ? undefined : r.v;
  },
  enumerable: true,
  configurable: true,
});

function validate(bytes) {
  var u8 = toBytes(bytes);
  return !!need(callHost(obj("op", "validate"), u8), "v");
}

function compile(bytes) {
  return thenPromise(resolvedPromise(), function() {
    return new Module(bytes);
  });
}

function instantiate(bytesOrMod) {
  var importObject = arguments[1];
  return thenPromise(resolvedPromise(), function() {
    if (bytesOrMod instanceof Module) {
      return new Instance(bytesOrMod, importObject);
    }
    var mod = new Module(bytesOrMod);
    var inst = new Instance(mod, importObject);
    return { module: mod, instance: inst };
  });
}

function responseBytesForWasm(source) {
  return thenPromise(resolvedPromise(source), function(resp) {
    if (!resp || typeof resp !== "object" || typeof resp.arrayBuffer !== "function") {
      throw new g.TypeError("Argument 0 must be a Response or Promise<Response>");
    }
    if (resp.type !== "basic" && resp.type !== "cors" && resp.type !== "default" && resp.type !== undefined) {
      throw new g.TypeError("Response has opaque type");
    }
    if (!resp.ok) {
      throw new g.TypeError("HTTP status code is not ok");
    }
    var ct = resp.headers && typeof resp.headers.get === "function"
      ? String(resp.headers.get("content-type") || "")
      : "";
    var mime = ct.split(";")[0].trim().toLowerCase();
    if (mime !== "application/wasm") {
      throw new g.TypeError("Incorrect response MIME type. Expected 'application/wasm'.");
    }
    if (resp.bodyUsed) {
      throw new g.TypeError("Response body is already used");
    }
    return resp.arrayBuffer();
  });
}

function compileStreaming(source) {
  return thenPromise(responseBytesForWasm(source), function(buf) {
    return new Module(buf);
  });
}

function instantiateStreaming(source) {
  var importObject = arguments[1];
  return thenPromise(responseBytesForWasm(source), function(buf) {
    var mod = new Module(buf);
    var inst = new Instance(mod, importObject);
    return { module: mod, instance: inst };
  });
}

setFnInfo(validate, "validate", 1);
setFnInfo(compile, "compile", 1);
setFnInfo(instantiate, "instantiate", 1);
setFnInfo(compileStreaming, "compileStreaming", 1);
setFnInfo(instantiateStreaming, "instantiateStreaming", 1);

var WA = {};
var waNonEnum = [
  ["Module", Module],
  ["Instance", Instance],
  ["Memory", Memory],
  ["Table", Table],
  ["Global", Global],
  ["Tag", Tag],
  ["Exception", WasmException],
  ["CompileError", CompileError],
  ["LinkError", LinkError],
  ["RuntimeError", RuntimeError],
];
for (var wi = 0; wi < waNonEnum.length; wi++) {
  var ctorFn = waNonEnum[wi][1];
  try {
    defProp(ctorFn, "prototype", { value: ctorFn.prototype, writable: false, enumerable: false, configurable: false });
  } catch (e) {}
  defProp(WA, waNonEnum[wi][0], {
    value: ctorFn,
    writable: true,
    enumerable: false,
    configurable: true,
  });
}
var waEnum = [
  ["validate", validate],
  ["compile", compile],
  ["instantiate", instantiate],
  ["compileStreaming", compileStreaming],
  ["instantiateStreaming", instantiateStreaming],
];
for (var wj = 0; wj < waEnum.length; wj++) {
  defProp(WA, waEnum[wj][0], {
    value: waEnum[wj][1],
    writable: true,
    enumerable: true,
    configurable: true,
  });
}

if (symTag) {
  defProp(WA, symTag, { value: "WebAssembly", writable: false, enumerable: false, configurable: true });
  defProp(Module.prototype, symTag, { value: "WebAssembly.Module", writable: false, enumerable: false, configurable: true });
  defProp(Instance.prototype, symTag, { value: "WebAssembly.Instance", writable: false, enumerable: false, configurable: true });
  defProp(Memory.prototype, symTag, { value: "WebAssembly.Memory", writable: false, enumerable: false, configurable: true });
  defProp(Table.prototype, symTag, { value: "WebAssembly.Table", writable: false, enumerable: false, configurable: true });
  defProp(Global.prototype, symTag, { value: "WebAssembly.Global", writable: false, enumerable: false, configurable: true });
  defProp(Tag.prototype, symTag, { value: "WebAssembly.Tag", writable: false, enumerable: false, configurable: true });
  defProp(WasmException.prototype, symTag, { value: "WebAssembly.Exception", writable: false, enumerable: false, configurable: true });
}

defProp(globalObj, "WebAssembly", { value: WA, writable: true, enumerable: false, configurable: true });
return invokeCb;
})"##;
