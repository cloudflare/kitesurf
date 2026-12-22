// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Test262 host hooks and the `$262` object of each realm.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use wind::builtins::install_bootstrap_realm;
use wind::builtins::proxy::proxy_get_prototype_of;
use wind::compiler::compile_script;
use wind::error::{ErrorKind, JsError};
use wind::heap::{
    ClosureData, FLAG_CALLABLE, FLAG_CTOR, FLAG_ERROR, FLAG_EXTENSIBLE, ObjHeader, ObjectKind,
};
use wind::host::{HostHandle, HostHooks, PropDesc};
use wind::module::runtime::{ModuleSource, ModuleSourceLoader};
use wind::parser::parse_script_with_proposals;
use wind::realm::{Intrinsics, Realm};
use wind::value::{ObjectId, Value};
use wind::vm::{
    CallFrame, CallFrameCold, GlobalBinding, NativeFnPtr, OpenUpvalue, PendingCompletion, Vm,
    define_own_property, delete_property, get_element, get_own_property_desc, get_property,
    has_property, own_property_keys, set_element, set_property,
};
use wind::{Atom, ShapeId, SlabClass};

use crate::membrane::{
    RealmState, RealmTable, WrapperEntry, active_realm, call_target, construct_wrapped,
    finish_realm_result, install_realm, pass_in, pass_out, restore_realm, root_realm, switch_to,
    table, take_vm_realm, wrap_value, wrapper_entry_of, wrapper_target,
};

const NON_CONSTRUCTIBLE: u16 = 1 << 8;

pub const DONE_SCRIPT: &str = r#"
function $DONE(error) {
  if (error) { __ks_report(false); } else { __ks_report(true); }
}
"#;

pub const REALM_262_SCRIPT: &str = r#"
var $262 = (function(ProxyCtor, getFn, setFn, hasFn, realm262, create) {
  var id = __ks_active_realm_id();
  function makeGlobal() {
    return new ProxyCtor({}, {
      get: function(t, key) { return getFn(id, key); },
      set: function(t, key, value) { setFn(id, key, value); return true; },
      defineProperty: function(t, key, desc) { if ("value" in desc) setFn(id, key, desc.value); return Reflect.defineProperty(t, key, desc); },
      has: function(t, key) { return hasFn(id, key); },
      getOwnPropertyDescriptor: function(t, key) {
        if (!hasFn(id, key)) return undefined;
        return { value: getFn(id, key), writable: true, enumerable: true, configurable: true };
      }
    });
  }
  var global = makeGlobal();
  __ks_set_realm_globalThis(id, global);
  var dollar = {};
  dollar.global = global;
  dollar.evalScript = function(source) { return __ks_realm_eval(id, source); };
  dollar.createRealm = function() { return realm262(create()); };
  dollar.detachArrayBuffer = __ks_detach_array_buffer;
  dollar.gc = __ks_gc;
  return dollar;
})(Proxy, __ks_realm_global_get, __ks_realm_global_set, __ks_realm_global_has, __ks_realm_262, __ks_create_realm);
"#;

pub const SETUP_SCRIPT: &str = r#"
var $262 = {};
$262.global = globalThis; $262.evalScript = __ks_eval_script;
$262.createRealm = function() {
  return __ks_realm_262(__ks_create_realm());
};
$262.detachArrayBuffer = __ks_detach_array_buffer; $262.gc = __ks_gc;
$262.IsHTMLDDA = __ks_html_dda;
var __ks_call_factory = (function(call, construct, defineProperty, ownKeys, getDesc) {
  "use strict";
  return function(rid, target) {
    var wrapper = function() {
      if (new.target !== undefined && new.target !== null) {
        return construct(rid, target, arguments, new.target === wrapper ? target : new.target);
      }
      return call(rid, target, this, arguments);
    };
    var keys = ownKeys(target);
    for (var i = 0; i < keys.length; i++) {
      var key = keys[i];
      if (key === "name" || key === "length") continue;
      if (key === "prototype") { try { wrapper.prototype = target.prototype; } catch (e) {} continue; }
      var desc = getDesc(target, key);
      if (desc) { try { defineProperty(wrapper, key, desc); } catch (e) {} }
    }
    try {
      defineProperty(wrapper, "name", { value: target.name, writable: false, enumerable: false, configurable: true });
      defineProperty(wrapper, "length", { value: target.length, writable: false, enumerable: false, configurable: true });
    } catch (e) {}
    return wrapper;
  };
})(__ks_realm_call, __ks_realm_construct, Object.defineProperty, Reflect.ownKeys, Object.getOwnPropertyDescriptor);
var __ks_set_proto = (function(setPrototypeOf) { return function(o, p) { return setPrototypeOf(o, p); }; })(Reflect.setPrototypeOf);
"#;

pub const TRAVERSE_SCRIPT: &str = r#"
(function() {
  var wrap = __ks_wrap_value, ownKeys = Reflect.ownKeys, getDesc = Object.getOwnPropertyDescriptor, defProp = Object.defineProperty;
  var getProto = Object.getPrototypeOf, apply = Reflect.apply, seen = new Set(), has = Set.prototype.has, add = Set.prototype.add;
  function isSeen(o) { if (apply(has, seen, [o])) return true; apply(add, seen, [o]); return false; }
  function walk(obj, depth) {
    if (obj === null || depth > 12) return;
    var kind = typeof obj;
    if (kind !== "object" && kind !== "function") return;
    if (isSeen(obj)) return;
    var keys = ownKeys(obj);
    for (var k = 0; k < keys.length; k++) {
      var key = keys[k], desc;
      try { desc = getDesc(obj, key); } catch (e) { continue; }
      if (!desc) continue;
      if ("value" in desc) {
        var value = desc.value;
        if (typeof value === "function" && key !== "prototype") {
          var wrapped = wrap(value);
          if (wrapped !== value) { try { defProp(obj, key, { value: wrapped, writable: desc.writable, enumerable: desc.enumerable, configurable: desc.configurable }); } catch (e) {} }
        }
        walk(value, depth + 1);
      } else {
        var next = { enumerable: desc.enumerable, configurable: desc.configurable };
        next.get = desc.get ? wrap(desc.get) : desc.get;
        next.set = desc.set ? wrap(desc.set) : desc.set;
        if (next.get !== desc.get || next.set !== desc.set) { try { defProp(obj, key, next); } catch (e) {} }
      }
    }
  }
  walk(globalThis, 0);
  walk(getProto(function* () {}), 0);
  walk(getProto(async function* () {}), 0);
})();
"#;

#[rustfmt::skip]
fn is_relative_specifier(specifier: &str) -> bool { specifier == "." || specifier == ".." || specifier.starts_with("./") || specifier.starts_with("../") || specifier.starts_with('/') }
#[rustfmt::skip]
pub fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() { match component { Component::CurDir => {} Component::ParentDir => if !out.pop() { out.push(".."); }, other => out.push(other.as_os_str()) } }
    out
}

/// Filesystem-backed module loader for module tests and script dynamic imports.
pub struct FsModuleLoader {
    pub entry_url: String,
    pub entry_source: String,
}

impl ModuleSourceLoader for FsModuleLoader {
    fn resolve_specifier(
        &mut self,
        specifier: &str,
        referrer: Option<&str>,
        _mod_type: Option<&str>,
    ) -> Result<String, JsError> {
        if !is_relative_specifier(specifier) {
            return Ok(specifier.to_owned());
        }
        let base = if specifier.starts_with('/') {
            PathBuf::new()
        } else {
            referrer
                .and_then(|url| Path::new(url).parent())
                .map(Path::to_path_buf)
                .unwrap_or_default()
        };
        let resolved = normalize_path(&base.join(specifier));
        Ok(resolved.to_string_lossy().replace('\\', "/"))
    }

    fn load_source(&mut self, url: &str, mod_type: Option<&str>) -> Result<ModuleSource, JsError> {
        if let Some(path) = url.strip_suffix("?ksbytes") {
            let bytes = fs::read(path).map_err(|_| {
                JsError::new(ErrorKind::SyntaxError, format!("cannot load module {url}"))
            })?;
            return Ok(ModuleSource::Source(bytes_module_source(&bytes)));
        }
        if mod_type == Some("bytes") {
            let bytes = fs::read(url).map_err(|_| {
                JsError::new(ErrorKind::SyntaxError, format!("cannot load module {url}"))
            })?;
            return Ok(ModuleSource::Source(bytes_module_source(&bytes)));
        }
        if url == self.entry_url && mod_type.is_none() {
            return Ok(ModuleSource::Source(self.entry_source.clone()));
        }
        let text = fs::read_to_string(url).map_err(|_| {
            JsError::new(ErrorKind::SyntaxError, format!("cannot load module {url}"))
        })?;
        Ok(module_source_for(url, mod_type, text))
    }
}

#[rustfmt::skip]
fn module_source_for(url: &str, mod_type: Option<&str>, text: String) -> ModuleSource {
    match mod_type {
        Some("json") => ModuleSource::Json(text), Some("text") => ModuleSource::Text(text), Some(_) => ModuleSource::Source(text),
        None => match Path::new(url).extension().and_then(|ext| ext.to_str()) { Some("json") => ModuleSource::Json(text), Some("txt") => ModuleSource::Text(text), _ => ModuleSource::Source(text) },
    }
}

fn bytes_module_source(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 4 + 140);
    out.push_str("export default (function(){var ab=new ArrayBuffer(");
    out.push_str(&bytes.len().to_string());
    out.push_str(");var v=new Uint8Array(ab);v.set([");
    for (index, byte) in bytes.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&byte.to_string());
    }
    out.push_str("]);return new Uint8Array(ab.transferToImmutable());})();");
    out
}

#[rustfmt::skip]
fn global_value(vm: &mut Vm, name: &str) -> Option<Value> { let atom = vm.atoms.intern(name); let value = vm.global_binding(atom).filter(|b| b.defined).map(|b| b.value); if let Some(v) = value { vm.native_objects.push(v); } value }
fn reset_realms(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, use_agent: bool) {
    let fresh = RealmTable {
        realms: vec![RealmState::default()],
        function_protos: vec![vm.intrinsics.function_proto],
        array_ctors: vec![None],
        factory: global_value(vm, "__ks_call_factory"),
        set_proto: global_value(vm, "__ks_set_proto"),
        reflect_construct: replace_reflect_construct(vm, host),
        first_test_global: vm.globals.len(),
        agents: use_agent,
        ..RealmTable::default()
    };
    table(|table| *table = fresh);
}
/// Only the runner knows the realm of a `newTarget`, which decides the default prototype. Its
/// version takes the place of the native code, so tests still see the function of the engine.
fn replace_reflect_construct(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Option<NativeFnPtr> {
    let reflect = global_value(vm, "Reflect")?;
    let construct_atom = vm.atoms.intern("construct");
    let construct = get_property(vm, host, reflect, construct_atom).ok()?;
    let index = vm.heap.header(construct.as_object()?).aux_u32 as usize;
    let native = vm.natives.get_mut(index)?;
    Some(std::mem::replace(
        &mut native.func,
        reflect_construct_native,
    ))
}
fn agents_enabled() -> bool {
    table(|table| table.agents)
}
#[rustfmt::skip]
fn realm_id_arg(_vm: &mut Vm, args: &[Value], index: usize) -> Result<usize, JsError> {
    let id = arg(args, index).as_i32().filter(|id| *id >= 0).map(|id| id as usize).ok_or_else(|| JsError::new(ErrorKind::TypeError, "invalid realm id"))?;
    if !table(|table| id < table.realms.len()) { return Err(JsError::new(ErrorKind::TypeError, "unknown realm id")); }
    Ok(id)
}
#[rustfmt::skip]
fn realm_binding(vm: &Vm, id: usize, atom: Atom) -> Option<GlobalBinding> { if active_realm() == id { return vm.global_binding(atom); } table(|table| table.realms.get(id).and_then(|s| s.binding(atom))) }
#[rustfmt::skip]
fn realm_declare(vm: &mut Vm, id: usize, atom: Atom, value: Value) { if active_realm() == id { vm.declare_global(atom, value, true); return; } table(|table| { if let Some(s) = table.realms.get_mut(id) { s.declare(atom, value); } }); vm.native_objects.push(value); }
#[rustfmt::skip]
pub(crate) fn collect_array(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Vec<Value>, JsError> {
    let length_atom = vm.atoms.intern("length"); let length = get_property(vm, host, value, length_atom)?.as_i32().unwrap_or(0).max(0) as usize;
    let mut out = Vec::with_capacity(length);
    for index in 0..length { let item = get_element(vm, host, value, Value::from_i32(index as i32))?; vm.native_objects.push(item); out.push(item); }
    Ok(out)
}
#[rustfmt::skip]
pub(crate) fn js_string(vm: &mut Vm, text: &str) -> Value { let id = if text.is_ascii() { vm.heap.alloc_latin1(text.as_bytes()) } else { let units: Vec<u16> = text.encode_utf16().collect(); vm.heap.alloc_utf16(&units) }; Value::from_string(id) }
#[rustfmt::skip]
pub(crate) fn make_realm_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, kind: ErrorKind, message: &str) -> Value {
    let proto = match kind {
        ErrorKind::Error | ErrorKind::AggregateError | ErrorKind::InternalError => vm.intrinsics.error_proto,
        ErrorKind::SyntaxError => vm.intrinsics.syntax_error_proto, ErrorKind::TypeError => vm.intrinsics.type_error_proto,
        ErrorKind::ReferenceError => vm.intrinsics.reference_error_proto, ErrorKind::RangeError => vm.intrinsics.range_error_proto,
        ErrorKind::UriError => vm.intrinsics.uri_error_proto, ErrorKind::EvalError => vm.intrinsics.eval_error_proto,
    };
    let value = vm.alloc_plain_object(SlabClass::Class2, ShapeId::EMPTY); let Some(id) = value.as_object() else { return Value::UNDEFINED; };
    vm.native_objects.push(value);
    if let Some(proto) = proto { let mut h = vm.heap.header(id); h.proto = Some(proto); h.flags |= FLAG_ERROR; vm.heap.set_header(id, &h); }
    let name_atom = vm.atoms.intern("name"); let name_value = js_string(vm, kind_name(kind)); let _ = set_property(vm, host, value, name_atom, name_value, false);
    if !message.is_empty() { let message_atom = vm.atoms.intern("message"); let message_value = js_string(vm, message); let _ = set_property(vm, host, value, message_atom, message_value, false); }
    value
}
#[rustfmt::skip]
fn set_value_proto(vm: &mut Vm, value: Value, proto: ObjectId) {
    let Some(id) = value.as_object() else { return; };
    let edit_id = wrapper_target(value).and_then(Value::as_object).unwrap_or(id);
    for object_id in [edit_id, id] { let mut h = vm.heap.header(object_id); if h.proto != Some(proto) { h.proto = Some(proto); vm.heap.set_header(object_id, &h); } }
    vm.heap.shapes.bump_all_proto_epochs();
}
#[rustfmt::skip]
fn wrapper_entry(handle: HostHandle) -> Result<WrapperEntry, JsError> { table(|table| table.wrappers.get(handle.raw() as usize).copied()).ok_or_else(|| JsError::new(ErrorKind::TypeError, "invalid host wrapper")) }
#[rustfmt::skip]
fn with_target<T>(vm: &mut Vm, handle: HostHandle, f: impl FnOnce(&mut Vm, &mut RealmHost, Value) -> Result<T, JsError>) -> Result<T, JsError> {
    let entry = wrapper_entry(handle)?; let prev = switch_to(vm, entry.realm); let mut host = RealmHost;
    let outcome = f(vm, &mut host, entry.target); restore_realm(vm, prev); outcome
}
#[rustfmt::skip]
pub(crate) fn call_helper(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, helper: Option<Value>, args: &[Value]) -> Result<Value, JsError> {
    let Some(helper) = helper else { return Err(JsError::new(ErrorKind::TypeError, "missing host helper")); };
    vm.call_value(helper, Value::UNDEFINED, args, host)
}

/// Host hooks used by the Test262 harness; realm calls switch the active realm.
#[derive(Clone, Copy)]
pub struct RealmHost;

#[rustfmt::skip]
impl HostHooks<Vm> for RealmHost {
    fn host_get_prop(&mut self, vm: &mut Vm, handle: HostHandle, _recv: Value, key: Atom) -> Result<Value, JsError> { with_target(vm, handle, |vm, host, target| get_property(vm, host, target, key)) }
    fn host_set_prop(&mut self, vm: &mut Vm, handle: HostHandle, _recv: Value, key: Atom, value: Value) -> Result<bool, JsError> { with_target(vm, handle, |vm, host, target| set_property(vm, host, target, key, value, false)) }
    fn host_get_elem(&mut self, vm: &mut Vm, handle: HostHandle, index: u32) -> Result<Value, JsError> { with_target(vm, handle, |vm, host, target| get_element(vm, host, target, Value::from_i32(index as i32))) }
    fn host_set_elem(&mut self, vm: &mut Vm, handle: HostHandle, index: u32, value: Value) -> Result<bool, JsError> { with_target(vm, handle, |vm, host, target| set_element(vm, host, target, Value::from_i32(index as i32), value, false)) }
    fn host_call(&mut self, vm: &mut Vm, handle: HostHandle, this: Value, args: &[Value]) -> Result<Value, JsError> { call_target(vm, self, wrapper_entry(handle)?, this, args) }
    fn host_construct(&mut self, vm: &mut Vm, handle: HostHandle, new_target: Value, args: &[Value]) -> Result<Value, JsError> { construct_wrapped(vm, self, wrapper_entry(handle)?, new_target, args) }
    fn host_is_array_constructor(&mut self, _vm: &mut Vm, handle: HostHandle) -> bool { wrapper_entry(handle).is_ok_and(|entry| table(|table| entry.realm != table.active && table.array_ctors[entry.realm] == entry.target.as_object())) }
    fn host_get_prop_dynamic(&mut self, vm: &mut Vm, handle: HostHandle, _recv: Value, key: Value) -> Result<Value, JsError> { with_target(vm, handle, |vm, host, target| get_element(vm, host, target, key)) }
    fn host_has_prop(&mut self, vm: &mut Vm, handle: HostHandle, key: Value) -> Result<bool, JsError> { with_target(vm, handle, |vm, host, target| { let atom = key_atom(vm, key).ok_or_else(|| JsError::new(ErrorKind::TypeError, "invalid property key"))?; has_property(vm, host, target, atom) }) }
    fn host_delete_prop(&mut self, vm: &mut Vm, handle: HostHandle, key: Value) -> Result<bool, JsError> { with_target(vm, handle, |vm, host, target| { let atom = key_atom(vm, key).ok_or_else(|| JsError::new(ErrorKind::TypeError, "invalid property key"))?; delete_property(vm, host, target, atom) }) }
    fn host_own_keys(&mut self, vm: &mut Vm, handle: HostHandle) -> Result<Vec<Value>, JsError> { let keys = with_target(vm, handle, |vm, host, target| own_property_keys(vm, host, target))?; vm.native_objects.extend_from_slice(&keys); Ok(keys) }
    fn host_get_own_prop_desc(&mut self, vm: &mut Vm, handle: HostHandle, key: Value) -> Result<Option<PropDesc>, JsError> { with_target(vm, handle, |vm, host, target| get_own_property_desc(vm, host, target, key)) }
    fn host_define_own_prop(&mut self, vm: &mut Vm, handle: HostHandle, key: Value, desc: PropDesc) -> Result<bool, JsError> { with_target(vm, handle, |vm, host, target| define_own_property(vm, host, target, key, &desc)) }
    fn host_get_proto(&mut self, vm: &mut Vm, handle: HostHandle) -> Result<Option<ObjectId>, JsError> { with_target(vm, handle, |vm, _host, target| Ok(target.as_object().and_then(|id| vm.heap.proto_of(id)))) }
    fn host_set_proto(&mut self, vm: &mut Vm, handle: HostHandle, proto: Option<ObjectId>) -> Result<bool, JsError> { with_target(vm, handle, |vm, host, target| { let proto = proto.map_or(Value::NULL, Value::from_object); let helper = table(|table| table.set_proto); let result = call_helper(vm, host, helper, &[target, proto])?; Ok(result.as_bool().unwrap_or(false)) }) }
    fn host_is_extensible(&mut self, vm: &mut Vm, handle: HostHandle) -> Result<bool, JsError> { with_target(vm, handle, |vm, _host, target| { let Some(id) = target.as_object() else { return Ok(false); }; Ok(vm.heap.header(id).flags & FLAG_EXTENSIBLE != 0) }) }
    fn host_import_dynamic(&mut self, vm: &mut Vm, spec: Value, referrer: Option<&str>, opts: Value) -> Result<ObjectId, JsError> { crate::agent::host_import_dynamic(vm, spec, referrer, opts) }
    fn now_ms(&self) -> f64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0) }
}

#[rustfmt::skip]
pub(crate) fn construct_target(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value, new_target: Value, args: &[Value]) -> Result<Value, JsError> {
    let result = vm.construct_value(host, target, args)?;
    if new_target.to_bits() != target.to_bits() { let proto_atom = vm.atoms.intern("prototype"); let proto = get_property(vm, host, new_target, proto_atom)?; if let Some(proto_id) = proto.as_object() { set_value_proto(vm, result, proto_id); } }
    Ok(result)
}
#[rustfmt::skip]
fn sync_global_bindings(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: usize) -> Result<(), JsError> {
    for index in 0..vm.globals.len() {
        let atom = vm.globals[index].atom; let name = vm.atoms.resolve(atom).unwrap_or("");
        if name.starts_with("__ks_") || name.starts_with('\0') || matches!(name, "Proxy" | "Symbol") { continue; }
        let value = vm.globals[index].value;
        if wind::vm::is_callable(vm, value) { let wrapped = wrap_value(vm, host, id, value, true)?; vm.globals[index].value = wrapped; }
    }
    Ok(())
}
fn root_exec_state(vm: &mut Vm) {
    let mut values: Vec<Value> = vm.regs.clone();
    values.extend_from_slice(&vm.handle_stack);
    values.extend(vm.frames.iter().map(|f| Value::from_object(f.closure)));
    for cold in &vm.cold_frames {
        values.push(cold.new_target);
        if let Some(id) = cold.arguments_obj {
            values.push(Value::from_object(id));
        }
        if let Some(id) = cold.dynamic_env {
            values.push(Value::from_object(id));
        }
        if let Some(PendingCompletion::Throw(v) | PendingCompletion::Return(v)) =
            &cold.pending_completion
        {
            values.push(*v);
        }
    }
    for value in values {
        vm.native_objects.push(value);
    }
}
#[rustfmt::skip]
pub(crate) struct ExecState { frames: Vec<CallFrame>, cold: Vec<CallFrameCold>, regs: Vec<Value>, handles: Vec<Value>, open_upvals: Vec<OpenUpvalue>, open_top: u32, open_by: Vec<u32>, active: u32, pending_error: Option<JsError>, pending_throw: Option<Value> }
#[rustfmt::skip]
pub(crate) fn suspend_exec_state(vm: &mut Vm) -> ExecState {
    root_exec_state(vm);
    ExecState { frames: std::mem::take(&mut vm.frames), cold: std::mem::take(&mut vm.cold_frames), regs: std::mem::take(&mut vm.regs), handles: std::mem::take(&mut vm.handle_stack), open_upvals: std::mem::take(&mut vm.open_upvals), open_top: std::mem::replace(&mut vm.open_upvals_top, 0), open_by: std::mem::take(&mut vm.open_by_upval), active: std::mem::replace(&mut vm.active_frames, 0), pending_error: vm.pending_error.take(), pending_throw: vm.pending_throw.take() }
}
#[rustfmt::skip]
pub(crate) fn resume_exec_state(vm: &mut Vm, saved: ExecState) {
    vm.frames = saved.frames; vm.cold_frames = saved.cold; vm.regs = saved.regs; vm.handle_stack = saved.handles; vm.open_upvals = saved.open_upvals; vm.open_upvals_top = saved.open_top; vm.open_by_upval = saved.open_by; vm.active_frames = saved.active; vm.pending_error = saved.pending_error; vm.pending_throw = saved.pending_throw;
}
#[rustfmt::skip]
fn install_fresh_builtins(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<Intrinsics, JsError> {
    let saved = suspend_exec_state(vm);
    let result = install_bootstrap_realm(vm, host);
    resume_exec_state(vm, saved);
    result
}
#[rustfmt::skip]
fn create_realm(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<usize, JsError> {
    let saved = take_vm_realm(vm); root_realm(vm, &saved);
    if let Err(error) = install_fresh_builtins(vm, host) { install_realm(vm, saved); return Err(error); }
    let mut state = take_vm_realm(vm);
    let registry_atom = vm.atoms.intern("\0ks_symbol_registry");
    if let Some(binding) = saved.binding(registry_atom) { state.hidden_globals.insert(registry_atom, binding.value); }
    root_realm(vm, &state);
    let array_atom = vm.atoms.intern("Array");
    let array = state.binding(array_atom).and_then(|binding| binding.value.as_object());
    let id = table(|table| { table.function_protos.push(state.intrinsics.function_proto); table.array_ctors.push(array); table.realms.push(state); table.realms.len() - 1 });
    install_realm(vm, saved);
    let previous = switch_to(vm, id);
    let setup = (|| -> Result<(), JsError> { 
        install_native(vm, "__ks_wrap_value", wrap_value_native);
        // Tests need this realm's own Proxy and Symbol, but the script wraps every global.
        let own = ["Proxy", "Symbol"].map(|name| { let atom = vm.atoms.intern(name); vm.global_binding(atom) });
        vm.with_harness_globals(|vm| eval_script_value(vm, host, TRAVERSE_SCRIPT))?;
        for binding in own.into_iter().flatten() { vm.declare_global(binding.atom, binding.value, binding.defined); }
        sync_global_bindings(vm, host, id)?;
        // No property leads to %ThrowTypeError%. Strict functions put it in their `arguments`.
        let thrower = vm.atoms.intern("__ks_arguments_thrower");
        if let Some(binding) = vm.global_binding(thrower) { let wrapped = wrap_value(vm, host, id, binding.value, true)?; vm.declare_global(thrower, wrapped, true); }
        install_realm_262(vm, host)
    })();
    restore_realm(vm, previous); setup?; Ok(id)
}
#[rustfmt::skip]
fn install_realm_262(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<(), JsError> {
    install_native(vm, "__ks_active_realm_id", active_realm_native);
    install_native(vm, "__ks_realm_262", realm_262_native);
    install_native(vm, "__ks_realm_eval", realm_eval_native);
    install_native(vm, "__ks_create_realm", create_realm_native);
    install_native(vm, "__ks_realm_global_get", realm_global_get_native);
    install_native(vm, "__ks_realm_global_set", realm_global_set_native);
    install_native(vm, "__ks_realm_global_has", realm_global_has_native);
    install_native(vm, "__ks_set_realm_globalThis", set_realm_global_native);
    install_native(vm, "__ks_detach_array_buffer", detach_array_buffer_native);
    install_native(vm, "__ks_gc", gc_native);
    install_native(vm, "__ks_eval_script", eval_script_native);
    vm.with_harness_globals(|vm| vm.eval_source(REALM_262_SCRIPT, host))?;
    if agents_enabled() { crate::agent::install_agent(vm, host)?; }
    Ok(())
}
#[rustfmt::skip]
fn create_realm_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> { Ok(Value::from_i32(create_realm(vm, host)? as i32)) }
#[rustfmt::skip]
fn active_realm_native(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> { Ok(Value::from_i32(active_realm() as i32)) }
#[rustfmt::skip]
fn realm_262_native(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = realm_id_arg(vm, args, 0)?; let atom = vm.atoms.intern("$262");
    let value = realm_binding(vm, id, atom).filter(|b| b.defined).map(|b| b.value).ok_or_else(|| JsError::new(ErrorKind::TypeError, "realm has no $262"))?;
    vm.native_objects.push(value); Ok(value)
}
#[rustfmt::skip]
fn wrap_value_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> { let id = active_realm(); wrap_value(vm, host, id, arg(args, 0), true) }
#[rustfmt::skip]
fn realm_eval_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = realm_id_arg(vm, args, 0)?; let source = string_arg(vm, args, 1)?; let prev = switch_to(vm, id);
    let result = eval_script_value(vm, host, &source); finish_realm_result(vm, host, prev, result)
}
/// The entry that a wrapper made by `__ks_call_factory` stands for.
fn factory_entry(vm: &mut Vm, args: &[Value]) -> Result<WrapperEntry, JsError> {
    let realm = realm_id_arg(vm, args, 0)?;
    let target = arg(args, 1);
    let target = wrapper_target(target).unwrap_or(target);
    let wrapper = target
        .as_object()
        .ok_or_else(|| JsError::new(ErrorKind::TypeError, "invalid wrapper target"))?;
    Ok(WrapperEntry {
        realm,
        target,
        wrapper,
        constructible: target_constructible(vm, target),
        in_place: false,
    })
}
#[rustfmt::skip]
fn realm_call_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let entry = factory_entry(vm, args)?; let call_args = collect_array(vm, host, arg(args, 3))?;
    call_target(vm, host, entry, arg(args, 2), &call_args)
}
#[rustfmt::skip]
pub(crate) fn target_constructible(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else { return false; };
    let header = vm.heap.header(id); let non_ctor = header.flags & NON_CONSTRUCTIBLE != 0;
    match header.kind { ObjectKind::Closure => !non_ctor, ObjectKind::NativeFn | ObjectKind::Host => header.flags & FLAG_CTOR != 0 && !non_ctor, ObjectKind::Proxy => true, _ => false }
}
#[rustfmt::skip]
fn realm_construct_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let entry = factory_entry(vm, args)?; let call_args = collect_array(vm, host, arg(args, 2))?;
    construct_wrapped(vm, host, entry, arg(args, 3), &call_args)
}
#[rustfmt::skip]
fn realm_global_get_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = realm_id_arg(vm, args, 0)?; let Some(atom) = key_atom(vm, arg(args, 1)) else { return Ok(Value::UNDEFINED); };
    let value = realm_binding(vm, id, atom).filter(|b| b.defined).map_or(Value::UNDEFINED, |b| b.value);
    let active = active_realm();
    if id == active || vm.atoms.resolve(atom) == Some("$262") { return Ok(value); }
    pass_out(vm, host, value, id, active)
}
#[rustfmt::skip]
fn realm_global_set_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = realm_id_arg(vm, args, 0)?; let value = pass_in(vm, host, arg(args, 2), id, true)?;
    if let Some(atom) = key_atom(vm, arg(args, 1)) { realm_declare(vm, id, atom, value); }
    Ok(Value::UNDEFINED)
}
#[rustfmt::skip]
fn realm_global_has_native(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = realm_id_arg(vm, args, 0)?; let present = key_atom(vm, arg(args, 1)).is_some_and(|atom| realm_binding(vm, id, atom).is_some_and(|b| b.defined));
    Ok(if present { Value::TRUE } else { Value::FALSE })
}
#[rustfmt::skip]
fn set_realm_global_native(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = realm_id_arg(vm, args, 0)?; let proxy = arg(args, 1); let proxy_id = proxy.as_object(); let atom = vm.atoms.intern("globalThis");
    if active_realm() == id { vm.declare_global(atom, proxy, true); vm.global_object = proxy_id; }
    else { table(|table| { if let Some(state) = table.realms.get_mut(id) { state.declare(atom, proxy); if proxy_id.is_some() { state.global_object = proxy_id; } } }); vm.native_objects.push(proxy); }
    Ok(Value::UNDEFINED)
}
/// GetFunctionRealm for a `newTarget`, as far as the runner can tell.
fn function_realm_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Option<usize> {
    value.as_object()?;
    let entry = wrapper_entry_of(value);
    let target = entry.map_or(value, |entry| entry.target);
    let id = target.as_object()?;
    let proto = if vm.heap.kind_of(id) == ObjectKind::Proxy {
        proxy_get_prototype_of(vm, host, id).unwrap_or(None)
    } else {
        vm.heap.proto_of(id)
    };
    let found = proto.and_then(|proto| {
        table(|table| table.function_protos.iter().position(|p| *p == Some(proto)))
    });
    found.or(entry.map(|entry| entry.realm))
}
/// Stands in for the native `Reflect.construct`, see `replace_reflect_construct`.
fn reflect_construct_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let original = table(|table| table.reflect_construct)
        .ok_or_else(|| JsError::new(ErrorKind::TypeError, "missing Reflect.construct"))?;
    if args.len() > 2
        && let Some(realm) = function_realm_of(vm, host, args[2]).filter(|realm| *realm > 0)
    {
        return construct_for_realm(vm, host, realm, args, original);
    }
    original(vm, host, this, args)
}
/// Constructs with a `newTarget` of `realm`, whose intrinsics provide the default prototype.
fn construct_for_realm(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    realm: usize,
    args: &[Value],
    original: NativeFnPtr,
) -> Result<Value, JsError> {
    let (target, call_args, new_target) = (arg(args, 0), arg(args, 1), arg(args, 2));
    let prototype_atom = vm.atoms.intern("prototype");
    let own = get_property(vm, host, new_target, prototype_atom)?;
    let name_atom = vm.atoms.intern("name");
    let name = get_property(vm, host, target, name_atom)?;
    let name = value_text(vm, name).unwrap_or_default();
    let hidden = match name.as_str() {
        "AsyncFunction" => Some("__ks_async_func_proto"),
        "GeneratorFunction" => Some("__ks_generator_func_proto"),
        "AsyncGeneratorFunction" => Some("__ks_async_gen_func_proto"),
        _ => None,
    };
    let proto = match own.as_object() {
        Some(id) => Some(id),
        None => default_proto(vm, host, realm, &name, hidden)?,
    };
    // These two look at `newTarget` themselves: one finds the realm, and one is abstract.
    let looks = matches!(name.as_str(), "AsyncFunction" | "Iterator");
    let effective = if own.is_object() || looks {
        new_target
    } else {
        target
    };
    let result = original(vm, host, Value::UNDEFINED, &[target, call_args, effective])?;
    let Some(proto) = proto else {
        return Ok(result);
    };
    if hidden.is_some() {
        // A function made from text is behind a proxy, which passes this on to the function.
        let helper = table(|table| table.set_proto);
        call_helper(vm, host, helper, &[result, Value::from_object(proto)])?;
    } else {
        set_value_proto(vm, result, proto);
    }
    Ok(result)
}
fn default_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    realm: usize,
    name: &str,
    hidden: Option<&str>,
) -> Result<Option<ObjectId>, JsError> {
    let global = |vm: &mut Vm, name: &str| {
        let atom = vm.atoms.intern(name);
        let binding = realm_binding(vm, realm, atom).filter(|binding| binding.defined);
        binding.map(|binding| binding.value)
    };
    let hidden = hidden.and_then(|hidden| global(vm, hidden));
    if let Some(proto) = hidden.and_then(Value::as_object) {
        return Ok(Some(proto));
    }
    let mut constructor = global(vm, name);
    if constructor.is_none()
        && let Some(intl) = global(vm, "Intl")
    {
        let atom = vm.atoms.intern(name);
        let found = get_property(vm, host, intl, atom).ok();
        constructor = found.filter(|value| value.is_object());
    }
    let Some(constructor) = constructor.or_else(|| global(vm, "Object")) else {
        return Ok(None);
    };
    let prototype_atom = vm.atoms.intern("prototype");
    Ok(get_property(vm, host, constructor, prototype_atom)?.as_object())
}

/// Sends every script through a file of stored functions, see `Vm::store_every_script`.
pub(crate) static STORED: AtomicBool = AtomicBool::new(false);

pub(crate) fn new_realm(lazy: bool) -> Result<Realm, JsError> {
    let mut realm = Realm::with_options(test262_options(lazy))?;
    if STORED.load(Ordering::Relaxed) {
        realm.vm.store_every_script();
    }
    Ok(realm)
}
pub(crate) fn test262_options(lazy: bool) -> wind::realm::RealmOptions {
    let policy = if lazy {
        wind::compiler::lazy_store::LazyPolicy {
            min_bytes: 0,
            force: true,
        }
    } else {
        wind::compiler::lazy_store::LazyPolicy::default()
    };
    wind::realm::RealmOptions {
        proposals: true,
        lazy: policy,
    }
}
#[rustfmt::skip]
pub(crate) fn arg(args: &[Value], index: usize) -> Value { args.get(index).copied().unwrap_or(Value::UNDEFINED) }
#[rustfmt::skip]
pub(crate) fn value_text(vm: &Vm, value: Value) -> Option<String> { let id = value.as_string()?; Some(String::from_utf16_lossy(&vm.heap.string_code_units(id))) }
#[rustfmt::skip]
pub(crate) fn string_arg(vm: &Vm, args: &[Value], index: usize) -> Result<String, JsError> { value_text(vm, arg(args, index)).ok_or_else(|| JsError::new(ErrorKind::TypeError, "expected a string argument")) }
#[rustfmt::skip]
pub(crate) fn key_atom(vm: &mut Vm, key: Value) -> Option<Atom> {
    if let Some(text) = value_text(vm, key) { return Some(vm.atoms.intern(&text)); }
    if let Some(int) = key.as_i32() { return Some(vm.atoms.intern(&int.to_string())); }
    if let Some(symbol) = key.as_symbol() { return Some(Atom::from_symbol(symbol)); }
    None
}

#[rustfmt::skip]
fn report_native(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let called = vm.atoms.intern("$ks_done_called"); vm.declare_global(called, Value::TRUE, true);
    if arg(args, 0).as_bool() != Some(true) { let failed = vm.atoms.intern("$ks_done_failed"); vm.declare_global(failed, Value::TRUE, true); }
    Ok(Value::UNDEFINED)
}
#[rustfmt::skip]
pub(crate) fn eval_script_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, source: &str) -> Result<Value, JsError> {
    let chunk = if vm.lazy_compilation_enabled() {
        vm.compile_script_deferred(source, None)?
    } else {
        let first = vm.chunks.len();
        let program = parse_script_with_proposals(source, &mut vm.atoms, false, vm.proposals)?;
        let chunk = compile_script(&program, &mut vm.heap, &mut vm.atoms, &mut vm.chunks, false)?;
        vm.attach_source(first, source);
        chunk
    };
    let index = vm.heap.alloc_closure(ClosureData { chunk: Some(chunk), env: None, upvalues: Vec::new(), home: None });
    let mut header = ObjHeader::new(wind::ObjectKind::Closure); header.proto = vm.intrinsics.function_proto; header.flags |= FLAG_CALLABLE;
    let id = vm.heap.alloc_object(SlabClass::Class0, header); let callee = Value::from_object(id); vm.heap.keep_alive_until_job_end(callee);
    let mut patched = vm.heap.header(id); patched.payload = u64::from(index); vm.heap.set_header(id, &patched);
    let this_atom = vm.atoms.intern("globalThis");
    let this = vm.global_binding(this_atom).filter(|b| b.defined).map_or(Value::UNDEFINED, |b| b.value);
    vm.call_value(callee, this, &[], host)
}
#[rustfmt::skip]
fn eval_script_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> { let source = string_arg(vm, args, 0)?; eval_script_value(vm, host, &source) }
/// The object that `$262.IsHTMLDDA` stands for has to return null when it is called.
fn html_dda_native(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::NULL)
}
fn install_html_dda(vm: &mut Vm) {
    let atom = vm.atoms.intern("__ks_html_dda");
    let function = vm.register_native(atom, html_dda_native);
    let Some(id) = function.as_object() else {
        return;
    };
    let mut header = vm.heap.header(id);
    header.flags = (header.flags & !FLAG_CTOR) | NON_CONSTRUCTIBLE;
    vm.heap.set_header(id, &header);
    vm.declare_global(atom, Value::undetectable_object(id), true);
}
#[rustfmt::skip]
fn detach_array_buffer_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let buffer = arg(args, 0);
    let id = buffer.as_object().filter(|&id| vm.heap.kind_of(id) == wind::ObjectKind::ArrayBuffer).ok_or_else(|| JsError::new(ErrorKind::TypeError, "detachArrayBuffer requires an ArrayBuffer"))?;
    let _ = id;
    let detached_atom = vm.atoms.intern("detached");
    if get_property(vm, host, buffer, detached_atom)?.as_bool() == Some(true) { return Ok(Value::UNDEFINED); }
    let transfer_atom = vm.atoms.intern("transfer");
    let transfer = get_property(vm, host, buffer, transfer_atom)?;
    if transfer.is_undefined() { return Err(JsError::new(ErrorKind::TypeError, "ArrayBuffer has no transfer method")); }
    vm.call_value(transfer, buffer, &[], host)?; Ok(Value::UNDEFINED)
}
#[rustfmt::skip]
fn gc_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> { let _ = vm.collect_garbage(host); Ok(Value::UNDEFINED) }

fn kind_name(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::Error => "Error",
        ErrorKind::SyntaxError => "SyntaxError",
        ErrorKind::TypeError => "TypeError",
        ErrorKind::ReferenceError => "ReferenceError",
        ErrorKind::RangeError => "RangeError",
        ErrorKind::UriError => "URIError",
        ErrorKind::EvalError => "EvalError",
        ErrorKind::AggregateError => "AggregateError",
        ErrorKind::InternalError => "InternalError",
    }
}

fn install_native(vm: &mut Vm, name: &str, func: NativeFnPtr) {
    let atom = vm.atoms.intern(name);
    let value = vm.register_native(atom, func);
    vm.declare_global(atom, value, true);
}

/// Installs `$262` natives and runs the setup script for one test.
pub fn install_host(
    realm: &mut Realm,
    host: &mut dyn HostHooks<Vm>,
    use_agent: bool,
    is_async: bool,
) -> Result<(), JsError> {
    let vm = &mut realm.vm;
    install_native(vm, "__ks_report", report_native);
    install_native(vm, "__ks_eval_script", eval_script_native);
    install_native(vm, "__ks_detach_array_buffer", detach_array_buffer_native);
    install_native(vm, "__ks_gc", gc_native);
    install_native(vm, "__ks_create_realm", create_realm_native);
    install_native(vm, "__ks_realm_262", realm_262_native);
    install_native(vm, "__ks_realm_eval", realm_eval_native);
    install_native(vm, "__ks_realm_call", realm_call_native);
    install_native(vm, "__ks_realm_construct", realm_construct_native);
    install_native(vm, "__ks_realm_global_get", realm_global_get_native);
    install_native(vm, "__ks_realm_global_set", realm_global_set_native);
    install_native(vm, "__ks_realm_global_has", realm_global_has_native);
    install_native(vm, "__ks_set_realm_globalThis", set_realm_global_native);
    install_html_dda(vm);
    vm.with_harness_globals(|vm| vm.eval_source(SETUP_SCRIPT, host))?;
    if is_async {
        vm.with_harness_globals(|vm| vm.eval_source(DONE_SCRIPT, host))?;
    }
    let promise_atom = vm.atoms.intern("Promise");
    if let Some(binding) = vm.global_binding(promise_atom) {
        crate::agent::set_original_promise(binding.value);
    }
    if use_agent {
        crate::agent::begin_main_test();
        crate::agent::install_agent(vm, host)?;
    }
    reset_realms(vm, host, use_agent);
    Ok(())
}
