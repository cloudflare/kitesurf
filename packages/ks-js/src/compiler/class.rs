// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Class declaration and expression codegen using `CreateClass` and property ops.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::error::{ErrorKind, JsError, Span};
use crate::parser::ast::*;

enum ClassOp {
    Method {
        key: PropKey,
        kind: MethodKind,
        is_static: bool,
        func: FnId,
    },
    Field {
        key: PropKey,
        value: ExprId,
        is_static: bool,
    },
    StaticBlock {
        body: Range,
        span: Span,
    },
    Constructor(FnId),
}

fn collect_ops(arena: &AstArena, elems: Range) -> Vec<ClassOp> {
    let mut ops = Vec::new();
    for elem in arena.class_elems(elems) {
        let op = match elem {
            ClassElementAst::Method {
                key,
                kind,
                is_static,
                func,
            } => {
                if *kind == MethodKind::Constructor && !*is_static {
                    ClassOp::Constructor(*func)
                } else {
                    ClassOp::Method {
                        key: *key,
                        kind: *kind,
                        is_static: *is_static,
                        func: *func,
                    }
                }
            }
            ClassElementAst::Field {
                key,
                value,
                is_static,
                ..
            } => ClassOp::Field {
                key: *key,
                value: *value,
                is_static: *is_static,
            },
            ClassElementAst::StaticBlock { body, span } => ClassOp::StaticBlock {
                body: *body,
                span: *span,
            },
        };
        ops.push(op);
    }
    ops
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
        let ops = collect_ops(self.arena, elems);
        let derived = !heritage.is_none();
        let mark = self.temp_mark();
        let mut heritage_reg = 0xFFFFu16;
        if derived {
            let reg = self.alloc_temp(span)?;
            self.compile_expr_to(heritage, reg)?;
            heritage_reg = u16::from(reg);
        }
        let ctor_id = ops.iter().find_map(|op| match op {
            ClassOp::Constructor(func) => Some(*func),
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
        let ctor_chunk = match ctor_id {
            Some(func) => self.compile_child_function(func, parent, ctor_flags)?,
            None => self.compile_child_empty_constructor(parent, derived, span)?,
        };
        let ctor_idx = self.push_child_chunk(ctor_chunk)?;
        let payload = ctor_idx as u32 | ((heritage_reg as u32) << 16);
        self.emit_ext(ExtOp::CreateClass, dst as u16, payload, span);
        let proto_reg = self.alloc_hidden_local(span)?;
        self.emit_class_prototype(proto_reg, dst, span)?;
        let result = self.emit_class_ops(&ops, dst, proto_reg, span);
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
        ops: &[ClassOp],
        class: u8,
        proto: u8,
        span: Span,
    ) -> Result<(), JsError> {
        for op in ops {
            match op {
                ClassOp::Constructor(_) => {}
                ClassOp::Method {
                    key,
                    kind,
                    is_static,
                    func,
                } => {
                    let target = if *is_static { class } else { proto };
                    let mark = self.temp_mark();
                    let value = self.alloc_temp(span)?;
                    self.compile_closure_into(*func, value, span)?;
                    let defined = self.define_member(target, *key, *kind, value, span);
                    self.free_temps(mark);
                    defined?;
                }
                ClassOp::Field {
                    key,
                    value,
                    is_static,
                } => {
                    if *is_static {
                        let mark = self.temp_mark();
                        let reg = self.alloc_temp(span)?;
                        if value.is_none() {
                            self.emit_undefined(reg, span);
                        } else {
                            self.compile_expr_to(*value, reg)?;
                        }
                        let defined =
                            self.define_member(class, *key, MethodKind::Method, reg, span);
                        self.free_temps(mark);
                        defined?;
                    }
                }
                ClassOp::StaticBlock {
                    body,
                    span: block_span,
                } => {
                    let stmts = self.arena.stmt_items(*body).to_vec();
                    self.compile_statements(&stmts).map_err(|err| JsError {
                        span: Some(*block_span),
                        ..err
                    })?;
                }
            }
        }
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
            let mark = self.temp_mark();
            let key_reg = self.alloc_temp(span)?;
            self.compile_expr_to(expr, key_reg)?;
            let payload = obj as u32 | ((key_reg as u32) << 8) | ((value as u32) << 16);
            self.emit_ext(ExtOp::DefineComputedProp, 0, payload, span);
            self.free_temps(mark);
            return Ok(());
        }
        let atom = self.key_atom(key)?;
        let is_accessor = matches!(kind, MethodKind::Get | MethodKind::Set);
        if !is_accessor && let Some(slot) = self.ic_slot(atom) {
            self.emit_abc(Opcode::SetPropIc, obj, value, slot, span);
            return Ok(());
        }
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

    fn key_atom(&mut self, key: PropKey) -> Result<Atom, JsError> {
        match key {
            PropKey::Ident(atom) | PropKey::Private(atom) => Ok(atom),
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
