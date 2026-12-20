// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Class declaration and expression codegen using `CreateClass` and property ops.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::unwrap_paren;
use crate::compiler::scope::{
    BindingKind, Resolved, analyze_lexicals, collect_block_lexicals, collect_function_vars,
};
use crate::error::{ErrorKind, Span};
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::value::ChunkId;

const PRIVATE_SYMBOL_BIT: u32 = 0x4000_0000;

fn private_atom(atom: Atom) -> Atom {
    Atom::from_symbol(crate::value::SymbolId(atom.0 | PRIVATE_SYMBOL_BIT))
}

#[derive(Clone, Copy)]
enum FieldKey {
    Literal(PropKey),
    Computed(Atom),
}

#[derive(Clone, Copy)]
struct InstanceField {
    key: FieldKey,
    value: ExprId,
}

#[derive(Clone, Copy)]
enum StaticEntry {
    Field { key: FieldKey, value: ExprId },
    Block { body: Range, span: Span },
}

impl<'a> Compiler<'a> {
    pub(crate) fn compile_class_into(
        &mut self,
        class_id: ClassId,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let parent = self.cur;
        let arena = self.arena;
        let node = &arena.classes[class_id.0 as usize];
        let (heritage, elems) = (node.heritage, node.elems);
        let derived = !heritage.is_none();
        let mark = self.temp_mark();
        let mut computed_keys: Vec<Option<Atom>> = Vec::new();
        let mut ctor_func: Option<FnId> = None;
        let mut instance_fields: Vec<InstanceField> = Vec::new();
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
                    let reg = self.alloc_hidden_local(span)?;
                    self.bind_local(atom, BindingKind::Var, reg, 0, false, false)?;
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
        let hidden_fields = if instance_fields.is_empty() {
            None
        } else {
            let atom = self.atoms.intern(&format!("\u{0}ks_fields_{}", class_id.0));
            Some(private_atom(atom))
        };
        let field_chunk = if hidden_fields.is_some() {
            Some(self.compile_instance_fields_chunk(parent, &instance_fields, span)?)
        } else {
            None
        };
        let mut heritage_reg = 0xFFFFu16;
        if derived {
            let reg = self.alloc_temp(span)?;
            self.compile_expr_to(heritage, reg)?;
            heritage_reg = u16::from(reg);
        }
        let ctor_chunk =
            self.compile_constructor_chunk(parent, ctor_func, derived, hidden_fields, span)?;
        let ctor_idx = self.push_child_chunk(ctor_chunk)?;
        let payload = ctor_idx as u32 | ((heritage_reg as u32) << 16);
        self.emit_ext(ExtOp::CreateClass, dst as u16, payload, span);
        let proto_reg = self.alloc_temp(span)?;
        self.emit_class_prototype(proto_reg, dst, span)?;
        if let (Some(chunk), Some(hidden)) = (field_chunk, hidden_fields) {
            let child_idx = self.push_child_chunk(chunk)?;
            let closure = self.alloc_temp(span)?;
            self.emit_ext(ExtOp::NewClosure, closure as u16, child_idx as u32, span);
            let atom_idx = self.chunk_atom_idx(hidden)?;
            let payload = proto_reg as u32 | ((closure as u32) << 8) | ((atom_idx as u32) << 16);
            self.emit_ext(ExtOp::DefineDataProp, 0, payload, span);
        }
        let result = self
            .emit_class_definition_ops(elems, &computed_keys, dst, proto_reg, span)
            .and_then(|_| self.emit_static_ops(&static_entries, dst, span));
        self.free_temps(mark);
        result
    }

    fn intern_hidden(&mut self, class_id: ClassId, tag: &str, index: usize) -> Atom {
        let name = format!("\u{0}ks_{}_{}_{}", tag, class_id.0, index);
        self.atoms.intern(&name)
    }

    fn local_binding_reg(&self, atom: Atom) -> Result<u8, JsError> {
        self.local_binding(atom)
            .map(|binding| binding.reg)
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "missing hidden class binding"))
    }

    fn load_name_to(&mut self, atom: Atom, dst: u8, span: Span) -> Result<(), JsError> {
        match self.resolve_name(atom)? {
            Resolved::Local { reg, .. } => self.emit_mov(dst, reg, span),
            Resolved::Upval { index, .. } => self.emit_abx(Opcode::GetUpval, dst, index, span),
            Resolved::Global => {
                let idx = self.chunk_atom_idx(atom)?;
                self.emit_abx(Opcode::GetGlobalIc, dst, idx, span);
            }
        }
        Ok(())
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
                    let reg = self.local_binding_reg(atom)?;
                    self.compile_expr_to(key_expr, reg)?;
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
                self.compile_closure_into(func, value, span)?;
                let defined = self
                    .apply_method_metadata(prop_key, kind, func, value, span)
                    .and_then(|_| self.define_member_key(target, field_key, kind, value, span));
                self.free_temps(mark);
                defined?;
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

    fn field_key_name_atom(&mut self, key: FieldKey) -> Option<Atom> {
        let atom = match key {
            FieldKey::Literal(PropKey::Ident(atom)) => atom,
            FieldKey::Literal(PropKey::Private(atom)) => {
                let name = format!("#{}", self.atoms.resolve(atom).unwrap_or(""));
                return Some(self.atoms.intern(&name));
            }
            FieldKey::Literal(PropKey::String(id)) => {
                let text = self.strings.to_lossy_string(id);
                return Some(self.atoms.intern(&text));
            }
            FieldKey::Literal(PropKey::Number(number)) => {
                let name = format!("{}", number);
                return Some(self.atoms.intern(&name));
            }
            FieldKey::Literal(PropKey::Computed(_)) | FieldKey::Computed(_) => return None,
        };
        Some(atom)
    }

    fn function_length(&self, params: Range) -> usize {
        let mut length = 0usize;
        for &pat in self.arena.pat_items(params) {
            if matches!(
                self.arena.pat(pat).kind,
                PatKind::Default { .. } | PatKind::Rest(_)
            ) {
                break;
            }
            length += 1;
        }
        length
    }

    fn define_data_prop_atom(
        &mut self,
        obj: u8,
        value: u8,
        name: &str,
        span: Span,
    ) -> Result<(), JsError> {
        let atom = self.atoms.intern(name);
        let atom_idx = self.chunk_atom_idx(atom)?;
        let payload = obj as u32 | ((value as u32) << 8) | ((atom_idx as u32) << 16);
        self.emit_ext(ExtOp::DefineDataProp, 0, payload, span);
        Ok(())
    }

    fn apply_function_metadata(
        &mut self,
        value_reg: u8,
        name: Option<Atom>,
        length: Option<usize>,
        span: Span,
    ) -> Result<(), JsError> {
        if let Some(name) = name {
            let mark = self.temp_mark();
            let name_reg = self.alloc_temp(span)?;
            self.emit_atom_key_const(name, name_reg, span)?;
            self.define_data_prop_atom(value_reg, name_reg, "name", span)?;
            self.free_temps(mark);
        }
        if let Some(length) = length {
            let mark = self.temp_mark();
            let len_reg = self.alloc_temp(span)?;
            self.emit_number(len_reg, length as f64, span)?;
            self.define_data_prop_atom(value_reg, len_reg, "length", span)?;
            self.free_temps(mark);
        }
        Ok(())
    }

    fn apply_method_metadata(
        &mut self,
        key: PropKey,
        kind: MethodKind,
        func: FnId,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let name = self
            .field_key_name_atom(FieldKey::Literal(key))
            .map(|base| {
                if matches!(kind, MethodKind::Get | MethodKind::Set) {
                    let prefix = if kind == MethodKind::Get {
                        "get "
                    } else {
                        "set "
                    };
                    let text = format!("{}{}", prefix, self.atoms.resolve(base).unwrap_or(""));
                    self.atoms.intern(&text)
                } else {
                    base
                }
            });
        let params = self.arena.functions[func.0 as usize].params;
        let length = self.function_length(params);
        self.apply_function_metadata(value_reg, name, Some(length), span)
    }

    fn set_field_function_metadata(
        &mut self,
        value_expr: ExprId,
        key: FieldKey,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if value_expr.is_none() {
            return Ok(());
        }
        let name = if self.is_anonymous_function_definition(value_expr) {
            self.field_key_name_atom(key)
        } else {
            None
        };
        let mut id = value_expr;
        while let ExprKind::Paren { inner } = self.arena.expr(id).kind {
            id = inner;
        }
        let length = match self.arena.expr(id).kind {
            ExprKind::Arrow(func) | ExprKind::Function(func) => {
                Some(self.function_length(self.arena.functions[func.0 as usize].params))
            }
            _ => None,
        };
        if name.is_none() && length.is_none() {
            return Ok(());
        }
        self.apply_function_metadata(value_reg, name, length, span)
    }

    fn define_instance_literal_field(
        &mut self,
        key: PropKey,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if matches!(key, PropKey::Private(_)) {
            let atom = self.key_atom(key)?;
            let atom_idx = self.chunk_atom_idx(atom)?;
            let payload = (value_reg as u32) << 8 | ((atom_idx as u32) << 16);
            self.emit_ext(ExtOp::DefineDataProp, 0, payload, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let atom = self.key_atom(key)?;
        let key_reg = self.alloc_temp(span)?;
        let result = self.emit_atom_key_const(atom, key_reg, span);
        let result = result.and_then(|_| self.js_define_data_property(0, key_reg, value_reg, span));
        self.free_temps(mark);
        result
    }

    fn begin_synthetic_function(&mut self, parent: usize, span: Span) -> Result<(), JsError> {
        self.push_func(Some(parent), true, false, Atom::INVALID);
        self.ctx_mut().source_span = span;
        self.ctx_mut().flags = ChunkFlags::STRICT;
        let scope_idx = self.push_scope_frame(0);
        self.ctx_mut().func_scope = scope_idx;
        self.bind_local(self.atom_this, BindingKind::Param, 0, 0, false, false)
    }

    fn finish_synthetic(&mut self, span: Span) -> Result<ChunkId, JsError> {
        let mark = self.temp_mark();
        let dst = self.alloc_temp(span)?;
        self.emit_undefined(dst, span);
        self.emit_abx(Opcode::Return, dst, 0, span);
        self.free_temps(mark);
        self.finalize_current()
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
        span: Span,
    ) -> Result<ChunkId, JsError> {
        let result = (|| {
            self.begin_synthetic_function(parent, span)?;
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
                    let reg = self.alloc_hidden_local(span)?;
                    self.bind_local(atom, kind, reg, 0, false, false)?;
                }
            }
            let mut lexicals = collect_block_lexicals(self.arena, &stmts);
            analyze_lexicals(self.arena, &stmts, &mut lexicals);
            let mut resets: SmallVec<[u8; 4]> = SmallVec::new();
            for decl in lexicals {
                if decl.kind == BindingKind::Function || self.local_binding(decl.atom).is_some() {
                    continue;
                }
                let reg = self.alloc_hidden_local(span)?;
                self.bind_local(
                    decl.atom,
                    decl.kind,
                    reg,
                    decl.init_pos,
                    decl.needs_tdz,
                    false,
                )?;
                if decl.needs_tdz {
                    resets.push(reg);
                }
            }
            for (_, func) in self.collect_hoisted_functions(&stmts) {
                self.emit_hoisted_class_function(func, span)?;
            }
            for reg in resets {
                self.emit_load_prim(PrimKind::Empty, reg, span);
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
        let chunk = match func {
            Some(id) => self.compile_child_function(id, parent, flags)?,
            None => self.compile_child_empty_constructor(parent, derived, &[], span)?,
        };
        if let Some(hidden) = hidden_fields {
            self.patch_constructor_fields(chunk, hidden, derived && func.is_none(), span)?;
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

    fn patch_constructor_fields(
        &mut self,
        chunk: ChunkId,
        hidden: Atom,
        empty_derived: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let body = self
            .chunks
            .get_mut(chunk)
            .and_then(|entry| entry.as_resident_mut())
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "constructor chunk missing"))?;
        if body.ics.len() >= 256 {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "class chunk table overflow",
            ));
        }
        let slot = body.ics.len() as u8;
        body.ics.push(InlineCache::new(hidden));
        let scratch1 = body.max_regs;
        let scratch2 = scratch1 + 1;
        if scratch2 >= 254 {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "class constructor register overflow",
            ));
        }
        body.max_regs = scratch2 + 1;
        let mut prefix: Vec<u32> = Vec::new();
        if empty_derived {
            prefix.push(encode_abx(Opcode::Ext, ExtOp::SuperConstruct as u8, 0));
            prefix.push(0);
        }
        prefix.push(encode_abc(Opcode::GetPropIc, scratch1 as u8, 0, slot));
        prefix.push(encode_abx(Opcode::Mov, scratch2 as u8, 0));
        prefix.push(encode_abc(Opcode::Call, scratch1 as u8, 0, 0));
        let shift = prefix.len() as u32;
        body.code.splice(0..0, prefix.iter().copied());
        body.spans
            .splice(0..0, core::iter::repeat_n(span, prefix.len()));
        for handler in &mut body.handlers {
            handler.try_start += shift;
            handler.try_end += shift;
            handler.handler_pc += shift;
        }
        Ok(())
    }

    fn define_member_key(
        &mut self,
        obj: u8,
        key: FieldKey,
        kind: MethodKind,
        value: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let accessor = matches!(kind, MethodKind::Get | MethodKind::Set);
        match key {
            FieldKey::Computed(atom) => {
                let key_reg = self.local_binding_reg(atom)?;
                if accessor {
                    return self
                        .js_define_accessor_property(obj, key_reg, kind, value, false, span);
                }
                let payload = obj as u32 | ((key_reg as u32) << 8) | ((value as u32) << 16);
                self.emit_ext(ExtOp::DefineComputedProp, 0, payload, span);
            }
            FieldKey::Literal(key @ PropKey::Private(_)) if accessor => {
                let atom = self.key_atom(key)?;
                let atom_idx = self.chunk_atom_idx(atom)?;
                let payload = obj as u32 | ((value as u32) << 8) | ((atom_idx as u32) << 16);
                let op = if kind == MethodKind::Get {
                    ExtOp::DefineGetter
                } else {
                    ExtOp::DefineSetter
                };
                self.emit_ext(op, 0, payload, span);
            }
            FieldKey::Literal(key) if accessor => {
                let mark = self.temp_mark();
                let atom = self.key_atom(key)?;
                let key_reg = self.alloc_temp(span)?;
                let result = self.emit_atom_key_const(atom, key_reg, span).and_then(|_| {
                    self.js_define_accessor_property(obj, key_reg, kind, value, false, span)
                });
                self.free_temps(mark);
                result?;
            }
            FieldKey::Literal(key) => {
                let atom = self.key_atom(key)?;
                let atom_idx = self.chunk_atom_idx(atom)?;
                let payload = obj as u32 | ((value as u32) << 8) | ((atom_idx as u32) << 16);
                self.emit_ext(ExtOp::DefineDataProp, 0, payload, span);
            }
        }
        Ok(())
    }

    fn define_field_key(
        &mut self,
        obj: u8,
        key: FieldKey,
        value: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let atom = match key {
            FieldKey::Literal(key) => return self.define_field(obj, key, value, span),
            FieldKey::Computed(atom) => atom,
        };
        let mark = self.temp_mark();
        let raw_reg = self.alloc_temp(span)?;
        self.load_name_to(atom, raw_reg, span)?;
        let key_reg = self.alloc_temp(span)?;
        self.emit_ext(ExtOp::ToPropertyKey, key_reg as u16, raw_reg as u32, span);
        let end = self.new_label();
        let prototype_label = self.new_label();
        let proto_atom = self.atoms.intern("prototype");
        let proto_str = self.alloc_temp(span)?;
        self.emit_atom_key_const(proto_atom, proto_str, span)?;
        let cmp = self.alloc_temp(span)?;
        self.emit_abc(Opcode::StrictEq, cmp, key_reg, proto_str, span);
        self.emit_jmp_if_true_label(cmp, prototype_label, span);
        self.emit_abc(Opcode::SetElem, obj, key_reg, value, span);
        self.emit_jmp_label(end, span);
        self.bind_label(prototype_label);
        let result = self.js_define_data_property(obj, key_reg, value, span);
        self.bind_label(end);
        self.free_temps(mark);
        result
    }

    fn define_field(
        &mut self,
        obj: u8,
        key: PropKey,
        value: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let atom = self.key_atom(key)?;
        if let Some(slot) = self.ic_slot(atom) {
            self.emit_abc(Opcode::SetPropIc, obj, value, slot, span);
            return Ok(());
        }
        let atom_idx = self.chunk_atom_idx(atom)?;
        let payload = obj as u32 | ((value as u32) << 8) | ((atom_idx as u32) << 16);
        self.emit_ext(ExtOp::DefineDataProp, 0, payload, span);
        Ok(())
    }

    fn js_define_property(
        &mut self,
        target: u8,
        key_reg: u8,
        value_field: Option<(&str, u8)>,
        attrs: (Option<bool>, bool, bool),
        span: Span,
    ) -> Result<(), JsError> {
        let (writable, enumerable, configurable) = attrs;
        let mark = self.temp_mark();
        let object_atom = self.atoms.intern("Object");
        let object_idx = self.chunk_atom_idx(object_atom)?;
        let object_reg = self.alloc_temp(span)?;
        self.emit_abx(Opcode::GetGlobalIc, object_reg, object_idx, span);
        let define_atom = self.atoms.intern("defineProperty");
        let slot = self
            .ic_slot(define_atom)
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "missing inline cache slot"))?;
        let callee_reg = self.alloc_temp(span)?;
        self.emit_abc(Opcode::GetPropIc, callee_reg, object_reg, slot, span);
        let desc_reg = self.alloc_temp(span)?;
        self.emit_abx(Opcode::NewObject, desc_reg, 0, span);
        if let Some((name, value)) = value_field {
            self.define_data_prop_atom(desc_reg, value, name, span)?;
        }
        let truth = self.alloc_temp(span)?;
        self.emit_bool(true, truth, span);
        let falsity = self.alloc_temp(span)?;
        self.emit_bool(false, falsity, span);
        let flag = |on: bool| if on { truth } else { falsity };
        if let Some(on) = writable {
            self.define_data_prop_atom(desc_reg, flag(on), "writable", span)?;
        }
        self.define_data_prop_atom(desc_reg, flag(enumerable), "enumerable", span)?;
        self.define_data_prop_atom(desc_reg, flag(configurable), "configurable", span)?;
        let win = self.alloc_temps(5, span)?;
        self.emit_mov(win, callee_reg, span);
        self.emit_undefined(win + 1, span);
        self.emit_mov(win + 2, target, span);
        self.emit_mov(win + 3, key_reg, span);
        self.emit_mov(win + 4, desc_reg, span);
        self.emit_abc(Opcode::Call, win, 3, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    fn js_define_data_property(
        &mut self,
        target: u8,
        key_reg: u8,
        value: u8,
        span: Span,
    ) -> Result<(), JsError> {
        self.js_define_property(
            target,
            key_reg,
            Some(("value", value)),
            (Some(true), true, true),
            span,
        )
    }

    pub(crate) fn js_define_accessor_property(
        &mut self,
        target: u8,
        key_reg: u8,
        kind: MethodKind,
        value: u8,
        enumerable: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let field = if kind == MethodKind::Set {
            "set"
        } else {
            "get"
        };
        self.js_define_property(
            target,
            key_reg,
            Some((field, value)),
            (None, enumerable, true),
            span,
        )
    }

    fn key_atom(&mut self, key: PropKey) -> Result<Atom, JsError> {
        match key {
            PropKey::Ident(atom) => Ok(atom),
            PropKey::Private(atom) => Ok(private_atom(atom)),
            PropKey::Number(n) => {
                let text = crate::builtins::number_ops::number_to_string(n, 10);
                Ok(self.atoms.intern(&text))
            }
            PropKey::String(id) => {
                let text = self.strings.to_lossy_string(id);
                Ok(self.atoms.intern(&text))
            }
            PropKey::Computed(_) => Err(JsError::new(
                ErrorKind::InternalError,
                "computed key reached key_atom",
            )),
        }
    }
}
