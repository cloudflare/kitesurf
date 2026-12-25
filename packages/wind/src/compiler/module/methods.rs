// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fused emission for plain object literals that contain only shorthand methods.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::{ChunkFlags, ExtOp, Opcode, decode_op};
use crate::compiler::emit::Compiler;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::{FnId, MethodKind, PropAst, PropId, PropKey};
use crate::value::ChunkId;

impl<'a> Compiler<'a> {
    /// Stamps a compiled child chunk with its literal method name.
    /// Updates the lazy store entry too so restored stubs keep the same name.
    pub(super) fn set_child_chunk_name(&mut self, child: ChunkId, atom: Atom) {
        let Some(body) = self
            .chunks
            .get_mut(child)
            .and_then(|entry| entry.as_resident_mut())
        else {
            return;
        };
        body.name = atom;
        if body
            .code
            .first()
            .is_some_and(|word| decode_op(*word) == Opcode::CompileLazy)
            && let Some(&lazy_id) = body.code.get(1)
            && let Some(store) = self.lazy_store.as_mut()
            && let Some(entry) = store
                .entries
                .get_mut(lazy_id as usize)
                .and_then(|slot| slot.as_mut())
        {
            entry.name = atom;
        }
    }

    pub(super) fn try_emit_method_object(
        &mut self,
        dst: u8,
        entries: &[PropId],
        span: Span,
    ) -> Result<bool, JsError> {
        let count = entries.len();
        let valid_count = (2..=usize::from(crate::shape::MAX_SHAPE_PROPS)).contains(&count);
        if self.scope_source().is_some()
            || !valid_count
            || self.ctx().child_chunks.len() + count > usize::from(u16::MAX)
        {
            return Ok(false);
        }
        let mut specs: SmallVec<[(Atom, FnId); 32]> = SmallVec::with_capacity(count);
        for &prop_id in entries {
            let (key, func) = match &self.arena.props[prop_id.0 as usize] {
                PropAst::Method {
                    key,
                    kind: MethodKind::Method,
                    func,
                } => (*key, *func),
                _ => return Ok(false),
            };
            if !matches!(
                key,
                PropKey::Ident(_) | PropKey::String(_) | PropKey::Number(_)
            ) {
                return Ok(false);
            }
            {
                let func_ast = &self.arena.functions[func.0 as usize];
                if func_ast.is_async
                    || func_ast.is_generator
                    || func_ast.is_arrow
                    || func_ast.mentions_super
                    || func_ast.has_direct_eval
                {
                    return Ok(false);
                }
            }
            let Some(atom) = self.prop_key_atom(key)? else {
                return Ok(false);
            };
            if atom.is_invalid() || atom.is_symbol() {
                return Ok(false);
            }
            let indexed = self
                .atoms
                .resolve(atom)
                .is_some_and(|text| crate::builtins::object::parse_index_string(text).is_some());
            if indexed || specs.iter().any(|&(seen, _)| seen == atom) {
                return Ok(false);
            }
            specs.push((atom, func));
        }
        let mut children: SmallVec<[ChunkId; 32]> = SmallVec::with_capacity(count);
        for (atom, func) in specs {
            let parent = self.cur;
            let child = self.compile_child_function(func, parent, ChunkFlags::METHOD)?;
            self.set_child_chunk_name(child, atom);
            children.push(child);
        }
        let start = self.ctx().child_chunks.len() as u16;
        self.ctx_mut().child_chunks.extend_from_slice(&children);
        let payload = u32::from(start) | ((count as u32) << 16);
        self.emit_ext(ExtOp::NewMethodObject, u16::from(dst), payload, span);
        Ok(true)
    }
}
