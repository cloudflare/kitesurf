// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Class field, static-entry, metadata, and constructor bytecode helpers.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::scope::Resolved;
use crate::error::{ErrorKind, Span};
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::value::{ChunkId, SymbolId, Value};

use super::private_atom;

#[derive(Clone, Copy)]
pub(super) enum FieldKey {
    Literal(PropKey),
    Computed(Atom),
}

#[derive(Clone, Copy)]
pub(super) struct InstanceField {
    pub key: FieldKey,
    pub value: ExprId,
}

#[derive(Clone, Copy)]
pub(super) enum StaticEntry {
    Field { key: FieldKey, value: ExprId },
    Block { body: Range, span: Span },
}

#[derive(Clone, Copy)]
pub(super) struct PrivateMethodInit {
    pub key: Atom,
    pub binding: Atom,
    pub name: Atom,
    pub length: usize,
}

impl<'a> Compiler<'a> {
    pub(super) fn intern_hidden(&mut self, class_id: ClassId, tag: &str, index: usize) -> Atom {
        let name = format!("\u{0}ks_{}_{}_{}", tag, class_id.0, index);
        self.atoms.intern(&name)
    }

    pub(super) fn local_binding_reg(&self, atom: Atom) -> Result<u8, JsError> {
        self.local_binding(atom)
            .map(|binding| binding.reg)
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "missing hidden class binding"))
    }

    pub(super) fn load_name_to(&mut self, atom: Atom, dst: u8, span: Span) -> Result<(), JsError> {
        match self.resolve_name(atom)? {
            Resolved::Local { reg, .. } => self.emit_mov(dst, reg, span),
            Resolved::WideLocal { slot, .. } => self.emit_get_wide_local(dst, slot, span),
            Resolved::Upval { index, .. } => self.emit_abx(Opcode::GetUpval, dst, index, span),
            Resolved::Global => {
                let idx = self.chunk_atom_idx(atom)?;
                self.emit_abx(Opcode::GetGlobalIc, dst, idx, span);
            }
        }
        Ok(())
    }

    pub(super) fn store_name_reg(
        &mut self,
        atom: Atom,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        match self.resolve_name(atom)? {
            Resolved::Local { reg, .. } => self.emit_mov(reg, value_reg, span),
            Resolved::WideLocal { slot, .. } => self.emit_set_wide_local(value_reg, slot, span),
            Resolved::Upval { index, .. } => {
                self.emit_abx(Opcode::SetUpval, value_reg, index, span)
            }
            Resolved::Global => {
                let idx = self.chunk_atom_idx(atom)?;
                self.emit_ext(ExtOp::SetGlobalIc, value_reg as u16, idx as u32, span);
            }
        }
        Ok(())
    }

    fn emit_atom_string(&mut self, atom: Atom, dst: u8, span: Span) -> Result<(), JsError> {
        self.emit_atom_key_const(atom, dst, span)
    }

    /// Converts a computed class element name to a property key exactly once,
    /// at class definition time. Uses `Object.defineProperty` for non-string
    /// keys so a `Symbol.toPrimitive` result stays a symbol.
    pub(super) fn emit_property_key(&mut self, key_reg: u8, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let type_str = self.alloc_temp(span)?;
        let str_atom = self.atoms.intern("string");
        let str_str = self.alloc_temp(span)?;
        let sym_atom = self.atoms.intern("symbol");
        let sym_str = self.alloc_temp(span)?;
        let cmp = self.alloc_temp(span)?;
        self.emit_ext(ExtOp::TypeOf, type_str as u16, key_reg as u32, span);
        self.emit_atom_string(str_atom, str_str, span)?;
        self.emit_abc(Opcode::StrictEq, cmp, type_str, str_str, span);
        let done = self.new_label();
        self.emit_jmp_if_true_label(cmp, done, span);
        self.emit_atom_string(sym_atom, sym_str, span)?;
        self.emit_abc(Opcode::StrictEq, cmp, type_str, sym_str, span);
        self.emit_jmp_if_true_label(cmp, done, span);
        let obj = self.alloc_temp(span)?;
        self.emit_abx(Opcode::NewObject, obj, 0, span);
        self.js_define_property(obj, key_reg, None, (None, false, false), span)?;
        let win = self.alloc_temps(3, span)?;
        let reflect_atom = self.atoms.intern("Reflect");
        let idx = self.chunk_atom_idx(reflect_atom)?;
        self.emit_abx(Opcode::GetGlobalIc, win + 1, idx, span);
        let own_atom = self.atoms.intern("ownKeys");
        let own_key = self.alloc_temp(span)?;
        self.emit_atom_string(own_atom, own_key, span)?;
        self.emit_abc(Opcode::GetElem, win, win + 1, own_key, span);
        self.emit_mov(win + 2, obj, span);
        self.emit_abc(Opcode::Call, win, 1, 0, span);
        let zero = self.alloc_temp(span)?;
        self.emit_number(zero, 0.0, span)?;
        self.emit_abc(Opcode::GetElem, key_reg, win, zero, span);
        self.bind_label(done);
        self.free_temps(mark);
        Ok(())
    }

    /// Derives a function name from a runtime property key value (string or symbol).
    pub(super) fn emit_key_name(
        &mut self,
        key_reg: u8,
        dst: u8,
        kind: MethodKind,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let type_str = self.alloc_temp(span)?;
        let sym_atom = self.atoms.intern("symbol");
        let sym_str = self.alloc_temp(span)?;
        let cmp = self.alloc_temp(span)?;
        self.emit_ext(ExtOp::TypeOf, type_str as u16, key_reg as u32, span);
        self.emit_atom_string(sym_atom, sym_str, span)?;
        self.emit_abc(Opcode::StrictEq, cmp, type_str, sym_str, span);
        let non_symbol = self.new_label();
        let end = self.new_label();
        self.emit_jmp_if_false_label(cmp, non_symbol, span);
        let open_atom = self.atoms.intern("[");
        let open = self.alloc_temp(span)?;
        self.emit_atom_string(open_atom, open, span)?;
        let empty_atom = self.atoms.intern("");
        let empty = self.alloc_temp(span)?;
        self.emit_atom_string(empty_atom, empty, span)?;
        let close_atom = self.atoms.intern("]");
        let close = self.alloc_temp(span)?;
        self.emit_atom_string(close_atom, close, span)?;
        let desc_atom = self.atoms.intern("description");
        let desc_key = self.alloc_temp(span)?;
        self.emit_atom_string(desc_atom, desc_key, span)?;
        let desc = self.alloc_temp(span)?;
        self.emit_abc(Opcode::GetElem, desc, key_reg, desc_key, span);
        let undef = self.alloc_temp(span)?;
        self.emit_undefined(undef, span);
        self.emit_abc(Opcode::StrictEq, cmp, desc, undef, span);
        let no_desc = self.new_label();
        let join = self.new_label();
        self.emit_jmp_if_true_label(cmp, no_desc, span);
        let bracket = self.alloc_temp(span)?;
        self.emit_abc(Opcode::Add, bracket, open, desc, span);
        self.emit_abc(Opcode::Add, dst, bracket, close, span);
        self.emit_jmp_label(join, span);
        self.bind_label(no_desc);
        self.emit_mov(dst, empty, span);
        self.bind_label(join);
        self.emit_jmp_label(end, span);
        self.bind_label(non_symbol);
        self.emit_mov(dst, key_reg, span);
        self.bind_label(end);
        self.prepend_method_prefix(dst, kind, span)?;
        self.free_temps(mark);
        Ok(())
    }

    fn prepend_method_prefix(
        &mut self,
        value_reg: u8,
        kind: MethodKind,
        span: Span,
    ) -> Result<(), JsError> {
        let prefix = match kind {
            MethodKind::Get => "get ",
            MethodKind::Set => "set ",
            _ => return Ok(()),
        };
        let mark = self.temp_mark();
        let prefix_atom = self.atoms.intern(prefix);
        let prefix_reg = self.alloc_temp(span)?;
        self.emit_atom_string(prefix_atom, prefix_reg, span)?;
        let out = self.alloc_temp(span)?;
        self.emit_abc(Opcode::Add, out, prefix_reg, value_reg, span);
        self.emit_mov(value_reg, out, span);
        self.free_temps(mark);
        Ok(())
    }

    fn define_function_prop(
        &mut self,
        func_reg: u8,
        key_atom: Atom,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let key_reg = self.alloc_temp(span)?;
        let result = self
            .emit_atom_string(key_atom, key_reg, span)
            .and_then(|_| {
                self.js_define_property(
                    func_reg,
                    key_reg,
                    Some(("value", value_reg)),
                    (Some(false), false, true),
                    span,
                )
            });
        self.free_temps(mark);
        result
    }

    fn define_function_prop_reg(
        &mut self,
        func_reg: u8,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let key_atom = self.atoms.intern("name");
        self.define_function_prop(func_reg, key_atom, value_reg, span)
    }

    pub(super) fn apply_length(
        &mut self,
        func_reg: u8,
        length: usize,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let len_reg = self.alloc_temp(span)?;
        let result = self
            .emit_number(len_reg, length as f64, span)
            .and_then(|_| {
                let key_atom = self.atoms.intern("length");
                self.define_function_prop(func_reg, key_atom, len_reg, span)
            });
        self.free_temps(mark);
        result
    }

    pub(super) fn apply_name_atom(
        &mut self,
        func_reg: u8,
        name: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let name_reg = self.alloc_temp(span)?;
        let result = self
            .emit_atom_string(name, name_reg, span)
            .and_then(|_| self.define_function_prop_reg(func_reg, name_reg, span));
        self.free_temps(mark);
        result
    }

    pub(super) fn apply_class_metadata(
        &mut self,
        class_reg: u8,
        name: Option<Atom>,
        length: usize,
        proto_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        self.apply_length(class_reg, length, span)?;
        if let Some(name) = name {
            self.apply_name_atom(class_reg, name, span)?;
        }
        let mark = self.temp_mark();
        let key_reg = self.alloc_temp(span)?;
        let key_atom = self.atoms.intern("prototype");
        let result = self
            .emit_atom_string(key_atom, key_reg, span)
            .and_then(|_| {
                self.js_define_property(
                    class_reg,
                    key_reg,
                    Some(("value", proto_reg)),
                    (Some(false), false, false),
                    span,
                )
            });
        self.free_temps(mark);
        result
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

    pub(super) fn function_length(&self, params: Range) -> usize {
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

    pub(super) fn apply_method_metadata(
        &mut self,
        key: FieldKey,
        kind: MethodKind,
        func: FnId,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let params = self.arena.functions[func.0 as usize].params;
        let length = self.function_length(params);
        self.apply_length(value_reg, length, span)?;
        match key {
            FieldKey::Literal(prop_key) => {
                let Some(base) = self.field_key_name_atom(FieldKey::Literal(prop_key)) else {
                    return Ok(());
                };
                let name = if matches!(kind, MethodKind::Get | MethodKind::Set) {
                    let prefix = if kind == MethodKind::Get {
                        "get "
                    } else {
                        "set "
                    };
                    let text = format!("{}{}", prefix, self.atoms.resolve(base).unwrap_or(""));
                    self.atoms.intern(&text)
                } else {
                    base
                };
                self.apply_name_atom(value_reg, name, span)
            }
            FieldKey::Computed(atom) => {
                let mark = self.temp_mark();
                let key_reg = self.alloc_temp(span)?;
                let name_reg = self.alloc_temp(span)?;
                let result = self
                    .load_name_to(atom, key_reg, span)
                    .and_then(|_| self.emit_key_name(key_reg, name_reg, kind, span))
                    .and_then(|_| self.define_function_prop_reg(value_reg, name_reg, span));
                self.free_temps(mark);
                result
            }
        }
    }

    pub(super) fn set_field_function_metadata(
        &mut self,
        value_expr: ExprId,
        key: FieldKey,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if value_expr.is_none() {
            return Ok(());
        }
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
        if let Some(length) = length {
            self.apply_length(value_reg, length, span)?;
        }
        if value_expr.is_none() || !self.is_anonymous_function_definition(value_expr) {
            return Ok(());
        }
        match key {
            FieldKey::Literal(_) => {
                if let Some(name) = self.field_key_name_atom(key) {
                    self.apply_name_atom(value_reg, name, span)?;
                }
                Ok(())
            }
            FieldKey::Computed(atom) => {
                let mark = self.temp_mark();
                let key_reg = self.alloc_temp(span)?;
                let name_reg = self.alloc_temp(span)?;
                let result = self
                    .load_name_to(atom, key_reg, span)
                    .and_then(|_| self.emit_key_name(key_reg, name_reg, MethodKind::Method, span))
                    .and_then(|_| self.define_function_prop_reg(value_reg, name_reg, span));
                self.free_temps(mark);
                result
            }
        }
    }

    pub(super) fn define_instance_literal_field(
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

    pub(super) fn patch_constructor_fields(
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
        let atom_idx = push_chunk_atom(body, hidden)?;
        let scratch1 = body.max_regs;
        let scratch2 = scratch1 + 1;
        let scratch3 = scratch1 + 2;
        if scratch3 >= 254 {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "class constructor register overflow",
            ));
        }
        body.max_regs = scratch3 + 1;
        let load = hidden_field_load(scratch3 as u8, atom_idx);
        let insert = [
            encode_abx(Opcode::Mov, scratch1 as u8, scratch3),
            encode_abx(Opcode::Mov, scratch2 as u8, 0),
            encode_abc(Opcode::Call, scratch1 as u8, 0, 0),
        ];
        if empty_derived {
            let prefix = [
                load[0],
                load[1],
                encode_abx(Opcode::Ext, ExtOp::SuperConstruct as u8, 0),
                0,
                insert[0],
                insert[1],
                insert[2],
            ];
            prepend_code(body, &prefix, span);
            return Ok(());
        }
        if body.flags.has(ChunkFlags::DERIVED_CTOR) {
            prepend_code(body, &load, span);
            return insert_fields_after_super(body, &insert, span);
        }
        let prefix = [load[0], load[1], insert[0], insert[1], insert[2]];
        prepend_code(body, &prefix, span);
        Ok(())
    }

    pub(super) fn emit_bind_receiver(
        &mut self,
        dst: u8,
        func_reg: u8,
        receiver_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(3, span)?;
        let bind_atom = self.atoms.intern("bind");
        let key_reg = self.alloc_temp(span)?;
        let result = self.emit_atom_string(bind_atom, key_reg, span).map(|_| {
            self.emit_abc(Opcode::GetElem, base, func_reg, key_reg, span);
            self.emit_mov(base + 1, func_reg, span);
            self.emit_mov(base + 2, receiver_reg, span);
            self.emit_abc(Opcode::Call, base, 1, 0, span);
            self.emit_mov(dst, base, span);
        });
        self.free_temps(mark);
        result
    }

    pub(super) fn define_private_readonly_prop(
        &mut self,
        target_reg: u8,
        raw_atom: Atom,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let key_reg = self.alloc_temp(span)?;
        let atom = private_atom(raw_atom);
        let Some(symbol) = atom.symbol_id() else {
            self.free_temps(mark);
            return Err(JsError::new(
                ErrorKind::InternalError,
                "private key is not a symbol",
            ));
        };
        let value = Value::from_symbol(SymbolId(symbol.0));
        let result = self.emit_const_value(key_reg, value, span).and_then(|_| {
            self.js_define_property(
                target_reg,
                key_reg,
                Some(("value", value_reg)),
                (Some(false), false, false),
                span,
            )
        });
        self.free_temps(mark);
        result
    }

    pub(super) fn chunk_uses_private_env(&self, chunk: ChunkId) -> bool {
        let Some(body) = self.chunks.get(chunk).and_then(|entry| entry.as_resident()) else {
            return false;
        };
        let mut pc = 0usize;
        while pc < body.code.len() {
            let word = body.code[pc];
            if decode_op(word) == Opcode::Ext {
                let sub = decode_a(word);
                if sub == ExtOp::GetPrivate as u8
                    || sub == ExtOp::SetPrivate as u8
                    || sub == ExtOp::HasPrivate as u8
                    || sub == ExtOp::GetSuperProp as u8
                    || sub == ExtOp::SetSuperProp as u8
                {
                    return true;
                }
            }
            pc += instruction_width(word);
        }
        body.child_chunks
            .iter()
            .any(|&child| self.chunk_uses_private_env(child))
    }

    pub(super) fn define_member_key(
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

    pub(super) fn define_field_key(
        &mut self,
        obj: u8,
        key: FieldKey,
        value: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if let FieldKey::Literal(prop_key) = key
            && matches!(prop_key, PropKey::Private(_))
        {
            return self.define_field(obj, prop_key, value, span);
        }
        match key {
            FieldKey::Computed(atom) => {
                let key_reg = self.local_binding_reg(atom)?;
                self.js_define_data_property(obj, key_reg, value, span)
            }
            FieldKey::Literal(prop_key) => {
                let atom = self.key_atom(prop_key)?;
                let mark = self.temp_mark();
                let key_reg = self.alloc_temp(span)?;
                let result = self
                    .emit_atom_key_const(atom, key_reg, span)
                    .and_then(|_| self.js_define_data_property(obj, key_reg, value, span));
                self.free_temps(mark);
                result
            }
        }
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

    pub(super) fn js_define_property(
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

    pub(super) fn js_define_data_property(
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

    pub(super) fn key_atom(&mut self, key: PropKey) -> Result<Atom, JsError> {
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

fn push_chunk_atom(body: &mut ChunkBody, atom: Atom) -> Result<u16, JsError> {
    if let Some(index) = body.atoms.iter().position(|&entry| entry == atom) {
        return Ok(index as u16);
    }
    if body.atoms.len() >= u16::MAX as usize {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "class chunk table overflow",
        ));
    }
    body.atoms.push(atom);
    Ok((body.atoms.len() - 1) as u16)
}

fn hidden_field_load(dst: u8, atom_idx: u16) -> [u32; 2] {
    [
        encode_abx(Opcode::Ext, ExtOp::GetPrivate as u8, u16::from(dst)),
        (atom_idx as u32) << 8,
    ]
}

fn prepend_code(body: &mut ChunkBody, prefix: &[u32], span: Span) {
    body.code.splice(0..0, prefix.iter().copied());
    body.spans
        .splice(0..0, core::iter::repeat_n(span, prefix.len()));
    let shift = prefix.len() as u32;
    for handler in &mut body.handlers {
        handler.try_start += shift;
        handler.try_end += shift;
        handler.handler_pc += shift;
    }
}

fn sign_extend_24(value: u32) -> i64 {
    ((value as i32) << 8 >> 8) as i64
}

fn instruction_width(word: u32) -> usize {
    match decode_op(word) {
        Opcode::Ext
        | Opcode::BinaryConst
        | Opcode::LtJmpFalseImm
        | Opcode::LeJmpFalseImm
        | Opcode::EqJmpFalseImm
        | Opcode::AddIntImmJmp => 2,
        _ => 1,
    }
}

fn jump_target(old_code: &[u32], pc: usize, word: u32) -> Option<i64> {
    match decode_op(word) {
        Opcode::Jmp => Some(pc as i64 + 1 + i64::from(decode_sjx(word))),
        Opcode::JmpIfFalse | Opcode::JmpIfTrue => Some(pc as i64 + 1 + i64::from(decode_sbx(word))),
        Opcode::LtJmpFalse | Opcode::LeJmpFalse | Opcode::EqJmpFalse => {
            Some(pc as i64 + 1 + i64::from(decode_imm8(word)))
        }
        Opcode::LtJmpFalseImm
        | Opcode::LeJmpFalseImm
        | Opcode::EqJmpFalseImm
        | Opcode::AddIntImmJmp => Some(pc as i64 + 2 + sign_extend_24(old_code[pc + 1])),
        Opcode::Ext => {
            let sub = decode_a(word);
            if sub == ExtOp::IterNext as u8
                || sub == ExtOp::ForInNext as u8
                || sub == ExtOp::JmpIfNullish as u8
                || sub == ExtOp::JmpIfNotNullish as u8
            {
                Some(pc as i64 + 2 + sign_extend_24(old_code[pc + 1]))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Inserts `insert` immediately after every `SuperConstruct` instruction. The
/// constructor chunk is already finalized, so jumps and handlers are relocated
/// through an old-to-new word index map.
fn insert_fields_after_super(
    body: &mut ChunkBody,
    insert: &[u32],
    span: Span,
) -> Result<(), JsError> {
    let old_code = core::mem::take(&mut body.code);
    let old_spans = core::mem::take(&mut body.spans);
    let old_len = old_code.len();
    let mut new_code: Vec<u32> = Vec::with_capacity(old_len + insert.len() * 2);
    let mut new_spans: Vec<Span> = Vec::with_capacity(old_len + insert.len() * 2);
    let mut map: Vec<u32> = vec![0; old_len + 1];
    let mut jumps: Vec<(usize, i64)> = Vec::new();
    let mut i = 0usize;
    while i < old_len {
        map[i] = new_code.len() as u32;
        let word = old_code[i];
        let op = decode_op(word);
        let width = instruction_width(word);
        let target = jump_target(&old_code, i, word);
        let new_pc = new_code.len();
        for offset in 0..width {
            if i + offset < old_len {
                new_code.push(old_code[i + offset]);
                new_spans.push(old_spans.get(i + offset).copied().unwrap_or(span));
            }
        }
        if let Some(old_target) = target {
            jumps.push((new_pc, old_target));
        }
        if op == Opcode::Ext && decode_a(word) == ExtOp::SuperConstruct as u8 {
            for &ins in insert {
                new_code.push(ins);
                new_spans.push(span);
            }
        }
        i += width;
    }
    map[old_len] = new_code.len() as u32;
    for (new_pc, old_target) in jumps {
        let target = map
            .get(old_target.max(0) as usize)
            .copied()
            .unwrap_or(new_code.len() as u32) as i64;
        let header = new_code[new_pc];
        match decode_op(header) {
            Opcode::Jmp => {
                let delta = target - (new_pc as i64 + 1);
                new_code[new_pc] = encode_sjx(Opcode::Jmp, delta as i32);
            }
            Opcode::JmpIfFalse | Opcode::JmpIfTrue => {
                let delta = target - (new_pc as i64 + 1);
                new_code[new_pc] =
                    encode_abx(decode_op(header), decode_a(header), delta as i16 as u16);
            }
            Opcode::LtJmpFalse | Opcode::LeJmpFalse | Opcode::EqJmpFalse => {
                let delta = target - (new_pc as i64 + 1);
                new_code[new_pc] = encode_abci(
                    decode_op(header),
                    decode_a(header),
                    decode_b(header),
                    delta as i8,
                );
            }
            Opcode::Ext
            | Opcode::LtJmpFalseImm
            | Opcode::LeJmpFalseImm
            | Opcode::EqJmpFalseImm
            | Opcode::AddIntImmJmp => {
                let delta = (target - (new_pc as i64 + 2)) as i32;
                if new_pc + 1 < new_code.len() {
                    new_code[new_pc + 1] =
                        (new_code[new_pc + 1] & 0xFF00_0000) | ((delta as u32) & 0x00FF_FFFF);
                }
            }
            _ => {}
        }
    }
    for handler in &mut body.handlers {
        handler.try_start = map
            .get(handler.try_start as usize)
            .copied()
            .unwrap_or(handler.try_start);
        handler.try_end = map
            .get(handler.try_end as usize)
            .copied()
            .unwrap_or(handler.try_end);
        handler.handler_pc = map
            .get(handler.handler_pc as usize)
            .copied()
            .unwrap_or(handler.handler_pc);
    }
    body.code = new_code;
    body.spans = new_spans;
    Ok(())
}

#[cfg(test)]
mod tests {
    fn run(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn derived_fields_ignore_base_return_and_custom_new_target() {
        let base = "class A { constructor() { return { base: 1 }; } } class B extends A { field = 2; } var b = new B(); [b.base, b.field].join(',')";
        assert_eq!(run(base), "1,2");
        let target = "class A { constructor(v) { this.v = v; } } class B extends A { field = 2; } function C() {} var o = Reflect.construct(B, [5], C); [o.v, o.field, Object.getPrototypeOf(o) === C.prototype].join(',')";
        assert_eq!(run(target), "5,2,true");
    }

    #[test]
    fn static_fields_use_create_data_property() {
        let src = "var log = []; class Base { static set x(v) { log.push('setter'); } static ro = 1; } Object.defineProperty(Base, 'ro', { value: 1, writable: false, configurable: false }); class C extends Base { static x = 2; static ro = 3; static ['k'] = 4; } var dx = Object.getOwnPropertyDescriptor(C, 'x'); var dro = Object.getOwnPropertyDescriptor(C, 'ro'); [dx.value, dx.writable, dx.enumerable, dx.configurable, dro.value, C.k, log.length].join(',')";
        assert_eq!(run(src), "2,true,true,true,3,4,0");
    }

    #[test]
    fn boa_class_try_matches_expected_checksum() {
        let text = include_str!("../../../../scripts/hotpath/boa-cases.mjs");
        let marker = "const classTrySource = `";
        let start = text.find(marker).expect("classTry marker") + marker.len();
        let end = start + text[start..].find('`').expect("classTry end");
        assert_eq!(run(&text[start..end]), "433786746");
    }
}
