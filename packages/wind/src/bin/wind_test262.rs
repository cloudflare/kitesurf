// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `wind_test262` CLI: `--eval <code>` and the Test262 JSON reporter.

use std::cell::RefCell;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

use rustc_hash::FxHashMap;
use wind::builtins::install_bootstrap_realm;
use wind::builtins::promise::drain_microtasks;
use wind::builtins::proxy::proxy_get_prototype_of;
use wind::compiler::compile_script;
use wind::error::{ErrorKind, JsError};
use wind::eval_fresh;
use wind::heap::{
    ClosureData, FLAG_CALLABLE, FLAG_CTOR, FLAG_EXOTIC, FLAG_EXTENSIBLE, ObjHeader, ObjectKind,
};
use wind::host::{HostHandle, HostHooks, PropDesc};
use wind::module::runtime::{ModuleRuntime, ModuleSource, ModuleSourceLoader};
use wind::parser::parse_script;
use wind::realm::{Intrinsics, Realm};
use wind::value::{ObjectId, Value};
use wind::vm::{
    CallFrame, CallFrameCold, GlobalBinding, NativeFnPtr, OpenUpvalue, PendingCompletion, Vm,
    delete_property, get_element, get_own_property_desc, get_property, has_property, set_element,
    set_property,
};
use wind::{Atom, ShapeId, SlabClass};

const FUEL_PER_TEST: u64 = 5_000_000;
const MAX_MICROTASK_STEPS: usize = 4096;

const SETUP_SCRIPT: &str = r#"
function $DONE(error) {
  if (error) { __ks_report(false); } else { __ks_report(true); }
}
function __ks_make_global() {
  return new Proxy({}, {
    get: function(target, key) { return __ks_global_get(key); },
    set: function(target, key, value) { __ks_global_set(key, value); return true; },
    has: function(target, key) { return __ks_global_has(key); },
    getOwnPropertyDescriptor: function(target, key) {
      if (!__ks_global_has(key)) return undefined;
      return { value: __ks_global_get(key), writable: true, enumerable: true, configurable: true };
    }
  });
}
var globalThis = __ks_make_global(); var $262 = {};
$262.global = __ks_make_global(); $262.evalScript = __ks_eval_script;
$262.createRealm = function() {
  var id = __ks_create_realm(); var global = __ks_make_realm_global(id);
  __ks_set_realm_globalThis(id, global);
  return { global: global, evalScript: function(source) { return __ks_realm_eval(id, source); } };
};
$262.detachArrayBuffer = __ks_detach_array_buffer; $262.gc = __ks_gc;
var __ks_make_realm_global = (function(ProxyCtor, getFn, setFn, hasFn) {
  return function(id) {
    return new ProxyCtor({}, {
      get: function(t, key) { return getFn(id, key); },
      set: function(t, key, value) { setFn(id, key, value); return true; },
      defineProperty: function(t, key, desc) { if ("value" in desc) setFn(id, key, desc.value); return true; },
      has: function(t, key) { return hasFn(id, key); },
      getOwnPropertyDescriptor: function(t, key) {
        if (!hasFn(id, key)) return undefined;
        return { value: getFn(id, key), writable: true, enumerable: true, configurable: true };
      }
    });
  };
})(Proxy, __ks_realm_global_get, __ks_realm_global_set, __ks_realm_global_has);
function __ks_throw_value(value) { throw value; }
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
var __ks_own_keys = (function(ownKeys) { return function(o) { return ownKeys(o); }; })(Reflect.ownKeys);
var __ks_define_prop = (function(defineProperty) { return function(o, k, d) { return defineProperty(o, k, d); }; })(Object.defineProperty);
var __ks_set_proto = (function(setPrototypeOf) { return function(o, p) { return setPrototypeOf(o, p); }; })(Reflect.setPrototypeOf);
var __ks_reflect_construct = Reflect.construct;
(function(orig, apply, realmOf, cross) {
  var wrapper = function(target, args, newTarget) {
    if (arguments.length >= 3) {
      var rid = realmOf(newTarget);
      if (rid > 0) return cross(rid, target, args, newTarget);
    }
    return apply(orig, this, arguments);
  };
  Object.defineProperty(wrapper, "length", { value: 2, writable: false, enumerable: false, configurable: true });
  Object.defineProperty(wrapper, "name", { value: "construct", writable: false, enumerable: false, configurable: true });
  Object.defineProperty(Reflect, "construct", { value: wrapper, writable: true, enumerable: false, configurable: true });
})(Reflect.construct, Reflect.apply, __ks_function_realm, __ks_cross_construct);
"#;
const TRAVERSE_SCRIPT: &str = r#"
(function() {
  var wrap = __ks_wrap_value, ownKeys = Reflect.ownKeys, getDesc = Object.getOwnPropertyDescriptor, defProp = Object.defineProperty, seen = [];
  function isSeen(o) { for (var i = 0; i < seen.length; i++) if (seen[i] === o) return true; seen.push(o); return false; }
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

#[derive(Default)]
struct Meta {
    flags: Vec<String>,
    includes: Vec<String>,
    negative: bool,
    negative_phase: String,
    negative_type: Option<String>,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--eval") {
        return match eval_fresh(&args.get(1).cloned().unwrap_or_default()) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
    }
    match args.first().map(String::as_str) {
        Some("run") => match run_test262(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                eprintln!("{message}");
                ExitCode::FAILURE
            }
        },
        _ => {
            eprintln!(
                "usage: wind_test262 --eval <code> | run --test262-path <dir> --output <dir>"
            );
            ExitCode::FAILURE
        }
    }
}

fn option_value(args: &[String], index: &mut usize, name: &str) -> Option<String> {
    if args.get(*index).map(String::as_str) == Some(name) {
        *index += 1;
        return args.get(*index).cloned();
    }
    None
}

fn run_test262(args: &[String]) -> Result<(), String> {
    let mut root: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut filter: Option<String> = None;
    let mut index = 0usize;
    while index < args.len() {
        if let Some(value) = option_value(args, &mut index, "--test262-path") {
            root = Some(PathBuf::from(value));
        } else if let Some(value) = option_value(args, &mut index, "--output") {
            output = Some(PathBuf::from(value));
        } else if let Some(value) = option_value(args, &mut index, "--config") {
            let _ = value;
        } else if let Some(value) = option_value(args, &mut index, "--filter") {
            filter = Some(value);
        }
        index += 1;
    }
    let root = root.ok_or_else(|| "missing --test262-path".to_owned())?;
    let output = output.ok_or_else(|| "missing --output".to_owned())?;
    let mut files = Vec::new();
    collect_tests(&root.join("test"), &root.join("test"), &mut files)?;
    files.sort();
    let harness = root.join("harness");
    let mut cases: Vec<(String, char)> = Vec::with_capacity(files.len());
    for path in files {
        let relative = path
            .strip_prefix(root.join("test"))
            .map_err(|_| "test path escaped root".to_owned())?;
        let name = relative.to_string_lossy().replace('\\', "/");
        let case_name = name.trim_end_matches(".js").to_owned();
        if let Some(pattern) = &filter
            && !case_name.contains(pattern)
        {
            continue;
        }
        let source = match fs::read_to_string(&path) {
            Ok(source) => source,
            Err(_) => {
                cases.push((case_name, 'F'));
                continue;
            }
        };
        let status = evaluate_case(&harness, &path, &source);
        cases.push((case_name, status));
    }
    fs::create_dir_all(&output).map_err(|error| format!("cannot create output dir: {error}"))?;
    let json = render_report(&cases);
    fs::write(output.join("latest.json"), json)
        .map_err(|error| format!("cannot write latest.json: {error}"))?;
    Ok(())
}

fn collect_tests(dir: &Path, root: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries =
        fs::read_dir(dir).map_err(|error| format!("cannot read {}: {error}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("read_dir entry failed: {error}"))?;
        let path = entry.path();
        if path.is_dir() {
            collect_tests(&path, root, out)?;
        } else if path.extension().is_some_and(|ext| ext == "js") {
            let name = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("");
            if !name.ends_with("FIXTURE.js") && path.starts_with(root) {
                out.push(path);
            }
        }
    }
    Ok(())
}

fn parse_meta(source: &str) -> Meta {
    let mut meta = Meta::default();
    let Some(start) = source.find("/*---") else {
        return meta;
    };
    let rest = &source[start + 5..];
    let Some(end) = rest.find("---*/") else {
        return meta;
    };
    let block = &rest[..end];
    let mut list_key: Option<&str> = None;
    for line in block.lines() {
        let trimmed = line.trim();
        if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("-"))
        {
            let item = item.trim().trim_matches('"').trim_matches('\'');
            match list_key {
                Some("flags") if !item.is_empty() => meta.flags.push(item.to_owned()),
                Some("includes") if !item.is_empty() => meta.includes.push(item.to_owned()),
                _ => {}
            }
            continue;
        }
        list_key = None;
        if let Some(rest) = trimmed.strip_prefix("flags:") {
            parse_list(rest, &mut meta.flags);
            if rest.trim().is_empty() {
                list_key = Some("flags");
            }
        } else if let Some(rest) = trimmed.strip_prefix("includes:") {
            parse_list(rest, &mut meta.includes);
            if rest.trim().is_empty() {
                list_key = Some("includes");
            }
        } else if trimmed.starts_with("negative:") {
            meta.negative = true;
        } else if let Some(rest) = trimmed.strip_prefix("phase:") {
            meta.negative_phase = rest.trim().to_owned();
        } else if let Some(rest) = trimmed.strip_prefix("type:")
            && (!meta.negative || meta.negative_type.is_none())
        {
            meta.negative_type = Some(rest.trim().to_owned());
        }
    }
    meta
}

fn parse_list(rest: &str, into: &mut Vec<String>) {
    let trimmed = rest.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(trimmed);
    for item in inner.split(',') {
        let item = item.trim().trim_matches('"').trim_matches('\'');
        if !item.is_empty() {
            into.push(item.to_owned());
        }
    }
}

fn harness_source(harness: &Path, includes: &[String]) -> Option<String> {
    let mut names = vec!["sta.js".to_owned(), "assert.js".to_owned()];
    names.extend(includes.iter().cloned());
    let mut combined = String::new();
    for name in names {
        let path = harness.join(&name);
        if let Ok(text) = fs::read_to_string(path) {
            combined.push_str(&text);
            combined.push('\n');
        } else if name != "sta.js" && name != "assert.js" {
            return None;
        }
    }
    Some(combined)
}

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

fn matches_error(error: &JsError, expected: Option<&String>) -> bool {
    let Some(expected) = expected else {
        return true;
    };
    kind_name(error.kind) == expected
}

fn install_native(vm: &mut Vm, name: &str, func: NativeFnPtr) {
    let atom = vm.atoms.intern(name);
    let value = vm.register_native(atom, func);
    vm.declare_global(atom, value, true);
}

fn install_host(realm: &mut Realm, host: &mut dyn HostHooks<Vm>) -> Result<(), JsError> {
    let vm = &mut realm.vm;
    install_native(vm, "__ks_report", report_native);
    install_native(vm, "__ks_eval_script", eval_script_native);
    install_native(vm, "__ks_global_get", global_get_native);
    install_native(vm, "__ks_global_set", global_set_native);
    install_native(vm, "__ks_global_has", global_has_native);
    install_native(vm, "__ks_detach_array_buffer", detach_array_buffer_native);
    install_native(vm, "__ks_gc", gc_native);
    install_native(vm, "__ks_create_realm", create_realm_native);
    install_native(vm, "__ks_realm_eval", realm_eval_native);
    install_native(vm, "__ks_realm_call", realm_call_native);
    install_native(vm, "__ks_realm_construct", realm_construct_native);
    install_native(vm, "__ks_realm_global_get", realm_global_get_native);
    install_native(vm, "__ks_realm_global_set", realm_global_set_native);
    install_native(vm, "__ks_realm_global_has", realm_global_has_native);
    install_native(vm, "__ks_set_realm_globalThis", set_realm_global_native);
    install_native(vm, "__ks_function_realm", function_realm_native);
    install_native(vm, "__ks_cross_construct", cross_construct_native);
    vm.eval_source(SETUP_SCRIPT, host)?;
    reset_realms(vm);
    Ok(())
}

#[rustfmt::skip]
struct RealmState { intrinsics: Intrinsics, globals: Vec<GlobalBinding>, global_index: FxHashMap<Atom, u32>, global_object: Option<ObjectId> }
#[rustfmt::skip]
impl RealmState {
    fn empty() -> Self { Self { intrinsics: Intrinsics::default(), globals: Vec::new(), global_index: FxHashMap::default(), global_object: None } }
    fn binding(&self, atom: Atom) -> Option<GlobalBinding> { self.global_index.get(&atom).and_then(|slot| self.globals.get(*slot as usize).copied()) }
    fn declare(&mut self, atom: Atom, value: Value) { if let Some(&slot) = self.global_index.get(&atom) { let b = &mut self.globals[slot as usize]; b.value = value; b.defined = true; return; } self.globals.push(GlobalBinding { atom, value, defined: true }); self.global_index.insert(atom, (self.globals.len() - 1) as u32); }
}
#[rustfmt::skip]
#[derive(Clone, Copy)]
struct WrapperEntry { realm: usize, target: Value, wrapper: ObjectId, constructible: bool }
#[rustfmt::skip]
struct RealmTable { realms: Vec<RealmState>, active: usize, thrower: Option<Value>, factory: Option<Value>, own_keys: Option<Value>, define_prop: Option<Value>, set_proto: Option<Value>, reflect_construct: Option<Value>, wrappers: Vec<WrapperEntry> }
#[rustfmt::skip]
thread_local! { static REALMS: RefCell<RealmTable> = RefCell::new(RealmTable { realms: Vec::new(), active: 0, thrower: None, factory: None, own_keys: None, define_prop: None, set_proto: None, reflect_construct: None, wrappers: Vec::new() }); }

#[rustfmt::skip]
fn take_vm_realm(vm: &mut Vm) -> RealmState { RealmState { intrinsics: vm.intrinsics, globals: std::mem::take(&mut vm.globals), global_index: std::mem::take(&mut vm.global_index), global_object: vm.global_object.take() } }
#[rustfmt::skip]
fn install_realm(vm: &mut Vm, state: RealmState) { vm.intrinsics = state.intrinsics; vm.globals = state.globals; vm.global_index = state.global_index; vm.global_object = state.global_object; }
#[rustfmt::skip]
fn root_realm(vm: &mut Vm, state: &RealmState) { for b in &state.globals { vm.native_objects.push(b.value); } if let Some(g) = state.global_object { vm.native_objects.push(Value::from_object(g)); } }
#[rustfmt::skip]
fn active_realm() -> usize { REALMS.with(|c| c.borrow().active) }
#[rustfmt::skip]
fn switch_to(vm: &mut Vm, id: usize) -> usize {
    let prev = active_realm(); if prev == id { return prev; }
    let current = take_vm_realm(vm); root_realm(vm, &current);
    let target = REALMS.with(|c| { let mut t = c.borrow_mut(); let _ = std::mem::replace(&mut t.realms[prev], current); let target = std::mem::replace(&mut t.realms[id], RealmState::empty()); t.active = id; target });
    install_realm(vm, target); prev
}
#[rustfmt::skip]
fn restore_realm(vm: &mut Vm, prev: usize) {
    let current_id = active_realm(); if current_id == prev { return; }
    let current = take_vm_realm(vm); root_realm(vm, &current);
    let target = REALMS.with(|c| { let mut t = c.borrow_mut(); let _ = std::mem::replace(&mut t.realms[current_id], current); let target = std::mem::replace(&mut t.realms[prev], RealmState::empty()); t.active = prev; target });
    install_realm(vm, target);
}
#[rustfmt::skip]
fn global_value(vm: &mut Vm, name: &str) -> Option<Value> { let atom = vm.atoms.intern(name); let value = vm.global_binding(atom).filter(|b| b.defined).map(|b| b.value); if let Some(v) = value { vm.native_objects.push(v); } value }
#[rustfmt::skip]
fn reset_realms(vm: &mut Vm) {
    let thrower = global_value(vm, "__ks_throw_value"); let factory = global_value(vm, "__ks_call_factory");
    let own_keys = global_value(vm, "__ks_own_keys"); let define_prop = global_value(vm, "__ks_define_prop");
    let set_proto = global_value(vm, "__ks_set_proto"); let reflect_construct = global_value(vm, "__ks_reflect_construct");
    REALMS.with(|c| { *c.borrow_mut() = RealmTable { realms: vec![RealmState::empty()], active: 0, thrower, factory, own_keys, define_prop, set_proto, reflect_construct, wrappers: Vec::new() }; });
}
#[rustfmt::skip]
fn realm_id_arg(_vm: &mut Vm, args: &[Value], index: usize) -> Result<usize, JsError> {
    let id = arg(args, index).as_i32().filter(|id| *id >= 0).map(|id| id as usize).ok_or_else(|| JsError::new(ErrorKind::TypeError, "invalid realm id"))?;
    if !REALMS.with(|c| id < c.borrow().realms.len()) { return Err(JsError::new(ErrorKind::TypeError, "unknown realm id")); }
    Ok(id)
}
#[rustfmt::skip]
fn realm_binding(vm: &Vm, id: usize, atom: Atom) -> Option<GlobalBinding> { if active_realm() == id { return vm.global_binding(atom); } REALMS.with(|c| c.borrow().realms.get(id).and_then(|s| s.binding(atom))) }
#[rustfmt::skip]
fn realm_declare(vm: &mut Vm, id: usize, atom: Atom, value: Value) { if active_realm() == id { vm.declare_global(atom, value, true); return; } REALMS.with(|c| { if let Some(s) = c.borrow_mut().realms.get_mut(id) { s.declare(atom, value); } }); vm.native_objects.push(value); }
#[rustfmt::skip]
fn wrapper_target(_vm: &Vm, value: Value) -> Option<Value> { let id = value.as_object()?; REALMS.with(|c| c.borrow().wrappers.iter().find(|e| e.wrapper == id).map(|e| e.target)) }

#[rustfmt::skip]
fn collect_array(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Vec<Value>, JsError> {
    let length_atom = vm.atoms.intern("length"); let length = get_property(vm, host, value, length_atom)?.as_i32().unwrap_or(0).max(0) as usize;
    let mut out = Vec::with_capacity(length);
    for index in 0..length { let item = get_element(vm, host, value, Value::from_i32(index as i32))?; vm.native_objects.push(item); out.push(item); }
    Ok(out)
}
#[rustfmt::skip]
fn js_string(vm: &mut Vm, text: &str) -> Value { let id = if text.is_ascii() { vm.heap.alloc_latin1(text.as_bytes()) } else { let units: Vec<u16> = text.encode_utf16().collect(); vm.heap.alloc_utf16(&units) }; Value::from_string(id) }
#[rustfmt::skip]
fn make_realm_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, kind: ErrorKind, message: &str) -> Value {
    let proto = match kind {
        ErrorKind::Error | ErrorKind::AggregateError | ErrorKind::InternalError => vm.intrinsics.error_proto,
        ErrorKind::SyntaxError => vm.intrinsics.syntax_error_proto, ErrorKind::TypeError => vm.intrinsics.type_error_proto,
        ErrorKind::ReferenceError => vm.intrinsics.reference_error_proto, ErrorKind::RangeError => vm.intrinsics.range_error_proto,
        ErrorKind::UriError => vm.intrinsics.uri_error_proto, ErrorKind::EvalError => vm.intrinsics.eval_error_proto,
    };
    let value = vm.alloc_plain_object(SlabClass::Class2, ShapeId::EMPTY); let Some(id) = value.as_object() else { return Value::UNDEFINED; };
    vm.native_objects.push(value);
    if let Some(proto) = proto { let mut h = vm.heap.header(id); h.proto = Some(proto); h.flags |= FLAG_EXOTIC; vm.heap.set_header(id, &h); }
    let name_atom = vm.atoms.intern("name"); let name_value = js_string(vm, kind_name(kind)); let _ = set_property(vm, host, value, name_atom, name_value, false);
    if !message.is_empty() { let message_atom = vm.atoms.intern("message"); let message_value = js_string(vm, message); let _ = set_property(vm, host, value, message_atom, message_value, false); }
    value
}
#[rustfmt::skip]
fn throw_js_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> JsError {
    let Some(thrower) = REALMS.with(|c| c.borrow().thrower) else { return JsError::new(ErrorKind::TypeError, "missing throw helper"); };
    match vm.call_value(thrower, Value::UNDEFINED, &[value], host) { Err(e) => e, Ok(_) => JsError::new(ErrorKind::TypeError, "throw helper returned") }
}

#[rustfmt::skip]
fn wrap_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, realm: usize, value: Value) -> Result<Value, JsError> {
    let Some(id) = value.as_object() else { return Ok(value); };
    if !wind::vm::is_callable(vm, value) || vm.heap.kind_of(id) == ObjectKind::Proxy { return Ok(value); }
    let existing = REALMS.with(|c| { let t = c.borrow(); if t.wrappers.iter().any(|e| e.wrapper == id) { return Some(value); } t.wrappers.iter().find(|e| e.realm == realm && e.target.as_object() == Some(id)).map(|e| Value::from_object(e.wrapper)) });
    if let Some(value) = existing { return Ok(value); }
    let target_header = vm.heap.header(id); let constructible = target_constructible(vm, value);
    let index = REALMS.with(|c| c.borrow().wrappers.len());
    let wrapped = if constructible {
        let wrapped = vm.alloc_host_object(HostHandle::new(index as u32), true);
        let Some(wrapper_id) = wrapped.as_object() else { return Ok(value); };
        let mut h = vm.heap.header(wrapper_id); h.proto = target_header.proto; vm.heap.set_header(wrapper_id, &h); wrapped
    } else {
        let Some(factory) = REALMS.with(|c| c.borrow().factory) else { return Ok(value); };
        let wrapped = vm.call_value(factory, Value::UNDEFINED, &[Value::from_i32(realm as i32), value], host)?;
        let Some(wrapper_id) = wrapped.as_object() else { return Ok(value); };
        let mut h = vm.heap.header(wrapper_id); h.proto = target_header.proto; h.flags &= !FLAG_CTOR; vm.heap.set_header(wrapper_id, &h); wrapped
    };
    let Some(wrapper_id) = wrapped.as_object() else { return Ok(value); };
    REALMS.with(|c| c.borrow_mut().wrappers.push(WrapperEntry { realm, target: value, wrapper: wrapper_id, constructible }));
    vm.native_objects.push(value); vm.native_objects.push(wrapped); Ok(wrapped)
}
#[rustfmt::skip]
fn set_value_proto(vm: &mut Vm, value: Value, proto: ObjectId) {
    let Some(id) = value.as_object() else { return; };
    let edit_id = wrapper_target(vm, value).and_then(Value::as_object).unwrap_or(id);
    for object_id in [edit_id, id] { let mut h = vm.heap.header(object_id); if h.proto != Some(proto) { h.proto = Some(proto); vm.heap.set_header(object_id, &h); } }
    vm.heap.shapes.bump_all_proto_epochs();
}
#[rustfmt::skip]
fn wrapper_entry(handle: HostHandle) -> Result<WrapperEntry, JsError> { REALMS.with(|c| c.borrow().wrappers.get(handle.raw() as usize).copied()).ok_or_else(|| JsError::new(ErrorKind::TypeError, "invalid host wrapper")) }
#[rustfmt::skip]
fn with_target<T>(vm: &mut Vm, handle: HostHandle, f: impl FnOnce(&mut Vm, &mut RealmHost, Value) -> Result<T, JsError>) -> Result<T, JsError> {
    let entry = wrapper_entry(handle)?; let prev = switch_to(vm, entry.realm); let mut host = RealmHost;
    let outcome = f(vm, &mut host, entry.target); restore_realm(vm, prev); outcome
}
#[rustfmt::skip]
fn call_helper(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, helper: Option<Value>, args: &[Value]) -> Result<Value, JsError> {
    let Some(helper) = helper else { return Err(JsError::new(ErrorKind::TypeError, "missing host helper")); };
    vm.call_value(helper, Value::UNDEFINED, args, host)
}

#[rustfmt::skip]
#[derive(Clone, Copy)]
struct RealmHost;
#[rustfmt::skip]
impl HostHooks<Vm> for RealmHost {
    fn host_get_prop(&mut self, vm: &mut Vm, handle: HostHandle, _recv: Value, key: Atom) -> Result<Value, JsError> { with_target(vm, handle, |vm, host, target| get_property(vm, host, target, key)) }
    fn host_set_prop(&mut self, vm: &mut Vm, handle: HostHandle, _recv: Value, key: Atom, value: Value) -> Result<bool, JsError> { with_target(vm, handle, |vm, host, target| set_property(vm, host, target, key, value, false)) }
    fn host_get_elem(&mut self, vm: &mut Vm, handle: HostHandle, index: u32) -> Result<Value, JsError> { with_target(vm, handle, |vm, host, target| get_element(vm, host, target, Value::from_i32(index as i32))) }
    fn host_set_elem(&mut self, vm: &mut Vm, handle: HostHandle, index: u32, value: Value) -> Result<bool, JsError> { with_target(vm, handle, |vm, host, target| set_element(vm, host, target, Value::from_i32(index as i32), value, false)) }
    fn host_call(&mut self, vm: &mut Vm, handle: HostHandle, this: Value, args: &[Value]) -> Result<Value, JsError> { let entry = wrapper_entry(handle)?; let prev = switch_to(vm, entry.realm); let mut host = RealmHost; let result = vm.call_value(entry.target, this, args, &mut host); finish_realm_result(vm, &mut host, entry.realm, prev, result) }
    fn host_construct(&mut self, vm: &mut Vm, handle: HostHandle, new_target: Value, args: &[Value]) -> Result<Value, JsError> { let entry = wrapper_entry(handle)?; if !entry.constructible { return Err(JsError::new(ErrorKind::TypeError, "value is not a constructor")); } let new_target = wrapper_target(vm, new_target).unwrap_or(new_target); let prev = switch_to(vm, entry.realm); let mut host = RealmHost; let result = construct_target(vm, &mut host, entry.target, new_target, args); finish_realm_result(vm, &mut host, entry.realm, prev, result) }
    fn host_get_prop_dynamic(&mut self, vm: &mut Vm, handle: HostHandle, _recv: Value, key: Value) -> Result<Value, JsError> { with_target(vm, handle, |vm, host, target| get_element(vm, host, target, key)) }
    fn host_has_prop(&mut self, vm: &mut Vm, handle: HostHandle, key: Value) -> Result<bool, JsError> { with_target(vm, handle, |vm, host, target| { let atom = key_atom(vm, key).ok_or_else(|| JsError::new(ErrorKind::TypeError, "invalid property key"))?; has_property(vm, host, target, atom) }) }
    fn host_delete_prop(&mut self, vm: &mut Vm, handle: HostHandle, key: Value) -> Result<bool, JsError> { with_target(vm, handle, |vm, host, target| { let atom = key_atom(vm, key).ok_or_else(|| JsError::new(ErrorKind::TypeError, "invalid property key"))?; delete_property(vm, host, target, atom) }) }
    fn host_own_keys(&mut self, vm: &mut Vm, handle: HostHandle) -> Result<Vec<Value>, JsError> { with_target(vm, handle, |vm, host, target| { let helper = REALMS.with(|c| c.borrow().own_keys); let keys = call_helper(vm, host, helper, &[target])?; collect_array(vm, host, keys) }) }
    fn host_get_own_prop_desc(&mut self, vm: &mut Vm, handle: HostHandle, key: Value) -> Result<Option<PropDesc>, JsError> { with_target(vm, handle, |vm, host, target| get_own_property_desc(vm, host, target, key)) }
    fn host_define_own_prop(&mut self, vm: &mut Vm, handle: HostHandle, key: Value, desc: PropDesc) -> Result<bool, JsError> {
        with_target(vm, handle, |vm, host, target| {
            let object = vm.alloc_plain_object(SlabClass::Class3, ShapeId::EMPTY); vm.native_objects.push(object);
            let mut fields = Vec::new();
            if let Some(v) = desc.value { fields.push(("value", v)); }
            if let Some(v) = desc.get { fields.push(("get", v)); }
            if let Some(v) = desc.set { fields.push(("set", v)); }
            for (name, opt) in [("writable", desc.writable), ("enumerable", desc.enumerable), ("configurable", desc.configurable)] { if let Some(v) = opt { fields.push((name, if v { Value::TRUE } else { Value::FALSE })); } }
            for (name, value) in fields { let atom = vm.atoms.intern(name); let _ = set_property(vm, host, object, atom, value, false); }
            let helper = REALMS.with(|c| c.borrow().define_prop); let result = call_helper(vm, host, helper, &[target, key, object])?; Ok(result.as_bool().unwrap_or(false))
        })
    }
    fn host_get_proto(&mut self, vm: &mut Vm, handle: HostHandle) -> Result<Option<ObjectId>, JsError> { with_target(vm, handle, |vm, _host, target| Ok(target.as_object().and_then(|id| vm.heap.proto_of(id)))) }
    fn host_set_proto(&mut self, vm: &mut Vm, handle: HostHandle, proto: Option<ObjectId>) -> Result<bool, JsError> { with_target(vm, handle, |vm, host, target| { let proto = proto.map_or(Value::NULL, Value::from_object); let helper = REALMS.with(|c| c.borrow().set_proto); let result = call_helper(vm, host, helper, &[target, proto])?; Ok(result.as_bool().unwrap_or(false)) }) }
    fn host_is_extensible(&mut self, vm: &mut Vm, handle: HostHandle) -> Result<bool, JsError> { with_target(vm, handle, |vm, _host, target| { let Some(id) = target.as_object() else { return Ok(false); }; Ok(vm.heap.header(id).flags & FLAG_EXTENSIBLE != 0) }) }
}

#[rustfmt::skip]
fn finish_realm_result(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: usize, prev: usize, result: Result<Value, JsError>) -> Result<Value, JsError> {
    let outcome = match result {
        Ok(value) => if wind::vm::is_callable(vm, value) { wrap_value(vm, host, id, value) } else { Ok(value) },
        Err(error) => { let thrown = make_realm_error(vm, host, error.kind, &error.message); Err(throw_js_value(vm, host, thrown)) }
    };
    restore_realm(vm, prev); outcome
}
#[rustfmt::skip]
fn construct_target(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value, new_target: Value, args: &[Value]) -> Result<Value, JsError> {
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
        if wind::vm::is_callable(vm, value) { let wrapped = wrap_value(vm, host, id, value)?; vm.globals[index].value = wrapped; }
    }
    Ok(())
}
#[rustfmt::skip]
fn root_exec_state(vm: &mut Vm) {
    let mut values: Vec<Value> = vm.regs.clone(); values.extend_from_slice(&vm.handle_stack); values.extend(vm.frames.iter().map(|f| Value::from_object(f.closure)));
    for cold in &vm.cold_frames { values.push(cold.new_target); if let Some(id) = cold.arguments_obj { values.push(Value::from_object(id)); } if let Some(id) = cold.dynamic_env { values.push(Value::from_object(id)); } if let Some(c) = &cold.pending_completion { if let PendingCompletion::Throw(v) | PendingCompletion::Return(v) = c { values.push(*v); } } }
    for value in values { vm.native_objects.push(value); }
}
#[rustfmt::skip]
struct ExecState { frames: Vec<CallFrame>, cold: Vec<CallFrameCold>, regs: Vec<Value>, handles: Vec<Value>, open_upvals: Vec<OpenUpvalue>, open_top: u32, open_by: Vec<u32>, active: u32, pending_error: Option<JsError>, pending_throw: Option<Value> }
#[rustfmt::skip]
fn install_fresh_builtins(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<Intrinsics, JsError> {
    root_exec_state(vm);
    let saved = ExecState { frames: std::mem::take(&mut vm.frames), cold: std::mem::take(&mut vm.cold_frames), regs: std::mem::take(&mut vm.regs), handles: std::mem::take(&mut vm.handle_stack), open_upvals: std::mem::take(&mut vm.open_upvals), open_top: std::mem::replace(&mut vm.open_upvals_top, 0), open_by: std::mem::take(&mut vm.open_by_upval), active: std::mem::replace(&mut vm.active_frames, 0), pending_error: vm.pending_error.take(), pending_throw: vm.pending_throw.take() };
    let result = install_bootstrap_realm(vm, host);
    vm.frames = saved.frames; vm.cold_frames = saved.cold; vm.regs = saved.regs; vm.handle_stack = saved.handles; vm.open_upvals = saved.open_upvals; vm.open_upvals_top = saved.open_top; vm.open_by_upval = saved.open_by; vm.active_frames = saved.active; vm.pending_error = saved.pending_error; vm.pending_throw = saved.pending_throw;
    result
}
#[rustfmt::skip]
fn create_realm(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<usize, JsError> {
    let saved = take_vm_realm(vm); root_realm(vm, &saved);
    if let Err(error) = install_fresh_builtins(vm, host) { install_realm(vm, saved); return Err(error); }
    let mut state = take_vm_realm(vm);
    let registry_atom = vm.atoms.intern("\0ks_symbol_registry");
    if let Some(binding) = saved.binding(registry_atom) { state.declare(registry_atom, binding.value); }
    root_realm(vm, &state);
    let id = REALMS.with(|c| { let mut t = c.borrow_mut(); let id = t.realms.len(); t.realms.push(state); id });
    install_realm(vm, saved);
    let previous = switch_to(vm, id);
    let setup = (|| -> Result<(), JsError> { install_native(vm, "__ks_wrap_value", wrap_value_native); eval_script_value(vm, host, TRAVERSE_SCRIPT)?; sync_global_bindings(vm, host, id) })();
    restore_realm(vm, previous); setup?; Ok(id)
}
#[rustfmt::skip]
fn create_realm_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> { Ok(Value::from_i32(create_realm(vm, host)? as i32)) }
#[rustfmt::skip]
fn wrap_value_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> { let id = active_realm(); wrap_value(vm, host, id, arg(args, 0)) }
#[rustfmt::skip]
fn realm_eval_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = realm_id_arg(vm, args, 0)?; let source = string_arg(vm, args, 1)?; let prev = switch_to(vm, id);
    let result = eval_script_value(vm, host, &source); finish_realm_result(vm, host, id, prev, result)
}
#[rustfmt::skip]
fn realm_call_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = realm_id_arg(vm, args, 0)?; let target = arg(args, 1); let this = arg(args, 2); let call_args = collect_array(vm, host, arg(args, 3))?;
    let prev = switch_to(vm, id); let result = vm.call_value(target, this, &call_args, host); finish_realm_result(vm, host, id, prev, result)
}
#[rustfmt::skip]
fn target_constructible(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else { return false; };
    let header = vm.heap.header(id); let non_ctor = header.flags & 0x0100 != 0;
    match header.kind { ObjectKind::Closure => !non_ctor, ObjectKind::NativeFn | ObjectKind::Host => header.flags & FLAG_CTOR != 0 && !non_ctor, ObjectKind::Proxy => true, _ => false }
}
#[rustfmt::skip]
fn realm_construct_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = realm_id_arg(vm, args, 0)?; let target = wrapper_target(vm, arg(args, 1)).unwrap_or(arg(args, 1));
    if !target_constructible(vm, target) { return Err(JsError::new(ErrorKind::TypeError, "value is not a constructor")); }
    let call_args = collect_array(vm, host, arg(args, 2))?; let new_target = wrapper_target(vm, arg(args, 3)).unwrap_or(arg(args, 3));
    let prev = switch_to(vm, id); let result = construct_target(vm, host, target, new_target, &call_args); finish_realm_result(vm, host, id, prev, result)
}
#[rustfmt::skip]
fn realm_global_get_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = realm_id_arg(vm, args, 0)?; let Some(atom) = key_atom(vm, arg(args, 1)) else { return Ok(Value::UNDEFINED); };
    let value = realm_binding(vm, id, atom).filter(|b| b.defined).map_or(Value::UNDEFINED, |b| b.value);
    if id != active_realm() && wind::vm::is_callable(vm, value) { return wrap_value(vm, host, id, value); }
    Ok(value)
}
#[rustfmt::skip]
fn realm_global_set_native(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = realm_id_arg(vm, args, 0)?; let value = arg(args, 2);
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
    else { REALMS.with(|c| { if let Some(state) = c.borrow_mut().realms.get_mut(id) { state.declare(atom, proxy); if proxy_id.is_some() { state.global_object = proxy_id; } } }); vm.native_objects.push(proxy); }
    Ok(Value::UNDEFINED)
}
#[rustfmt::skip]
fn function_realm_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> i32 {
    let Some(id) = value.as_object() else { return -1; };
    let info = REALMS.with(|c| c.borrow().wrappers.iter().find(|e| e.wrapper == id).map(|e| (e.realm, e.target)));
    let (stored, target) = match info { Some((realm, target)) => (Some(realm), target), None => (None, value) };
    let proto = target.as_object().and_then(|tid| if vm.heap.kind_of(tid) == ObjectKind::Proxy { proxy_get_prototype_of(vm, host, tid).unwrap_or(None) } else { vm.heap.proto_of(tid) });
    let active = active_realm(); let active_fp = vm.intrinsics.function_proto;
    let found = REALMS.with(|c| { let t = c.borrow(); t.realms.iter().enumerate().find_map(|(i, s)| { let fp = if i == active { active_fp } else { s.intrinsics.function_proto }; if fp.is_some() && fp == proto { Some(i as i32) } else { None } }) });
    found.or(stored.map(|r| r as i32)).unwrap_or(-1)
}
#[rustfmt::skip]
fn function_realm_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> { Ok(Value::from_i32(function_realm_of(vm, host, arg(args, 0)))) }

#[rustfmt::skip]
fn cross_construct_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let rid = realm_id_arg(vm, args, 0)?; let target = arg(args, 1); let call_args = arg(args, 2); let new_target = arg(args, 3);
    let proto_atom = vm.atoms.intern("prototype"); let proto = get_property(vm, host, new_target, proto_atom)?;
    let proto_id = if let Some(id) = proto.as_object() { Some(id) } else {
        let name_atom = vm.atoms.intern("name"); let name_value = get_property(vm, host, target, name_atom)?; let name = value_text(vm, name_value).unwrap_or_default();
        let ctor_atom = vm.atoms.intern(&name);
        let mut ctor = realm_binding(vm, rid, ctor_atom).filter(|b| b.defined).map(|b| b.value);
        let intl_atom = vm.atoms.intern("Intl"); let namespace_atom = vm.atoms.intern(&name);
        let intl = realm_binding(vm, rid, intl_atom).filter(|b| b.defined).map(|b| b.value);
        let found = intl.and_then(|intl| get_property(vm, host, intl, namespace_atom).ok());
        if ctor.is_none() && found.as_ref().is_some_and(|v| v.is_object()) { ctor = found; }
        if ctor.is_none() { let object_atom = vm.atoms.intern("Object"); ctor = realm_binding(vm, rid, object_atom).filter(|b| b.defined).map(|b| b.value); }
        let proto_atom = vm.atoms.intern("prototype");
        match ctor { Some(ctor) => get_property(vm, host, ctor, proto_atom)?.as_object(), None => None }
    };
    let helper = REALMS.with(|c| c.borrow().reflect_construct);
    let effective_new_target = if proto.is_object() { new_target } else { target };
    let result = call_helper(vm, host, helper, &[target, call_args, effective_new_target])?;
    if let Some(proto_id) = proto_id { set_value_proto(vm, result, proto_id); }
    Ok(result)
}
#[rustfmt::skip]
fn arg(args: &[Value], index: usize) -> Value { args.get(index).copied().unwrap_or(Value::UNDEFINED) }
#[rustfmt::skip]
fn value_text(vm: &Vm, value: Value) -> Option<String> { let id = value.as_string()?; Some(String::from_utf16_lossy(&vm.heap.string_code_units(id))) }
#[rustfmt::skip]
fn string_arg(vm: &Vm, args: &[Value], index: usize) -> Result<String, JsError> { value_text(vm, arg(args, index)).ok_or_else(|| JsError::new(ErrorKind::TypeError, "expected a string argument")) }
#[rustfmt::skip]
fn key_atom(vm: &mut Vm, key: Value) -> Option<Atom> {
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
fn eval_script_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, source: &str) -> Result<Value, JsError> {
    let program = parse_script(source, &mut vm.atoms, false)?;
    let chunk = compile_script(&program, &mut vm.heap, &mut vm.atoms, &mut vm.chunks, false)?;
    let index = vm.heap.alloc_closure(ClosureData { chunk: Some(chunk), env: None, upvalues: Vec::new() });
    let mut header = ObjHeader::new(wind::ObjectKind::Closure); header.proto = vm.intrinsics.function_proto; header.flags |= FLAG_CALLABLE;
    let id = vm.heap.alloc_object(SlabClass::Class0, header); let callee = Value::from_object(id); vm.heap.keep_alive_until_job_end(callee);
    let mut patched = vm.heap.header(id); patched.payload = u64::from(index); vm.heap.set_header(id, &patched);
    let this_atom = vm.atoms.intern("globalThis");
    let this = vm.global_binding(this_atom).filter(|b| b.defined).map_or(Value::UNDEFINED, |b| b.value);
    vm.call_value(callee, this, &[], host)
}
#[rustfmt::skip]
fn eval_script_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> { let source = string_arg(vm, args, 0)?; eval_script_value(vm, host, &source) }
#[rustfmt::skip]
fn global_get_native(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let Some(atom) = key_atom(vm, arg(args, 0)) else { return Ok(Value::UNDEFINED); };
    Ok(vm.global_binding(atom).filter(|b| b.defined).map_or(Value::UNDEFINED, |b| b.value))
}
#[rustfmt::skip]
fn global_set_native(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    if let Some(atom) = key_atom(vm, arg(args, 0)) { vm.declare_global(atom, arg(args, 1), true); }
    Ok(Value::UNDEFINED)
}
#[rustfmt::skip]
fn global_has_native(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let present = key_atom(vm, arg(args, 0)).is_some_and(|atom| vm.global_binding(atom).is_some_and(|b| b.defined));
    Ok(if present { Value::TRUE } else { Value::FALSE })
}
#[rustfmt::skip]
fn detach_array_buffer_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let buffer = arg(args, 0);
    let id = buffer.as_object().filter(|&id| vm.heap.kind_of(id) == wind::ObjectKind::ArrayBuffer).ok_or_else(|| JsError::new(ErrorKind::TypeError, "detachArrayBuffer requires an ArrayBuffer"))?;
    let _ = id;
    let transfer_atom = vm.atoms.intern("transfer");
    let transfer = get_property(vm, host, buffer, transfer_atom)?;
    if transfer.is_undefined() { return Err(JsError::new(ErrorKind::TypeError, "ArrayBuffer has no transfer method")); }
    vm.call_value(transfer, buffer, &[], host)?; Ok(Value::UNDEFINED)
}
#[rustfmt::skip]
fn gc_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> Result<Value, JsError> { let _ = vm.collect_garbage(host); Ok(Value::UNDEFINED) }
#[rustfmt::skip]
fn async_done_ok(vm: &mut Vm) -> bool {
    let called_atom = vm.atoms.intern("$ks_done_called");
    let failed_atom = vm.atoms.intern("$ks_done_failed");
    let called = vm.global_binding(called_atom).is_some_and(|b| b.defined && b.value.as_bool() == Some(true));
    let failed = vm.global_binding(failed_atom).is_some_and(|b| b.defined && b.value.as_bool() == Some(true));
    called && !failed
}
#[rustfmt::skip]
fn classify(result: Result<(), JsError>, meta: &Meta, async_ok: bool) -> char {
    match result {
        Ok(()) => if meta.negative { 'F' } else if async_ok { 'O' } else { 'F' },
        Err(error) => if meta.negative && matches_error(&error, meta.negative_type.as_ref()) { 'O' } else { 'F' },
    }
}

fn run_script_variant(
    prefix: &str,
    source: &str,
    strict: bool,
    is_async: bool,
    meta: &Meta,
) -> char {
    let mut host = RealmHost;
    let mut realm = match Realm::new() {
        Ok(realm) => realm,
        Err(_) => return 'F',
    };
    if install_host(&mut realm, &mut host).is_err() {
        return 'F';
    }
    realm.vm.fuel = FUEL_PER_TEST;
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut combined = String::with_capacity(prefix.len() + source.len() + 32);
        if strict {
            combined.push_str("\"use strict\";\n");
        }
        combined.push_str(prefix);
        combined.push_str(source);
        let mut result = realm.vm.eval_source(&combined, &mut host).map(|_| ());
        if result.is_ok() {
            result = drain_microtasks(&mut realm.vm, &mut host, MAX_MICROTASK_STEPS).map(|_| ());
        }
        let async_ok = if result.is_ok() && is_async {
            async_done_ok(&mut realm.vm)
        } else {
            true
        };
        (result, async_ok)
    }));
    match outcome {
        Err(_) => 'P',
        Ok((result, async_ok)) => classify(result, meta, async_ok),
    }
}

fn run_module_variant(
    prefix: &str,
    source: &str,
    path: &Path,
    is_async: bool,
    meta: &Meta,
) -> char {
    let mut host = RealmHost;
    let mut realm = match Realm::new() {
        Ok(realm) => realm,
        Err(_) => return 'F',
    };
    if install_host(&mut realm, &mut host).is_err() {
        return 'F';
    }
    realm.vm.fuel = FUEL_PER_TEST;
    let entry_path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|dir| dir.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let entry_url = normalize_path(&entry_path)
        .to_string_lossy()
        .replace('\\', "/");
    let mut combined = String::with_capacity(prefix.len() + source.len() + 1);
    combined.push_str(prefix);
    combined.push_str(source);
    let mut loader = FsModuleLoader {
        entry_url: entry_url.clone(),
        entry_source: combined,
    };
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut runtime = ModuleRuntime::new();
        let mut result = runtime
            .load_and_evaluate(&mut realm, &mut loader, &entry_url)
            .map(|_| ());
        if result.is_ok() {
            result = drain_microtasks(&mut realm.vm, &mut host, MAX_MICROTASK_STEPS).map(|_| ());
        }
        let async_ok = if result.is_ok() && is_async {
            async_done_ok(&mut realm.vm)
        } else {
            true
        };
        (result, async_ok)
    }));
    match outcome {
        Err(_) => 'P',
        Ok((result, async_ok)) => classify(result, meta, async_ok),
    }
}

struct FsModuleLoader {
    entry_url: String,
    entry_source: String,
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
fn is_relative_specifier(specifier: &str) -> bool { specifier == "." || specifier == ".." || specifier.starts_with("./") || specifier.starts_with("../") || specifier.starts_with('/') }
#[rustfmt::skip]
fn module_source_for(url: &str, mod_type: Option<&str>, text: String) -> ModuleSource {
    match mod_type {
        Some("json") => ModuleSource::Json(text), Some("text") => ModuleSource::Text(text), Some(_) => ModuleSource::Source(text),
        None => match Path::new(url).extension().and_then(|ext| ext.to_str()) { Some("json") => ModuleSource::Json(text), Some("txt") => ModuleSource::Text(text), _ => ModuleSource::Source(text) },
    }
}
#[rustfmt::skip]
fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() { match component { Component::CurDir => {} Component::ParentDir => if !out.pop() { out.push(".."); }, other => out.push(other.as_os_str()) } }
    out
}
#[rustfmt::skip]
fn evaluate_case(harness: &Path, path: &Path, source: &str) -> char {
    let meta = parse_meta(source);
    let prefix = if meta.flags.iter().any(|f| f == "raw") { String::new() } else { match harness_source(harness, &meta.includes) { Some(p) => p, None => return 'I' } };
    let is_async = meta.flags.iter().any(|f| f == "async");
    if meta.flags.iter().any(|f| f == "module") { return run_module_variant(&prefix, source, path, is_async, &meta); }
    let strict_variants: Vec<bool> = if meta.flags.iter().any(|f| f == "onlyStrict") { vec![true] } else if meta.flags.iter().any(|f| f == "noStrict") { vec![false] } else { vec![false, true] };
    for strict in strict_variants { let status = run_script_variant(&prefix, source, strict, is_async, &meta); if status != 'O' { return status; } }
    'O'
}
#[rustfmt::skip]
fn escape_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    for ch in text.chars() { match ch { '"' => out.push_str("\\\""), '\\' => out.push_str("\\\\"), '\n' => out.push_str("\\n"), '\r' => out.push_str("\\r"), '\t' => out.push_str("\\t"), ch if ch < ' ' => out.push_str(&format!("\\u{:04x}", ch as u32)), ch => out.push(ch) } }
    out
}
#[rustfmt::skip]
fn render_report(cases: &[(String, char)]) -> String {
    let mut out = String::from("{\"r\":{\"n\":\"test\",\"t\":[");
    for (index, (name, status)) in cases.iter().enumerate() { if index > 0 { out.push(','); } out.push_str("{\"n\":\""); out.push_str(&escape_json(name)); out.push_str("\",\"r\":\""); out.push(*status); out.push_str("\"}"); }
    out.push_str("],\"s\":[],\"a\":{\"t\":"); out.push_str(&cases.len().to_string()); out.push_str("}}}"); out
}
