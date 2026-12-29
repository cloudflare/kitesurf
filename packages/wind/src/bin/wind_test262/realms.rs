// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0


use std::fs;
use std::path::{Component, Path, PathBuf};

use wind::builtins::install_bootstrap_realm;
use wind::builtins::proxy::proxy_get_prototype_of;
use wind::error::{ErrorKind, JsError};
use wind::host::{HostHandle, HostHooks, PropDesc};
use wind::module::runtime::{ModuleSource, ModuleSourceLoader};
use wind::parser::parse_script_with_proposals;
use wind::realm::{Intrinsics, Realm};
use wind::vm::{
};
use wind::{Atom, ShapeId, SlabClass};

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
$262.createRealm = function() {
  return __ks_realm_262(__ks_create_realm());
};
$262.detachArrayBuffer = __ks_detach_array_buffer; $262.gc = __ks_gc;
var __ks_call_factory = (function(call, construct, defineProperty, ownKeys, getDesc) {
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
fn global_value(vm: &mut Vm, name: &str) -> Option<Value> { let atom = vm.atoms.intern(name); let value = vm.hidden_global(atom).or_else(|| vm.global_binding(atom).filter(|b| b.defined).map(|b| b.value)); if let Some(v) = value { vm.native_objects.push(v); } value }
}
    native.magic_fn = None;
    native.magic = 0;
}
}
#[rustfmt::skip]
fn realm_id_arg(_vm: &mut Vm, args: &[Value], index: usize) -> Result<usize, JsError> {
    let id = arg(args, index).as_i32().filter(|id| *id >= 0).map(|id| id as usize).ok_or_else(|| JsError::new(ErrorKind::TypeError, "invalid realm id"))?;
    Ok(id)
}
#[rustfmt::skip]
fn realm_binding(vm: &Vm, id: usize, atom: Atom) -> Option<GlobalBinding> {
    if active_realm() == id {
        return vm
            .hidden_global(atom)
            .map(|value| GlobalBinding::new(atom, value, true))
            .or_else(|| vm.global_binding(atom));
    }
    table(|table| table.realms.get(id).and_then(|s| s.binding(atom)))
}
#[rustfmt::skip]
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
    for object_id in [edit_id, id] { let mut h = vm.heap.header(object_id); if h.proto != Some(proto) { h.proto = Some(proto); vm.heap.set_header(object_id, &h); } }
    vm.heap.shapes.bump_all_proto_epochs();
}
#[rustfmt::skip]
#[rustfmt::skip]
fn with_target<T>(vm: &mut Vm, handle: HostHandle, f: impl FnOnce(&mut Vm, &mut RealmHost, Value) -> Result<T, JsError>) -> Result<T, JsError> {
    let entry = wrapper_entry(handle)?; let prev = switch_to(vm, entry.realm); let mut host = RealmHost;
    let outcome = f(vm, &mut host, entry.target); restore_realm(vm, prev); outcome
}
#[rustfmt::skip]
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
    fn host_get_prop_dynamic(&mut self, vm: &mut Vm, handle: HostHandle, _recv: Value, key: Value) -> Result<Value, JsError> { with_target(vm, handle, |vm, host, target| get_element(vm, host, target, key)) }
    fn host_has_prop(&mut self, vm: &mut Vm, handle: HostHandle, key: Value) -> Result<bool, JsError> { with_target(vm, handle, |vm, host, target| { let atom = key_atom(vm, key).ok_or_else(|| JsError::new(ErrorKind::TypeError, "invalid property key"))?; has_property(vm, host, target, atom) }) }
    fn host_delete_prop(&mut self, vm: &mut Vm, handle: HostHandle, key: Value) -> Result<bool, JsError> { with_target(vm, handle, |vm, host, target| { let atom = key_atom(vm, key).ok_or_else(|| JsError::new(ErrorKind::TypeError, "invalid property key"))?; delete_property(vm, host, target, atom) }) }
    fn host_get_own_prop_desc(&mut self, vm: &mut Vm, handle: HostHandle, key: Value) -> Result<Option<PropDesc>, JsError> { with_target(vm, handle, |vm, host, target| get_own_property_desc(vm, host, target, key)) }
    fn host_get_proto(&mut self, vm: &mut Vm, handle: HostHandle) -> Result<Option<ObjectId>, JsError> { with_target(vm, handle, |vm, _host, target| Ok(target.as_object().and_then(|id| vm.heap.proto_of(id)))) }
    fn host_is_extensible(&mut self, vm: &mut Vm, handle: HostHandle) -> Result<bool, JsError> { with_target(vm, handle, |vm, _host, target| { let Some(id) = target.as_object() else { return Ok(false); }; Ok(vm.heap.header(id).flags & FLAG_EXTENSIBLE != 0) }) }
    fn host_import_dynamic(&mut self, vm: &mut Vm, spec: Value, referrer: Option<&str>, opts: Value) -> Result<ObjectId, JsError> { crate::agent::host_import_dynamic(vm, spec, referrer, opts) }
    fn now_ms(&self) -> f64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0) }
}

#[rustfmt::skip]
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
    }
    Ok(())
}
}
#[rustfmt::skip]
fn create_realm(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<usize, JsError> {
    let saved = take_vm_realm(vm); root_realm(vm, &saved);
    if let Err(error) = install_fresh_builtins(vm, host) { install_realm(vm, saved); return Err(error); }
    let mut state = take_vm_realm(vm);
    let registry_atom = vm.atoms.intern("\0ks_symbol_registry");
    if let Some(binding) = saved.binding(registry_atom) { state.hidden_globals.insert(registry_atom, binding.value); }
    root_realm(vm, &state);
    install_realm(vm, saved);
    let previous = switch_to(vm, id);
    let setup = (|| -> Result<(), JsError> { 
        install_native(vm, "__ks_wrap_value", wrap_value_native);
        // Tests need this realm's own Proxy and Symbol, but the script wraps every global.
        let own = ["Proxy", "Symbol"].map(|name| { let atom = vm.atoms.intern(name); vm.global_binding(atom) });
        vm.with_harness_globals(|vm| eval_script_value(vm, host, TRAVERSE_SCRIPT))?;
        for binding in own.into_iter().flatten() { vm.declare_global(binding.atom, binding.value, binding.defined); }
        sync_global_bindings(vm, host, id)?;
        if let Some(value) = vm.hidden_global(thrower) {
            let wrapped = wrap_value(vm, host, id, value, true)?;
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
#[rustfmt::skip]
fn realm_eval_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = realm_id_arg(vm, args, 0)?; let source = string_arg(vm, args, 1)?; let prev = switch_to(vm, id);
}
#[rustfmt::skip]
fn realm_call_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
}
#[rustfmt::skip]
    let Some(id) = value.as_object() else { return false; };
    match header.kind { ObjectKind::Closure => !non_ctor, ObjectKind::NativeFn | ObjectKind::Host => header.flags & FLAG_CTOR != 0 && !non_ctor, ObjectKind::Proxy => true, _ => false }
}
#[rustfmt::skip]
fn realm_construct_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
}
#[rustfmt::skip]
fn realm_global_get_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = realm_id_arg(vm, args, 0)?; let Some(atom) = key_atom(vm, arg(args, 1)) else { return Ok(Value::UNDEFINED); };
    let value = realm_binding(vm, id, atom).filter(|b| b.defined).map_or(Value::UNDEFINED, |b| b.value);
}
#[rustfmt::skip]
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
    Ok(Value::UNDEFINED)
}
}
    };
    };
    Ok(result)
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
        let program = parse_script_with_proposals(source, &mut vm.atoms, false, vm.proposals)?;
        vm.attach_source(first, source);
        chunk
    };
    let id = vm.heap.alloc_object(SlabClass::Class0, header); let callee = Value::from_object(id); vm.heap.keep_alive_until_job_end(callee);
    let this_atom = vm.atoms.intern("globalThis");
    let this = vm.global_binding(this_atom).filter(|b| b.defined).map_or(Value::UNDEFINED, |b| b.value);
    vm.call_value(callee, this, &[], host)
}
#[rustfmt::skip]
fn eval_script_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> { let source = string_arg(vm, args, 0)?; eval_script_value(vm, host, &source) }
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
) -> Result<Value, JsError> {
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
    Ok(())
}
