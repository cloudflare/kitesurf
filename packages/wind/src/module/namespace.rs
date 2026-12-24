// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Module namespace objects: eager and deferred proxies over live bindings.

use crate::atom::Atom;
use crate::builtins::symbol::SYMBOL_TO_STRING_TAG;
use crate::builtins::{sval, with_roots};
use crate::error::JsError;
use crate::heap::{ClosureData, FLAG_CALLABLE, ObjHeader, ProxyData, SlabClass};
use crate::module::graph::{BindingName, ModuleGraph, ModuleId};
use crate::value::{ShapeId, Value};
use crate::vm::{Vm, define_own_property, prevent_extensions};
use crate::host::{HostHooks, PropDesc};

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

/// The scripts below make the handler of a namespace. They can run after the page did, so they
/// use no function or property that a page can replace.
const NS_HEAD: &str = r#"(function(T){
var keys=[__KEYS__];
var getters=[__GETTERS__];
function same(a,b){if(a!==a&&b!==b)return true;if(a===b)return a!==0||1/a===1/b;return false;}
function accepts(d,v,open){
  d={__proto__:null,...d};
  if("get" in d||"set" in d)return false;
  if("configurable" in d&&d.configurable!==false)return false;
  if("enumerable" in d&&d.enumerable!==open)return false;
  if("writable" in d&&d.writable!==open)return false;
  return !("value" in d)||same(d.value,v);
}
function describe(v,open){return {__proto__:null,value:v,writable:open,enumerable:open,configurable:false};}
"#;

const NS_BODY: &str = r#"function has(k){if(k===T)return true;for(var i=0;i<getters.length;i++)if(keys[i]===k)return true;return false;}
return {
  get:function(t,k){if(k===T)return "Module";for(var i=0;i<getters.length;i++)if(keys[i]===k)return getters[i]();return undefined;},
  set:function(t,k){for(var i=0;i<getters.length;i++)if(keys[i]===k){getters[i]();break;}return false;},
  has:function(t,k){return has(k);},
  deleteProperty:function(t,k){return !has(k);},
  ownKeys:function(){return keys;},
  getOwnPropertyDescriptor:function(t,k){
    if(k===T)return describe("Module",false);
    for(var i=0;i<getters.length;i++)if(keys[i]===k)return describe(getters[i](),true);
    return undefined;
  },
  defineProperty:function(t,k,d){
    if(k===T)return accepts(d,"Module",false);
    for(var i=0;i<getters.length;i++)if(keys[i]===k)return accepts(d,getters[i](),true);
    return false;
  },
"#;

const DEFERRED_NS_BODY: &str = r#"var ensureHost=__ENSURE__;
var done=false;
function ensure(){if(done)return;ensureHost();done=true;}
function hasName(k){for(var i=0;i<getters.length;i++)if(keys[i]===k)return true;return false;}
function valueOf(k){for(var i=0;i<getters.length;i++)if(keys[i]===k)return getters[i]();return undefined;}
function trigger(k){if(typeof k==="string"&&k!=="then")ensure();}
return {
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
  deleteProperty:function(t,k){if(k===T)return false;trigger(k);return !hasName(k);},
  ownKeys:function(){ensure();return keys;},
  getOwnPropertyDescriptor:function(t,k){
    if(k===T)return describe("Deferred Module",false);
    if(typeof k==="symbol")return undefined;
    if(k!=="then")ensure();
    return hasName(k)?describe(valueOf(k),true):undefined;
  },
  defineProperty:function(t,k,d){
    if(k===T)return accepts(d,"Deferred Module",false);
    trigger(k);
    return typeof k!=="symbol"&&hasName(k)&&accepts(d,valueOf(k),true);
  },
"#;

const NS_TAIL: &str = r#"  getPrototypeOf:function(){return null;},
  setPrototypeOf:function(t,p){return p===null;},
  isExtensible:function(){return false;},
  preventExtensions:function(){return true;}
};})"#;

fn push_unique(out: &mut Vec<String>, name: &str) {
    if !out.iter().any(|seen| seen == name) {
        out.push(name.to_owned());
    }
}

fn collect_exports_rec(graph: &ModuleGraph, id: ModuleId, out: &mut Vec<String>) -> Res<()> {
    let mut seen = Vec::new();
    let mut work = vec![(id, true)];
    while let Some((current, root)) = work.pop() {
        if seen.contains(&current) {
            continue;
        }
        seen.push(current);
        let (names, star_targets) = {
            let record = graph.record(current);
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
        for name in names {
            if root || name != "default" {
                push_unique(out, &name);
            }
        }
        for target in star_targets.into_iter().rev() {
            work.push((target, false));
        }
    }
    Ok(())
}

pub(crate) fn collect_export_names(graph: &ModuleGraph, id: ModuleId) -> Res<Vec<String>> {
    let mut raw = Vec::new();
    collect_exports_rec(graph, id, &mut raw)?;
    let mut names = Vec::new();
    for name in raw {
        if names.contains(&name) {
            continue;
        }
        if let Ok(Some(_)) = graph.resolve_export(id, name.as_str()) {
            names.push(name);
        }
    }
    sort_export_names(&mut names);
    Ok(names)
}

/// Shell sort by UTF-16 code units; export names are unique, so stability does not matter.
#[optimize(size)]
fn sort_export_names(names: &mut [String]) {
    let mut gap = names.len() / 2;
    while gap > 0 {
        for index in gap..names.len() {
            let mut current = index;
            while current >= gap
                && names[current]
                    .encode_utf16()
                    .cmp(names[current - gap].encode_utf16())
                    .is_lt()
            {
                names.swap(current, current - gap);
                current -= gap;
            }
        }
        gap /= 2;
    }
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
    name_list.push("T".to_owned());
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

/// Makes the target of the proxy. The proxy checks what the handler answers against it.
fn build_target(vm: &mut Vm, names: &[String], tag: Value) -> Res<Value> {
    let host = &mut crate::DefaultHost;
    let mut header = ObjHeader::new(crate::heap::ObjectKind::Ordinary);
    header.proto = None;
    let target = Value::from_object(vm.rooted_alloc_object(SlabClass::Class0, header));
    vm.root_temp(target);
    let fixed = PropDesc::data(tag, false, false, false);
    let live = PropDesc::data(Value::UNDEFINED, true, true, false);
    let tag_key = Value::from_symbol(SYMBOL_TO_STRING_TAG);
    let mut defined = define_own_property(vm, host, target, tag_key, &fixed)?;
    for name in names {
        let key = sval(vm, name);
        vm.root_temp(key);
        defined &= define_own_property(vm, host, target, key, &live)?;
    }
    defined &= prevent_extensions(vm, host, target)?;
    debug_assert!(defined, "namespace target");
    Ok(target)
}

fn install_script(vm: &mut Vm, source: &str, names: &[String], tag: &str) -> Res<Value> {
    let chunk = {
        let program =
            crate::parser::parse_script_with_proposals(source, &mut vm.atoms, true, vm.proposals)?;
        let heap = &mut vm.heap;
        let atoms = &mut vm.atoms;
        crate::compiler::compile_script(&program, heap, atoms, &mut vm.chunks, true)?
    };
    let make_handler = run_chunk(vm, chunk, &mut crate::DefaultHost)?;
    with_roots(vm, |vm| {
        vm.root_temp(make_handler);
        let tag = sval(vm, tag);
        vm.root_temp(tag);
        let target = build_target(vm, names, tag)?;
        let tag_key = Value::from_symbol(SYMBOL_TO_STRING_TAG);
        let host = &mut crate::DefaultHost;
        let handler = vm.call_value(make_handler, Value::UNDEFINED, &[tag_key], host)?;
        vm.root_temp(handler);
        let header = ObjHeader::new(crate::heap::ObjectKind::Ordinary);
        let object = vm.heap.alloc_object(SlabClass::Class0, header);
        let raw = vm.heap.proxies.alloc_raw(ProxyData::new(target, handler));
        let mut patched = vm.heap.header(object);
        patched.kind = crate::heap::ObjectKind::Proxy;
        patched.shape = ShapeId::PROXY;
        patched.payload = u64::from(raw);
        vm.heap.set_header(object, &patched);
        vm.heap.keep_alive_until_job_end(Value::from_object(object));
        Ok(Value::from_object(object))
    })
}

pub(crate) fn build_namespace(
    vm: &mut Vm,
    seed: u32,
    graph: &ModuleGraph,
    id: ModuleId,
    names: &[String],
) -> Res<Value> {
    let (keys, getters) = build_script(seed, graph, id, names)?;
    let source = [NS_HEAD, NS_BODY, NS_TAIL]
        .concat()
        .replace("__KEYS__", &keys)
        .replace("__GETTERS__", &getters);
    install_script(vm, &source, names, "Module")
}

pub(crate) fn build_deferred_namespace(
    vm: &mut Vm,
    seed: u32,
    graph: &ModuleGraph,
    id: ModuleId,
    names: &[String],
) -> Res<Value> {
    let (keys, getters) = build_script(seed, graph, id, names)?;
    let helper = defer_helper_name(seed, id);
    let source = [NS_HEAD, DEFERRED_NS_BODY, NS_TAIL]
        .concat()
        .replace("__KEYS__", &keys)
        .replace("__GETTERS__", &getters)
        .replace("__ENSURE__", &helper);
    install_script(vm, &source, names, "Deferred Module")
}
