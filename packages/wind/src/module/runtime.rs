// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES module runtime: source, JSON, and text evaluation with live namespace
//! objects, `import.meta`, and dynamic `import()` helpers.

use crate::atom::Atom;
use crate::builtins::json_codec::json_parse_into_heap;
use crate::builtins::sval;
use crate::compiler::bytecode::{
    ChunkBody, ExtOp, Opcode, decode_a, decode_bx, decode_op, encode_abc, encode_abx,
};
use crate::compiler::compile_module;
use crate::error::{ErrorKind, JsError, Span};
use crate::heap::{ClosureData, FLAG_CALLABLE, ObjHeader, ObjectKind, ProxyData, SlabClass};
use crate::host::{HostHandle, HostHooks};
use crate::module::graph::{
    BindingName, ModuleGraph, ModuleHost, ModuleId, ModuleLoader, ModuleRequest, ModuleStaticInfo,
    extract_module_info,
};
use crate::parser::ast::{ExportDecl, ImportSpecifier, ModuleItem, Program, StmtKind, VarKind};
use crate::parser::{parse_module, parse_script};
use crate::realm::{Intrinsics, Realm};
use crate::value::{ChunkId, ShapeId, Value};
use crate::vm::{Vm, decode_extop, get_property, set_property};
use rustc_hash::{FxHashMap, FxHashSet};
type Res<T> = Result<T, JsError>;

fn err(kind: ErrorKind, message: &str) -> JsError {
    JsError::new(kind, message)
}
fn internal(message: &str) -> JsError {
    err(ErrorKind::InternalError, message)
}

#[derive(Clone, Debug)]
pub enum ModuleSource {
    Source(String),
    Json(String),
    Text(String),
}

pub trait ModuleSourceLoader {
    fn resolve_specifier(
        &mut self,
        specifier: &str,
        referrer: Option<&str>,
        mod_type: Option<&str>,
    ) -> Res<String>;
    fn load_source(&mut self, url: &str, mod_type: Option<&str>) -> Res<ModuleSource>;
}

#[derive(Clone, Copy)]
enum ModuleKind {
    Source(ChunkId),
    Json(Value),
    Text(Value),
}

#[derive(Clone)]
struct ImmutableBinding {
    atom: Atom,
    init_span: Option<Span>,
}

#[derive(Clone)]
struct PreparedModule {
    kind: ModuleKind,
    immutable: Vec<ImmutableBinding>,
}

#[derive(Default)]
pub struct ModuleRuntime {
    graph: ModuleGraph,
    prepared: Prepared,
    modules: Modules,
    namespaces: FxHashMap<ModuleId, Value>,
    host_entries: Vec<String>,
    seed: u32,
}

fn namespace_cache_atom(vm: &mut Vm, url: &str, mod_type: Option<&str>) -> Atom {
    let key = format!("$ksns${}${}${}", url.len(), url, mod_type.unwrap_or(""));
    vm.atoms.intern(&key)
}

fn mangle_name(seed: u32, module: ModuleId, atom: Atom) -> String {
    format!("$ksm${seed}${}${}", module.0, atom.0)
}
fn ns_name(seed: u32, module: ModuleId) -> String {
    format!("$ksn${seed}${}", module.0)
}
fn mangle_atom(vm: &mut Vm, seed: u32, module: ModuleId, atom: Atom) -> Atom {
    let name = mangle_name(seed, module, atom);
    vm.atoms.intern(&name)
}
fn ns_atom(vm: &mut Vm, seed: u32, module: ModuleId) -> Atom {
    let name = ns_name(seed, module);
    vm.atoms.intern(&name)
}
fn default_module_info(vm: &mut Vm) -> ModuleStaticInfo {
    let atom = vm.atoms.intern("*default*");
    let mut info = ModuleStaticInfo::default();
    info.local_exports.push(("default".to_owned(), atom));
    info
}
fn set_prop(vm: &mut Vm, object: Value, atom: Atom, value: Value) -> Res<()> {
    set_property(vm, &mut crate::DefaultHost, object, atom, value, false).map(|_| ())
}

fn prepare_module(
    vm: &mut Vm,
    intrinsics: Intrinsics,
    mod_type: Option<&str>,
    source: ModuleSource,
) -> Res<(ModuleStaticInfo, PreparedModule)> {
    let value = match (source, mod_type) {
        (ModuleSource::Json(text), _) => {
            let base = vm.enter_roots();
            let parsed = json_parse_into_heap(
                &text,
                &mut vm.heap,
                &mut vm.atoms,
                intrinsics.object_proto,
                intrinsics.array_proto,
            );
            vm.exit_roots(base);
            ModuleKind::Json(parsed?)
        }
        (ModuleSource::Text(text), _) => {
            ModuleKind::Text(Value::from_string(vm.heap.strings.intern_str(&text)))
        }
        (ModuleSource::Source(text), None) => {
            let (info, chunk, immutable) = compile_source(vm, &text)?;
            return Ok((
                info,
                PreparedModule {
                    kind: ModuleKind::Source(chunk),
                    immutable,
                },
            ));
        }
        (ModuleSource::Source(_), Some(other)) => {
            return Err(err(
                ErrorKind::SyntaxError,
                &format!("Unsupported module type '{other}'"),
            ));
        }
    };
    if let ModuleKind::Json(v) | ModuleKind::Text(v) = value {
        vm.heap.keep_alive_until_job_end(v);
    }
    Ok((
        default_module_info(vm),
        PreparedModule {
            kind: value,
            immutable: Vec::new(),
        },
    ))
}

fn collect_const_stmt(
    arena: &crate::parser::ast::AstArena,
    id: crate::parser::ast::StmtId,
    out: &mut Vec<ImmutableBinding>,
) {
    if id.is_none() {
        return;
    }
    if let StmtKind::VarDecl {
        kind: VarKind::Const,
        decls,
    } = &arena.stmt(id).kind
    {
        for decl in arena.declarators(*decls) {
            if let crate::parser::ast::PatKind::Ident(atom) = arena.pat(decl.pat).kind {
                out.push(ImmutableBinding {
                    atom,
                    init_span: Some(arena.stmt(id).span),
                });
            }
        }
    }
}

fn collect_immutable(program: &Program) -> Vec<ImmutableBinding> {
    let mut out = Vec::new();
    for &item_id in program.module_items() {
        match &program.arena.module_items[item_id.0 as usize] {
            ModuleItem::Import(decl) => {
                for spec in program.arena.import_specs(decl.specifiers) {
                    let atom = match spec {
                        ImportSpecifier::Default(a)
                        | ImportSpecifier::Namespace(a)
                        | ImportSpecifier::Named { local: a, .. } => *a,
                    };
                    out.push(ImmutableBinding {
                        atom,
                        init_span: None,
                    });
                }
            }
            ModuleItem::Stmt(id) => collect_const_stmt(&program.arena, *id, &mut out),
            ModuleItem::Export(ExportDecl::Declaration(id)) => {
                collect_const_stmt(&program.arena, *id, &mut out);
            }
            _ => {}
        }
    }
    out
}

fn compile_source(
    vm: &mut Vm,
    source: &str,
) -> Res<(ModuleStaticInfo, ChunkId, Vec<ImmutableBinding>)> {
    let program = parse_module(source, &mut vm.atoms)?;
    let info = extract_module_info(&program, &mut vm.atoms)?;
    let immutable = collect_immutable(&program);
    let chunk = compile_module(&program, &mut vm.heap, &mut vm.atoms, &mut vm.chunks)?;
    Ok((info, chunk, immutable))
}

const DEFAULT_NAME_HELPER: &str = "$ks_default_name";
const IMMUTABLE_ASSIGN_HELPER: &str = "$ks_immutable_assign";

fn ensure_helpers(vm: &mut Vm) -> Res<()> {
    let helpers = [
        (
            DEFAULT_NAME_HELPER,
            "(function(o,n){if(typeof o==='function'&&Object.getOwnPropertyDescriptor(o,'name')===undefined){Object.defineProperty(o,'name',{value:n,configurable:true});}return o;})",
        ),
        (
            IMMUTABLE_ASSIGN_HELPER,
            "(function(){throw new TypeError('Assignment to constant variable');})",
        ),
    ];
    for (name, source) in helpers {
        let atom = vm.atoms.intern(name);
        if vm.global_binding(atom).is_some() {
            continue;
        }
        let program = parse_script(source, &mut vm.atoms, true)?;
        let chunk = {
            let heap = &mut vm.heap;
            let atoms = &mut vm.atoms;
            crate::compiler::compile_script(&program, heap, atoms, &mut vm.chunks, true)?
        };
        let value = vm.execute_chunk(chunk, Value::UNDEFINED, &[], &mut crate::DefaultHost)?;
        vm.heap.keep_alive_until_job_end(value);
        vm.declare_global(atom, value, true);
    }
    Ok(())
}

fn collect_root_bindings(vm: &Vm, chunk: ChunkId) -> Res<Vec<(Atom, bool)>> {
    let body = vm
        .chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .ok_or_else(|| internal("module chunk not resident"))?;
    let (mut out, mut seen, mut pc) = (Vec::new(), FxHashSet::default(), 0);
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) != Opcode::Ext {
            pc += 1;
            continue;
        }
        let op = decode_extop(decode_a(word));
        if matches!(op, Some(ExtOp::DeclareGlobalVar | ExtOp::DeclareGlobalLex)) {
            let payload = body.code.get(pc + 1).copied().unwrap_or_default();
            let atom = *body
                .atoms
                .get((payload & 0xFFFF) as usize)
                .ok_or_else(|| internal("module atom index"))?;
            if seen.insert(atom) {
                out.push((atom, op == Some(ExtOp::DeclareGlobalVar)));
            }
        }
        pc += 2;
    }
    Ok(out)
}

fn push_atom(atoms: &mut Vec<Atom>, atom: Atom) -> Res<u16> {
    let index = u16::try_from(atoms.len()).map_err(|_| internal("module atom overflow"))?;
    atoms.push(atom);
    Ok(index)
}

fn remap_atom(atoms: &mut Vec<Atom>, index: u16, rename: &FxHashMap<Atom, Atom>) -> Res<u16> {
    let old = *atoms
        .get(index as usize)
        .ok_or_else(|| internal("module atom index"))?;
    let Some(&new) = rename.get(&old) else {
        return Ok(index);
    };
    if new == old {
        return Ok(index);
    }
    push_atom(atoms, new)
}

fn rewrite_body(
    body: &mut ChunkBody,
    rename: &FxHashMap<Atom, Atom>,
    meta: Atom,
    immutable: &[ImmutableBinding],
    throw_helper: Atom,
) -> Res<()> {
    let mut pc = 0;
    let mut scratch: Option<u8> = None;
    let mut helper_index: Option<u16> = None;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) != Opcode::Ext {
            if decode_op(word) == Opcode::GetGlobalIc {
                let index = remap_atom(&mut body.atoms, decode_bx(word), rename)?;
                body.code[pc] = encode_abx(Opcode::GetGlobalIc, decode_a(word), index);
            }
            pc += 1;
            continue;
        }
        let header = word;
        let payload = body.code[pc + 1];
        match decode_extop(decode_a(header)) {
            Some(ExtOp::SetGlobalIc) => {
                let atom_index = (payload & 0xFFFF) as u16;
                let old = *body
                    .atoms
                    .get(atom_index as usize)
                    .ok_or_else(|| internal("module atom index"))?;
                let span = body.spans.get(pc).copied().unwrap_or_default();
                let immutable_hit = immutable.iter().find(|entry| entry.atom == old);
                let is_init = immutable_hit
                    .is_some_and(|entry| entry.init_span.is_some_and(|init| init == span));
                if immutable_hit.is_some() && !is_init && body.max_regs <= 254 {
                    let base = match scratch {
                        Some(base) => base,
                        None => {
                            let base = body.max_regs as u8;
                            body.max_regs += 2;
                            let index = push_atom(&mut body.atoms, throw_helper)?;
                            scratch = Some(base);
                            helper_index = Some(index);
                            base
                        }
                    };
                    let index = helper_index.unwrap_or(0);
                    body.code[pc] = encode_abx(Opcode::GetGlobalIc, base, index);
                    body.code[pc + 1] = encode_abc(Opcode::Call, base, 0, 0);
                    pc += 2;
                    continue;
                }
                let index = remap_atom(&mut body.atoms, atom_index, rename)?;
                body.code[pc + 1] = (payload & 0xFFFF_0000) | u32::from(index);
            }
            Some(ExtOp::DeclareGlobalVar | ExtOp::DeclareGlobalLex) | Some(ExtOp::TypeOfGlobal) => {
                let index = remap_atom(&mut body.atoms, (payload & 0xFFFF) as u16, rename)?;
                body.code[pc + 1] = (payload & 0xFFFF_0000) | u32::from(index);
            }
            Some(ExtOp::GetImportMeta) => {
                let dst = decode_bx(header) as u8;
                let index = push_atom(&mut body.atoms, meta)?;
                body.code[pc] = encode_abx(Opcode::GetGlobalIc, dst, index);
                body.code[pc + 1] = encode_abx(Opcode::Mov, 0, 0);
            }
            _ => {}
        }
        pc += 2;
    }
    Ok(())
}

fn rewrite_chunks(
    vm: &mut Vm,
    root: ChunkId,
    rename: &FxHashMap<Atom, Atom>,
    meta: Atom,
    immutable: &[ImmutableBinding],
    throw_helper: Atom,
) -> Res<()> {
    let (mut stack, mut seen) = (vec![root], FxHashSet::default());
    while let Some(chunk) = stack.pop() {
        if !seen.insert(chunk) {
            continue;
        }
        let body = vm
            .chunks
            .get_mut(chunk)
            .and_then(|entry| entry.as_resident_mut())
            .ok_or_else(|| internal("module chunk not resident"))?;
        stack.extend(body.child_chunks.iter().copied());
        rewrite_body(body, rename, meta, immutable, throw_helper)?;
    }
    Ok(())
}

fn predeclare_source(
    vm: &mut Vm,
    seed: u32,
    graph: &ModuleGraph,
    id: ModuleId,
    chunk: ChunkId,
) -> Res<FxHashMap<Atom, Atom>> {
    let bindings = collect_root_bindings(vm, chunk)?;
    let record = graph.record(id);
    let mut rename = FxHashMap::default();
    for (atom, is_var) in bindings {
        let entry = record.live_bindings.get(&atom).copied();
        let binding = entry.map(|resolved| resolved.binding);
        let replacement = match binding {
            Some(BindingName::Name(target)) => {
                let module = record.live_bindings[&atom].module;
                mangle_atom(vm, seed, module, target)
            }
            other => {
                let global = mangle_atom(vm, seed, id, atom);
                let defined = is_var && other.is_none();
                vm.declare_global(global, Value::UNDEFINED, defined);
                global
            }
        };
        rename.insert(atom, replacement);
    }
    Ok(rename)
}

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
    let record = graph.record(id);
    let local = record.info.local_exports.iter().map(|entry| &entry.0);
    let indirect = record.info.indirect_exports.iter().map(|entry| &entry.0);
    for name in local.chain(indirect) {
        push_unique(out, name);
    }
    for &request in &record.info.star_exports {
        let Some(Some(target)) = record.requested_modules.get(request).copied() else {
            continue;
        };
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

fn collect_export_names(graph: &ModuleGraph, id: ModuleId) -> Res<Vec<String>> {
    let mut raw = Vec::new();
    collect_exports_rec(graph, id, &mut Vec::new(), &mut raw)?;
    let mut names = Vec::new();
    for name in raw {
        if names.contains(&name) {
            continue;
        }
        if let Ok(Some(_)) = graph.resolve_export(id, &name) {
            names.push(name);
        }
    }
    names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    Ok(names)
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

const NS_SCRIPT: &str = r#"(function(){var T=Symbol.toStringTag;var names=[__NAMES__];var getters=[__GETTERS__];var target=Object.create(null);Object.defineProperty(target,T,{value:"Module",writable:false,enumerable:false,configurable:false});for(var i=0;i<names.length;i++)Object.defineProperty(target,names[i],{value:undefined,writable:true,enumerable:true,configurable:false});Object.preventExtensions(target);function has(k){if(k===T)return true;for(var i=0;i<names.length;i++)if(names[i]===k)return true;return false;}function same(a,b){if(a!==a&&b!==b)return true;if(a===b)return a!==0||1/a===1/b;return false;}function own(d,k){return Object.prototype.hasOwnProperty.call(d,k);}function get(k){if(k===T)return "Module";for(var i=0;i<names.length;i++)if(names[i]===k)return getters[i]();return undefined;}return {target:target,handler:{get:function(t,k){return get(k);},set:function(t,k){if(k!==T){for(var i=0;i<names.length;i++)if(names[i]===k){getters[i]();break;}}return false;},has:function(t,k){return has(k);},deleteProperty:function(t,k){return !has(k);},ownKeys:function(){var out=[];for(var i=0;i<names.length;i++)out.push(names[i]);out.push(T);return out;},getOwnPropertyDescriptor:function(t,k){if(k===T)return {value:"Module",writable:false,enumerable:false,configurable:false};for(var i=0;i<names.length;i++)if(names[i]===k){var v=getters[i]();return {value:v,writable:true,enumerable:true,configurable:false};}return undefined;},defineProperty:function(t,k,d){if(k===T){if(own(d,"configurable")&&d.configurable!==false)return false;if(own(d,"enumerable")&&d.enumerable!==false)return false;if(own(d,"writable")&&d.writable!==false)return false;if(own(d,"get")||own(d,"set"))return false;if(own(d,"value")&&d.value!=="Module")return false;return true;}for(var i=0;i<names.length;i++)if(names[i]===k){var v=getters[i]();if(own(d,"configurable")&&d.configurable!==false)return false;if(own(d,"enumerable")&&d.enumerable!==true)return false;if(own(d,"writable")&&d.writable!==true)return false;if(own(d,"get")||own(d,"set"))return false;if(own(d,"value")&&!same(d.value,v))return false;return true;}return false;},getPrototypeOf:function(){return null;},setPrototypeOf:function(t,p){return p===null;},isExtensible:function(){return false;},preventExtensions:function(){return true;}}};})()"#;

fn build_namespace_script(
    seed: u32,
    graph: &ModuleGraph,
    id: ModuleId,
    names: &[String],
) -> Res<String> {
    let mut name_list = Vec::with_capacity(names.len());
    let mut getters = Vec::with_capacity(names.len());
    for name in names {
        let resolved = graph
            .resolve_export(id, name)?
            .ok_or_else(|| internal("unresolved export"))?;
        let ident = match resolved.binding {
            BindingName::Name(atom) => mangle_name(seed, resolved.module, atom),
            BindingName::Namespace => ns_name(seed, resolved.module),
        };
        name_list.push(js_quote(name));
        getters.push(format!("function(){{return {ident};}}"));
    }
    Ok(NS_SCRIPT
        .replace("__NAMES__", &name_list.join(","))
        .replace("__GETTERS__", &getters.join(",")))
}

fn run_chunk(vm: &mut Vm, chunk: ChunkId, host: &mut dyn HostHooks<Vm>) -> Res<Value> {
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = vm.intrinsics.function_proto;
    header.flags |= FLAG_CALLABLE;
    let id = vm.alloc_object_with_closure(
        &header,
        ClosureData {
            chunk: Some(chunk),
            env: None,
            upvalues: Vec::new(),
        },
    );
    vm.call_value(Value::from_object(id), Value::UNDEFINED, &[], host)
}

fn build_namespace(
    vm: &mut Vm,
    seed: u32,
    graph: &ModuleGraph,
    id: ModuleId,
    names: &[String],
) -> Res<Value> {
    let source = build_namespace_script(seed, graph, id, names)?;
    let chunk = {
        let program = parse_script(&source, &mut vm.atoms, true)?;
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
    let header = ObjHeader::new(ObjectKind::Ordinary);
    let object = vm.heap.alloc_object(SlabClass::Class0, header);
    let raw = vm.heap.proxies.alloc_raw(ProxyData {
        target,
        handler,
        revoked: false,
    });
    let mut patched = vm.heap.header(object);
    patched.kind = ObjectKind::Proxy;
    patched.shape = ShapeId::PROXY;
    patched.payload = u64::from(raw);
    vm.heap.set_header(object, &patched);
    vm.exit_roots(base);
    vm.heap.keep_alive_until_job_end(Value::from_object(object));
    Ok(Value::from_object(object))
}

type Prepared = FxHashMap<(String, Option<String>), PreparedModule>;
type Modules = FxHashMap<ModuleId, ModuleKind>;
type Loader<'a> = &'a mut dyn ModuleSourceLoader;

struct GraphLoader<'a>(Loader<'a>, &'a mut Vm, Intrinsics, &'a mut Prepared);

impl ModuleLoader for GraphLoader<'_> {
    fn resolve(&mut self, g: &ModuleGraph, from: ModuleId, req: &ModuleRequest) -> Res<String> {
        let referrer = g.record(from).url.clone();
        let mt = req.mod_type.as_deref();
        self.0
            .resolve_specifier(&req.specifier, Some(&referrer), mt)
    }
    fn load(&mut self, url: &str, mod_type: Option<&str>) -> Res<ModuleStaticInfo> {
        let source = self.0.load_source(url, mod_type)?;
        let (info, prepared) = prepare_module(self.1, self.2, mod_type, source)?;
        self.3
            .insert((url.to_owned(), mod_type.map(str::to_owned)), prepared);
        Ok(info)
    }
}

struct EvalHooks<'a> {
    loader: &'a mut dyn ModuleSourceLoader,
    referrers: &'a [String],
    intrinsics: Intrinsics,
    referrer: String,
    local: Option<Box<ModuleRuntime>>,
}

fn eval_hooks<'a>(
    loader: &'a mut dyn ModuleSourceLoader,
    referrers: &'a [String],
    intrinsics: Intrinsics,
) -> EvalHooks<'a> {
    EvalHooks {
        loader,
        referrers,
        intrinsics,
        referrer: String::new(),
        local: None,
    }
}

impl HostHooks<Vm> for EvalHooks<'_> {
    fn host_call(&mut self, vm: &mut Vm, h: HostHandle, _: Value, args: &[Value]) -> Res<Value> {
        let Some(referrer) = self.referrers.get(h.raw() as usize) else {
            return Err(err(ErrorKind::TypeError, "unknown module host hook"));
        };
        let spec = args.first().copied().unwrap_or(Value::UNDEFINED);
        let value = crate::vm::ops::to_string_value(vm, spec)?;
        let id = value
            .as_string()
            .ok_or_else(|| err(ErrorKind::TypeError, "bad spec"))?;
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let resolved = self.loader.resolve_specifier(&text, Some(referrer), None)?;
        Ok(sval(vm, &resolved))
    }
    fn host_import_dynamic(
        &mut self,
        vm: &mut Vm,
        spec: Value,
        referrer: Option<&str>,
        opts: Value,
    ) -> Result<crate::value::ObjectId, JsError> {
        let referrer = referrer
            .map(str::to_owned)
            .or_else(|| (!self.referrer.is_empty()).then(|| self.referrer.clone()));
        let runtime = self
            .local
            .get_or_insert_with(|| Box::new(ModuleRuntime::new()));
        let outcome = runtime.import_module(
            vm,
            self.intrinsics,
            &mut *self.loader,
            referrer.as_deref(),
            spec,
            opts,
        );
        let (value, fulfilled) = match outcome {
            Ok(namespace) => (namespace, true),
            Err(error) => (error_value(vm, &error), false),
        };
        promise_from_value(vm, value, fulfilled)?
            .as_object()
            .ok_or_else(|| internal("dynamic import did not return a promise"))
    }
}

fn error_value(vm: &mut Vm, error: &JsError) -> Value {
    let name = match error.kind {
        ErrorKind::SyntaxError => "SyntaxError",
        ErrorKind::TypeError => "TypeError",
        ErrorKind::ReferenceError => "ReferenceError",
        ErrorKind::RangeError => "RangeError",
        _ => "Error",
    };
    let atom = vm.atoms.intern(name);
    let message = sval(vm, &error.message);
    vm.heap.keep_alive_until_job_end(message);
    let Some(ctor) = vm.global_binding(atom).map(|binding| binding.value) else {
        return message;
    };
    let value = vm
        .call_value(ctor, Value::UNDEFINED, &[message], &mut crate::DefaultHost)
        .unwrap_or(message);
    vm.heap.keep_alive_until_job_end(value);
    value
}

fn promise_from_value(vm: &mut Vm, value: Value, fulfilled: bool) -> Res<Value> {
    let atom = vm.atoms.intern("Promise");
    let promise = vm
        .global_binding(atom)
        .ok_or_else(|| internal("Promise constructor is missing"))?
        .value;
    let name = if fulfilled { "resolve" } else { "reject" };
    let method_atom = vm.atoms.intern(name);
    let method = get_property(vm, &mut crate::DefaultHost, promise, method_atom)?;
    let result = vm.call_value(method, promise, &[value], &mut crate::DefaultHost)?;
    vm.heap.keep_alive_until_job_end(result);
    Ok(result)
}

type AsyncResult = (ModuleId, Option<JsError>);

struct EvalHost<'a>(
    &'a mut Vm,
    EvalHooks<'a>,
    &'a Modules,
    &'a mut Vec<AsyncResult>,
);

impl ModuleHost for EvalHost<'_> {
    fn execute(&mut self, graph: &ModuleGraph, module: ModuleId) -> Res<()> {
        let kind = self
            .2
            .get(&module)
            .copied()
            .ok_or_else(|| internal("missing module"))?;
        self.1.referrer = graph.record(module).url.clone();
        match kind {
            ModuleKind::Source(chunk) => {
                run_chunk(self.0, chunk, &mut self.1)?;
                Ok(())
            }
            ModuleKind::Json(_) | ModuleKind::Text(_) => Ok(()),
        }
    }
    fn execute_async(&mut self, graph: &ModuleGraph, module: ModuleId) {
        let result = self.execute(graph, module).err();
        self.3.push((module, result));
    }
}

impl ModuleRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load_and_evaluate(
        &mut self,
        realm: &mut Realm,
        loader: &mut dyn ModuleSourceLoader,
        entry_url: &str,
    ) -> Res<Value> {
        let (_, namespace) =
            self.evaluate_vm(&mut realm.vm, realm.intrinsics, loader, entry_url, None)?;
        Ok(namespace)
    }

    pub fn module_id(&self, url: &str, mod_type: Option<&str>) -> Option<ModuleId> {
        self.graph.lookup_module(url, mod_type)
    }

    pub fn namespace(&self, id: ModuleId) -> Option<Value> {
        self.namespaces.get(&id).copied()
    }

    pub fn dynamic_import(
        &mut self,
        realm: &mut Realm,
        loader: &mut dyn ModuleSourceLoader,
        referrer_url: Option<&str>,
        specifier: Value,
        options: Value,
    ) -> Res<Value> {
        let namespace = self.import_module(
            &mut realm.vm,
            realm.intrinsics,
            loader,
            referrer_url,
            specifier,
            options,
        )?;
        promise_from_value(&mut realm.vm, namespace, true)
    }

    fn import_module(
        &mut self,
        vm: &mut Vm,
        intrinsics: Intrinsics,
        loader: &mut dyn ModuleSourceLoader,
        referrer_url: Option<&str>,
        specifier: Value,
        options: Value,
    ) -> Res<Value> {
        let spec = crate::vm::ops::to_string_value(vm, specifier)?;
        let spec_id = spec
            .as_string()
            .ok_or_else(|| err(ErrorKind::TypeError, "bad spec"))?;
        let text = vm.heap.strings.to_rust_string_lossy(spec_id);
        let mod_type = module_options_type(vm, options)?;
        let url = loader.resolve_specifier(&text, referrer_url, mod_type.as_deref())?;
        if self
            .graph
            .lookup_module(&url, mod_type.as_deref())
            .is_none()
        {
            let atom = namespace_cache_atom(vm, &url, mod_type.as_deref());
            if let Some(binding) = vm.global_binding(atom)
                && binding.defined
                && !binding.value.is_undefined()
            {
                return Ok(binding.value);
            }
        }
        let (_, namespace) = self.evaluate_vm(vm, intrinsics, loader, &url, mod_type.as_deref())?;
        Ok(namespace)
    }

    fn ensure_seed(&mut self, vm: &mut Vm) {
        if self.seed != 0 {
            return;
        }
        let atom = vm.atoms.intern("$ks_mod_seed");
        let current = vm
            .global_binding(atom)
            .and_then(|binding| binding.value.as_i32())
            .unwrap_or(0);
        let next = current.wrapping_add(1).max(1);
        vm.declare_global(atom, Value::from_i32(next), true);
        self.seed = next as u32;
    }

    fn evaluate_vm(
        &mut self,
        vm: &mut Vm,
        intrinsics: Intrinsics,
        loader: &mut dyn ModuleSourceLoader,
        url: &str,
        mod_type: Option<&str>,
    ) -> Res<(ModuleId, Value)> {
        self.ensure_seed(vm);
        let seed = self.seed;
        let id = match self.graph.lookup_module(url, mod_type) {
            Some(id) => id,
            None => {
                let source = loader.load_source(url, mod_type)?;
                let (info, prepared) = prepare_module(vm, intrinsics, mod_type, source)?;
                let id = self.graph.add_module(url, mod_type, info);
                self.prepared
                    .insert((url.to_owned(), mod_type.map(str::to_owned)), prepared);
                id
            }
        };
        let mut gl = GraphLoader(loader, vm, intrinsics, &mut self.prepared);
        self.graph.prefetch(id, &mut gl)?;
        self.graph.link(id)?;
        self.process_reachable(vm, seed, id)?;
        ensure_helpers(vm)?;
        let mut async_results: Vec<AsyncResult> = Vec::new();
        {
            let hooks = eval_hooks(&mut *loader, self.host_entries.as_slice(), intrinsics);
            let mut host = EvalHost(vm, hooks, &self.modules, &mut async_results);
            self.graph.evaluate(id, &mut host)?;
        }
        while !async_results.is_empty() {
            for (module, error) in std::mem::take(&mut async_results) {
                if let Some(error) = error {
                    self.graph.async_module_rejected(module, error);
                    continue;
                }
                let hooks = eval_hooks(&mut *loader, self.host_entries.as_slice(), intrinsics);
                let mut host = EvalHost(vm, hooks, &self.modules, &mut async_results);
                self.graph.async_module_fulfilled(module, &mut host);
            }
        }
        let hooks = eval_hooks(&mut *loader, self.host_entries.as_slice(), intrinsics);
        let mut host = EvalHost(vm, hooks, &self.modules, &mut async_results);
        self.graph.evaluate(id, &mut host)?;
        let namespace = self
            .namespaces
            .get(&id)
            .copied()
            .ok_or_else(|| internal("missing entry namespace"))?;
        Ok((id, namespace))
    }

    fn process_reachable(&mut self, vm: &mut Vm, seed: u32, entry: ModuleId) -> Res<()> {
        let new_ids = self.unprocessed(entry);
        if new_ids.is_empty() {
            return Ok(());
        }
        let default_atom = vm.atoms.intern("*default*");
        for &id in &new_ids {
            let key = {
                let record = self.graph.record(id);
                (record.url.clone(), record.mod_type.clone())
            };
            let prepared = self
                .prepared
                .remove(&key)
                .ok_or_else(|| internal("missing prepared module"))?;
            let kind = prepared.kind;
            match kind {
                ModuleKind::Source(chunk) => {
                    let meta = self.build_import_meta(vm, seed, id, &key.0)?;
                    let rename = predeclare_source(vm, seed, &self.graph, id, chunk)?;
                    let throw_helper = vm.atoms.intern(IMMUTABLE_ASSIGN_HELPER);
                    rewrite_chunks(vm, chunk, &rename, meta, &prepared.immutable, throw_helper)?;
                }
                ModuleKind::Json(value) | ModuleKind::Text(value) => {
                    let global = mangle_atom(vm, seed, id, default_atom);
                    vm.declare_global(global, value, true);
                }
            }
            self.modules.insert(id, kind);
        }
        self.build_namespaces(vm, seed, &new_ids)
    }

    fn unprocessed(&self, entry: ModuleId) -> Vec<ModuleId> {
        let (mut ids, mut stack, mut seen) = (Vec::new(), vec![entry], FxHashSet::default());
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            if !self.modules.contains_key(&id) {
                ids.push(id);
            }
            for slot in &self.graph.record(id).requested_modules {
                if let Some(dep) = *slot {
                    stack.push(dep);
                }
            }
        }
        ids
    }

    fn build_namespaces(&mut self, vm: &mut Vm, seed: u32, ids: &[ModuleId]) -> Res<()> {
        for &id in ids {
            let names = collect_export_names(&self.graph, id)?;
            let value = build_namespace(vm, seed, &self.graph, id, &names)?;
            self.namespaces.insert(id, value);
        }
        for &id in ids {
            let value = self.namespaces[&id];
            let global = ns_atom(vm, seed, id);
            vm.declare_global(global, value, true);
            let record = self.graph.record(id);
            let cache = namespace_cache_atom(vm, &record.url, record.mod_type.as_deref());
            vm.declare_global(cache, value, true);
        }
        for &id in ids {
            let record = self.graph.record(id);
            for (&local, resolved) in &record.live_bindings {
                if resolved.binding != BindingName::Namespace {
                    continue;
                }
                let value = self.namespaces[&resolved.module];
                let global = mangle_atom(vm, seed, id, local);
                vm.declare_global(global, value, true);
            }
        }
        Ok(())
    }

    fn build_import_meta(&mut self, vm: &mut Vm, seed: u32, id: ModuleId, url: &str) -> Res<Atom> {
        let index = self.host_entries.len() as u32;
        self.host_entries.push(url.to_owned());
        let mut header = ObjHeader::new(ObjectKind::Ordinary);
        header.proto = None;
        let object = vm.rooted_alloc_object(SlabClass::Class2, header);
        let object_value = Value::from_object(object);
        vm.heap.keep_alive_until_job_end(object_value);
        let url_value = sval(vm, url);
        vm.heap.keep_alive_until_job_end(url_value);
        let url_atom = vm.atoms.intern("url");
        set_prop(vm, object_value, url_atom, url_value)?;
        let resolve = vm.alloc_host_object(HostHandle::new(index), true);
        vm.heap.keep_alive_until_job_end(resolve);
        let resolve_atom = vm.atoms.intern("resolve");
        set_prop(vm, object_value, resolve_atom, resolve)?;
        let global = vm.atoms.intern(&format!("$ksi${seed}${}", id.0));
        vm.declare_global(global, object_value, true);
        Ok(global)
    }
}

fn module_options_type(vm: &mut Vm, options: Value) -> Res<Option<String>> {
    if options.is_nullish() {
        return Ok(None);
    }
    let with_atom = vm.atoms.intern("with");
    let with = get_property(vm, &mut crate::DefaultHost, options, with_atom)?;
    if with.is_nullish() {
        return Ok(None);
    }
    let type_atom = vm.atoms.intern("type");
    let value = get_property(vm, &mut crate::DefaultHost, with, type_atom)?;
    if value.is_undefined() {
        return Ok(None);
    }
    let text = crate::vm::ops::to_string_value(vm, value)?;
    let id = text
        .as_string()
        .ok_or_else(|| err(ErrorKind::TypeError, "bad type"))?;
    Ok(Some(vm.heap.strings.to_rust_string_lossy(id)))
}
