// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::builtins::object::parse_index_string;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::unwrap_paren;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::value::{ChunkId, ShapeId, Value};

use super::class_fields::{FieldKey, StaticEntry};
use super::{ClassBuild, private_atom};

pub(super) fn set_chunk_inferred_name(
    chunks: &mut ChunkArena,
    lazy_store: &mut Option<crate::compiler::lazy_store::LazyStore>,
    chunk: ChunkId,
    name: Atom,
) {
    let Some(entry) = chunks.get_mut(chunk) else {
        return;
    };
    match &mut entry.storage {
        ChunkStorage::Resident(body) => body.set_inferred_name(name),
        ChunkStorage::Lazy(id) => {
            if let Some(entry) = lazy_store.as_mut().and_then(|s| s.entry_mut(*id)) {
                entry.set_inferred_name(name);
            }
        }
        ChunkStorage::Swapped(_) | ChunkStorage::Freed(_) => {}
    }
}

fn chunk_needs_home(chunks: &ChunkArena, chunk: ChunkId) -> bool {
    let Some(entry) = chunks.get(chunk) else {
        return true;
    };
    let body = match &entry.storage {
        ChunkStorage::Resident(body) => body,
        ChunkStorage::Lazy(_) => return true,
        ChunkStorage::Swapped(_) | ChunkStorage::Freed(_) => return true,
    };
    let mut pc = 0usize;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == Opcode::Ext
            && matches!(
                ExtOp::from_byte(decode_a(word)),
                Some(
                    ExtOp::GetSuperProp
                        | ExtOp::GetSuperBase
                        | ExtOp::GetSuperElem
                        | ExtOp::SetSuperElem
                        | ExtOp::SuperConstruct
                        | ExtOp::CallDirectEval
                )
            )
        {
            return true;
        }
        pc += crate::compiler::bytecode::decode::instruction_words(word).max(1);
    }
    for &child in body.child_chunks() {
        let Some(entry) = chunks.get(child) else {
            continue;
        };
        let arrow = match &entry.storage {
            ChunkStorage::Resident(body) => body.flags.has(ChunkFlags::ARROW),
            ChunkStorage::Lazy(_) => return true,
            ChunkStorage::Swapped(meta) => ChunkFlags(meta.flags).has(ChunkFlags::ARROW),
            ChunkStorage::Freed(_) => false,
        };
        if arrow && chunk_needs_home(chunks, child) {
            return true;
        }
    }
    false
}

fn insert_class_member(
    members: &mut Vec<ClassMember>,
    atom: Atom,
    kind: MethodKind,
    child_idx: u16,
    needs_home: bool,
) {
    let existing = members.iter().position(|member| member.atom == atom);
    match (kind, existing) {
        (MethodKind::Get, Some(pos)) => {
            if let ClassMemberKind::AccessorPair {
                set_idx,
                set_needs_home,
                ..
            } = members[pos].kind
            {
                members[pos].kind = ClassMemberKind::AccessorPair {
                    get_idx: child_idx,
                    set_idx,
                    get_needs_home: needs_home,
                    set_needs_home,
                };
            }
        }
        (MethodKind::Get, None) => members.push(ClassMember {
            atom,
            kind: ClassMemberKind::Getter {
                get_idx: child_idx,
                needs_home,
            },
        }),
        (MethodKind::Set, Some(pos)) => {
            if let ClassMemberKind::Getter {
                get_idx,
                needs_home: get_needs_home,
            } = members[pos].kind
            {
                members[pos].kind = ClassMemberKind::AccessorPair {
                    get_idx,
                    set_idx: child_idx,
                    get_needs_home,
                    set_needs_home: needs_home,
                };
            }
        }
        (MethodKind::Set, None) => members.push(ClassMember {
            atom,
            kind: ClassMemberKind::AccessorPair {
                get_idx: u16::MAX,
                set_idx: child_idx,
                get_needs_home: false,
                set_needs_home: needs_home,
            },
        }),
        (_, _) => members.push(ClassMember {
            atom,
            kind: ClassMemberKind::Method {
                child_idx,
                needs_home,
            },
        }),
    }
}

impl<'a> Compiler<'a> {
    fn can_emit_define_class(&mut self, elems: Range, build: &ClassBuild) -> bool {
        if self.scope_source().is_some() || !build.instance_private_methods.is_empty() {
            return false;
        }
        let arena = self.arena;
        let mut seen: Vec<(Atom, bool, u8)> = Vec::new();
        let mut proto_unique = 0usize;
        let mut static_unique = 0usize;
        for elem in arena.class_elems(elems).iter() {
            match elem {
                ClassElementAst::Method {
                    key: PropKey::Computed(_),
                    ..
                }
                | ClassElementAst::Field {
                    key: PropKey::Computed(_),
                    ..
                } => return false,
                ClassElementAst::Method {
                    key: PropKey::Private(_),
                    is_static: true,
                    ..
                } => return false,
                ClassElementAst::Method {
                    key,
                    kind,
                    is_static,
                    ..
                } => {
                    if *kind == MethodKind::Constructor && !*is_static {
                        continue;
                    }
                    let Some(atom) = self.simple_key_atom(*key) else {
                        return false;
                    };
                    if self
                        .atoms
                        .resolve(atom)
                        .and_then(parse_index_string)
                        .is_some()
                    {
                        return false;
                    }
                    if !is_static {
                        if atom == Atom::CONSTRUCTOR || atom == private_atom(Atom::FIELD_INIT) {
                            return false;
                        }
                    } else if matches!(atom, Atom::LENGTH | Atom::NAME | Atom::PROTOTYPE) {
                        return false;
                    }
                    let bit = match kind {
                        MethodKind::Method => 1u8,
                        MethodKind::Get => 2u8,
                        MethodKind::Set => 4u8,
                        MethodKind::Constructor => 1u8,
                    };
                    if let Some(entry) = seen
                        .iter_mut()
                        .find(|entry| entry.0 == atom && entry.1 == *is_static)
                    {
                        let slot = entry.2;
                        if slot != 0 && !((slot == 2 && bit == 4) || (slot == 4 && bit == 2)) {
                            return false;
                        }
                        entry.2 |= bit;
                    } else {
                        seen.push((atom, *is_static, bit));
                        if *is_static {
                            static_unique += 1;
                        } else {
                            proto_unique += 1;
                        }
                        if proto_unique > 64 || 3 + static_unique > 64 {
                            return false;
                        }
                    }
                }
                _ => {}
            }
        }
        let proto_count = 1 + usize::from(!build.instance_fields.is_empty()) + proto_unique;
        if proto_count > 64 || 3 + static_unique > 64 {
            return false;
        }
        true
    }

    fn try_const_static_value(&mut self, expr: ExprId) -> Option<Value> {
        if expr.is_none() {
            return Some(Value::UNDEFINED);
        }
        let arena = self.arena;
        let id = unwrap_paren(arena, expr);
        match &arena.expr(id).kind {
            ExprKind::Number(n) => Some(Value::from_number(*n)),
            ExprKind::Boolean(b) => Some(if *b { Value::TRUE } else { Value::FALSE }),
            ExprKind::Null => Some(Value::NULL),
            ExprKind::String(id) => Some(self.pool_str_const_value(*id)),
            ExprKind::Unary {
                op: UnaryOp::Minus,
                arg,
            } => {
                let arg = unwrap_paren(arena, *arg);
                match &arena.expr(arg).kind {
                    ExprKind::Number(n) => Some(Value::from_number(-*n)),
                    _ => None,
                }
            }
            ExprKind::Unary {
                op: UnaryOp::Plus,
                arg,
            } => {
                let arg = unwrap_paren(arena, *arg);
                match &arena.expr(arg).kind {
                    ExprKind::Number(n) => Some(Value::from_number(*n)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn atom_string_value(&mut self, atom: Atom) -> Value {
        let text = self.atoms.resolve(atom).unwrap_or("");
        if text.is_ascii() {
            return Value::from_string(self.heap.strings.literal_ascii(text.as_bytes()));
        }
        let units = crate::names::to_units(text);
        self.string_const_value(&units)
    }

    fn method_inferred_name(&mut self, atom: Atom, kind: MethodKind) -> Atom {
        if matches!(kind, MethodKind::Get | MethodKind::Set) {
            let prefix = if kind == MethodKind::Get {
                "get "
            } else {
                "set "
            };
            let base = self.atoms.resolve(atom).unwrap_or("");
            let mut text = String::with_capacity(prefix.len() + base.len());
            text.push_str(prefix);
            text.push_str(base);
            return self.atoms.intern(&text);
        }
        atom
    }

    fn fold_static_members(
        &mut self,
        entries: &[StaticEntry],
        static_members: &mut Vec<ClassMember>,
    ) -> usize {
        let mut folded = 0usize;
        for entry in entries {
            let StaticEntry::Field {
                key: FieldKey::Literal(prop_key),
                value,
            } = *entry
            else {
                break;
            };
            if matches!(prop_key, PropKey::Private(_)) {
                break;
            }
            let Some(atom) = self.simple_key_atom(prop_key) else {
                break;
            };
            if self
                .atoms
                .resolve(atom)
                .and_then(parse_index_string)
                .is_some()
            {
                break;
            }
            if matches!(atom, Atom::LENGTH | Atom::NAME | Atom::PROTOTYPE) {
                break;
            }
            if static_members.iter().any(|member| member.atom == atom) {
                break;
            }
            if 3 + static_members.len() >= 64 {
                break;
            }
            let Some(value) = self.try_const_static_value(value) else {
                break;
            };
            let Some(const_idx) = self
                .ctx_mut()
                .add_const(value)
                .and_then(|idx| u16::try_from(idx).ok())
            else {
                break;
            };
            static_members.push(ClassMember {
                atom,
                kind: ClassMemberKind::ConstField { const_idx },
            });
            folded += 1;
        }
        folded
    }

    fn compile_empty_class_method(&mut self, func: FnId, name_atom: Atom) -> Option<ChunkId> {
        let arena = self.arena;
        let f = &arena.functions[func.0 as usize];
        let empty = f.name.is_none()
            && !f.is_arrow
            && !f.is_async
            && !f.is_generator
            && !f.has_var
            && !f.has_direct_eval
            && !f.mentions_arguments
            && !f.mentions_new_target
            && !f.mentions_super
            && arena.pat_items(f.params).is_empty()
            && matches!(f.body(arena), FunctionBody::Stmts { stmts: [], .. })
            && self.pending_lazy_plan.is_none();
        if !empty {
            return None;
        }
        let span = f.span;
        let flags = ChunkFlags::METHOD
            | ChunkFlags::STRICT
            | crate::compiler::bytecode::entry::flags_from_scan(0);
        let code = Box::from([encode_abx(Opcode::Return, 0, RETURN_UNDEFINED)]);
        let (spans, span_index) = SpanTable::pack_indexed(&[span]);
        let cold = ChunkBody::pack_cold(
            Vec::new(),
            Box::default(),
            Vec::new(),
            Box::default(),
            span_index,
            0,
        );
        let body = ChunkBody {
            name: Atom::INVALID,
            inferred_name: name_atom,
            flags: ChunkFlags(flags),
            param_count: 0,
            length: 0,
            max_regs: 1,
            code,
            consts: Vec::new(),
            ics: Box::default(),
            ic_atoms: Box::default(),
            pics: Box::default(),
            upvalues: Vec::new(),
            spans,
            source_span: span,
            cold,
            expected_slots: 0,
            ctor_samples: 0,
            source_id: 0,
        };
        let body = crate::compiler::bytecode::VerifiedChunkBody::verify_inner(body).ok()?;
        Some(self.chunks.push(body))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_emit_define_class(
        &mut self,
        dst: u8,
        elems: Range,
        build: &ClassBuild,
        name: Option<Atom>,
        heritage_reg: u16,
        ctor_func: Option<FnId>,
        ctor_chunk: ChunkId,
        ctor_length: usize,
        field_chunk: Option<ChunkId>,
        hidden_fields: Option<Atom>,
        span: Span,
    ) -> Result<Option<usize>, JsError> {
        if !self.can_emit_define_class(elems, build) {
            return Ok(None);
        }
        if self.ctx().class_defs.len() >= u16::MAX as usize {
            return Ok(None);
        }
        let name_const = match name {
            None => u16::MAX,
            Some(atom) => {
                let value = self.atom_string_value(atom);
                let Some(idx) = self.ctx_mut().add_const(value) else {
                    return Ok(None);
                };
                let Ok(idx) = u16::try_from(idx) else {
                    return Ok(None);
                };
                idx
            }
        };
        let ctor_child = self.push_child_chunk(ctor_chunk)?;
        let fields_child = match field_chunk {
            Some(chunk) => self.push_child_chunk(chunk)?,
            None => u16::MAX,
        };
        let mut proto_members: Vec<ClassMember> = Vec::new();
        let mut static_members: Vec<ClassMember> = Vec::new();
        let arena = self.arena;
        for elem in arena.class_elems(elems).iter() {
            let ClassElementAst::Method {
                key,
                kind,
                is_static,
                func,
            } = elem
            else {
                continue;
            };
            if *kind == MethodKind::Constructor && !*is_static {
                continue;
            }
            let (key, kind, is_static, func) = (*key, *kind, *is_static, *func);
            let Some(atom) = self.simple_key_atom(key) else {
                continue;
            };
            let name_atom = self.method_inferred_name(atom, kind);
            let child = if let Some(child) = self.compile_empty_class_method(func, name_atom) {
                child
            } else {
                let child = self.compile_child_function(func, self.cur, ChunkFlags::METHOD)?;
                set_chunk_inferred_name(self.chunks, &mut self.lazy_store, child, name_atom);
                child
            };
            let func_ast = &arena.functions[func.0 as usize];
            let needs_home = func_ast.mentions_super || func_ast.has_direct_eval;
            let child_idx = self.push_child_chunk(child)?;
            let target = if is_static {
                &mut static_members
            } else {
                &mut proto_members
            };
            insert_class_member(target, atom, kind, child_idx, needs_home);
        }
        let folded_statics = self.fold_static_members(&build.static_entries, &mut static_members);
        let mut flags = 0u8;
        if ctor_func.is_none() {
            flags |= CLASS_DEF_IMPLICIT;
        }
        let ctor_home = hidden_fields.is_some()
            || ctor_func.is_some_and(|id| {
                let func = &arena.functions[id.0 as usize];
                func.mentions_super || func.has_direct_eval
            });
        if ctor_home {
            flags |= CLASS_DEF_CTOR_HOME;
        }
        if field_chunk.is_some_and(|chunk| chunk_needs_home(self.chunks, chunk)) {
            flags |= CLASS_DEF_FIELDS_HOME;
        }
        let def_idx = self.ctx().class_defs.len();
        let def = ClassDef {
            ctor_child,
            ctor_length: u16::try_from(ctor_length).unwrap_or(u16::MAX),
            name_const,
            fields_child,
            flags,
            proto_members: Box::from(proto_members.as_slice()),
            static_members: Box::from(static_members.as_slice()),
            proto_shape: ShapeId::EMPTY,
            ctor_shape: ShapeId::EMPTY,
        };
        self.ctx_mut().class_defs.push(def);
        let payload = (def_idx as u32) | ((heritage_reg as u32) << 16);
        self.emit_ext(ExtOp::DefineClass, dst as u16, payload, span);
        Ok(Some(folded_statics))
    }
}
