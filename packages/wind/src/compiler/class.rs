// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Class declaration and expression codegen using `CreateClass` and property ops.

#[path = "class_fields.rs"]
pub(crate) mod class_fields;

#[path = "class_def.rs"]
mod class_def;

use alloc::vec::Vec;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::unwrap_paren;
use crate::compiler::scope::{
    BindingKind, analyze_lexicals, collect_block_lexicals, collect_function_vars,
    reads_class_name_early,
};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::value::ChunkId;

use class_fields::{FieldKey, InstanceField, PrivateMethodInit, StaticEntry};

const PRIVATE_SYMBOL_BIT: u32 = 0x4000_0000;

#[derive(Default)]
struct ClassBuild {
    instance_fields: Vec<InstanceField>,
    instance_private_methods: Vec<PrivateMethodInit>,
    static_entries: Vec<StaticEntry>,
}

impl Drop for ClassBuild {
    #[cold]
    #[inline(never)]
    fn drop(&mut self) {
        // Outline the Vec deallocations so unwind pads stay small.
        drop(core::mem::take(&mut self.instance_fields));
        drop(core::mem::take(&mut self.instance_private_methods));
        drop(core::mem::take(&mut self.static_entries));
    }
}

#[optimize(size)]
pub(crate) fn private_atom(atom: Atom) -> Atom {
    Atom::from_symbol(crate::value::SymbolId(atom.0 | PRIVATE_SYMBOL_BIT))
}

/// Carries an anonymous class's `NamedEvaluation` name into class creation so
/// static members observe it and any static `name` member still wins.
#[derive(Clone, Copy)]
pub(crate) enum ClassFnName {
    None,
    Atom(Atom),
    KeyReg(u8),
}

impl<'a> Compiler<'a> {
    #[optimize(size)]
    pub(crate) fn compile_class_into(
        &mut self,
        class_id: ClassId,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        self.compile_named_class_into(class_id, dst, ClassFnName::None, span)
    }

    /// Compiles an initializer, passing a NamedEvaluation name into an anonymous class before its
    /// static elements run. Other expressions keep the runtime name definition.
    #[optimize(size)]
    pub(crate) fn compile_named_initializer(
        &mut self,
        expr: ExprId,
        dst: u8,
        name: Option<Atom>,
        span: Span,
    ) -> Result<(), JsError> {
        let inner = super::expr::unwrap_paren(self.arena, expr);
        if let Some(atom) = name
            && let ExprKind::Class(class) = self.arena.expr(inner).kind
        {
            let class_span = self.arena.expr(inner).span;
            return self.compile_named_class_into(class, dst, ClassFnName::Atom(atom), class_span);
        }
        self.compile_expr_to(expr, dst)?;
        if let Some(atom) = name {
            self.emit_define_function_name(dst, atom, span)?;
        }
        Ok(())
    }

    /// Compiles an initializer whose `NamedEvaluation` key is a `ToPropertyKey` register.
    /// Anonymous classes take the key before static elements run; other functions name after.
    #[optimize(size)]
    pub(crate) fn compile_computed_named_initializer(
        &mut self,
        expr: ExprId,
        dst: u8,
        key_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let inner = super::expr::unwrap_paren(self.arena, expr);
        if self.is_anonymous_function_definition(expr)
            && let ExprKind::Class(class) = self.arena.expr(inner).kind
        {
            let class_span = self.arena.expr(inner).span;
            return self.compile_named_class_into(
                class,
                dst,
                ClassFnName::KeyReg(key_reg),
                class_span,
            );
        }
        self.compile_expr_to(expr, dst)?;
        if self.is_anonymous_function_definition(expr) {
            self.apply_computed_member_name(dst, key_reg, MethodKind::Method, span)?;
        }
        Ok(())
    }

    // NamedEvaluation names an anonymous class before its static elements run, so a static
    // `name` member still overrides `fn_name` and static initializers already observe it.
    #[optimize(size)]
    pub(crate) fn compile_named_class_into(
        &mut self,
        class_id: ClassId,
        dst: u8,
        fn_name: ClassFnName,
        span: Span,
    ) -> Result<(), JsError> {
        let parent = self.cur;
        let arena = self.arena;
        let node = &arena.classes[class_id.0 as usize];
        let (heritage, elems, class_name) = (node.heritage, node.elems, node.name);
        let class_end = node.span.end;
        let derived = !heritage.is_none();
        let saved_locals = self.ctx().locals_next;
        let saved_wide = self.ctx().wide_locals_next;
        let capture_base = self.ctx().capture_events;
        let mark = self.temp_mark();
        let start_reg = self.ctx().locals_next as u8;
        self.push_scope_frame(start_reg);
        let mut class_name_reg = None;
        if let Some(atom) = class_name {
            let (reg, wide) = self.alloc_local_slot(span)?;
            let has_computed = arena.class_elems(elems).iter().any(|elem| {
                matches!(
                    elem,
                    ClassElementAst::Method {
                        key: PropKey::Computed(_),
                        ..
                    } | ClassElementAst::Field {
                        key: PropKey::Computed(_),
                        ..
                    }
                )
            });
            let early = if !derived && !has_computed {
                false
            } else if !has_computed
                && let ExprKind::Identifier(name) = &arena.expr(unwrap_paren(arena, heritage)).kind
            {
                *name == atom
            } else {
                reads_class_name_early(arena, class_id, atom, self.atom_eval)
            };
            self.bind_local_slot(atom, BindingKind::Const, reg, wide, class_end, early, false)?;
            if early {
                self.emit_reset_local(reg, wide, span)?;
            }
            class_name_reg = Some((reg, wide));
        }
        let mut ctor_func: Option<FnId> = None;
        let mut build = ClassBuild::default();
        for (idx, elem) in arena.class_elems(elems).iter().enumerate() {
            let computed = match elem {
                ClassElementAst::Method {
                    key: PropKey::Computed(_),
                    ..
                }
                | ClassElementAst::Field {
                    key: PropKey::Computed(_),
                    ..
                } => Some(self.intern_hidden(class_id, "k", idx)),
                _ => None,
            };
            if let Some(atom) = computed {
                let (reg, wide) = self.alloc_local_slot(span)?;
                self.bind_local_slot(atom, BindingKind::Var, reg, wide, 0, false, false)?;
            }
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
                    kind,
                    is_static: false,
                    func: _,
                } if *kind != MethodKind::Constructor => {
                    let binding = self.intern_hidden(class_id, "pm", idx);
                    build.instance_private_methods.push(PrivateMethodInit {
                        key: *atom,
                        binding,
                        kind: *kind,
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
                        build.static_entries.push(StaticEntry::Field {
                            key: field_key,
                            value: *value,
                        });
                    } else {
                        build.instance_fields.push(InstanceField {
                            key: field_key,
                            value: *value,
                        });
                    }
                }
                ClassElementAst::StaticBlock {
                    body,
                    span: block_span,
                } => {
                    build.static_entries.push(StaticEntry::Block {
                        body: *body,
                        span: *block_span,
                    });
                }
                _ => {}
            }
        }
        for init in &build.instance_private_methods {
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
            let binding = init.binding;
            self.bind_local_slot(binding, BindingKind::Var, reg, wide, 0, false, false)?;
        }
        let mut heritage_reg = 0xFFFFu16;
        if derived {
            let reg = self.alloc_temp(span)?;
            self.compile_expr_to(heritage, reg)?;
            heritage_reg = u16::from(reg);
        }
        self.declare_private_names(class_id, elems, span)?;
        let effective_name = match class_name {
            Some(atom) => ClassFnName::Atom(atom),
            None => fn_name,
        };
        let result = self.emit_named_class_body(
            class_id,
            dst,
            parent,
            span,
            effective_name,
            class_name_reg,
            ctor_func,
            heritage_reg,
            &build,
        );
        drop(build);
        if self
            .private_scopes
            .pop()
            .is_some_and(|frame| !frame.is_empty())
        {
            self.private_epoch = self.private_epoch.wrapping_add(1);
        }
        if result.is_ok() && self.ctx().capture_events != capture_base {
            self.close_upvalues_from(saved_locals, saved_wide, span);
        }
        self.pop_scope_frame();
        self.free_temps(mark);
        self.restore_locals(saved_locals, saved_wide);
        result
    }

    #[optimize(size)]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn emit_named_class_body(
        &mut self,
        class_id: ClassId,
        dst: u8,
        parent: usize,
        span: Span,
        name: ClassFnName,
        class_name_reg: Option<(u8, Option<u16>)>,
        ctor_func: Option<FnId>,
        heritage_reg: u16,
        build: &ClassBuild,
    ) -> Result<(), JsError> {
        let derived = heritage_reg != 0xFFFF;
        let elems = self.arena.classes[class_id.0 as usize].elems;
        let hidden_fields =
            if build.instance_fields.is_empty() && build.instance_private_methods.is_empty() {
                None
            } else {
                Some(private_atom(self.atoms.intern("\0ks_fields")))
            };
        let field_chunk = if hidden_fields.is_some() {
            Some(self.compile_instance_fields_chunk(
                parent,
                &build.instance_fields,
                &build.instance_private_methods,
                span,
            )?)
        } else {
            None
        };
        let ctor_length = match ctor_func {
            Some(id) => self.function_length(self.arena.functions[id.0 as usize].params),
            None => 0,
        };
        let flags = if derived {
            ChunkFlags::DERIVED_CTOR
        } else {
            ChunkFlags::CONSTRUCTOR
        };
        let has_fields = hidden_fields.is_some();
        let ctor_chunk = match ctor_func {
            Some(id) => self.compile_constructor_function(id, parent, flags, has_fields)?,
            None => self.compile_empty_constructor(parent, derived, has_fields, span)?,
        };
        // A class is its constructor, so its text is the text of the whole class.
        self.chunks
            .set_text_span(ctor_chunk, self.arena.classes[class_id.0 as usize].span);
        let define_name = match name {
            ClassFnName::Atom(atom) => Some(atom),
            ClassFnName::None | ClassFnName::KeyReg(_) => None,
        };
        if let Some(atom) = define_name {
            class_def::set_chunk_inferred_name(self.chunks, &mut self.lazy_store, ctor_chunk, atom);
        }
        if let Some(folded_statics) = self.try_emit_define_class(
            dst,
            elems,
            build,
            define_name,
            heritage_reg,
            ctor_func,
            ctor_chunk,
            ctor_length,
            field_chunk,
            hidden_fields,
            span,
        )? {
            if let ClassFnName::KeyReg(key_reg) = name {
                self.apply_computed_member_name(dst, key_reg, MethodKind::Method, span)?;
            }
            if let Some((reg, wide)) = class_name_reg {
                match wide {
                    Some(slot) => self.emit_set_wide_local(dst, slot, span),
                    None => self.emit_mov(reg, dst, span),
                }
            }
            return self.emit_static_ops(&build.static_entries[folded_statics..], dst, span);
        }
        let ctor_idx = self.push_child_chunk(ctor_chunk)?;
        let payload = ctor_idx as u32 | ((heritage_reg as u32) << 16);
        self.emit_ext(ExtOp::CreateClass, dst as u16, payload, span);
        let proto_reg = self.alloc_temp(span)?;
        let proto_atom = self.atoms.intern("prototype");
        self.emit_get_prop_atom(proto_reg, dst, proto_atom, span)?;
        let metadata_name = match name {
            ClassFnName::Atom(atom) => Some(atom),
            ClassFnName::None => Some(self.atoms.intern("")),
            ClassFnName::KeyReg(_) => None,
        };
        self.apply_class_metadata(dst, metadata_name, ctor_length, proto_reg, span)?;
        if let ClassFnName::KeyReg(key_reg) = name {
            self.apply_computed_member_name(dst, key_reg, MethodKind::Method, span)?;
        }
        if let (Some(chunk), Some(hidden)) = (field_chunk, hidden_fields) {
            let child_idx = self.push_child_chunk(chunk)?;
            let closure = self.alloc_temp(span)?;
            self.emit_new_closure(closure, child_idx, span);
            self.emit_ext(ExtOp::SetHomeObject, closure as u16, proto_reg as u32, span);
            let atom_idx = self.chunk_atom_idx(hidden)?;
            let payload = proto_reg as u32 | ((closure as u32) << 8) | ((atom_idx as u32) << 16);
            self.emit_ext(ExtOp::DefineDataProp, 0, payload, span);
        }
        self.emit_class_definition_ops(class_id, elems, dst, proto_reg, span)?;
        if let Some((reg, wide)) = class_name_reg {
            match wide {
                Some(slot) => self.emit_set_wide_local(dst, slot, span),
                None => self.emit_mov(reg, dst, span),
            }
        }
        self.emit_static_ops(&build.static_entries, dst, span)
    }

    #[optimize(size)]
    fn emit_class_definition_ops(
        &mut self,
        class_id: ClassId,
        elems: Range,
        class: u8,
        proto: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        for (idx, elem) in arena.class_elems(elems).iter().enumerate() {
            let key_expr = match elem {
                ClassElementAst::Method {
                    key: PropKey::Computed(expr),
                    ..
                }
                | ClassElementAst::Field {
                    key: PropKey::Computed(expr),
                    ..
                } => Some(*expr),
                _ => None,
            };
            if let Some(key_expr) = key_expr {
                let atom = self.intern_hidden(class_id, "k", idx);
                let mark = self.temp_mark();
                let (reg, wide) = self.local_binding_slot(atom)?;
                match wide {
                    Some(slot) => {
                        let tmp = self.alloc_temp(span)?;
                        self.compile_expr_to(key_expr, tmp)?;
                        self.emit_ext(ExtOp::ToPropertyKey, u16::from(tmp), u32::from(tmp), span);
                        self.emit_set_wide_local(tmp, slot, span);
                    }
                    None => {
                        self.compile_expr_to(key_expr, reg)?;
                        self.emit_ext(ExtOp::ToPropertyKey, u16::from(reg), u32::from(reg), span);
                    }
                }
                self.free_temps(mark);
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
                let field_key = match prop_key {
                    PropKey::Computed(_) => {
                        FieldKey::Computed(self.intern_hidden(class_id, "k", idx))
                    }
                    _ => FieldKey::Literal(prop_key),
                };
                let mark = self.temp_mark();
                let value = self.alloc_temp(span)?;
                let child_id = self.compile_child_function(func, self.cur, ChunkFlags::METHOD)?;
                if let Some(name) = self.literal_method_name(field_key, kind) {
                    class_def::set_chunk_inferred_name(
                        self.chunks,
                        &mut self.lazy_store,
                        child_id,
                        name,
                    );
                }
                let child_idx = self.push_child_chunk(child_id)?;
                let result = (|| {
                    self.emit_new_closure(value, child_idx, span);
                    self.emit_ext(ExtOp::SetHomeObject, value as u16, target as u32, span);
                    self.apply_method_metadata(field_key, kind, value, span)?;
                    if let PropKey::Private(raw_atom) = prop_key {
                        let params = self.arena.functions[func.0 as usize].params;
                        let length = self.function_length(params);
                        self.apply_length(value, length, span)?;
                        if is_static {
                            let mode = crate::compiler::private_names::private_member_mode(kind);
                            return self.emit_private_define(class, raw_atom, value, mode, span);
                        }
                        let binding = self.intern_hidden(class_id, "pm", idx);
                        return self.store_name(binding, value, span);
                    }
                    self.define_member_key(target, field_key, kind, value, span)
                })();
                self.free_temps(mark);
                result?;
            }
        }
        Ok(())
    }

    #[optimize(size)]
    fn emit_class_chunk_call(
        &mut self,
        chunk: ChunkId,
        class: u8,
        span: Span,
    ) -> Result<u8, JsError> {
        let child_idx = self.push_child_chunk(chunk)?;
        let mark = self.temp_mark();
        let base = self.alloc_temps(2, span)?;
        self.emit_new_closure(base, child_idx, span);
        self.emit_ext(ExtOp::SetHomeObject, base as u16, class as u32, span);
        self.emit_mov(base + 1, class, span);
        self.emit_abc(Opcode::Call, base, 0, 0, span.point());
        self.free_temps(mark);
        Ok(base)
    }

    #[optimize(size)]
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
                        let chunk = self.compile_static_field_chunk(self.cur, key, value, span)?;
                        let base = self.emit_class_chunk_call(chunk, class, span)?;
                        self.emit_mov(value_reg, base, span);
                    }
                    let result = self.define_field_key(class, key, value_reg, span);
                    self.free_temps(mark);
                    result?;
                }
                StaticEntry::Block {
                    body,
                    span: block_span,
                } => {
                    let chunk = self.compile_static_block_chunk(self.cur, body, block_span)?;
                    self.emit_class_chunk_call(chunk, class, span)?;
                }
            }
        }
        Ok(())
    }

    #[optimize(size)]
    pub(crate) fn is_anonymous_function_definition(&self, expr: ExprId) -> bool {
        let id = unwrap_paren(self.arena, expr);
        match &self.arena.expr(id).kind {
            ExprKind::Arrow(_) => true,
            ExprKind::Function(func) => self.arena.functions[func.0 as usize].name.is_none(),
            ExprKind::Class(class) => self.arena.classes[class.0 as usize].name.is_none(),
            _ => false,
        }
    }

    #[optimize(size)]
    fn begin_synthetic_function(&mut self, parent: usize, span: Span) -> Result<(), JsError> {
        self.push_func(Some(parent), true, false, Atom::INVALID);
        self.ctx_mut().source_span = span;
        self.ctx_mut().flags = ChunkFlags::STRICT;
        self.ctx_mut().class_init = true;
        let scope_idx = self.push_scope_frame(0);
        self.ctx_mut().func_scope = scope_idx;
        self.bind_local(self.atom_this, BindingKind::Param, 0, 0, false, false)
    }

    #[optimize(size)]
    fn finish_synthetic(&mut self, span: Span) -> Result<ChunkId, JsError> {
        self.emit_abx(Opcode::Return, 0, RETURN_UNDEFINED, span);
        self.finalize_current()
    }

    #[optimize(size)]
    fn fail_child<T>(&mut self, parent: usize, result: Result<T, JsError>) -> Result<T, JsError> {
        if result.is_err() {
            self.funcs.truncate(parent + 1);
            self.snapshot_cache.truncate(self.funcs.len());
            self.cur = parent;
        }
        result
    }

    #[optimize(size)]
    fn compile_field_value(
        &mut self,
        value: ExprId,
        key: FieldKey,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if value.is_none() {
            self.emit_undefined(dst, span);
            return Ok(());
        }
        if !self.is_anonymous_function_definition(value) {
            return self.compile_expr_to(value, dst);
        }
        match key {
            FieldKey::Literal(_) => {
                let name = self.field_key_name_atom(key);
                self.compile_named_initializer(value, dst, name, span)
            }
            FieldKey::Computed(atom) => {
                let mark = self.temp_mark();
                let key_reg = self.alloc_temp(span)?;
                let result = self.load_name_to(atom, key_reg, span).and_then(|_| {
                    self.compile_computed_named_initializer(value, dst, key_reg, span)
                });
                self.free_temps(mark);
                result
            }
        }
    }

    #[optimize(size)]
    fn define_instance_field(
        &mut self,
        key: FieldKey,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        match key {
            FieldKey::Literal(prop_key) => {
                self.define_instance_literal_field(prop_key, value_reg, span)
            }
            FieldKey::Computed(atom) => {
                let key_reg = self.alloc_temp(span)?;
                self.load_name_to(atom, key_reg, span)?;
                let payload = (key_reg as u32) << 8 | ((value_reg as u32) << 16);
                self.emit_ext(ExtOp::DefineComputedProp, 0, payload, span);
                Ok(())
            }
        }
    }

    #[optimize(size)]
    fn compile_static_field_chunk(
        &mut self,
        parent: usize,
        key: FieldKey,
        value: ExprId,
        span: Span,
    ) -> Result<ChunkId, JsError> {
        let result = (|| {
            self.begin_synthetic_function(parent, span)?;
            let mark = self.temp_mark();
            let dst = self.alloc_temp(span)?;
            self.compile_field_value(value, key, dst, span)?;
            self.emit_abx(Opcode::Return, dst, 0, span);
            self.free_temps(mark);
            self.finalize_current()
        })();
        self.fail_child(parent, result)
    }

    #[optimize(size)]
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
                let mode = crate::compiler::private_names::private_member_mode(init.kind);
                let result = self
                    .load_name_to(init.binding, value_reg, span)
                    .and_then(|_| self.emit_this(this_reg, span))
                    .and_then(|_| {
                        self.emit_private_define(this_reg, init.key, value_reg, mode, span)
                    });
                self.free_temps(mark);
                result?;
            }
            for field in fields {
                let mark = self.temp_mark();
                let value_reg = self.alloc_temp(span)?;
                let defined = self
                    .compile_field_value(field.value, field.key, value_reg, span)
                    .and_then(|_| self.define_instance_field(field.key, value_reg, span));
                self.free_temps(mark);
                defined?;
            }
            self.finish_synthetic(span)
        })();
        self.fail_child(parent, result)
    }

    #[optimize(size)]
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
                    self.declare_undefined_var(atom, kind, span)?;
                }
            }
            let mut lexicals = collect_block_lexicals(self.arena, &stmts);
            let eval_atom = self.atom_eval;
            analyze_lexicals(self.arena, &stmts, &mut lexicals, eval_atom);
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
            for &stmt in &stmts {
                let func = match self.arena.stmt(stmt).kind {
                    StmtKind::FunctionDecl { func } => func,
                    _ => continue,
                };
                let Some(atom) = self.arena.functions[func.0 as usize].name else {
                    continue;
                };
                let mark = self.temp_mark();
                let tmp = self.alloc_temp(span)?;
                let result = self.compile_closure_into(func, tmp, span);
                if result.is_ok() {
                    self.store_name(atom, tmp, span)?;
                }
                self.free_temps(mark);
                result?;
            }
            for &(reg, wide) in resets.iter() {
                self.emit_reset_local(reg, wide, span)?;
            }
            self.compile_statements(&stmts)?;
            self.finish_synthetic(span)
        })();
        self.fail_child(parent, result)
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
    fn private_method_class_expression_as_new_callee() {
        let source = r#"(() => {
          var c = new (class { #read() { return 7; } get() { return this.#read(); } })();
          return c.get();
        })()"#;
        assert_eq!(
            eval_fresh(source).expect("class expression as new callee"),
            "7"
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
