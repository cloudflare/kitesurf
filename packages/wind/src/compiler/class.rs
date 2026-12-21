// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Class declaration and expression codegen using `CreateClass` and property ops.

#[path = "class_fields.rs"]
mod class_fields;

#[path = "class_fields_patch.rs"]
mod class_fields_patch;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::unwrap_paren;
use crate::compiler::scope::{
    BindingKind, Resolved, analyze_lexicals, collect_block_lexicals, collect_function_vars,
};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::value::{ChunkId, Value};

use class_fields::{FieldKey, InstanceField, PrivateMethodInit, StaticEntry};

const PRIVATE_SYMBOL_BIT: u32 = 0x4000_0000;

pub(super) fn private_atom(atom: Atom) -> Atom {
    Atom::from_symbol(crate::value::SymbolId(atom.0 | PRIVATE_SYMBOL_BIT))
}

impl<'a> Compiler<'a> {
    pub(crate) fn compile_class_into(
        &mut self,
        class_id: ClassId,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        self.compile_named_class_into(class_id, dst, None, span)
    }

    // NamedEvaluation names an anonymous class before its static elements run, so a static
    // `name` member still overrides `fn_name` and static initializers already observe it.
    pub(crate) fn compile_named_class_into(
        &mut self,
        class_id: ClassId,
        dst: u8,
        fn_name: Option<Atom>,
        span: Span,
    ) -> Result<(), JsError> {
        let parent = self.cur;
        let arena = self.arena;
        let node = &arena.classes[class_id.0 as usize];
        let (heritage, elems, class_name) = (node.heritage, node.elems, node.name);
        let derived = !heritage.is_none();
        let mark = self.temp_mark();
        let mut computed_keys: Vec<Option<Atom>> = Vec::new();
        let mut ctor_func: Option<FnId> = None;
        let mut instance_fields: Vec<InstanceField> = Vec::new();
        let mut instance_private_methods: Vec<PrivateMethodInit> = Vec::new();
        let mut static_entries: Vec<StaticEntry> = Vec::new();
        computed_keys.reserve(arena.class_elems(elems).len());
        for (idx, elem) in arena.class_elems(elems).iter().enumerate() {
            let computed = match elem {
                ClassElementAst::Method {
                    key: PropKey::Computed(_),
                    ..
                }
                | ClassElementAst::Field {
                    key: PropKey::Computed(_),
                    ..
                } => {
                    let atom = self.intern_hidden(class_id, "k", idx);
                    let (reg, wide) = self.alloc_local_slot(span)?;
                    self.bind_local_slot(atom, BindingKind::Var, reg, wide, 0, false, false)?;
                    Some(atom)
                }
                _ => None,
            };
            computed_keys.push(computed);
            match elem {
                ClassElementAst::Method {
                    kind: MethodKind::Constructor,
                    is_static: false,
                    func,
                    ..
                } => {
                    ctor_func = Some(*func);
                }
                ClassElementAst::Method {
                    key: PropKey::Private(atom),
                    kind: MethodKind::Method,
                    is_static: false,
                    func,
                } => {
                    let binding = self.intern_hidden(class_id, "pm", idx);
                    let (reg, wide) = self.alloc_local_slot(span)?;
                    match wide {
                        Some(slot) => {
                            let mark = self.temp_mark();
                            let tmp = self.alloc_temp(span)?;
                            self.emit_undefined(tmp, span);
                            self.emit_set_wide_local(tmp, slot, span);
                            self.free_temps(mark);
                        }
                        None => self.emit_undefined(reg, span),
                    }
                    self.bind_local_slot(binding, BindingKind::Var, reg, wide, 0, false, false)?;
                    let name_text = format!("#{}", self.atoms.resolve(*atom).unwrap_or(""));
                    let name = self.atoms.intern(&name_text);
                    let length = self.function_length(self.arena.functions[func.0 as usize].params);
                    instance_private_methods.push(PrivateMethodInit {
                        key: *atom,
                        binding,
                        name,
                        length,
                    });
                }
                ClassElementAst::Field {
                    key,
                    value,
                    is_static,
                    ..
                } => {
                    let field_key = computed
                        .map(FieldKey::Computed)
                        .unwrap_or(FieldKey::Literal(*key));
                    if *is_static {
                        static_entries.push(StaticEntry::Field {
                            key: field_key,
                            value: *value,
                        });
                    } else {
                        instance_fields.push(InstanceField {
                            key: field_key,
                            value: *value,
                        });
                    }
                }
                ClassElementAst::StaticBlock {
                    body,
                    span: block_span,
                } => {
                    static_entries.push(StaticEntry::Block {
                        body: *body,
                        span: *block_span,
                    });
                }
                _ => {}
            }
        }
        let mut heritage_reg = 0xFFFFu16;
        if derived {
            let reg = self.alloc_temp(span)?;
            self.compile_expr_to(heritage, reg)?;
            heritage_reg = u16::from(reg);
        }
        let start_reg = self.ctx().locals_next as u8;
        let _name_scope = self.push_scope_frame(start_reg);
        let mut class_name_reg = None;
        if let Some(atom) = class_name {
            let (reg, wide) = self.alloc_local_slot(span)?;
            self.bind_local_slot(atom, BindingKind::Const, reg, wide, 0, false, false)?;
            class_name_reg = Some((reg, wide));
        }
        let result = (|| {
            let hidden_fields = if instance_fields.is_empty() && instance_private_methods.is_empty()
            {
                None
            } else {
                let atom = self.atoms.intern(&format!("\u{0}ks_fields_{}", class_id.0));
                Some(private_atom(atom))
            };
            let field_chunk = if hidden_fields.is_some() {
                Some(self.compile_instance_fields_chunk(
                    parent,
                    &instance_fields,
                    &instance_private_methods,
                    span,
                )?)
            } else {
                None
            };
            let ctor_length = match ctor_func {
                Some(id) => self.function_length(self.arena.functions[id.0 as usize].params),
                None => 0,
            };
            let ctor_chunk =
                self.compile_constructor_chunk(parent, ctor_func, derived, hidden_fields, span)?;
            let ctor_idx = self.push_child_chunk(ctor_chunk)?;
            let payload = ctor_idx as u32 | ((heritage_reg as u32) << 16);
            self.emit_ext(ExtOp::CreateClass, dst as u16, payload, span);
            if let Some((reg, wide)) = class_name_reg {
                match wide {
                    Some(slot) => self.emit_set_wide_local(dst, slot, span),
                    None => self.emit_mov(reg, dst, span),
                }
            }
            let proto_reg = self.alloc_temp(span)?;
            self.emit_class_prototype(proto_reg, dst, span)?;
            let is_module_root =
                self.funcs.len() == 1 && self.atoms.resolve(self.funcs[0].name) == Some("module");
            let named = class_name.or(fn_name);
            let metadata_name = if named.is_some() || !is_module_root {
                let atom = named.unwrap_or_else(|| self.atoms.intern(""));
                Some(atom)
            } else {
                None
            };
            self.apply_class_metadata(dst, metadata_name, ctor_length, proto_reg, span)?;
            if let (Some(chunk), Some(hidden)) = (field_chunk, hidden_fields) {
                let child_idx = self.push_child_chunk(chunk)?;
                let closure = self.alloc_temp(span)?;
                self.emit_ext(ExtOp::NewClosure, closure as u16, child_idx as u32, span);
                self.emit_ext(ExtOp::SetHomeObject, closure as u16, proto_reg as u32, span);
                let atom_idx = self.chunk_atom_idx(hidden)?;
                let payload =
                    proto_reg as u32 | ((closure as u32) << 8) | ((atom_idx as u32) << 16);
                self.emit_ext(ExtOp::DefineDataProp, 0, payload, span);
            }
            self.emit_class_definition_ops(class_id, elems, &computed_keys, dst, proto_reg, span)?;
            self.emit_static_ops(&static_entries, dst, span)
        })();
        self.pop_scope_frame();
        self.free_temps(mark);
        result
    }

    fn emit_class_prototype(&mut self, proto: u8, class: u8, span: Span) -> Result<(), JsError> {
        let atom = self.atoms.intern("prototype");
        if let Some(slot) = self.ic_slot(atom) {
            self.emit_abc(Opcode::GetPropIc, proto, class, slot, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let key = self.alloc_temp(span)?;
        self.emit_atom_key_const(atom, key, span)?;
        self.emit_abc(Opcode::GetElem, proto, class, key, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_class_definition_ops(
        &mut self,
        class_id: ClassId,
        elems: Range,
        computed_keys: &[Option<Atom>],
        class: u8,
        proto: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        for (idx, elem) in arena.class_elems(elems).iter().enumerate() {
            if let Some(atom) = computed_keys.get(idx).copied().flatten() {
                let key_expr = match elem {
                    ClassElementAst::Method {
                        key: PropKey::Computed(expr),
                        ..
                    }
                    | ClassElementAst::Field {
                        key: PropKey::Computed(expr),
                        ..
                    } => *expr,
                    _ => ExprId::NONE,
                };
                if !key_expr.is_none() {
                    let mark = self.temp_mark();
                    let (reg, wide) = self.local_binding_slot(atom)?;
                    match wide {
                        Some(slot) => {
                            let tmp = self.alloc_temp(span)?;
                            self.compile_expr_to(key_expr, tmp)?;
                            self.emit_ext(
                                ExtOp::ToPropertyKey,
                                u16::from(tmp),
                                u32::from(tmp),
                                span,
                            );
                            self.emit_set_wide_local(tmp, slot, span);
                        }
                        None => {
                            self.compile_expr_to(key_expr, reg)?;
                            self.emit_ext(
                                ExtOp::ToPropertyKey,
                                u16::from(reg),
                                u32::from(reg),
                                span,
                            );
                        }
                    }
                    self.free_temps(mark);
                }
            }
            if let ClassElementAst::Method {
                key,
                kind,
                is_static,
                func,
            } = elem
            {
                if *kind == MethodKind::Constructor && !*is_static {
                    continue;
                }
                let (prop_key, kind, func, is_static) = (*key, *kind, *func, *is_static);
                let target = if is_static { class } else { proto };
                let field_key = computed_keys
                    .get(idx)
                    .copied()
                    .flatten()
                    .map(FieldKey::Computed)
                    .unwrap_or(FieldKey::Literal(prop_key));
                let mark = self.temp_mark();
                let value = self.alloc_temp(span)?;
                let child_id = self.compile_child_function(func, self.cur, ChunkFlags::METHOD)?;
                let needs_binding =
                    matches!((prop_key, kind), (PropKey::Private(_), MethodKind::Method))
                        && self.chunk_uses_private_env(child_id);
                let child_idx = self.push_child_chunk(child_id)?;
                let result = (|| {
                    self.emit_ext(ExtOp::NewClosure, value as u16, child_idx as u32, span);
                    self.emit_ext(ExtOp::SetHomeObject, value as u16, target as u32, span);
                    let (PropKey::Private(raw_atom), MethodKind::Method) = (prop_key, kind) else {
                        self.apply_method_metadata(field_key, kind, value, span)?;
                        return self.define_member_key(target, field_key, kind, value, span);
                    };
                    if needs_binding && !is_static {
                        let binding = self.intern_hidden(class_id, "pm", idx);
                        return self.store_name_reg(binding, value, span);
                    }
                    if needs_binding {
                        let bound = self.alloc_temp(span)?;
                        self.emit_bind_receiver(bound, value, class, span)?;
                        let params = self.arena.functions[func.0 as usize].params;
                        self.apply_length(bound, self.function_length(params), span)?;
                        self.apply_method_metadata(field_key, kind, bound, span)?;
                        return self.define_private_readonly_prop(class, raw_atom, bound, span);
                    }
                    self.apply_method_metadata(field_key, kind, value, span)?;
                    self.define_private_readonly_prop(target, raw_atom, value, span)
                })();
                self.free_temps(mark);
                result?;
            }
        }
        Ok(())
    }

    fn emit_static_ops(
        &mut self,
        entries: &[StaticEntry],
        class: u8,
        span: Span,
    ) -> Result<(), JsError> {
        for entry in entries {
            match *entry {
                StaticEntry::Field { key, value } => {
                    let mark = self.temp_mark();
                    let value_reg = self.alloc_temp(span)?;
                    if value.is_none() {
                        self.emit_undefined(value_reg, span);
                    } else {
                        let chunk = self.compile_expression_chunk(self.cur, value, span)?;
                        let child_idx = self.push_child_chunk(chunk)?;
                        let call_mark = self.temp_mark();
                        let base = self.alloc_temps(2, span)?;
                        self.emit_ext(ExtOp::NewClosure, base as u16, child_idx as u32, span);
                        self.emit_ext(ExtOp::SetHomeObject, base as u16, class as u32, span);
                        self.emit_mov(base + 1, class, span);
                        self.emit_abc(Opcode::Call, base, 0, 0, span);
                        self.emit_mov(value_reg, base, span);
                        self.free_temps(call_mark);
                    }
                    let result = self
                        .set_field_function_metadata(value, key, value_reg, span)
                        .and_then(|_| self.define_field_key(class, key, value_reg, span));
                    self.free_temps(mark);
                    result?;
                }
                StaticEntry::Block {
                    body,
                    span: block_span,
                } => {
                    let chunk = self.compile_static_block_chunk(self.cur, body, block_span)?;
                    let child_idx = self.push_child_chunk(chunk)?;
                    let mark = self.temp_mark();
                    let base = self.alloc_temps(2, span)?;
                    self.emit_ext(ExtOp::NewClosure, base as u16, child_idx as u32, span);
                    self.emit_ext(ExtOp::SetHomeObject, base as u16, class as u32, span);
                    self.emit_mov(base + 1, class, span);
                    self.emit_abc(Opcode::Call, base, 0, 0, span);
                    self.free_temps(mark);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn is_anonymous_function_definition(&self, expr: ExprId) -> bool {
        let id = unwrap_paren(self.arena, expr);
        match &self.arena.expr(id).kind {
            ExprKind::Arrow(_) => true,
            ExprKind::Function(func) => self.arena.functions[func.0 as usize].name.is_none(),
            ExprKind::Class(class) => {
                let node = &self.arena.classes[class.0 as usize];
                node.name.is_none()
                    && !self
                        .arena
                        .class_elems(node.elems)
                        .iter()
                        .any(|elem| match elem {
                            ClassElementAst::Method {
                                key,
                                is_static: true,
                                ..
                            }
                            | ClassElementAst::Field {
                                key,
                                is_static: true,
                                ..
                            } => match *key {
                                PropKey::Ident(atom) => self.atoms.resolve(atom) == Some("name"),
                                PropKey::String(id) => self.strings.to_lossy_string(id) == "name",
                                _ => false,
                            },
                            _ => false,
                        })
            }
            _ => false,
        }
    }

    fn begin_synthetic_function(&mut self, parent: usize, span: Span) -> Result<(), JsError> {
        self.push_func(Some(parent), true, false, Atom::INVALID);
        self.ctx_mut().source_span = span;
        self.ctx_mut().flags = ChunkFlags::STRICT;
        self.ctx_mut().class_init = true;
        let scope_idx = self.push_scope_frame(0);
        self.ctx_mut().func_scope = scope_idx;
        self.bind_local(self.atom_this, BindingKind::Param, 0, 0, false, false)
    }

    fn finish_synthetic(&mut self, span: Span) -> Result<ChunkId, JsError> {
        self.record_synthetic_eval_scope();
        let mark = self.temp_mark();
        let dst = self.alloc_temp(span)?;
        self.emit_undefined(dst, span);
        self.emit_abx(Opcode::Return, dst, 0, span);
        self.free_temps(mark);
        self.finalize_current()
    }

    fn record_synthetic_eval_scope(&mut self) {
        let cur = self.cur;
        let scope = self.funcs.get(cur).map(|f| f.func_scope).unwrap_or(0);
        let mut text = String::from("\u{1}ks-eval-scope|fn|0|");
        let mut first = true;
        let frame = self.funcs.get(cur).and_then(|f| f.scopes.get(scope));
        for binding in frame.into_iter().flat_map(|f| f.bindings.iter()) {
            if binding.global {
                continue;
            }
            let Some(name) = self.atoms.resolve(binding.atom) else {
                continue;
            };
            let tag = match binding.kind {
                BindingKind::Var => 'v',
                BindingKind::Function => 'f',
                BindingKind::Param => 'p',
                BindingKind::Arguments => 'a',
                BindingKind::Catch => 'c',
                BindingKind::Let | BindingKind::Const | BindingKind::Class => 'l',
            };
            if !first {
                text.push(';');
            }
            first = false;
            let slot = binding.wide_slot.map_or(u32::from(binding.reg), u32::from);
            text.push_str(&format!("{name}={slot}={tag}"));
        }
        let id = self.heap.strings.intern_str(&text);
        let value = Value::from_string(id);
        self.ctx_mut().consts.push(value);
    }

    fn fail_child<T>(&mut self, parent: usize, result: Result<T, JsError>) -> Result<T, JsError> {
        if result.is_err() {
            self.funcs.truncate(parent + 1);
            self.cur = parent;
        }
        result
    }

    fn compile_expression_chunk(
        &mut self,
        parent: usize,
        value: ExprId,
        span: Span,
    ) -> Result<ChunkId, JsError> {
        let result = (|| {
            self.begin_synthetic_function(parent, span)?;
            let mark = self.temp_mark();
            let dst = self.alloc_temp(span)?;
            self.compile_expr_to(value, dst)?;
            self.record_synthetic_eval_scope();
            self.emit_abx(Opcode::Return, dst, 0, span);
            self.free_temps(mark);
            self.finalize_current()
        })();
        self.fail_child(parent, result)
    }

    fn compile_instance_fields_chunk(
        &mut self,
        parent: usize,
        fields: &[InstanceField],
        private_methods: &[PrivateMethodInit],
        span: Span,
    ) -> Result<ChunkId, JsError> {
        let result = (|| {
            self.begin_synthetic_function(parent, span)?;
            for init in private_methods {
                let mark = self.temp_mark();
                let value_reg = self.alloc_temp(span)?;
                let this_reg = self.alloc_temp(span)?;
                let bound_reg = self.alloc_temp(span)?;
                let result = self
                    .load_name_to(init.binding, value_reg, span)
                    .and_then(|_| {
                        let skip = self.new_label();
                        let undef = self.alloc_temp(span)?;
                        let cmp = self.alloc_temp(span)?;
                        self.emit_undefined(undef, span);
                        self.emit_abc(Opcode::StrictEq, cmp, value_reg, undef, span);
                        self.emit_jmp_if_true_label(cmp, skip, span);
                        let bound = self
                            .emit_this(this_reg, span)
                            .and_then(|_| {
                                self.emit_bind_receiver(bound_reg, value_reg, this_reg, span)
                            })
                            .and_then(|_| self.apply_name_atom(bound_reg, init.name, span))
                            .and_then(|_| self.apply_length(bound_reg, init.length, span))
                            .and_then(|_| {
                                self.define_private_readonly_prop(
                                    this_reg, init.key, bound_reg, span,
                                )
                            });
                        self.bind_label(skip);
                        bound
                    });
                self.free_temps(mark);
                result?;
            }
            for field in fields {
                let mark = self.temp_mark();
                let value_reg = self.alloc_temp(span)?;
                let compiled = if field.value.is_none() {
                    self.emit_undefined(value_reg, span);
                    Ok(())
                } else {
                    self.compile_expr_to(field.value, value_reg)
                };
                if compiled.is_ok() {
                    let defined = self
                        .set_field_function_metadata(field.value, field.key, value_reg, span)
                        .and_then(|_| match field.key {
                            FieldKey::Literal(key) => {
                                self.define_instance_literal_field(key, value_reg, span)
                            }
                            FieldKey::Computed(atom) => {
                                let key_reg = self.alloc_temp(span)?;
                                self.load_name_to(atom, key_reg, span)?;
                                let payload = (key_reg as u32) << 8 | ((value_reg as u32) << 16);
                                self.emit_ext(ExtOp::DefineComputedProp, 0, payload, span);
                                Ok(())
                            }
                        });
                    self.free_temps(mark);
                    defined?;
                } else {
                    self.free_temps(mark);
                    compiled?;
                }
            }
            self.finish_synthetic(span)
        })();
        self.fail_child(parent, result)
    }

    fn compile_static_block_chunk(
        &mut self,
        parent: usize,
        body: Range,
        span: Span,
    ) -> Result<ChunkId, JsError> {
        let stmts: Vec<StmtId> = self.arena.stmt_items(body).to_vec();
        let result = (|| {
            self.begin_synthetic_function(parent, span)?;
            for (atom, kind) in collect_function_vars(self.arena, &stmts, false) {
                if self.local_binding(atom).is_none() {
                    let (reg, wide) = self.alloc_local_slot(span)?;
                    self.bind_local_slot(atom, kind, reg, wide, 0, false, false)?;
                }
            }
            let mut lexicals = collect_block_lexicals(self.arena, &stmts);
            analyze_lexicals(self.arena, &stmts, &mut lexicals);
            let mut resets: SmallVec<[(u8, Option<u16>); 4]> = SmallVec::new();
            for decl in lexicals {
                if decl.kind == BindingKind::Function || self.local_binding(decl.atom).is_some() {
                    continue;
                }
                let (reg, wide) = self.alloc_local_slot(span)?;
                self.bind_local_slot(
                    decl.atom,
                    decl.kind,
                    reg,
                    wide,
                    decl.init_pos,
                    decl.needs_tdz,
                    false,
                )?;
                if decl.needs_tdz {
                    resets.push((reg, wide));
                }
            }
            for (_, func) in self.collect_hoisted_functions(&stmts) {
                self.emit_hoisted_class_function(func, span)?;
            }
            for &(reg, wide) in resets.iter() {
                self.emit_reset_local(reg, wide, span)?;
            }
            self.compile_statements(&stmts)?;
            self.finish_synthetic(span)
        })();
        self.fail_child(parent, result)
    }

    fn collect_hoisted_functions(&mut self, stmts: &[StmtId]) -> Vec<(Atom, FnId)> {
        let mut funcs = Vec::new();
        for &stmt in stmts {
            if let StmtKind::FunctionDecl { func } = self.arena.stmt(stmt).kind
                && let Some(atom) = self.arena.functions[func.0 as usize].name
            {
                funcs.push((atom, func));
            }
        }
        funcs
    }

    fn emit_hoisted_class_function(&mut self, func: FnId, span: Span) -> Result<(), JsError> {
        let name = self.arena.functions[func.0 as usize].name;
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        let result = self.compile_closure_into(func, tmp, span);
        if result.is_ok()
            && let Some(atom) = name
        {
            match self.resolve_name(atom)? {
                Resolved::Local { reg, .. } => self.emit_mov(reg, tmp, span),
                Resolved::WideLocal { slot, .. } => self.emit_set_wide_local(tmp, slot, span),
                Resolved::Upval { index, .. } => self.emit_abx(Opcode::SetUpval, tmp, index, span),
                Resolved::Global => {
                    let idx = self.chunk_atom_idx(atom)?;
                    self.emit_ext(ExtOp::SetGlobalIc, tmp as u16, idx as u32, span);
                }
            }
        }
        self.free_temps(mark);
        result
    }

    fn compile_constructor_chunk(
        &mut self,
        parent: usize,
        func: Option<FnId>,
        derived: bool,
        hidden_fields: Option<Atom>,
        span: Span,
    ) -> Result<ChunkId, JsError> {
        let flags = if derived {
            ChunkFlags::DERIVED_CTOR
        } else {
            ChunkFlags::CONSTRUCTOR
        };
        let explicit = func.is_some();
        let chunk = match func {
            Some(id) => self.compile_child_function(id, parent, flags)?,
            None => self.compile_child_empty_constructor(parent, derived, &[], span)?,
        };
        if let Some(hidden) = hidden_fields {
            self.patch_constructor_fields(chunk, hidden, derived && !explicit, span)?;
        }
        Ok(chunk)
    }

    pub(crate) fn emit_instance_fields(
        &mut self,
        fields: &[(PropKey, ExprId)],
        span: Span,
    ) -> Result<(), JsError> {
        for &(key, value) in fields {
            let mark = self.temp_mark();
            let this_reg = self.alloc_temp(span)?;
            self.emit_this(this_reg, span)?;
            let value_reg = self.alloc_temp(span)?;
            if value.is_none() {
                self.emit_undefined(value_reg, span);
            } else {
                self.compile_expr_to(value, value_reg)?;
            }
            let result: Result<(), JsError> = match key {
                PropKey::Private(atom) => {
                    let atom_idx = self.chunk_atom_idx(atom)?;
                    let payload =
                        this_reg as u32 | ((value_reg as u32) << 8) | ((atom_idx as u32) << 16);
                    self.emit_ext(ExtOp::SetPrivate, 0, payload, span);
                    Ok(())
                }
                PropKey::Computed(key_expr) => {
                    let key_reg = self.alloc_temp(span)?;
                    self.compile_expr_to(key_expr, key_reg)?;
                    let payload =
                        this_reg as u32 | ((key_reg as u32) << 8) | ((value_reg as u32) << 16);
                    self.emit_ext(ExtOp::DefineComputedProp, 0, payload, span);
                    Ok(())
                }
                other => {
                    let atom = self.key_atom(other)?;
                    let atom_idx = self.chunk_atom_idx(atom)?;
                    let payload =
                        this_reg as u32 | ((value_reg as u32) << 8) | ((atom_idx as u32) << 16);
                    self.emit_ext(ExtOp::DefineDataProp, 0, payload, span);
                    Ok(())
                }
            };
            self.free_temps(mark);
            result?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::eval_fresh;

    #[test]
    fn computed_field_key_converts_once_at_class_definition() {
        let source = r#"(() => {
          var log = [];
          var key = Symbol('k');
          var proto = { [Symbol.toPrimitive]: function() { log.push('key'); return key; } };
          class C { [proto] = 1; static { log.push('static'); } }
          var c = new C();
          return log.join(',') + ':' + (c[key] === 1);
        })()"#;
        assert_eq!(
            eval_fresh(source).expect("computed field key"),
            "key,static:true"
        );
    }

    #[test]
    fn private_method_receiver_and_descriptors() {
        let source = r#"(() => {
          class C {
            #value = 7;
            #read() { return this.#value; }
            get() { return this.#read(); }
          }
          var c = new C();
          var name = Object.getOwnPropertyDescriptor(C.prototype.get, 'name');
          var proto = Object.getOwnPropertyDescriptor(C, 'prototype');
          return [c.get(), name.value, name.writable, name.configurable,
            proto.writable, proto.configurable, 'prototype' in C.prototype.get].join(',');
        })()"#;
        assert_eq!(
            eval_fresh(source).expect("private method receiver"),
            "7,get,false,true,false,false,false"
        );
    }

    #[test]
    fn derived_fields_initialize_after_super_return_override() {
        let source = r#"(() => {
          class A { constructor() { return { base: 1 }; } }
          class B extends A { field = 2; constructor() { super(); } }
          var b = new B();
          return b.base === 1 && b.field === 2;
        })()"#;
        assert_eq!(
            eval_fresh(source).expect("derived fields after super"),
            "true"
        );
    }
}
