// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Module namespace objects: eager and deferred proxies over live bindings.

use crate::atom::Atom;
use crate::error::JsError;
use crate::heap::{ClosureData, FLAG_CALLABLE, ObjHeader, ProxyData, SlabClass};
use crate::module::graph::{BindingName, ModuleGraph, ModuleId};
use crate::value::{ShapeId, Value};
use crate::vm::{Vm, get_property};
use crate::host::HostHooks;

type Res<T> = Result<T, JsError>;

pub(crate) fn mangle_name(seed: u32, module: ModuleId, atom: Atom) -> String {
    format!("$ksm${seed}${}${}", module.0, atom.0)
}
pub(crate) fn ns_name(seed: u32, module: ModuleId) -> String {
    format!("$ksn${seed}${}", module.0)
}
pub(crate) fn dns_name(seed: u32, module: ModuleId) -> String {
    format!("$ksd${seed}${}", module.0)
}
pub(crate) fn defer_helper_name(seed: u32, module: ModuleId) -> String {
    format!("$kse${seed}${}", module.0)
}
/// Whether `name` is one of the names above, which hold module state and stay off the window.
pub(crate) fn is_module_slot(name: &str) -> bool {
    ["$ksm$", "$ksn$", "$ksd$", "$kse$"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}
pub(crate) fn mangle_atom(vm: &mut Vm, seed: u32, module: ModuleId, atom: Atom) -> Atom {
    let name = mangle_name(seed, module, atom);
    vm.atoms.intern(&name)
}
pub(crate) fn ns_atom(vm: &mut Vm, seed: u32, module: ModuleId) -> Atom {
    let name = ns_name(seed, module);
    vm.atoms.intern(&name)
}
pub(crate) fn dns_atom(vm: &mut Vm, seed: u32, module: ModuleId) -> Atom {
    let name = dns_name(seed, module);
    vm.atoms.intern(&name)
}
pub(crate) fn defer_helper_atom(vm: &mut Vm, seed: u32, module: ModuleId) -> Atom {
    let name = defer_helper_name(seed, module);
    vm.atoms.intern(&name)
}

pub(crate) fn run_chunk(
    vm: &mut Vm,
    chunk: crate::value::ChunkId,
    host: &mut dyn HostHooks<Vm>,
) -> Res<Value> {
    let mut header = ObjHeader::new(crate::heap::ObjectKind::Closure);
    header.proto = vm.intrinsics.function_proto;
    header.flags |= FLAG_CALLABLE;
    let id = vm.alloc_object_with_closure(
        &header,
        ClosureData {
            chunk: Some(chunk),
            env: None,
            upvalues: Vec::new(),
            home: None,
        },
    );
    vm.call_value(Value::from_object(id), Value::UNDEFINED, &[], host)
}

const NS_SCRIPT: &str = r#"(function(){var T=Symbol.toStringTag;var names=[__NAMES__];var getters=[__GETTERS__];var target=Object.create(null);Object.defineProperty(target,T,{value:"Module",writable:false,enumerable:false,configurable:false});for(var i=0;i<names.length;i++)Object.defineProperty(target,names[i],{value:undefined,writable:true,enumerable:true,configurable:false});Object.preventExtensions(target);function has(k){if(k===T)return true;for(var i=0;i<names.length;i++)if(names[i]===k)return true;return false;}function same(a,b){if(a!==a&&b!==b)return true;if(a===b)return a!==0||1/a===1/b;return false;}function own(d,k){return Object.prototype.hasOwnProperty.call(d,k);}function get(k){if(k===T)return "Module";for(var i=0;i<names.length;i++)if(names[i]===k)return getters[i]();return undefined;}return {target:target,handler:{get:function(t,k){return get(k);},set:function(t,k){if(k!==T){for(var i=0;i<names.length;i++)if(names[i]===k){getters[i]();break;}}return false;},has:function(t,k){return has(k);},deleteProperty:function(t,k){return !has(k);},ownKeys:function(){var out=[];for(var i=0;i<names.length;i++)out.push(names[i]);out.push(T);return out;},getOwnPropertyDescriptor:function(t,k){if(k===T)return {value:"Module",writable:false,enumerable:false,configurable:false};for(var i=0;i<names.length;i++)if(names[i]===k){var v=getters[i]();return {value:v,writable:true,enumerable:true,configurable:false};}return undefined;},defineProperty:function(t,k,d){if(k===T){if(own(d,"configurable")&&d.configurable!==false)return false;if(own(d,"enumerable")&&d.enumerable!==false)return false;if(own(d,"writable")&&d.writable!==false)return false;if(own(d,"get")||own(d,"set"))return false;if(own(d,"value")&&d.value!=="Module")return false;return true;}for(var i=0;i<names.length;i++)if(names[i]===k){var v=getters[i]();if(own(d,"configurable")&&d.configurable!==false)return false;if(own(d,"enumerable")&&d.enumerable!==true)return false;if(own(d,"writable")&&d.writable!==true)return false;if(own(d,"get")||own(d,"set"))return false;if(own(d,"value")&&!same(d.value,v))return false;return true;}return false;},getPrototypeOf:function(){return null;},setPrototypeOf:function(t,p){return p===null;},isExtensible:function(){return false;},preventExtensions:function(){return true;}}};})()"#;

const DEFERRED_NS_SCRIPT: &str = r#"(function(){
var T=Symbol.toStringTag;
var names=[__NAMES__];
var getters=[__GETTERS__];
var ensureHost=__ENSURE__;
var done=false;
function ensure(){if(done)return;ensureHost();done=true;}
function hasName(k){for(var i=0;i<names.length;i++)if(names[i]===k)return true;return false;}
function valueOf(k){for(var i=0;i<names.length;i++)if(names[i]===k)return getters[i]();return undefined;}
function same(a,b){if(a!==a&&b!==b)return true;if(a===b)return a!==0||1/a===1/b;return false;}
function own(d,k){return Object.prototype.hasOwnProperty.call(d,k);}
function trigger(k){if(typeof k==="string"&&k!=="then")ensure();}
var target=Object.create(null);
Object.defineProperty(target,T,{value:"Deferred Module",writable:false,enumerable:false,configurable:false});
for(var i=0;i<names.length;i++)Object.defineProperty(target,names[i],{value:undefined,writable:true,enumerable:true,configurable:false});
Object.preventExtensions(target);
function descriptorFor(k){
  if(k===T)return {value:"Deferred Module",writable:false,enumerable:false,configurable:false};
  if(typeof k==="symbol")return undefined;
  if(k!=="then")ensure();
  if(!hasName(k))return undefined;
  return {value:valueOf(k),writable:true,enumerable:true,configurable:false};
}
return {target:target,handler:{
  get:function(t,k){
    if(k===T)return "Deferred Module";
    if(typeof k==="symbol")return undefined;
    if(k!=="then")ensure();
    return valueOf(k);
  },
  set:function(t,k){return false;},
  has:function(t,k){
    if(k===T)return true;
    if(typeof k==="symbol")return false;
    trigger(k);
    return hasName(k);
  },
  deleteProperty:function(t,k){trigger(k);return !hasName(k);},
  ownKeys:function(){ensure();var out=[];for(var i=0;i<names.length;i++)out.push(names[i]);out.push(T);return out;},
  getOwnPropertyDescriptor:function(t,k){return descriptorFor(k);},
  defineProperty:function(t,k,d){
    if(k===T){
      if(own(d,"configurable")&&d.configurable!==false)return false;
      if(own(d,"enumerable")&&d.enumerable!==false)return false;
      if(own(d,"writable")&&d.writable!==false)return false;
      if(own(d,"get")||own(d,"set"))return false;
      if(own(d,"value")&&d.value!=="Deferred Module")return false;
      return true;
    }
    trigger(k);
    if(typeof k==="symbol"||!hasName(k))return false;
    var v=valueOf(k);
    if(own(d,"configurable")&&d.configurable!==false)return false;
    if(own(d,"enumerable")&&d.enumerable!==true)return false;
    if(own(d,"writable")&&d.writable!==true)return false;
    if(own(d,"get")||own(d,"set"))return false;
    if(own(d,"value")&&!same(d.value,v))return false;
    return true;
  },
  getPrototypeOf:function(){return null;},
  setPrototypeOf:function(t,p){return p===null;},
  isExtensible:function(){return false;},
  preventExtensions:function(){return true;}
}};})()"#;

fn push_unique(out: &mut Vec<String>, name: &str) {
    if !out.iter().any(|seen| seen == name) {
        out.push(name.to_owned());
    }
}

fn collect_exports_rec(
    graph: &ModuleGraph,
    id: ModuleId,
    stack: &mut Vec<ModuleId>,
    out: &mut Vec<String>,
) -> Res<()> {
    if stack.contains(&id) {
        return Ok(());
    }
    stack.push(id);
    let (names, star_targets) = {
        let record = graph.record(id);
        let local = record
            .info
            .local_exports
            .iter()
            .map(|entry| entry.0.clone());
        let indirect = record
            .info
            .indirect_exports
            .iter()
            .map(|entry| entry.0.clone());
        let names: Vec<String> = local.chain(indirect).collect();
        let mut star_targets = Vec::new();
        for &request in &record.info.star_exports {
            if let Some(Some(target)) = record.requested_modules.get(request).copied() {
                star_targets.push(target);
            }
        }
        (names, star_targets)
    };
    for name in &names {
        push_unique(out, name);
    }
    for target in star_targets {
        let mut sub = Vec::new();
        collect_exports_rec(graph, target, stack, &mut sub)?;
        for name in sub {
            if name != "default" {
                push_unique(out, &name);
            }
        }
    }
    stack.pop();
    Ok(())
}

pub(crate) fn collect_export_names(graph: &ModuleGraph, id: ModuleId) -> Res<Vec<String>> {
    let mut raw = Vec::new();
    collect_exports_rec(graph, id, &mut Vec::new(), &mut raw)?;
    let mut names = Vec::new();
    for name in raw {
        if names.contains(&name) {
            continue;
        }
        if let Ok(Some(_)) = graph.resolve_export(id, name.as_str()) {
            names.push(name);
        }
    }
    names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    Ok(names)
}

fn build_script(
    seed: u32,
    graph: &ModuleGraph,
    id: ModuleId,
    names: &[String],
) -> Res<(String, String)> {
    let mut name_list = Vec::with_capacity(names.len());
    let mut getters = Vec::with_capacity(names.len());
    for name in names {
        let resolved = graph.resolve_export(id, name)?.ok_or_else(|| {
            JsError::new(crate::error::ErrorKind::InternalError, "unresolved export")
        })?;
        let ident = match resolved.binding {
            BindingName::Name(atom) => mangle_name(seed, resolved.module, atom),
            BindingName::Namespace => ns_name(seed, resolved.module),
            BindingName::DeferredNamespace => dns_name(seed, resolved.module),
        };
        name_list.push(js_quote(name));
        getters.push(format!("function(){{return {ident};}}"));
    }
    Ok((name_list.join(","), getters.join(",")))
}

fn js_quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for unit in text.encode_utf16() {
        match unit {
            0x22 => out.push_str("\\\""),
            0x5C => out.push_str("\\\\"),
            0x20..=0x7E => out.push(unit as u8 as char),
            _ => out.push_str(&format!("\\u{unit:04x}")),
        }
    }
    out.push('"');
    out
}

fn install_script(vm: &mut Vm, source: &str) -> Res<Value> {
    let chunk = {
        let program =
            crate::parser::parse_script_with_proposals(source, &mut vm.atoms, true, vm.proposals)?;
        let heap = &mut vm.heap;
        let atoms = &mut vm.atoms;
        crate::compiler::compile_script(&program, heap, atoms, &mut vm.chunks, true)?
    };
    let parts = run_chunk(vm, chunk, &mut crate::DefaultHost)?;
    let base = vm.enter_roots();
    vm.root_temp(parts);
    let target_atom = vm.atoms.intern("target");
    let target = get_property(vm, &mut crate::DefaultHost, parts, target_atom)?;
    let handler_atom = vm.atoms.intern("handler");
    let handler = get_property(vm, &mut crate::DefaultHost, parts, handler_atom)?;
    vm.root_temp(target);
    vm.root_temp(handler);
    let header = ObjHeader::new(crate::heap::ObjectKind::Ordinary);
    let object = vm.heap.alloc_object(SlabClass::Class0, header);
    let raw = vm.heap.proxies.alloc_raw(ProxyData {
        target,
        handler,
        revoked: false,
    });
    let mut patched = vm.heap.header(object);
    patched.kind = crate::heap::ObjectKind::Proxy;
    patched.shape = ShapeId::PROXY;
    patched.payload = u64::from(raw);
    vm.heap.set_header(object, &patched);
    vm.exit_roots(base);
    vm.heap.keep_alive_until_job_end(Value::from_object(object));
    Ok(Value::from_object(object))
}

pub(crate) fn build_namespace(
    vm: &mut Vm,
    seed: u32,
    graph: &ModuleGraph,
    id: ModuleId,
    names: &[String],
) -> Res<Value> {
    let (name_list, getters) = build_script(seed, graph, id, names)?;
    let source = NS_SCRIPT
        .replace("__NAMES__", &name_list)
        .replace("__GETTERS__", &getters);
    install_script(vm, &source)
}

pub(crate) fn build_deferred_namespace(
    vm: &mut Vm,
    seed: u32,
    graph: &ModuleGraph,
    id: ModuleId,
    names: &[String],
) -> Res<Value> {
    let (name_list, getters) = build_script(seed, graph, id, names)?;
    let helper = defer_helper_name(seed, id);
    let source = DEFERRED_NS_SCRIPT
        .replace("__NAMES__", &name_list)
        .replace("__GETTERS__", &getters)
        .replace("__ENSURE__", &helper);
    install_script(vm, &source)
}
