// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES module runtime: source, JSON, and text evaluation with live namespace
//! objects, `import.meta`, and dynamic `import()` helpers.

use crate::atom::{Atom, AtomTable};
use crate::builtins::json_codec::json_parse_into_heap;
use crate::builtins::sval;
use crate::compiler::bytecode::{ChunkBody, ExtOp, Opcode, decode_a, decode_bx, decode_op, encode_abx};
use crate::compiler::compile_module;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ObjHeader, ObjectKind, PromiseData, PromiseState, SlabClass};
use crate::host::{HostHandle, HostHooks};
use crate::module::graph::{
    BindingName, ModuleGraph, ModuleHost, ModuleId, ModuleLoader, ModuleRequest, ModuleStaticInfo,
    ResolvedBinding, extract_module_info,
};
use crate::parser::ast::{AstArena, ExportDecl, ModuleItem, Program};
use crate::parser::{parse_module, parse_script};
use crate::realm::{Intrinsics, Realm};
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ChunkId, ShapeId, SymbolId, Value};
use crate::vm::{Vm, decode_extop, get_property, set_property};
use rustc_hash::{FxHashMap, FxHashSet};

const TO_STRING_TAG: SymbolId = SymbolId(11);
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

#[derive(Default)]
pub struct ModuleRuntime {
    graph: ModuleGraph,
    prepared: Prepared,
    modules: Modules,
    namespaces: FxHashMap<ModuleId, Value>,
    getters: FxHashMap<Atom, Value>,
    host_entries: Vec<String>,
}

fn mangle_name(module: ModuleId, atom: Atom) -> String {
    format!("$ksm${}${}", module.0, atom.0)
}
fn ns_name(module: ModuleId) -> String {
    format!("$ksn${}", module.0)
}
fn mangle_atom(vm: &mut Vm, module: ModuleId, atom: Atom) -> Atom {
    let name = mangle_name(module, atom);
    vm.atoms.intern(&name)
}
fn ns_atom(vm: &mut Vm, module: ModuleId) -> Atom {
    let name = ns_name(module);
    vm.atoms.intern(&name)
}
fn default_module(vm: &mut Vm, kind: ModuleKind) -> (ModuleStaticInfo, ModuleKind) {
    let atom = vm.atoms.intern("*default*");
    let info = ModuleStaticInfo {
        local_exports: vec![("default".to_owned(), atom)],
        ..ModuleStaticInfo::default()
    };
    (info, kind)
}
fn set_prop(vm: &mut Vm, object: Value, atom: Atom, value: Value) -> Res<()> {
    set_property(vm, &mut crate::DefaultHost, object, atom, value, false).map(|_| ())
}

fn prepare_module(
    vm: &mut Vm,
    intrinsics: Intrinsics,
    mod_type: Option<&str>,
    source: ModuleSource,
) -> Res<(ModuleStaticInfo, ModuleKind)> {
    match (source, mod_type) {
        (ModuleSource::Json(text), _) => {
            let protos = (intrinsics.object_proto, intrinsics.array_proto);
            let base = vm.enter_roots();
            let parsed =
                json_parse_into_heap(&text, &mut vm.heap, &mut vm.atoms, protos.0, protos.1);
            vm.exit_roots(base);
            let value = parsed?;
            vm.heap.keep_alive_until_job_end(value);
            Ok(default_module(vm, ModuleKind::Json(value)))
        }
        (ModuleSource::Text(text), _) => {
            let id = vm.heap.strings.intern_str(&text);
            let value = Value::from_string(id);
            vm.heap.keep_alive_until_job_end(value);
            Ok(default_module(vm, ModuleKind::Text(value)))
        }
        (ModuleSource::Source(text), None) => {
            let (info, chunk) = compile_source(vm, &text)?;
            Ok((info, ModuleKind::Source(chunk)))
        }
        (ModuleSource::Source(_), Some(other)) => Err(err(
            ErrorKind::SyntaxError,
            &format!("Unsupported module type '{other}'"),
        )),
    }
}

fn compile_source(vm: &mut Vm, source: &str) -> Res<(ModuleStaticInfo, ChunkId)> {
    let program = parse_module(source, &mut vm.atoms)?;
    let rewritten = rewrite_defaults(source, &program, &vm.atoms)?;
    let (program, default_name) = match rewritten {
        Some((text, name)) => (parse_module(&text, &mut vm.atoms)?, Some(name)),
        None => (program, None),
    };
    let mut info = extract_module_info(&program, &mut vm.atoms)?;
    if let Some(name) = default_name {
        let atom = vm.atoms.intern(&name);
        info.local_exports.push(("default".to_owned(), atom));
    }
    let chunk = compile_module(&program, &mut vm.heap, &mut vm.atoms, &mut vm.chunks)?;
    Ok((info, chunk))
}

fn find_export_start(source: &str, node_start: usize) -> Res<usize> {
    let trimmed = source[..node_start].trim_end();
    let Some(head) = trimmed.strip_suffix("default").map(str::trim_end) else {
        return Err(internal("malformed default export"));
    };
    if !head.ends_with("export") {
        return Err(internal("malformed default export"));
    }
    Ok(head.len() - 6)
}

fn name_text(atoms: &AtomTable, name: Option<Atom>) -> Option<String> {
    name.and_then(|atom| atoms.resolve(atom)).map(str::to_owned)
}

fn default_span(
    arena: &AstArena,
    decl: &ExportDecl,
    atoms: &AtomTable,
) -> Option<(usize, Option<String>)> {
    let (span, name) = match decl {
        ExportDecl::DefaultExpr(expr) => (arena.expr(*expr).span, None),
        ExportDecl::DefaultFunction(func) => {
            let node = &arena.functions[func.0 as usize];
            (node.span, node.name)
        }
        ExportDecl::DefaultClass(class) => {
            let node = &arena.classes[class.0 as usize];
            (node.span, node.name)
        }
        _ => return None,
    };
    Some((span.start as usize, name_text(atoms, name)))
}

fn rewrite_defaults(
    source: &str,
    program: &Program,
    atoms: &AtomTable,
) -> Res<Option<(String, String)>> {
    let arena = &program.arena;
    let mut edits = Vec::new();
    let mut default_name: Option<String> = None;
    for &item_id in program.module_items() {
        let ModuleItem::Export(decl) = &arena.module_items[item_id.0 as usize] else {
            continue;
        };
        let Some((node_start, existing)) = default_span(arena, decl, atoms) else {
            continue;
        };
        if default_name.is_some() {
            return Err(err(ErrorKind::SyntaxError, "Duplicate default export"));
        }
        let name = existing.unwrap_or_else(|| "$ks$default".to_owned());
        let start = find_export_start(source, node_start)?;
        edits.push((start, node_start, format!("const {name} = ")));
        default_name = Some(name);
    }
    if edits.is_empty() {
        return Ok(None);
    }
    let mut out = String::with_capacity(source.len() + 16);
    let mut cursor = 0;
    for (start, end, replacement) in edits {
        out.push_str(&source[cursor..start]);
        out.push_str(&replacement);
        cursor = end;
    }
    out.push_str(&source[cursor..]);
    let name = default_name.ok_or_else(|| internal("missing default export"))?;
    Ok(Some((out, name)))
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
        let ext = decode_op(word) == Opcode::Ext;
        let op = if ext {
            decode_extop(decode_a(word))
        } else {
            None
        };
        if matches!(op, Some(ExtOp::DeclareGlobalVar | ExtOp::DeclareGlobalLex)) {
            let payload = body.code.get(pc + 1).copied().unwrap_or_default();
            let index = (payload & 0xFFFF) as usize;
            let atom = *body
                .atoms
                .get(index)
                .ok_or_else(|| internal("module atom index"))?;
            if seen.insert(atom) {
                out.push((atom, op == Some(ExtOp::DeclareGlobalVar)));
            }
        }
        pc += if ext { 2 } else { 1 };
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

fn rewrite_body(body: &mut ChunkBody, rename: &FxHashMap<Atom, Atom>, meta: Atom) -> Res<()> {
    let mut pc = 0;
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
            Some(ExtOp::SetGlobalIc | ExtOp::DeclareGlobalVar | ExtOp::DeclareGlobalLex)
            | Some(ExtOp::TypeOfGlobal) => {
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
        rewrite_body(body, rename, meta)?;
    }
    Ok(())
}

fn predeclare_source(
    vm: &mut Vm,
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
                mangle_atom(vm, module, target)
            }
            other => {
                let global = mangle_atom(vm, id, atom);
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
        if !names.contains(&name) && graph.resolve_export(id, &name)?.is_some() {
            names.push(name);
        }
    }
    names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    Ok(names)
}

fn binding_atom(vm: &mut Vm, resolved: ResolvedBinding) -> Atom {
    let name = match resolved.binding {
        BindingName::Name(atom) => mangle_name(resolved.module, atom),
        BindingName::Namespace => ns_name(resolved.module),
    };
    vm.atoms.intern(&name)
}

fn getter_for(vm: &mut Vm, cache: &mut FxHashMap<Atom, Value>, ident: Atom) -> Res<Value> {
    if let Some(value) = cache.get(&ident).copied() {
        return Ok(value);
    }
    let text = vm
        .atoms
        .resolve(ident)
        .ok_or_else(|| internal("unresolved export atom"))?
        .to_owned();
    let source = format!("(function(){{return {text};}})");
    let chunk = {
        let program = parse_script(&source, &mut vm.atoms, true)?;
        let heap = &mut vm.heap;
        let atoms = &mut vm.atoms;
        crate::compiler::compile_script(&program, heap, atoms, &mut vm.chunks, true)?
    };
    let value = vm.execute_chunk(chunk, Value::UNDEFINED, &[], &mut crate::DefaultHost)?;
    vm.heap.keep_alive_until_job_end(value);
    cache.insert(ident, value);
    Ok(value)
}

fn build_namespace(
    vm: &mut Vm,
    graph: &ModuleGraph,
    id: ModuleId,
    names: &[String],
    cache: &mut FxHashMap<Atom, Value>,
) -> Res<Value> {
    crate::builtins::with_roots(vm, |vm| build_namespace_inner(vm, graph, id, names, cache))
}

fn build_namespace_inner(
    vm: &mut Vm,
    graph: &ModuleGraph,
    id: ModuleId,
    names: &[String],
    cache: &mut FxHashMap<Atom, Value>,
) -> Res<Value> {
    let mut dict = DictObject::new();
    let accessor = PropertyFlags::ACCESSOR.union(PropertyFlags::ENUMERABLE);
    for name in names {
        let resolved = graph
            .resolve_export(id, name)?
            .ok_or_else(|| internal("unresolved export"))?;
        let ident = binding_atom(vm, resolved);
        let getter = getter_for(vm, cache, ident)?;
        let atom = vm.atoms.intern(name);
        dict.insert(atom, accessor, getter, Value::UNDEFINED);
    }
    let tag = Value::from_string(vm.heap.strings.intern_latin1(b"Module"));
    vm.root_temp(tag);
    let tag_atom = Atom::from_symbol(TO_STRING_TAG);
    dict.insert(tag_atom, PropertyFlags::NONE, tag, Value::UNDEFINED);
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.shape = ShapeId::DICT;
    header.proto = None;
    header.aux = vm.heap.alloc_dict(dict).raw();
    let object = vm.rooted_alloc_object(SlabClass::Class0, header);
    let value = Value::from_object(object);
    vm.root_temp(value);
    Ok(value)
}

type Prepared = FxHashMap<(String, Option<String>), ModuleKind>;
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
        let (info, kind) = prepare_module(self.1, self.2, mod_type, source)?;
        self.3
            .insert((url.to_owned(), mod_type.map(str::to_owned)), kind);
        Ok(info)
    }
}

struct EvalHooks<'a>(Loader<'a>, &'a [String]);

impl HostHooks<Vm> for EvalHooks<'_> {
    fn host_call(&mut self, vm: &mut Vm, h: HostHandle, _: Value, args: &[Value]) -> Res<Value> {
        let Some(referrer) = self.1.get(h.raw() as usize) else {
            return Err(err(ErrorKind::TypeError, "unknown module host hook"));
        };
        let spec = args.first().copied().unwrap_or(Value::UNDEFINED);
        let value = crate::vm::ops::to_string_value(vm, spec)?;
        let Some(id) = value.as_string() else {
            return Err(err(ErrorKind::TypeError, "specifier must be a string"));
        };
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let resolved = self.0.resolve_specifier(&text, Some(referrer), None)?;
        Ok(sval(vm, &resolved))
    }
}

struct EvalHost<'a>(&'a mut Vm, EvalHooks<'a>, &'a Modules);

impl ModuleHost for EvalHost<'_> {
    fn execute(&mut self, _graph: &ModuleGraph, module: ModuleId) -> Res<()> {
        let kind = *self
            .2
            .get(&module)
            .ok_or_else(|| internal("missing module"))?;
        match kind {
            ModuleKind::Source(chunk) => {
                self.0
                    .execute_chunk(chunk, Value::UNDEFINED, &[], &mut self.1)?;
                Ok(())
            }
            ModuleKind::Json(_) | ModuleKind::Text(_) => Ok(()),
        }
    }
    fn execute_async(&mut self, graph: &ModuleGraph, module: ModuleId) {
        let _ = self.execute(graph, module);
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
        let (_, namespace) = self.evaluate_entry(realm, loader, entry_url, None)?;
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
        let spec = crate::vm::ops::to_string_value(&mut realm.vm, specifier)?;
        let spec_id = spec
            .as_string()
            .ok_or_else(|| err(ErrorKind::TypeError, "specifier must be a string"))?;
        let text = realm.vm.heap.strings.to_rust_string_lossy(spec_id);
        let mod_type = module_options_type(&mut realm.vm, options)?;
        let url = loader.resolve_specifier(&text, referrer_url, mod_type.as_deref())?;
        let (_, namespace) = self.evaluate_entry(realm, loader, &url, mod_type.as_deref())?;
        fulfilled_promise(&mut realm.vm, namespace)
    }

    fn evaluate_entry(
        &mut self,
        realm: &mut Realm,
        loader: &mut dyn ModuleSourceLoader,
        url: &str,
        mod_type: Option<&str>,
    ) -> Res<(ModuleId, Value)> {
        let vm = &mut realm.vm;
        let id = match self.graph.lookup_module(url, mod_type) {
            Some(id) => id,
            None => {
                let source = loader.load_source(url, mod_type)?;
                let (info, kind) = prepare_module(vm, realm.intrinsics, mod_type, source)?;
                let id = self.graph.add_module(url, mod_type, info);
                self.prepared
                    .insert((url.to_owned(), mod_type.map(str::to_owned)), kind);
                id
            }
        };
        let mut gl = GraphLoader(loader, vm, realm.intrinsics, &mut self.prepared);
        self.graph.prefetch(id, &mut gl)?;
        self.graph.link(id)?;
        self.process_reachable(vm, id)?;
        let hooks = EvalHooks(loader, self.host_entries.as_slice());
        let mut host = EvalHost(vm, hooks, &self.modules);
        self.graph.evaluate(id, &mut host)?;
        let namespace = self
            .namespaces
            .get(&id)
            .copied()
            .ok_or_else(|| internal("missing entry namespace"))?;
        Ok((id, namespace))
    }

    fn process_reachable(&mut self, vm: &mut Vm, entry: ModuleId) -> Res<()> {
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
            let kind = self
                .prepared
                .remove(&key)
                .ok_or_else(|| internal("missing prepared module"))?;
            match kind {
                ModuleKind::Source(chunk) => {
                    let meta = self.build_import_meta(vm, id, &key.0)?;
                    let rename = predeclare_source(vm, &self.graph, id, chunk)?;
                    rewrite_chunks(vm, chunk, &rename, meta)?;
                }
                ModuleKind::Json(value) | ModuleKind::Text(value) => {
                    let global = mangle_atom(vm, id, default_atom);
                    vm.declare_global(global, value, true);
                }
            }
            self.modules.insert(id, kind);
        }
        self.build_namespaces(vm, &new_ids)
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

    fn build_namespaces(&mut self, vm: &mut Vm, ids: &[ModuleId]) -> Res<()> {
        for &id in ids {
            let names = collect_export_names(&self.graph, id)?;
            let value = build_namespace(vm, &self.graph, id, &names, &mut self.getters)?;
            vm.heap.keep_alive_until_job_end(value);
            self.namespaces.insert(id, value);
        }
        for &id in ids {
            let value = self.namespaces[&id];
            let global = ns_atom(vm, id);
            vm.declare_global(global, value, true);
        }
        for &id in ids {
            let record = self.graph.record(id);
            for (&local, resolved) in &record.live_bindings {
                if resolved.binding != BindingName::Namespace {
                    continue;
                }
                let value = self.namespaces[&resolved.module];
                let global = mangle_atom(vm, id, local);
                vm.declare_global(global, value, true);
            }
        }
        Ok(())
    }

    fn build_import_meta(&mut self, vm: &mut Vm, id: ModuleId, url: &str) -> Res<Atom> {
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
        let global = vm.atoms.intern(&format!("$ksi${}", id.0));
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
    let Some(id) = text.as_string() else {
        return Err(err(ErrorKind::TypeError, "module type must be a string"));
    };
    Ok(Some(vm.heap.strings.to_rust_string_lossy(id)))
}

fn fulfilled_promise(vm: &mut Vm, result: Value) -> Res<Value> {
    let mut header = ObjHeader::new(ObjectKind::Promise);
    header.proto = vm.intrinsics.object_proto;
    let object = vm.rooted_alloc_object(SlabClass::Class0, header);
    let data = PromiseData {
        state: PromiseState::Fulfilled,
        result,
        reactions: Vec::new(),
    };
    let raw = vm.heap.promises.alloc_raw(data);
    let mut header = vm.heap.header(object);
    header.payload = u64::from(raw);
    vm.heap.set_header(object, &header);
    let value = Value::from_object(object);
    vm.heap.keep_alive_until_job_end(value);
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::ops::to_string_value;
    use crate::vm::own_enumerable_keys;

    #[derive(Default)]
    struct MemoryLoader {
        files: FxHashMap<(String, Option<String>), ModuleSource>,
    }

    impl MemoryLoader {
        fn add(&mut self, url: &str, mt: Option<&str>, source: ModuleSource) {
            self.files
                .insert((url.to_owned(), mt.map(str::to_owned)), source);
        }
        fn source(&mut self, url: &str, text: &str) {
            let source = ModuleSource::Source(text.to_owned());
            self.add(url, None, source);
        }
        fn json(&mut self, url: &str, text: &str) {
            self.add(url, Some("json"), ModuleSource::Json(text.to_owned()));
        }
        fn text(&mut self, url: &str, text: &str) {
            self.add(url, Some("text"), ModuleSource::Text(text.to_owned()));
        }
    }

    impl ModuleSourceLoader for MemoryLoader {
        fn resolve_specifier(
            &mut self,
            spec: &str,
            refer: Option<&str>,
            _mt: Option<&str>,
        ) -> Res<String> {
            let Some(rest) = spec.strip_prefix("./") else {
                return Ok(spec.to_owned());
            };
            let Some((dir, _)) = refer.and_then(|url| url.rsplit_once('/')) else {
                return Ok(rest.to_owned());
            };
            Ok(format!("{dir}/{rest}"))
        }
        fn load_source(&mut self, url: &str, mt: Option<&str>) -> Res<ModuleSource> {
            let key = (url.to_owned(), mt.map(str::to_owned));
            let source = self.files.get(&key).cloned();
            source.ok_or_else(|| err(ErrorKind::SyntaxError, url))
        }
    }

    fn realm() -> Realm {
        Realm::new().expect("realm")
    }
    fn load(rt: &mut ModuleRuntime, r: &mut Realm, l: &mut MemoryLoader, u: &str) -> Value {
        rt.load_and_evaluate(r, l, u).expect("load")
    }
    fn get_atom(vm: &mut Vm, object: Value, atom: Atom) -> Value {
        let mut host = crate::DefaultHost;
        get_property(vm, &mut host, object, atom).expect("get")
    }
    fn get(vm: &mut Vm, object: Value, name: &str) -> Value {
        let atom = vm.atoms.intern(name);
        get_atom(vm, object, atom)
    }
    fn set_strict(vm: &mut Vm, object: Value, name: &str, value: Value) -> Res<bool> {
        let atom = vm.atoms.intern(name);
        let mut host = crate::DefaultHost;
        set_property(vm, &mut host, object, atom, value, true)
    }
    fn keys(vm: &mut Vm, object: Value) -> Vec<String> {
        let mut host = crate::DefaultHost;
        let list = own_enumerable_keys(vm, &mut host, object).expect("keys");
        let ids: Vec<_> = list.iter().filter_map(|v| v.as_string()).collect();
        let strings = &vm.heap.strings;
        ids.into_iter()
            .map(|id| strings.to_rust_string_lossy(id))
            .collect()
    }
    fn as_text(vm: &mut Vm, value: Value) -> String {
        let text = to_string_value(vm, value).expect("string");
        let id = text.as_string().expect("string value");
        vm.heap.strings.to_rust_string_lossy(id)
    }
    fn call(vm: &mut Vm, function: Value, args: &[Value]) -> Value {
        let mut host = crate::DefaultHost;
        let out = vm.call_value(function, Value::UNDEFINED, args, &mut host);
        out.expect("call")
    }

    #[test]
    fn cyclic_live_bindings_and_tdz() {
        let mut l = MemoryLoader::default();
        let a_src = "import{b}from'./b';export let a=1;export function bump(){a+=1;}\
            export function sum(){return a+b;}";
        let b_src = "import{a}from'./a';export let b=2;export function total(){return a+b;}";
        let x = "import{b}from'./y';export const a=1;export const s=b;";
        let y = "import{a}from'./x';export const b=a+1;";
        l.source("a", a_src);
        l.source("b", b_src);
        l.source("x", x);
        l.source("y", y);
        let (mut r, mut rt) = (realm(), ModuleRuntime::new());
        let a = load(&mut rt, &mut r, &mut l, "a");
        let b_id = rt.module_id("b", None).expect("b id");
        let b = rt.namespace(b_id).expect("b ns");
        assert_eq!(get(&mut r.vm, a, "a").as_i32(), Some(1));
        assert_eq!(get(&mut r.vm, b, "b").as_i32(), Some(2));
        let bump = get(&mut r.vm, a, "bump");
        call(&mut r.vm, bump, &[]);
        assert_eq!(get(&mut r.vm, a, "a").as_i32(), Some(2));
        let total = get(&mut r.vm, b, "total");
        assert_eq!(call(&mut r.vm, total, &[]).as_i32(), Some(4));
        let sum = get(&mut r.vm, a, "sum");
        assert_eq!(call(&mut r.vm, sum, &[]).as_i32(), Some(4));
        let error = rt.load_and_evaluate(&mut r, &mut l, "x").expect_err("tdz");
        assert_eq!(error.kind, ErrorKind::ReferenceError);
        assert_eq!(crate::eval_fresh("1 + 1").expect("control"), "2");
    }

    #[test]
    fn star_reexports_and_namespace_metadata() {
        let mut l = MemoryLoader::default();
        let leaf_src = "export const b=2;export const a=1;export default 9;";
        let star_src = "export*from'./leaf';export const c=3;";
        l.source("leaf", leaf_src);
        l.source("star", star_src);
        let (mut r, mut rt) = (realm(), ModuleRuntime::new());
        let star = load(&mut rt, &mut r, &mut l, "star");
        assert_eq!(keys(&mut r.vm, star), vec!["a", "b", "c"]);
        let object = star.as_object().expect("object");
        assert!(r.vm.heap.header(object).proto.is_none());
        let tag_atom = Atom::from_symbol(TO_STRING_TAG);
        let tag = get_atom(&mut r.vm, star, tag_atom);
        assert_eq!(as_text(&mut r.vm, tag), "Module");
        let error = set_strict(&mut r.vm, star, "a", Value::from_i32(7));
        assert_eq!(error.expect_err("immutable").kind, ErrorKind::TypeError);
        let leaf_id = rt.module_id("leaf", None).expect("leaf id");
        let leaf = rt.namespace(leaf_id).expect("leaf ns");
        assert_eq!(keys(&mut r.vm, leaf), vec!["a", "b", "default"]);
        assert_eq!(get(&mut r.vm, leaf, "default").as_i32(), Some(9));
    }

    #[test]
    fn json_text_and_dual_url_modules() {
        let mut l = MemoryLoader::default();
        l.json("d.json", "{\"n\":7}");
        l.text("n.txt", "hello");
        l.source("dual", "export const kind='js';");
        l.json("dual", "{\"kind\":\"json\"}");
        let main_src = "import data from'./d.json'with{type:'json'};\
            import note from'./n.txt'with{type:'text'};\
            import{kind as jsKind}from'./dual';import dual from'./dual'with{type:'json'};\
            export{data,note,jsKind,dual};";
        l.source("main", main_src);
        let (mut r, mut rt) = (realm(), ModuleRuntime::new());
        let main = load(&mut rt, &mut r, &mut l, "main");
        let data = get(&mut r.vm, main, "data");
        assert_eq!(get(&mut r.vm, data, "n").as_i32(), Some(7));
        let note = get(&mut r.vm, main, "note");
        assert_eq!(as_text(&mut r.vm, note), "hello");
        let js_kind = get(&mut r.vm, main, "jsKind");
        assert_eq!(as_text(&mut r.vm, js_kind), "js");
        let dual = get(&mut r.vm, main, "dual");
        let kind = get(&mut r.vm, dual, "kind");
        assert_eq!(as_text(&mut r.vm, kind), "json");
        let js_id = rt.module_id("dual", None).expect("js dual");
        let json_id = rt.module_id("dual", Some("json")).expect("json dual");
        assert_ne!(js_id, json_id);
    }

    #[test]
    fn import_meta_and_dynamic_import() {
        let mut l = MemoryLoader::default();
        let src = "export const url=import.meta.url;\
            export const resolved=import.meta.resolve('./other.js');";
        l.source("meta/main.js", src);
        l.source("dyn/entry.js", "export const value=10;");
        let (mut r, mut rt) = (realm(), ModuleRuntime::new());
        let ns = load(&mut rt, &mut r, &mut l, "meta/main.js");
        let url = get(&mut r.vm, ns, "url");
        assert_eq!(as_text(&mut r.vm, url), "meta/main.js");
        let resolved = get(&mut r.vm, ns, "resolved");
        assert_eq!(as_text(&mut r.vm, resolved), "meta/other.js");
        let spec = sval(&mut r.vm, "./entry.js");
        let referrer = Some("dyn/main.js");
        let promise = rt
            .dynamic_import(&mut r, &mut l, referrer, spec, Value::UNDEFINED)
            .expect("dynamic");
        let object = promise.as_object().expect("promise object");
        let header = r.vm.heap.header(object);
        assert_eq!(header.kind, ObjectKind::Promise);
        let raw = header.payload as u32;
        let data = r.vm.heap.promises.get_raw(raw).expect("data");
        assert_eq!(data.state, PromiseState::Fulfilled);
        let result = data.result;
        assert_eq!(get(&mut r.vm, result, "value").as_i32(), Some(10));
    }
}
