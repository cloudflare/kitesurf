// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Host-bridged `WebAssembly` JS/Web API backed by workerd's native V8 `WebAssembly` engine
//! through a single synchronous `env.ww_wasm_host_call` Wasm import.

use std::cell::Cell;

use wind::builtins::typed_array::view::{
    alloc_external_buffer, buffer_byte_len, buffer_slice, external_buffer_handle,
};
use wind::error::JsError;
use wind::host::{HostHandle, HostHooks};
use wind::module::runtime::{error_value, take_thrown_value};
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element, is_callable};

use super::headers::value_to_bytes;
use super::helpers::{
    arg, arg_string, get_prop_named, global_object_id, global_value, str_value, value_to_number,
};
use crate::state::install_method;

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn ww_wasm_host_call(
        req_ptr: *const u8,
        req_len: u32,
        bin_ptr: *mut u8,
        bin_len: u32,
        out_pair: *mut u32,
    ) -> u32;
    fn ww_wasm_call_num(
        fn_id: u32,
        argc: u32,
        a0: f64,
        a1: f64,
        a2: f64,
        a3: f64,
        out_f64: *mut f64,
    ) -> u32;
    fn ww_wasm_mem_sync(id: u32, dir: u32, offset: u32, ptr: *mut u8, len: u32) -> u32;
}

// Active VM/host pointers while inside a synchronous `ww_wasm_host_call`, enabling re-entrant
// JS-imported callbacks from Wasm via `ww_wasm_invoke_cb` without aliasing the engine RefCell.
#[derive(Clone, Copy)]
struct ActiveCall {
    vm: *mut Vm,
    host: *mut dyn HostHooks<Vm>,
}

thread_local! {
    static ACTIVE_CALL: Cell<Option<ActiveCall>> = const { Cell::new(None) };
    static LAST_CB_FALLBACK: std::cell::RefCell<Vec<u8>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

struct ActiveCallGuard(Option<ActiveCall>);

impl ActiveCallGuard {
    fn enter(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Self {
        // Erase the lifetime on the trait object pointer; the guard restores the previous value
        // before the borrowed references leave scope.
        let host_ptr: *mut (dyn HostHooks<Vm> + 'static) =
            unsafe { std::mem::transmute::<*mut dyn HostHooks<Vm>, _>(host as *mut _) };
        let prev = ACTIVE_CALL.with(|cell| {
            cell.replace(Some(ActiveCall {
                vm: vm as *mut Vm,
                host: host_ptr,
            }))
        });
        Self(prev)
    }
}

impl Drop for ActiveCallGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        ACTIVE_CALL.with(|cell| cell.set(prev));
    }
}

#[cfg(target_arch = "wasm32")]
fn invoke_host_raw(req: &str, bin: &mut [u8]) -> Option<String> {
    let mut out_pair = [0u32; 2];
    let ok = unsafe {
        ww_wasm_host_call(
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
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    let text = String::from_utf8_lossy(slice).into_owned();
    unsafe { crate::ww_dealloc(ptr, len) };
    Some(text)
}

#[cfg(not(target_arch = "wasm32"))]
fn invoke_host_raw(_req: &str, _bin: &mut [u8]) -> Option<String> {
    None
}

#[cfg(target_arch = "wasm32")]
fn invoke_host_num(fn_id: u32, argc: u32, a: [f64; 4]) -> (u32, f64) {
    let mut out = 0.0f64;
    let status = unsafe { ww_wasm_call_num(fn_id, argc, a[0], a[1], a[2], a[3], &mut out) };
    (status, out)
}

#[cfg(not(target_arch = "wasm32"))]
fn invoke_host_num(_fn_id: u32, _argc: u32, _a: [f64; 4]) -> (u32, f64) {
    (0, 0.0)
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
    let _guard = ActiveCallGuard::enter(vm, host);
    let (status, out) = invoke_host_num(fn_id, argc as u32, a);
    drop(_guard);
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
    let _guard = ActiveCallGuard::enter(vm, host);
    match invoke_host_raw(&req, &mut bin) {
        Some(resp) => Ok(str_value(vm, &resp)),
        None => Ok(Value::NULL),
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn host_mem_len(id: u32) -> Option<(u32, bool)> {
    let len = unsafe { ww_wasm_mem_sync(id, 2, 0, std::ptr::null_mut(), 0) };
    if len == u32::MAX {
        Some((0, true))
    } else {
        Some((len, false))
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn host_mem_len(_id: u32) -> Option<(u32, bool)> {
    None
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn host_mem_read_slice(id: u32, offset: u32, out: &mut [u8]) -> bool {
    let rc = unsafe { ww_wasm_mem_sync(id, 0, offset, out.as_mut_ptr(), out.len() as u32) };
    rc != u32::MAX
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn host_mem_read_slice(_id: u32, _offset: u32, _out: &mut [u8]) -> bool {
    false
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn host_mem_write_slice(id: u32, offset: u32, src: &[u8]) -> bool {
    let rc = unsafe {
        ww_wasm_mem_sync(id, 1, offset, src.as_ptr().cast_mut(), src.len() as u32)
    };
    rc != u32::MAX
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn host_mem_write_slice(_id: u32, _offset: u32, _src: &[u8]) -> bool {
    false
}

/// Reads `start..end` from an owned or host-backed ArrayBuffer.
pub(crate) fn copy_buffer_range(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    buffer_id: ObjectId,
    start: usize,
    end: usize,
) -> Option<Vec<u8>> {
    if let Some(slice) = buffer_slice(vm, buffer_id) {
        return slice.get(start..end).map(|s| s.to_vec());
    }
    let handle = external_buffer_handle(vm, buffer_id)?;
    let total = buffer_byte_len(vm, buffer_id);
    if start > end || end > total {
        return None;
    }
    let mut out = vec![0u8; end - start];
    if !out.is_empty() && !host.host_buffer_read(vm, handle, start as u32, &mut out) {
        return None;
    }
    Some(out)
}

/// Allocates a zero-copy Wind ExternalBuffer backed directly by a host WebAssembly.Memory handle.
fn wasm_new_ext_buf_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0) as u32;
    let len = value_to_number(vm, host, arg(args, 1))
        .unwrap_or(0.0)
        .max(0.0) as u32;
    let proto = vm.intrinsics.array_buffer_proto;
    let buf_id = alloc_external_buffer(
        vm,
        HostHandle(id),
        len,
        len,
        false,
        false,
        false,
        proto,
    );
    Ok(Value::from_object(buf_id))
}

fn wasm_detach_ext_buf_native(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some(id) = arg(args, 0).as_object() {
        wind::builtins::typed_array::view::detach_external_buffer(vm, id);
    }
    Ok(Value::UNDEFINED)
}

fn wasm_mem_len_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0) as u32;
    let len = host_mem_len(id).map_or(u32::MAX, |(l, _)| l);
    Ok(Value::from_number(f64::from(len)))
}

/// Re-entry point invoked by `worker.js` when a host Wasm module calls a JS-imported function.
/// Writes a UTF-8 JSON result via `ww_alloc` into `out_pair[0..2]` and returns `1` on success.
pub(crate) fn handle_wasm_invoke_cb(
    cb_id: u32,
    args_ptr: *const u8,
    args_len: u32,
    out_pair: *mut u32,
) -> u32 {
    let Some(active) = ACTIVE_CALL.with(Cell::get) else {
        return 0;
    };
    let args_json = if args_ptr.is_null() || args_len == 0 {
        "[]"
    } else {
        let bytes = unsafe { std::slice::from_raw_parts(args_ptr, args_len as usize) };
        std::str::from_utf8(bytes).unwrap_or("[]")
    };
    let (vm, host) = unsafe { (&mut *active.vm, &mut *active.host) };
    let global = Value::from_object(global_object_id(vm));
    let cb_fn = get_prop_named(vm, host, global, "__ksWasmInvokeCb")
        .unwrap_or_else(|_| global_value(vm, "__ksWasmInvokeCb"));
    let result_json = if is_callable(vm, cb_fn) {
        let id_val = Value::from_u32(cb_id);
        let args_val = str_value(vm, args_json);
        match vm.call_value(cb_fn, Value::UNDEFINED, &[id_val, args_val], host) {
            Ok(val) => match val.as_string() {
                Some(sid) => vm.heap.strings.to_rust_string_lossy(sid),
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
    let ptr = crate::ww_alloc(bytes.len());
    if ptr.is_null() && !bytes.is_empty() {
        return 0;
    }
    if !bytes.is_empty() {
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len()) };
    }
    if !out_pair.is_null() {
        unsafe {
            *out_pair = ptr as u32;
            *out_pair.add(1) = bytes.len() as u32;
        }
    }
    1
}

fn cb_error_json(err: &JsError) -> String {
    let msg = format!("{err:?}")
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!("{{\"ok\":false,\"errKind\":\"Error\",\"message\":\"{msg}\"}}")
}

fn store_cb_fallback(json: &str) {
    LAST_CB_FALLBACK.with(|cell| *cell.borrow_mut() = json.as_bytes().to_vec());
}

/// Numeric fast path for a host Wasm -> Wind JS callback: up to four `f64` args, no JSON.
/// Returns 1 with an `f64` in `out_f64`, 2 for `undefined`, 3 with JSON in `LAST_CB_FALLBACK`,
/// or 0 when there is no active host call.
pub(crate) fn handle_wasm_invoke_cb_num(
    cb_id: u32,
    argc: u32,
    a0: f64,
    a1: f64,
    a2: f64,
    a3: f64,
    out_f64: *mut f64,
) -> u32 {
    let Some(active) = ACTIVE_CALL.with(Cell::get) else {
        return 0;
    };
    let (vm, host) = unsafe { (&mut *active.vm, &mut *active.host) };
    let global = Value::from_object(global_object_id(vm));
    let cb_list = get_prop_named(vm, host, global, "__ksWasmCbList")
        .unwrap_or_else(|_| global_value(vm, "__ksWasmCbList"));
    let cb_fn = get_element(vm, host, cb_list, Value::from_u32(cb_id)).unwrap_or(Value::UNDEFINED);
    if !is_callable(vm, cb_fn) {
        store_cb_fallback(
            r#"{"ok":false,"errKind":"TypeError","message":"imported function missing"}"#,
        );
        return 3;
    }
    let raw_args = [
        Value::from_number(a0),
        Value::from_number(a1),
        Value::from_number(a2),
        Value::from_number(a3),
    ];
    let n = (argc as usize).min(4);
    match vm.call_value(cb_fn, Value::UNDEFINED, &raw_args[..n], host) {
        Ok(val) => {
            if val.is_undefined() {
                return 2;
            }
            if let Some(num) = val.as_f64() {
                if !out_f64.is_null() {
                    unsafe { *out_f64 = num };
                }
                return 1;
            }
            if let Some(int) = val.as_i32() {
                if !out_f64.is_null() {
                    unsafe { *out_f64 = f64::from(int) };
                }
                return 1;
            }
            if val.is_null() {
                store_cb_fallback(r#"{"ok":true,"v":{"t":"nl"}}"#);
            } else if let Some(flag) = val.as_bool() {
                store_cb_fallback(&format!(r#"{{"ok":true,"v":{{"t":"b","v":{flag}}}}}"#));
            } else {
                let encode_fn = get_prop_named(vm, host, global, "__ksWasmEncodeResult")
                    .unwrap_or_else(|_| global_value(vm, "__ksWasmEncodeResult"));
                let json = if is_callable(vm, encode_fn) {
                    match vm.call_value(encode_fn, Value::UNDEFINED, &[val], host) {
                        Ok(encoded) => encoded
                            .as_string()
                            .map(|sid| vm.heap.strings.to_rust_string_lossy(sid))
                            .unwrap_or_else(|| "{\"ok\":true,\"v\":{\"t\":\"u\"}}".to_owned()),
                        Err(err) => cb_error_json(&err),
                    }
                } else {
                    "{\"ok\":true,\"v\":{\"t\":\"u\"}}".to_owned()
                };
                store_cb_fallback(&json);
            }
            3
        }
        Err(err) => {
            let thrown = take_thrown_value(vm, &err).unwrap_or_else(|| error_value(vm, &err));
            let enc_err = get_prop_named(vm, host, global, "__ksWasmEncodeError")
                .unwrap_or_else(|_| global_value(vm, "__ksWasmEncodeError"));
            let json = if is_callable(vm, enc_err) {
                match vm.call_value(enc_err, Value::UNDEFINED, &[thrown], host) {
                    Ok(encoded) => encoded
                        .as_string()
                        .map(|sid| vm.heap.strings.to_rust_string_lossy(sid))
                        .unwrap_or_else(|| cb_error_json(&err)),
                    Err(_) => cb_error_json(&err),
                }
            } else {
                cb_error_json(&err)
            };
            store_cb_fallback(&json);
            3
        }
    }
}

/// Hands the pending fallback JSON from `LAST_CB_FALLBACK` to the host via `out_pair[0..2]`.
pub(crate) fn handle_wasm_take_cb_fallback(out_pair: *mut u32) -> u32 {
    let bytes = LAST_CB_FALLBACK.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    let ptr = crate::ww_alloc(bytes.len());
    if ptr.is_null() && !bytes.is_empty() {
        return 0;
    }
    if !bytes.is_empty() {
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len()) };
    }
    if !out_pair.is_null() {
        unsafe {
            *out_pair = ptr as u32;
            *out_pair.add(1) = bytes.len() as u32;
        }
    }
    1
}

pub(super) fn install_webassembly(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let global = global_object_id(vm);
    install_method(vm, host, global, "__ksWasmHostCall", wasm_host_call_native);
    install_method(vm, host, global, "__ksWasmCallNum", wasm_call_num_native);
    install_method(vm, host, global, "__ksWasmNewExtBuf", wasm_new_ext_buf_native);
    install_method(vm, host, global, "__ksWasmDetachExtBuf", wasm_detach_ext_buf_native);
    install_method(vm, host, global, "__ksWasmMemLen", wasm_mem_len_native);
    let _ = vm.eval_source(WEBASSEMBLY_JS, host);
}

const WEBASSEMBLY_JS: &str = r##"(function(g){
"use strict";
var hostCall = g.__ksWasmHostCall;
var hostCallNum = g.__ksWasmCallNum;
var hostNewExtBuf = g.__ksWasmNewExtBuf;
var hostDetachExtBuf = g.__ksWasmDetachExtBuf;
var hostMemLen = g.__ksWasmMemLen;
if (typeof hostCall !== "function") return;

var defProp = g.Object.defineProperty;
var setProto = g.Object.setPrototypeOf;
var symTag = g.Symbol && g.Symbol.toStringTag;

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
var handleToObj = Object.create(null);
var objToHandle = new g.WeakMap();
var cbList = [null];
g.__ksWasmCbList = cbList;
var cbToId = new g.WeakMap();
var refList = [null];
var refToId = new g.WeakMap();
var trackedMemories = [];

function registerCallback(fn) {
  var id = cbToId.get(fn);
  if (id) return id;
  id = cbList.length;
  cbList.push(fn);
  cbToId.set(fn, id);
  return id;
}

function registerExternRef(obj) {
  var id = refToId.get(obj);
  if (id) return id;
  id = refList.length;
  refList.push(obj);
  refToId.set(obj, id);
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
      var r = fn.call(v);
      if (!isObjectOrFn(r)) prim = r;
    }
    if (isObjectOrFn(prim)) {
      fn = v.toString;
      if (typeof fn === "function") {
        var r2 = fn.call(v);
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
  var raw = hostCall(JSON.stringify(req), bin || null);
  if (raw === null || raw === undefined) {
    throw new CompileError("WebAssembly host bridge is unavailable");
  }
  var res = JSON.parse(raw);
  if (!res.ok) {
    throw makeHostError(res);
  }
  return res;
}

// WebAssembly.Memory.prototype.buffer is a zero-copy Wind ExternalBuffer backed directly by
// host memory, so Wasm calls need no full-heap sync copies in either direction.
function refreshGrownMemories() {
  for (var i = 0; i < trackedMemories.length; i++) {
    var m = trackedMemories[i];
    if (!m || !m._buf) continue;
    var len = hostMemLen(m._id);
    if (len !== 0xffffffff && len !== m._buf.byteLength) {
      hostDetachExtBuf(m._buf);
      m._buf = null;
    }
  }
}

function encodeVal(v) {
  if (v === undefined) return { t: "u" };
  if (v === null) return { t: "nl" };
  var ty = typeof v;
  if (ty === "boolean") return { t: "b", v: v };
  if (ty === "bigint") return { t: "bi", v: v.toString() };
  if (ty === "string") return { t: "s", v: v };
  if (ty === "number") {
    if (g.Number.isNaN(v) || !g.Number.isFinite(v) || g.Object.is(v, -0)) {
      f64Scratch[0] = v;
      return { t: "nb", lo: u32Scratch[0], hi: u32Scratch[1] };
    }
    return { t: "n", v: v };
  }
  var h = objToHandle.get(v);
  if (h) return { t: "h", id: h };
  if (g.Array.isArray(v)) {
    var arr = new g.Array(v.length);
    for (var i = 0; i < v.length; i++) arr[i] = encodeVal(v[i]);
    return { t: "arr", v: arr };
  }
  if (ty === "function") return { t: "cb", id: registerCallback(v) };
  return { t: "ref", id: registerExternRef(v) };
}

function decodeVal(d) {
  if (!d || typeof d !== "object") return undefined;
  switch (d.t) {
    case "u": return undefined;
    case "nl": return null;
    case "b": return !!d.v;
    case "n": return d.v;
    case "nb":
      u32Scratch[0] = d.lo >>> 0;
      u32Scratch[1] = d.hi >>> 0;
      return f64Scratch[0];
    case "bi": return g.BigInt(d.v);
    case "s": return d.v;
    case "cb": return cbList[d.id];
    case "ref": return refList[d.id];
    case "arr": {
      var out = new g.Array(d.v.length);
      for (var i = 0; i < d.v.length; i++) out[i] = decodeVal(d.v[i]);
      return out;
    }
    case "h": return wrapHandle(d.id, d.kind, d.meta);
    default: return undefined;
  }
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
        var fast = argc === 0 ? hostCallNum(id)
          : argc === 1 ? hostCallNum(id, arguments[0])
          : argc === 2 ? hostCallNum(id, arguments[0], arguments[1])
          : argc === 3 ? hostCallNum(id, arguments[0], arguments[1], arguments[2])
          : hostCallNum(id, arguments[0], arguments[1], arguments[2], arguments[3]);
        if (fast !== false) {
          if (trackedMemories.length > 0) refreshGrownMemories();
          return fast;
        }
        try {
          var fallback = callHost({ op: "take_last_call" });
          if (trackedMemories.length > 0) refreshGrownMemories();
          return decodeVal(fallback.v);
        } catch (e) {
          if (trackedMemories.length > 0) refreshGrownMemories();
          throw e;
        }
      }
    }
    var args = new g.Array(argc);
    for (var i = 0; i < argc; i++) args[i] = encodeVal(arguments[i]);
    try {
      var res = callHost({ op: "call_fn", id: id, args: args });
      if (trackedMemories.length > 0) refreshGrownMemories();
      return decodeVal(res.v);
    } catch (e) {
      if (trackedMemories.length > 0) refreshGrownMemories();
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
  objToHandle.set(fn, id);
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
  var obj = g.Object.create(proto);
  defProp(obj, "_id", { value: id, writable: false, enumerable: false, configurable: false });
  if (kind === "memory") {
    defProp(obj, "_buf", { value: null, writable: true, enumerable: false, configurable: true });
    trackedMemories.push(obj);
  }
  handleToObj[id] = obj;
  objToHandle.set(obj, id);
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
  ctor.prototype = g.Object.create(g.Error.prototype);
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
  var k = res.errKind;
  if (k === "Exception" && res.handleId) {
    return wrapHandle(res.handleId, "exception", null);
  }
  if (k === "CompileError") return new CompileError(res.message);
  if (k === "LinkError") return new LinkError(res.message);
  if (k === "RuntimeError") return new RuntimeError(res.message);
  if (k === "TypeError") return new g.TypeError(res.message);
  if (k === "RangeError") return new g.RangeError(res.message);
  if (k === "cb_ref" && res.refId) return refList[res.refId];
  return new g.Error(res.message || "WebAssembly error");
}

function encodeCbError(e) {
  if (e instanceof WasmException) {
    return JSON.stringify({ ok: false, errKind: "Exception", handleId: e._id });
  }
  var kind =
    e instanceof CompileError ? "CompileError" :
    e instanceof LinkError ? "LinkError" :
    e instanceof RuntimeError ? "RuntimeError" :
    e instanceof g.TypeError ? "TypeError" :
    e instanceof g.RangeError ? "RangeError" : "cb_ref";
  if (kind === "cb_ref" && isObjectOrFn(e)) {
    return JSON.stringify({ ok: false, errKind: "cb_ref", refId: registerExternRef(e), message: String(e) });
  }
  return JSON.stringify({ ok: false, errKind: kind, message: e && e.message !== undefined ? String(e.message) : String(e) });
}

g.__ksWasmInvokeCb = function(cbId, argsJson) {
  var fn = cbList[cbId];
  if (typeof fn !== "function") {
    return JSON.stringify({ ok: false, errKind: "TypeError", message: "imported function missing" });
  }
  try {
    if (trackedMemories.length > 0) refreshGrownMemories();
    var rawArgs = JSON.parse(argsJson);
    var jsArgs = new g.Array(rawArgs.length);
    for (var i = 0; i < rawArgs.length; i++) jsArgs[i] = decodeVal(rawArgs[i]);
    var ret = fn.apply(undefined, jsArgs);
    return JSON.stringify({ ok: true, v: encodeVal(ret) });
  } catch (e) {
    return encodeCbError(e);
  }
};

g.__ksWasmEncodeResult = function(v) { return JSON.stringify({ ok: true, v: encodeVal(v) }); };
g.__ksWasmEncodeError = encodeCbError;

function toBytes(source) {
  if (source instanceof g.ArrayBuffer) {
    return new g.Uint8Array(source);
  }
  if (typeof g.SharedArrayBuffer === "function" && source instanceof g.SharedArrayBuffer) {
    throw new g.TypeError("WebAssembly buffer source cannot be a SharedArrayBuffer");
  }
  if (g.ArrayBuffer.isView(source)) {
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
  var out = {};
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
        var arr = [];
        var it = v[g.Symbol.iterator]();
        for (;;) {
          var step = it.next();
          if (step.done) break;
          arr.push(encodeVal(String(step.value)));
        }
        out[k] = { t: "arr", v: arr };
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
  var impInfo = mod._imports || callHost({ op: "mod_imports", id: mod._id }).imports;
  if (!impInfo || impInfo.length === 0) return [];
  if (importObject === undefined) {
    throw new g.TypeError("Imports argument must be present and must be an object");
  }
  var resolved = [];
  for (var i = 0; i < impInfo.length; i++) {
    var imp = impInfo[i];
    var modObj = importObject[imp.module];
    if (modObj === null || (typeof modObj !== "object" && typeof modObj !== "function")) {
      throw new g.TypeError("Import module '" + imp.module + "' is not an object");
    }
    var val = modObj[imp.name];
    resolved.push({ module: imp.module, name: imp.name, kind: imp.kind, val: encodeVal(val) });
  }
  return resolved;
}

function Module(bytes) {
  if (!(this instanceof Module)) throw new g.TypeError("WebAssembly.Module must be invoked with 'new'");
  var u8 = toBytes(bytes);
  var res = callHost({ op: "new_module" }, u8);
  defProp(this, "_id", { value: res.id, writable: false, enumerable: false, configurable: false });
  defProp(this, "_imports", { value: res.imports || null, writable: false, enumerable: false, configurable: false });
  handleToObj[res.id] = this;
  objToHandle.set(this, res.id);
}
Module.exports = function(mod) {
  if (!(mod instanceof Module)) throw new g.TypeError("Argument 0 must be a WebAssembly.Module");
  return callHost({ op: "mod_exports", id: mod._id }).exports;
};
Module.imports = function(mod) {
  if (!(mod instanceof Module)) throw new g.TypeError("Argument 0 must be a WebAssembly.Module");
  return callHost({ op: "mod_imports", id: mod._id }).imports;
};
Module.customSections = function(mod, name) {
  if (!(mod instanceof Module)) throw new g.TypeError("Argument 0 must be a WebAssembly.Module");
  var res = callHost({ op: "mod_custom_sections", id: mod._id, name: String(name) });
  var out = [];
  for (var i = 0; i < res.sections.length; i++) {
    var raw = g.atob(res.sections[i]);
    var buf = new g.ArrayBuffer(raw.length);
    var u8 = new g.Uint8Array(buf);
    for (var j = 0; j < raw.length; j++) u8[j] = raw.charCodeAt(j);
    out.push(buf);
  }
  return out;
};
setFnInfo(Module.exports, "exports", 1);
setFnInfo(Module.imports, "imports", 1);
setFnInfo(Module.customSections, "customSections", 2);

function buildExportsObject(instId, list) {
  var exportsObj = g.Object.create(null);
  for (var i = 0; i < list.length; i++) {
    var e = list[i];
    exportsObj[e.name] = wrapHandle(e.id, e.kind, e.meta);
  }
  return g.Object.freeze(exportsObj);
}

function Instance(mod, importObject) {
  if (!(this instanceof Instance)) throw new g.TypeError("WebAssembly.Instance must be invoked with 'new'");
  if (!(mod instanceof Module)) throw new g.TypeError("Argument 0 must be a WebAssembly.Module");
  var resolved = resolveImports(mod, importObject);
  var res = callHost({ op: "new_instance", modId: mod._id, imports: resolved });
  if (trackedMemories.length > 0) refreshGrownMemories();
  defProp(this, "_id", { value: res.id, writable: false, enumerable: false, configurable: false });
  defProp(this, "_exports", { value: buildExportsObject(res.id, res.exports), writable: false, enumerable: false, configurable: false });
  handleToObj[res.id] = this;
  objToHandle.set(this, res.id);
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
  var res = callHost({ op: "new_memory", desc: encodeDescriptor(desc, ["address", "initial", "maximum", "shared"]) });
  defProp(this, "_id", { value: res.id, writable: false, enumerable: false, configurable: false });
  defProp(this, "_buf", { value: null, writable: true, enumerable: false, configurable: true });
  handleToObj[res.id] = this;
  objToHandle.set(this, res.id);
  trackedMemories.push(this);
}
var memoryBufferGet = function() {
  if (!(this instanceof Memory)) throw new g.TypeError("Illegal invocation");
  var len = hostMemLen(this._id);
  if (len === 0xffffffff) len = callHost({ op: "mem_len", id: this._id }).len;
  if (!this._buf || this._buf.byteLength !== len) {
    if (this._buf) hostDetachExtBuf(this._buf);
    this._buf = hostNewExtBuf(this._id, len);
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
  var oldBuf = this._buf;
  var res = callHost({ op: "mem_grow", id: this._id, delta: encodeVal(d) });
  if (oldBuf) hostDetachExtBuf(oldBuf);
  this._buf = null;
  return decodeVal(res.v);
};
setFnInfo(Memory.prototype.grow, "grow", 1);
Memory.prototype.toFixedLengthBuffer = function() {
  if (!(this instanceof Memory)) throw new g.TypeError("Illegal invocation");
  var oldBuf = this._buf;
  callHost({ op: "mem_to_fixed", id: this._id });
  if (oldBuf) hostDetachExtBuf(oldBuf);
  this._buf = null;
  return this.buffer;
};
Memory.prototype.toResizableBuffer = function() {
  if (!(this instanceof Memory)) throw new g.TypeError("Illegal invocation");
  var oldBuf = this._buf;
  callHost({ op: "mem_to_resizable", id: this._id });
  if (oldBuf) hostDetachExtBuf(oldBuf);
  this._buf = null;
  return this.buffer;
};

function Table(desc) {
  if (!(this instanceof Table)) throw new g.TypeError("WebAssembly.Table must be invoked with 'new'");
  var req = { op: "new_table", desc: encodeDescriptor(desc, ["address", "element", "initial", "maximum"]), hasValue: arguments.length >= 2 };
  if (arguments.length >= 2) req.value = encodeVal(arguments[1]);
  var res = callHost(req);
  defProp(this, "_id", { value: res.id, writable: false, enumerable: false, configurable: false });
  handleToObj[res.id] = this;
  objToHandle.set(this, res.id);
}
var tableLengthGet = function() {
  if (!(this instanceof Table)) throw new g.TypeError("Illegal invocation");
  return decodeVal(callHost({ op: "table_len", id: this._id }).v);
};
setFnInfo(tableLengthGet, "get length", 0);
defProp(Table.prototype, "length", {
  get: tableLengthGet,
  enumerable: true,
  configurable: true,
});
Table.prototype.get = function(index) {
  if (!(this instanceof Table)) throw new g.TypeError("Illegal invocation");
  return decodeVal(callHost({ op: "table_get", id: this._id, index: encodeVal(index) }).v);
};
Table.prototype.set = function(index, value) {
  if (!(this instanceof Table)) throw new g.TypeError("Illegal invocation");
  var req = { op: "table_set", id: this._id, index: encodeVal(index), hasValue: arguments.length >= 2 };
  if (arguments.length >= 2) req.value = encodeVal(value);
  callHost(req);
};
Table.prototype.grow = function(delta, value) {
  if (!(this instanceof Table)) throw new g.TypeError("Illegal invocation");
  var req = { op: "table_grow", id: this._id, delta: encodeVal(delta), hasValue: arguments.length >= 2 };
  if (arguments.length >= 2) req.value = encodeVal(value);
  return decodeVal(callHost(req).v);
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
  var req = {
    op: "new_global",
    desc: { value: encodeVal(valueType), mutable: encodeVal(mutable) },
    hasValue: hasValue
  };
  if (hasValue) req.value = encodeVal(converted);
  var res = callHost(req);
  defProp(this, "_id", { value: res.id, writable: false, enumerable: false, configurable: false });
  defProp(this, "_immutable", { value: !mutable, writable: false, enumerable: false, configurable: false });
  defProp(this, "_type", { value: valueType, writable: false, enumerable: false, configurable: false });
  handleToObj[res.id] = this;
  objToHandle.set(this, res.id);
}
var globalValueGet = function() {
  if (!(this instanceof Global)) throw new g.TypeError("Illegal invocation");
  return decodeVal(callHost({ op: "global_get", id: this._id }).v);
};
setFnInfo(globalValueGet, "get value", 0);
var globalValueSet = function(v) {
  if (!(this instanceof Global)) throw new g.TypeError("Illegal invocation");
  if (this._immutable) throw new g.TypeError("The global is immutable");
  var converted = toWasmGlobalValue(v, this._type);
  callHost({ op: "global_set", id: this._id, value: encodeVal(converted) });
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
  var res = callHost({ op: "new_tag", desc: encodeDescriptor(desc, ["parameters"]) });
  defProp(this, "_id", { value: res.id, writable: false, enumerable: false, configurable: false });
  handleToObj[res.id] = this;
  objToHandle.set(this, res.id);
}

function Exception(tag, payload) {
  if (!(this instanceof Exception)) throw new g.TypeError("WebAssembly.Exception must be invoked with 'new'");
  if (!(tag instanceof Tag)) throw new g.TypeError("Argument 0 must be a WebAssembly.Tag");
  var options = arguments[2];
  var arr = [];
  if (payload && typeof payload[g.Symbol.iterator] === "function") {
    var it = payload[g.Symbol.iterator]();
    for (;;) {
      var step = it.next();
      if (step.done) break;
      arr.push(encodeVal(step.value));
    }
  } else {
    throw new g.TypeError("Argument 1 must be iterable");
  }
  var traceStack = !!(options && options.traceStack);
  var res = callHost({ op: "new_exception", tagId: tag._id, payload: arr, traceStack: traceStack });
  defProp(this, "_id", { value: res.id, writable: false, enumerable: false, configurable: false });
  handleToObj[res.id] = this;
  objToHandle.set(this, res.id);
}
var WasmException = Exception;
WasmException.prototype.is = function(tag) {
  if (!(this instanceof WasmException)) throw new g.TypeError("Illegal invocation");
  if (!(tag instanceof Tag)) throw new g.TypeError("Argument 0 must be a WebAssembly.Tag");
  return !!callHost({ op: "exc_is", id: this._id, tagId: tag._id }).v;
};
WasmException.prototype.getArg = function(tag, index) {
  if (!(this instanceof WasmException)) throw new g.TypeError("Illegal invocation");
  if (!(tag instanceof Tag)) throw new g.TypeError("Argument 0 must be a WebAssembly.Tag");
  return decodeVal(callHost({ op: "exc_get_arg", id: this._id, tagId: tag._id, index: index >>> 0 }).v);
};
defProp(WasmException.prototype, "stack", {
  get: function() {
    if (!(this instanceof WasmException)) throw new g.TypeError("Illegal invocation");
    var r = callHost({ op: "exc_stack", id: this._id });
    return r.v === null ? undefined : r.v;
  },
  enumerable: true,
  configurable: true,
});

function validate(bytes) {
  var u8 = toBytes(bytes);
  return !!callHost({ op: "validate" }, u8).v;
}

function compile(bytes) {
  return g.Promise.resolve().then(function() {
    return new Module(bytes);
  });
}

function instantiate(bytesOrMod) {
  var importObject = arguments[1];
  return g.Promise.resolve().then(function() {
    if (bytesOrMod instanceof Module) {
      return new Instance(bytesOrMod, importObject);
    }
    var mod = new Module(bytesOrMod);
    var inst = new Instance(mod, importObject);
    return { module: mod, instance: inst };
  });
}

function responseBytesForWasm(source) {
  return g.Promise.resolve(source).then(function(resp) {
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
  return responseBytesForWasm(source).then(function(buf) {
    return new Module(buf);
  });
}

function instantiateStreaming(source) {
  var importObject = arguments[1];
  return responseBytesForWasm(source).then(function(buf) {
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

defProp(g, "WebAssembly", { value: WA, writable: true, enumerable: false, configurable: true });
})(globalThis);"##;
