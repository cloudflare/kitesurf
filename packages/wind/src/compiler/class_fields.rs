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

use super::class_fields_patch::{
    hidden_field_load, insert_fields_after_super, instruction_width, prepend_code, push_chunk_atom,
};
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

    pub(super) fn local_binding_slot(&self, atom: Atom) -> Result<(u8, Option<u16>), JsError> {
        self.local_binding(atom)
            .map(|binding| (binding.reg, binding.wide_slot))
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
        let fast_regs = self.chunks.fast_regs(chunk).ok_or_else(|| {
            JsError::new(
                ErrorKind::InternalError,
                "missing constructor fast register high-water",
            )
        })?;
        let body = self
            .chunks
            .get_mut(chunk)
            .and_then(|entry| entry.as_resident_mut())
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "constructor chunk missing"))?;
        let atom_idx = push_chunk_atom(body, hidden)?;
        let scratch1 = fast_regs.max(1);
        let scratch2 = scratch1 + 1;
        let scratch3 = scratch1 + 2;
        if scratch3 >= 254 {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "class constructor register overflow",
            ));
        }
        body.max_regs = body.max_regs.max(scratch3 + 1);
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
                let mark = self.temp_mark();
                let (stored, wide) = self.local_binding_slot(atom)?;
                let key_reg = match wide {
                    Some(slot) => {
                        let tmp = self.alloc_temp(span)?;
                        self.emit_get_wide_local(tmp, slot, span);
                        tmp
                    }
                    None => stored,
                };
                let result = if accessor {
                    self.js_define_accessor_property(obj, key_reg, kind, value, false, span)
                } else {
                    let payload = obj as u32 | ((key_reg as u32) << 8) | ((value as u32) << 16);
                    self.emit_ext(ExtOp::DefineComputedProp, 0, payload, span);
                    Ok(())
                };
                self.free_temps(mark);
                result?;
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
                let mark = self.temp_mark();
                let (stored, wide) = self.local_binding_slot(atom)?;
                let key_reg = match wide {
                    Some(slot) => {
                        let tmp = self.alloc_temp(span)?;
                        self.emit_get_wide_local(tmp, slot, span);
                        tmp
                    }
                    None => stored,
                };
                let result = self.js_define_data_property(obj, key_reg, value, span);
                self.free_temps(mark);
                result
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
