// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-evaluation private-name keys and private member bytecode helpers.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::scope::BindingKind;
use crate::error::{ErrorKind, Span};
use crate::parser::ast::{ClassElementAst, ClassId, MethodKind, PropKey, Range};
use crate::parser::PError as JsError;

pub(crate) fn private_member_mode(kind: MethodKind) -> u8 {
    match kind {
        MethodKind::Method | MethodKind::Constructor => 1,
        MethodKind::Get => 2,
        MethodKind::Set => 3,
    }
}

impl<'a> Compiler<'a> {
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
        self.private_scopes.push(frame);
        self.lazy_version = self.lazy_version.wrapping_add(1);
        Ok(())
    }

    pub(crate) fn load_private_key(
        &mut self,
        raw: Atom,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mut found = None;
        for frame in self.private_scopes.iter().rev() {
            if let Some(&(_, binding)) = frame.iter().find(|&&(name, _)| name == raw) {
                found = Some(binding);
                break;
            }
        }
        let binding = found
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "undeclared private name"))?;
        self.load_name_to(binding, dst, span)
    }

    pub(crate) fn emit_private_get(
        &mut self,
        dst: u8,
        obj: u8,
        raw: Atom,
        span: Span,
    ) -> Result<(), JsError> {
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
