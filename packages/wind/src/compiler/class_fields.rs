// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Class field, static-entry, metadata, and constructor bytecode helpers.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::scope::Resolved;
use crate::error::{ErrorKind, Span, push_u64};
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::value::ChunkId;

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
    pub kind: MethodKind,
}

impl<'a> Compiler<'a> {
    #[optimize(size)]
    pub(crate) fn intern_hidden(&mut self, class_id: ClassId, tag: &str, index: usize) -> Atom {
        let mut name = String::with_capacity(tag.len() + 24);
        name.push_str("\u{0}ks_");
        name.push_str(tag);
        name.push('_');
        push_u64(&mut name, u64::from(class_id.0));
        name.push('_');
        push_u64(&mut name, index as u64);
        self.atoms.intern(&name)
    }

    #[optimize(size)]
    pub(super) fn local_binding_slot(&self, atom: Atom) -> Result<(u8, Option<u16>), JsError> {
        self.local_binding(atom)
            .map(|binding| (binding.reg, binding.wide_slot))
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "missing hidden class binding"))
    }

    #[optimize(size)]
    pub(crate) fn load_name_to(&mut self, atom: Atom, dst: u8, span: Span) -> Result<(), JsError> {
        match self.resolve_static(atom)? {
            Resolved::Local { reg, .. } => self.emit_mov(dst, reg, span),
            Resolved::WideLocal { slot, .. } => self.emit_get_wide_local(dst, slot, span),
            Resolved::Upval { index, .. } => self.emit_abx(Opcode::GetUpval, dst, index, span),
            Resolved::Global => {
                let target = self.global_atom(atom);
                let idx = self.chunk_atom_idx(target)?;
                self.emit_abx(Opcode::GetGlobalIc, dst, idx, span);
            }
            Resolved::Dynamic { .. } => {
                return Err(JsError::new(
                    ErrorKind::InternalError,
                    "class binding resolved dynamically",
                ));
            }
        }
        Ok(())
    }

    /// Derives a function name from a runtime property key value (string or symbol).
    #[optimize(size)]
    pub(super) fn emit_key_name(
        &mut self,
        key_reg: u8,
        dst: u8,
        kind: MethodKind,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(10, span)?;
        let (type_str, sym_str, cmp, open, empty, close, desc_key, desc, undef, bracket) = (
            base,
            base + 1,
            base + 2,
            base + 3,
            base + 4,
            base + 5,
            base + 6,
            base + 7,
            base + 8,
            base + 9,
        );
        let sym_atom = self.atoms.intern("symbol");
        self.emit_ext(ExtOp::TypeOf, type_str as u16, key_reg as u32, span);
        self.emit_atom_key_const(sym_atom, sym_str, span)?;
        self.emit_abc(Opcode::StrictEq, cmp, type_str, sym_str, span);
        let non_symbol = self.new_label();
        let end = self.new_label();
        self.emit_jmp_if_false_label(cmp, non_symbol, span);
        let open_atom = self.atoms.intern("[");
        self.emit_atom_key_const(open_atom, open, span)?;
        let empty_atom = self.atoms.intern("");
        self.emit_atom_key_const(empty_atom, empty, span)?;
        let close_atom = self.atoms.intern("]");
        self.emit_atom_key_const(close_atom, close, span)?;
        let desc_atom = self.atoms.intern("description");
        self.emit_atom_key_const(desc_atom, desc_key, span)?;
        self.emit_abc(Opcode::GetElem, desc, key_reg, desc_key, span);
        self.emit_undefined(undef, span);
        self.emit_abc(Opcode::StrictEq, cmp, desc, undef, span);
        let no_desc = self.new_label();
        let join = self.new_label();
        self.emit_jmp_if_true_label(cmp, no_desc, span);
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
        let prefix = match kind {
            MethodKind::Get => Some("get "),
            MethodKind::Set => Some("set "),
            _ => None,
        };
        if let Some(prefix) = prefix {
            let prefix_mark = self.temp_mark();
            let prefix_atom = self.atoms.intern(prefix);
            let prefix_reg = self.alloc_temp(span)?;
            self.emit_atom_key_const(prefix_atom, prefix_reg, span)?;
            let out = self.alloc_temp(span)?;
            self.emit_abc(Opcode::Add, out, prefix_reg, dst, span);
            self.emit_mov(dst, out, span);
            self.free_temps(prefix_mark);
        }
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
    fn define_function_prop(
        &mut self,
        func_reg: u8,
        key_atom: Atom,
        value_reg: u8,
        attributes: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let key_reg = self.alloc_temp(span)?;
        let result = self
            .emit_atom_key_const(key_atom, key_reg, span)
            .and_then(|_| self.emit_descriptor(func_reg, key_reg, value_reg, attributes, span));
        self.free_temps(mark);
        result
    }

    #[optimize(size)]
    pub(super) fn define_function_prop_reg(
        &mut self,
        func_reg: u8,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let key_atom = self.atoms.intern("name");
        let attributes = PropertyFlags::CONFIGURABLE.0;
        self.define_function_prop(func_reg, key_atom, value_reg, attributes, span)
    }

    #[optimize(size)]
    fn define_computed_name(
        &mut self,
        value_reg: u8,
        key_reg: u8,
        kind: MethodKind,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let name_reg = self.alloc_temp(span)?;
        let result = self
            .emit_key_name(key_reg, name_reg, kind, span)
            .and_then(|_| self.define_function_prop_reg(value_reg, name_reg, span));
        self.free_temps(mark);
        result
    }

    #[optimize(size)]
    fn apply_computed_key_name(
        &mut self,
        atom: Atom,
        kind: MethodKind,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let key_reg = self.alloc_temp(span)?;
        let result = self
            .load_name_to(atom, key_reg, span)
            .and_then(|_| self.define_computed_name(value_reg, key_reg, kind, span));
        self.free_temps(mark);
        result
    }

    #[optimize(size)]
    pub(crate) fn apply_computed_member_name(
        &mut self,
        value_reg: u8,
        key_reg: u8,
        kind: MethodKind,
        span: Span,
    ) -> Result<(), JsError> {
        self.define_computed_name(value_reg, key_reg, kind, span)
    }

    #[optimize(size)]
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
                let attributes = PropertyFlags::CONFIGURABLE.0;
                self.define_function_prop(func_reg, key_atom, len_reg, attributes, span)
            });
        self.free_temps(mark);
        result
    }

    #[optimize(size)]
    pub(super) fn apply_name_atom(
        &mut self,
        func_reg: u8,
        name: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let name_reg = self.alloc_temp(span)?;
        let result = self
            .emit_atom_key_const(name, name_reg, span)
            .and_then(|_| self.define_function_prop_reg(func_reg, name_reg, span));
        self.free_temps(mark);
        result
    }

    #[optimize(size)]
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
        let key_atom = self.atoms.intern("prototype");
        let attributes = PropertyFlags::NONE.0;
        self.define_function_prop(class_reg, key_atom, proto_reg, attributes, span)
    }

    #[optimize(size)]
        Some(match key {
            PropKey::Ident(atom) => atom,
            PropKey::String(id) => {
                self.atoms.intern(&text)
            }
            PropKey::Number(number) => {
                self.atoms.intern(&name)
            }
            _ => return None,
        })
    }

    #[optimize(size)]
    fn field_key_name_atom(&mut self, key: FieldKey) -> Option<Atom> {
        match key {
            FieldKey::Literal(PropKey::Private(atom)) => {
                let text = self.atoms.resolve(atom).unwrap_or("");
                let mut name = String::with_capacity(text.len() + 1);
                name.push('#');
                name.push_str(text);
                Some(self.atoms.intern(&name))
            }
            FieldKey::Literal(key) => self.simple_key_atom(key),
            FieldKey::Computed(_) => None,
        }
    }

    #[optimize(size)]
        let length = u16::try_from(self.function_length(params))
            .map_err(|_| JsError::new(ErrorKind::InternalError, "too many function parameters"))?;
    #[optimize(size)]
    pub(crate) fn function_length(&self, params: Range) -> usize {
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

    #[optimize(size)]
    pub(super) fn apply_method_metadata(
        &mut self,
        key: FieldKey,
        kind: MethodKind,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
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
                    let base_text = self.atoms.resolve(base).unwrap_or("");
                    let mut text = String::with_capacity(prefix.len() + base_text.len());
                    text.push_str(prefix);
                    text.push_str(base_text);
                    self.atoms.intern(&text)
                } else {
                    base
                };
                self.apply_name_atom(value_reg, name, span)
            }
            FieldKey::Computed(atom) => self.apply_computed_key_name(atom, kind, value_reg, span),
        }
    }

    #[optimize(size)]
    pub(super) fn set_field_function_metadata(
        &mut self,
        value_expr: ExprId,
        key: FieldKey,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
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
                self.apply_computed_key_name(atom, MethodKind::Method, value_reg, span)
            }
        }
    }

    #[optimize(size)]
    pub(super) fn define_instance_literal_field(
        &mut self,
        key: PropKey,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if let PropKey::Private(raw) = key {
            return self.emit_private_define(0, raw, value_reg, 0, span);
        }
    #[optimize(size)]
        let atom = self.key_atom(key)?;
        let key_reg = self.alloc_temp(span)?;
        let result = self.emit_atom_key_const(atom, key_reg, span).and_then(|_| {
            let attributes = PropertyFlags::DEFAULT.0;
            self.emit_descriptor(obj, key_reg, value, attributes, span)
        });
        self.free_temps(mark);
        result
    }

    #[optimize(size)]
    fn load_hidden_key(&mut self, atom: Atom, span: Span) -> Result<u8, JsError> {
        let (stored, wide) = self.local_binding_slot(atom)?;
        match wide {
            Some(slot) => {
                let tmp = self.alloc_temp(span)?;
                self.emit_get_wide_local(tmp, slot, span);
                Ok(tmp)
            }
            None => Ok(stored),
        }
    }

    #[optimize(size)]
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
                let key_reg = self.load_hidden_key(atom, span)?;
                let result = if accessor {
                } else {
                    let payload = obj as u32 | ((key_reg as u32) << 8) | ((value as u32) << 16);
                    self.emit_ext(ExtOp::DefineComputedProp, 0, payload, span);
                    Ok(())
                };
                self.free_temps(mark);
                result?;
            }
            FieldKey::Literal(PropKey::Private(raw)) => {
                let mode = crate::compiler::private_names::private_member_mode(kind);
                self.emit_private_define(obj, raw, value, mode, span)?;
            }
            FieldKey::Literal(key) if accessor => {
                let mark = self.temp_mark();
                let atom = self.key_atom(key)?;
                let key_reg = self.alloc_temp(span)?;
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

    #[optimize(size)]
    pub(super) fn define_field_key(
        &mut self,
        obj: u8,
        key: FieldKey,
        value: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if let FieldKey::Literal(PropKey::Private(raw)) = key {
            return self.emit_private_define(obj, raw, value, 0, span);
        }
        match key {
            FieldKey::Computed(atom) => {
                let mark = self.temp_mark();
                let key_reg = self.load_hidden_key(atom, span)?;
                let attributes = PropertyFlags::DEFAULT.0;
                let result = self.emit_descriptor(obj, key_reg, value, attributes, span);
                self.free_temps(mark);
                result
            }
        }
    }

    #[optimize(size)]
        &mut self,
        target: u8,
        span: Span,
    ) -> Result<(), JsError> {
        Ok(())
    }

    #[optimize(size)]
        &mut self,
        target: u8,
        kind: MethodKind,
        value: u8,
        enumerable: bool,
        span: Span,
    ) -> Result<(), JsError> {
    }

    #[optimize(size)]
    pub(super) fn key_atom(&mut self, key: PropKey) -> Result<Atom, JsError> {
        match key {
            PropKey::Private(atom) => Ok(private_atom(atom)),
            _ => self.simple_key_atom(key).ok_or_else(|| {
                JsError::new(ErrorKind::InternalError, "computed key reached key_atom")
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    fn run(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn each_super_call_defines_the_fields_even_after_the_registers_were_reused() {
        let src = "var n = 0; class A { constructor(o) { return o; } } \
            class B extends A { f = ++n; constructor(a, b) { \
                super(a); let x = [1, 2, 3].map((v) => v * 2); \
                try { super(b); } catch (e) { x.push(e.name); } return { x }; } } \
            var p = {}, q = {}; var r = new B(p, q); [p.f, q.f, n, r.x].join()";
        assert_eq!(run(src), "1,,1,2,4,6,ReferenceError");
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
