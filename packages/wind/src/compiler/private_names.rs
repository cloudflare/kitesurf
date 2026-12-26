// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-evaluation private-name keys and private member bytecode helpers.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::scope::{BindingKind, Resolved};
use crate::error::{ErrorKind, Span};
use crate::parser::ast::{ClassElementAst, ClassId, MethodKind, PropKey, Range};
use crate::parser::PError as JsError;

/// The use of a private member that adds nothing to the object. Every other use is one more than
/// the mode of the addition, and has a cache of its own because a read must not fill that.
pub(crate) const PRIVATE_ACCESS: u8 = 0;

pub(crate) fn private_member_mode(kind: MethodKind) -> u8 {
    match kind {
        MethodKind::Method | MethodKind::Constructor => 1,
        MethodKind::Get => 2,
        MethodKind::Set => 3,
    }
}

impl<'a> Compiler<'a> {
    #[optimize(size)]
    pub(crate) fn declare_private_names(
        &mut self,
        class_id: ClassId,
        elems: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        let mut names: Vec<Atom> = Vec::new();
        for elem in arena.class_elems(elems) {
            let raw = match elem {
                ClassElementAst::Method {
                    key: PropKey::Private(atom),
                    ..
                }
                | ClassElementAst::Field {
                    key: PropKey::Private(atom),
                    ..
                } => *atom,
                _ => continue,
            };
            if !names.contains(&raw) {
                names.push(raw);
            }
        }
        let mut frame = Vec::with_capacity(names.len());
        for (index, raw) in names.into_iter().enumerate() {
            let hidden = self.intern_hidden(class_id, "pk", index);
            let (reg, wide) = self.alloc_local_slot(span)?;
            self.bind_local_slot(hidden, BindingKind::Var, reg, wide, 0, false, false)?;
            match wide {
                Some(slot) => {
                    let mark = self.temp_mark();
                    let tmp = self.alloc_temp(span)?;
                    self.emit_ext(ExtOp::CreatePrivateKey, tmp as u16, 0, span);
                    self.emit_set_wide_local(tmp, slot, span);
                    self.free_temps(mark);
                }
                None => {
                    self.emit_ext(ExtOp::CreatePrivateKey, reg as u16, 0, span);
                }
            }
            frame.push((raw, hidden));
        }
        if !frame.is_empty() {
            self.private_epoch = self.private_epoch.wrapping_add(1);
        }
        self.private_scopes.push(frame);
        Ok(())
    }

    fn private_binding(&self, raw: Atom) -> Result<Atom, JsError> {
        let mut frames = self.private_scopes.iter().rev();
        frames
            .find_map(|frame| frame.iter().find(|&&(name, _)| name == raw))
            .map(|&(_, binding)| binding)
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "undeclared private name"))
    }

    fn load_private_key(&mut self, raw: Atom, dst: u8, span: Span) -> Result<(), JsError> {
        let binding = self.private_binding(raw)?;
        self.load_name_to(binding, dst, span)
    }

    /// Returns a cache for one use of the private member `raw`. There is none in the function
    /// that defines the class, which runs once per class and has the key in a register.
    pub(crate) fn private_slot(&mut self, raw: Atom, usage: u8) -> Result<Option<u8>, JsError> {
        let binding = self.private_binding(raw)?;
        let Resolved::Upval { index, .. } = self.resolve_static(binding)? else {
            return Ok(None);
        };
        let place = u32::from(index) | (u32::from(usage) << 16);
        Ok(self.ctx_mut().private_ic_slot(place))
    }

    pub(crate) fn emit_private_get(
        &mut self,
        dst: u8,
        obj: u8,
        raw: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        if let Some(slot) = self.private_slot(raw, PRIVATE_ACCESS)? {
            self.emit_abc(Opcode::GetPropIc, dst, obj, slot, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let key = self.alloc_temp(span)?;
        let result = self.load_private_key(raw, key, span).map(|_| {
            let payload = u32::from(obj) | (u32::from(key) << 8);
            self.emit_ext(ExtOp::GetPrivateKey, u16::from(dst), payload, span);
        });
        self.free_temps(mark);
        result
    }

    pub(crate) fn emit_private_set(
        &mut self,
        obj: u8,
        raw: Atom,
        value: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if let Some(slot) = self.private_slot(raw, PRIVATE_ACCESS)? {
            self.emit_abc(Opcode::SetPropIc, obj, value, slot, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let key = self.alloc_temp(span)?;
        let result = self.load_private_key(raw, key, span).map(|_| {
            let payload = u32::from(obj) | (u32::from(key) << 8) | (u32::from(value) << 16);
            self.emit_ext(ExtOp::SetPrivateKey, 0, payload, span);
        });
        self.free_temps(mark);
        result
    }

    pub(crate) fn emit_private_has(
        &mut self,
        dst: u8,
        obj: u8,
        raw: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        if let Some(slot) = self.private_slot(raw, PRIVATE_ACCESS)? {
            let how = u32::from(HAS_THROUGH_CACHE) << 24;
            let payload = u32::from(obj) | (u32::from(slot) << 8) | how;
            self.emit_ext(ExtOp::HasPrivateKey, u16::from(dst), payload, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let key = self.alloc_temp(span)?;
        let result = self.load_private_key(raw, key, span).map(|_| {
            let payload = u32::from(obj) | (u32::from(key) << 8);
            self.emit_ext(ExtOp::HasPrivateKey, u16::from(dst), payload, span);
        });
        self.free_temps(mark);
        result
    }

    pub(crate) fn emit_private_define(
        &mut self,
        obj: u8,
        raw: Atom,
        value: u8,
        mode: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if let Some(slot) = self.private_slot(raw, mode + 1)? {
            self.emit_abc(Opcode::DefinePropIc, obj, value, slot, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let key = self.alloc_temp(span)?;
        let result = self.load_private_key(raw, key, span).map(|_| {
            let payload = u32::from(obj)
                | (u32::from(key) << 8)
                | (u32::from(value) << 16)
                | (u32::from(mode) << 24);
            self.emit_ext(ExtOp::DefinePrivateKey, 0, payload, span);
        });
        self.free_temps(mark);
        result
    }
}
