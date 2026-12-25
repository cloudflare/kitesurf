// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Module source compilation and bytecode rewriting for live bindings.

use crate::atom::Atom;
use crate::compiler::bytecode::{
    ChunkBody, ChunkStorage, ExtOp, Opcode, decode_a, decode_bx, decode_op, encode_abc, encode_abx,
    source_text_from_str,
};
use crate::compiler::{compile_linked_module, compile_linked_module_in_vm, instruction_words};
use crate::error::{ErrorKind, JsError, Span};
use crate::module::graph::{BindingName, ModuleGraph, ModuleId, ModuleStaticInfo, extract_module_info};
use crate::module::namespace::mangle_atom;
use crate::parser::ast::{ExportDecl, ImportSpecifier, ModuleItem, Program, StmtKind, VarKind};
use crate::parser::parse_module_with_lazy;
use crate::value::{ChunkId, Value};
use crate::vm::{Vm, decode_extop};
use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::RefCell;
use std::sync::Arc;

type Res<T> = Result<T, JsError>;

#[derive(Clone)]
pub(crate) struct ImmutableBinding {
    pub(crate) atom: Atom,
    pub(crate) init_span: Option<Span>,
}

/// The chunks of one source module: `link` declares its bindings and functions.
#[derive(Clone, Copy)]
pub(crate) struct SourceChunks {
    pub(crate) link: ChunkId,
    pub(crate) body: ChunkId,
}

fn internal(message: &str) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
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

pub(crate) fn collect_immutable(program: &Program) -> Vec<ImmutableBinding> {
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

thread_local! {
    static PARSED: RefCell<FxHashMap<String, Vec<(Program, ModuleStaticInfo)>>> =
        RefCell::new(FxHashMap::default());
}
#[cfg(test)]
thread_local! {
    static PARSE_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
pub(crate) fn parse_count() -> usize {
    PARSE_COUNT.with(|count| count.get())
}
pub fn clear_parsed_modules() {
    PARSED.with(|cache| cache.borrow_mut().clear());
}
fn parse_module_source(vm: &mut Vm, source: &str) -> Res<Program> {
    let min = if !vm.lazy_enabled || vm.installing_builtins {
        0
    } else if vm.lazy_policy.force {
        1
    } else {
        vm.lazy_policy.min_bytes
    };
    let program = parse_module_with_lazy(source, &mut vm.atoms, vm.proposals, min)?;
    #[cfg(test)]
    PARSE_COUNT.with(|count| count.set(count.get() + 1));
    Ok(program)
}
pub type ParsedModuleImport = (Vec<(String, Option<String>)>, Program, ModuleStaticInfo);

pub fn parse_module_for_import(vm: &mut Vm, source: &str) -> Result<ParsedModuleImport, JsError> {
    let program = parse_module_source(vm, source)?;
    let info = extract_module_info(&program, &mut vm.atoms)?;
    let requests = info
        .requests
        .iter()
        .map(|request| (request.specifier.clone(), request.mod_type.clone()))
        .collect();
    vm.extend_atom_pin();
    Ok((requests, program, info))
}
pub fn cache_parsed_module(source: &str, program: Program, info: ModuleStaticInfo) {
    PARSED.with(|cache| {
        cache
            .borrow_mut()
            .entry(source.to_owned())
            .or_default()
            .push((program, info));
    });
}
pub(crate) fn compile_source(
    vm: &mut Vm,
    source: &str,
) -> Res<(ModuleStaticInfo, SourceChunks, Vec<ImmutableBinding>)> {
    let first = vm.chunks.mark();
    let cached = PARSED.with(|cache| cache.borrow_mut().get_mut(source).and_then(Vec::pop));
    let (program, info) = match cached {
        Some(pair) => pair,
        None => {
            let program = parse_module_source(vm, source)?;
            let info = extract_module_info(&program, &mut vm.atoms)?;
            (program, info)
        }
    };
    let immutable = collect_immutable(&program);
    let lazy = vm.lazy_enabled && !vm.installing_builtins;
    let (link, body) = if lazy {
        let text = source_text_from_str(source);
        crate::compiler::lazy_store::with_vm_store(vm, |vm, store| {
            store.proposals = vm.proposals;
            let script = store.reserve_script(source.len());
            store.set_script_source(script, Arc::clone(&text));
            let result = compile_linked_module_in_vm(
                &program,
                &mut vm.heap,
                &mut vm.atoms,
                &mut vm.chunks,
                &mut *store,
                script,
            );
            if result.is_ok() {
                vm.chunks.add_source(first, &text);
            }
            store.drop_empty_script(script);
            result
        })?
    } else {
        compile_linked_module(&program, &mut vm.heap, &mut vm.atoms, &mut vm.chunks)?
    };
    drop(program);
    if !lazy {
        vm.attach_source(first, source);
    }
    // The graph refers to both for as long as it lives, and modules that are linked later need
    // the names that are in them.
    vm.chunks.hold(link);
    vm.chunks.hold(body);
    Ok((info, SourceChunks { link, body }, immutable))
}

fn collect_root_bindings(vm: &mut Vm, chunk: ChunkId) -> Res<Vec<(Atom, bool)>> {
    let body = vm.chunk_body(chunk)?;
    let (mut out, mut seen, mut pc) = (Vec::new(), FxHashSet::default(), 0);
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) != Opcode::Ext {
            pc += instruction_words(word);
            continue;
        }
        let op = decode_extop(decode_a(word));
        if matches!(op, Some(ExtOp::DeclareGlobalVar | ExtOp::DeclareGlobalLex)) {
            let payload = body.code.get(pc + 1).copied().unwrap_or_default();
            let atom = *body
                .atoms()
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
                let index = remap_atom(body.atoms_mut(), decode_bx(word), rename)?;
                body.code[pc] = encode_abx(Opcode::GetGlobalIc, decode_a(word), index);
            }
            pc += instruction_words(word);
            continue;
        }
        let header = word;
        let payload = body.code[pc + 1];
        match decode_extop(decode_a(header)) {
            Some(ExtOp::SetGlobalIc) => {
                let atom_index = (payload & 0xFFFF) as u16;
                let old = *body
                    .atoms()
                    .get(atom_index as usize)
                    .ok_or_else(|| internal("module atom index"))?;
                let immutable_hit = immutable.iter().find(|entry| entry.atom == old);
                let is_init = immutable_hit
                    .and_then(|entry| entry.init_span)
                    .is_some_and(|init| body.span_at(pc) == Some(init));
                if immutable_hit.is_some() && !is_init && body.max_regs <= 254 {
                    let base = match scratch {
                        Some(base) => base,
                        None => {
                            let base = body.max_regs as u8;
                            body.max_regs += 2;
                            let index = push_atom(body.atoms_mut(), throw_helper)?;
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
                let index = remap_atom(body.atoms_mut(), atom_index, rename)?;
                body.code[pc + 1] = (payload & 0xFFFF_0000) | u32::from(index);
            }
            Some(ExtOp::DeclareGlobalVar | ExtOp::DeclareGlobalLex) | Some(ExtOp::TypeOfGlobal) => {
                let index = remap_atom(body.atoms_mut(), (payload & 0xFFFF) as u16, rename)?;
                body.code[pc + 1] = (payload & 0xFFFF_0000) | u32::from(index);
            }
            Some(ExtOp::GetImportMeta) => {
                let dst = decode_bx(header) as u8;
                let index = push_atom(body.atoms_mut(), meta)?;
                body.code[pc] = encode_abx(Opcode::GetGlobalIc, dst, index);
                body.code[pc + 1] = encode_abx(Opcode::Mov, 0, 0);
            }
            _ => {}
        }
        pc += 2;
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct ModuleRewrite {
    pub(crate) rename: FxHashMap<Atom, Atom>,
    pub(crate) meta: Atom,
    pub(crate) immutable: Vec<ImmutableBinding>,
    pub(crate) throw_helper: Atom,
}
fn rewrite_tree(vm: &mut Vm, roots: &[ChunkId], rewrite: &ModuleRewrite) -> Res<()> {
    let (mut stack, mut seen) = (roots.to_vec(), FxHashSet::default());
    while let Some(chunk) = stack.pop() {
        if !seen.insert(chunk) {
            continue;
        }
        let lazy = matches!(
            vm.chunks.get(chunk).map(|entry| &entry.storage),
            Some(ChunkStorage::Lazy(_))
        );
        if lazy {
            vm.module_rewrites.insert(chunk, rewrite.clone());
            continue;
        }
        vm.load_chunk(chunk)?;
        let body = vm
            .chunks
            .get_mut(chunk)
            .and_then(|entry| entry.as_resident_mut())
            .ok_or_else(|| internal("module chunk not resident"))?;
        stack.extend(body.child_chunks().iter().copied());
        rewrite_body(
            body,
            &rewrite.rename,
            rewrite.meta,
            &rewrite.immutable,
            rewrite.throw_helper,
        )?;
    }
    Ok(())
}
pub(crate) fn rewrite_chunks(
    vm: &mut Vm,
    source: SourceChunks,
    rename: &FxHashMap<Atom, Atom>,
    meta: Atom,
    immutable: &[ImmutableBinding],
    throw_helper: Atom,
) -> Res<()> {
    let rewrite = ModuleRewrite {
        rename: rename.clone(),
        meta,
        immutable: immutable.to_vec(),
        throw_helper,
    };
    rewrite_tree(vm, &[source.link, source.body], &rewrite)
}
pub(crate) fn rewrite_lazy_module_chunk(vm: &mut Vm, root: ChunkId) -> Res<()> {
    let Some(rewrite) = vm.module_rewrites.remove(&root) else {
        return Ok(());
    };
    rewrite_tree(vm, &[root], &rewrite)
}

pub(crate) fn predeclare_source(
    vm: &mut Vm,
    seed: u32,
    graph: &ModuleGraph,
    id: ModuleId,
    chunk: ChunkId,
) -> Res<FxHashMap<Atom, Atom>> {
    let bindings = collect_root_bindings(vm, chunk)?;
    let mut rename = FxHashMap::default();
    for (atom, is_var) in bindings {
        let (entry, module_target) = {
            let record = graph.record(id);
            let entry = record.live_bindings.get(&atom).copied();
            let target = entry.map(|resolved| resolved.module);
            (entry, target)
        };
        let binding = entry.map(|resolved| resolved.binding);
        let replacement = match (binding, module_target) {
            (Some(BindingName::Name(target)), Some(module)) => {
                mangle_atom(vm, seed, module, target)
            }
            _ => {
                let global = mangle_atom(vm, seed, id, atom);
                let defined = is_var && binding.is_none();
                vm.declare_global(global, Value::UNDEFINED, defined);
                global
            }
        };
        rename.insert(atom, replacement);
    }
    Ok(rename)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::bytecode::BinaryConstOp;

    #[test]
    fn module_linker_skips_constant_payloads_that_look_like_headers() {
        let mut vm = Vm::new();
        let name = vm.intern("binding");
        let alias = vm.intern("alias");
        let mut body = ChunkBody {
            consts: vec![Value::TRUE; Opcode::Ext as usize + 1],
            cold: ChunkBody::pack_cold(
                vec![name],
                Box::default(),
                Vec::new(),
                Box::default(),
                Box::default(),
                0,
            ),
            ..ChunkBody::default()
        };
        let add = encode_abc(Opcode::BinaryConst, 0, 0, BinaryConstOp::Add as u8);
        let declare = encode_abx(Opcode::Ext, ExtOp::DeclareGlobalVar as u8, 0);
        let read = encode_abx(Opcode::GetGlobalIc, 0, 0);
        let index = Opcode::Ext as u32;
        body.code = vec![add, index, declare, 0, add, index, read].into_boxed_slice();
        let id = vm.chunks.push(body.clone());
        let roots = collect_root_bindings(&mut vm, id).expect("bindings");
        assert_eq!(roots, vec![(name, true)]);

        let mut rename = FxHashMap::default();
        rename.insert(name, alias);
        rewrite_body(&mut body, &rename, alias, &[], alias).expect("rewrite");
        assert_eq!(body.atoms()[body.code[3] as usize], alias);
        assert_eq!(body.atoms()[decode_bx(body.code[6]) as usize], alias);
    }
}
