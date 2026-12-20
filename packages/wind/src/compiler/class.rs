// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Class declaration and expression codegen using `CreateClass` and property ops.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::scope::BindingKind;
use crate::parser::PError as JsError;
use crate::error::{ErrorKind, Span};
use crate::parser::ast::*;

const PRIVATE_SYMBOL_BIT: u32 = 0x4000_0000;

fn private_atom(atom: Atom) -> Atom {
    Atom::from_symbol(crate::value::SymbolId(atom.0 | PRIVATE_SYMBOL_BIT))
}

impl<'a> Compiler<'a> {
    pub(crate) fn compile_class_into(
        &mut self,
        class_id: ClassId,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let parent = self.cur;
        let node = &self.arena.classes[class_id.0 as usize];
        let heritage = node.heritage;
        let elems = node.elems;
        let derived = !heritage.is_none();
        let mark = self.temp_mark();
        let mut heritage_reg = 0xFFFFu16;
        if derived {
            let reg = self.alloc_temp(span)?;
            self.compile_expr_to(heritage, reg)?;
            heritage_reg = u16::from(reg);
        }
        let ctor_id = self
            .arena
            .class_elems(elems)
            .iter()
            .find_map(|elem| match elem {
                ClassElementAst::Method {
                    kind: MethodKind::Constructor,
                    is_static: false,
                    func,
                    ..
                } => Some(*func),
                _ => None,
            });
        let mut ctor_flags = if derived {
            ChunkFlags::DERIVED_CTOR
        } else {
            ChunkFlags::CONSTRUCTOR
        };
        if self.ctx().strict {
            ctor_flags |= ChunkFlags::STRICT;
        }
        let instance_fields: Vec<(PropKey, ExprId)> = self
            .arena
            .class_elems(elems)
            .iter()
            .filter_map(|elem| match elem {
                ClassElementAst::Field {
                    key,
                    value,
                    is_static: false,
                    ..
                } => Some((*key, *value)),
                _ => None,
            })
            .collect();
        let ctor_chunk = match ctor_id {
            Some(func) => {
                self.compile_child_constructor(func, parent, ctor_flags, &instance_fields)?
            }
            None => {
                self.compile_child_empty_constructor(parent, derived, &instance_fields, span)?
            }
        };
        let ctor_idx = self.push_child_chunk(ctor_chunk)?;
        let payload = ctor_idx as u32 | ((heritage_reg as u32) << 16);
        self.emit_ext(ExtOp::CreateClass, dst as u16, payload, span);
        let proto_reg = self.alloc_temp(span)?;
        self.emit_class_prototype(proto_reg, dst, span)?;
        let result = self.emit_class_ops(elems, dst, proto_reg, span);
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

    fn emit_class_ops(
        &mut self,
        elems: Range,
        class: u8,
        proto: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        for elem in arena.class_elems(elems) {
            match elem {
                ClassElementAst::Method {
                    key,
                    kind,
                    is_static,
                    func,
                } => {
                    if *kind == MethodKind::Constructor && !*is_static {
                        continue;
                    }
                    let (key, kind, func, is_static) = (*key, *kind, *func, *is_static);
                    let target = if is_static { class } else { proto };
                    let mark = self.temp_mark();
                    let value = self.alloc_temp(span)?;
                    self.compile_closure_into(func, value, span)?;
                    let defined = self.define_member(target, key, kind, value, span);
                    self.free_temps(mark);
                    defined?;
                }
                ClassElementAst::Field {
                    key,
                    value,
                    is_static,
                    ..
                } => {
                    if *is_static {
                        let (key, value) = (*key, *value);
                        let mark = self.temp_mark();
                        let reg = self.alloc_temp(span)?;
                        if value.is_none() {
                            self.emit_undefined(reg, span);
                        } else {
                            self.compile_expr_to(value, reg)?;
                        }
                        let defined = self.define_field(class, key, reg, span);
                        self.free_temps(mark);
                        defined?;
                    }
                }
                ClassElementAst::StaticBlock { body, span } => {
                    let (body, block_span) = (*body, *span);
                    let mark = self.temp_mark();
                    let this_reg = self.alloc_temp(block_span)?;
                    let scope_idx = self.push_scope_frame(this_reg);
                    self.emit_mov(this_reg, class, block_span);
                    self.bind_local(
                        self.atom_this,
                        BindingKind::Param,
                        this_reg,
                        0,
                        false,
                        false,
                    )?;
                    let prev_strict = self.ctx().strict;
                    self.ctx_mut().strict = true;
                    let stmts = arena.stmt_items(body);
                    let result = self
                        .compile_statements(stmts)
                        .map_err(|err| err.with_span(block_span));
                    self.ctx_mut().strict = prev_strict;
                    if self.scope_has_captured(scope_idx) {
                        self.emit_ext(ExtOp::CloseUpvals, u16::from(this_reg), 0, block_span);
                    }
                    self.pop_scope_frame();
                    self.free_temps(mark);
                    result?;
                }
            }
        }
        Ok(())
    }

    fn define_computed_member(
        &mut self,
        obj: u8,
        expr: ExprId,
        value: u8,
        kind_bits: u32,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let key_reg = self.alloc_temp(span)?;
        self.compile_expr_to(expr, key_reg)?;
        let payload =
            obj as u32 | ((key_reg as u32) << 8) | ((value as u32) << 16) | (kind_bits << 24);
        self.emit_ext(ExtOp::DefineComputedProp, 0, payload, span);
        self.free_temps(mark);
        Ok(())
    }

    fn define_member(
        &mut self,
        obj: u8,
        key: PropKey,
        kind: MethodKind,
        value: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if let PropKey::Computed(expr) = key {
            let kind_bits = crate::compiler::module::computed_property_kind(kind);
            return self.define_computed_member(obj, expr, value, kind_bits, span);
        }
        let atom = self.key_atom(key)?;
        let atom_idx = self.chunk_atom_idx(atom)?;
        let payload = obj as u32 | ((value as u32) << 8) | ((atom_idx as u32) << 16);
        let op = match kind {
            MethodKind::Get => ExtOp::DefineGetter,
            MethodKind::Set => ExtOp::DefineSetter,
            _ => ExtOp::DefineDataProp,
        };
        self.emit_ext(op, 0, payload, span);
        Ok(())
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

    fn define_field(
        &mut self,
        obj: u8,
        key: PropKey,
        value: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if let PropKey::Computed(expr) = key {
            return self.define_computed_member(obj, expr, value, 0, span);
        }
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

    fn key_atom(&mut self, key: PropKey) -> Result<Atom, JsError> {
        match key {
            PropKey::Ident(atom) => Ok(atom),
            PropKey::Private(atom) => Ok(private_atom(atom)),
            PropKey::String(id) => {
                let text = self.strings.to_lossy_string(id);
                Ok(self.atoms.intern(&text))
            }
            PropKey::Number(n) => Ok(self.atoms.intern(&format!("{}", n))),
            PropKey::Computed(_) => Err(JsError::new(
                ErrorKind::InternalError,
                "computed key reached key_atom",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    fn eval(source: &str) -> String {
        crate::eval_fresh(source).expect("eval")
    }

    #[test]
    fn class_methods_are_non_enumerable() {
        let source = r#"(() => {
          class A { m() {} static s() {} }
          const m = Object.getOwnPropertyDescriptor(A.prototype, "m");
          const s = Object.getOwnPropertyDescriptor(A, "s");
          const o = Object.getOwnPropertyDescriptor({ m() {} }, "m");
          return [m.enumerable, m.writable, m.configurable, s.enumerable, s.writable, s.configurable, o.enumerable].join();
        })()"#;
        assert_eq!(eval(source), "false,true,true,false,true,true,true");
        let field = r#"(() => {
          class A { static x = 1 }
          const d = Object.getOwnPropertyDescriptor(A, "x");
          return [d.enumerable, d.writable, d.configurable].join();
        })()"#;
        assert_eq!(eval(field), "true,true,true");
    }

    #[test]
    fn class_inheritance_static_blocks_and_private_fields() {
        let source = r#"(() => {
          class Base { constructor(x) { this.x = x; } static s = 1; get val() { return this.x; } }
          class Derived extends Base {
            #priv = 2;
            static { this.s += 1; }
            constructor() { super(5); }
            total() { return super.val + this.#priv; }
          }
          const d = new Derived();
          return [d.total(), Base.s, Derived.s, typeof Derived].join();
        })()"#;
        assert_eq!(eval(source), "7,1,2,function");
    }

    #[test]
    fn computed_method_calls_pass_the_receiver() {
        assert_eq!(
            eval(
                r#"const sym = Symbol(); const o = { x: 7, [sym]() { return this.x; } }; o[sym]() === 7"#
            ),
            "true"
        );
        assert_eq!(eval(r#"(/a/)[Symbol.match]("ba")[0] === "a""#), "true");
        let source = r#"(() => {
          const o = { x: 9, m() { return this.x; } };
          const key = "m";
          const p = { x: 4, [Symbol.toPrimitive]() { return this.x; } };
          return [o[key](), o["m"](), p[Symbol.toPrimitive]()].join();
        })()"#;
        assert_eq!(eval(source), "9,9,4");
    }
}
