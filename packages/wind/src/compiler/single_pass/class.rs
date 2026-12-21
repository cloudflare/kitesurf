// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Simple class declaration emission.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::scope::BindingKind;
use crate::error::Span;
use crate::value::ChunkId;

use super::lexer::{Kw, P, Tk};
use super::{R, SinglePass};

impl SinglePass<'_> {
    pub(super) fn compile_class_decl(&mut self, span: Span) -> R<()> {
        self.expect_kw(Kw::Class)?;
        let (name, _) = self.expect_ident()?;
        let root = self.is_script_top();
        let func_idx = self.cur_func;
        let scope_idx = self.funcs[func_idx].scopes.len() - 1;
        if self.funcs[func_idx].scopes[scope_idx].find(name).is_some() {
            return Err(());
        }
        let target_reg = if root { 0 } else { self.alloc_hidden_local()? };
        self.bind_new_binding(
            func_idx,
            scope_idx,
            name,
            BindingKind::Class,
            target_reg,
            0,
            false,
            root,
        )?;
        if root {
            let idx = self.chunk_atom_idx(name)?;
            self.emit_ext(ExtOp::DeclareGlobalLex, 0, u32::from(idx), span);
        }
        let mark = self.temp_mark();
        let dst = if root { self.alloc_temp()? } else { target_reg };
        self.compile_class_into(dst, span)?;
        self.emit_define_function_name(dst, name, span)?;
        if root {
            let idx = self.chunk_atom_idx(name)?;
            self.emit_ext(ExtOp::SetGlobalIc, u16::from(dst), u32::from(idx), span);
        }
        self.free_temps(mark);
        Ok(())
    }

    fn class_key(&mut self) -> R<Atom> {
        match self.cur.kind {
            Tk::Ident(atom) => {
                self.bump()?;
                Ok(atom)
            }
            Tk::Keyword(_) => {
                let text = &self.lex.src[self.cur.start as usize..self.cur.end as usize];
                let atom = self.atoms.intern(text);
                self.bump()?;
                Ok(atom)
            }
            Tk::Str => {
                let tok = self.cur;
                let units = self.decode_string_token(tok)?;
                let text = String::from_utf16_lossy(&units);
                let atom = self.atoms.intern(&text);
                self.bump()?;
                Ok(atom)
            }
            Tk::Number(n) => {
                let atom = self.atoms.intern(&format!("{n}"));
                self.bump()?;
                Ok(atom)
            }
            _ => Err(()),
        }
    }

    fn method_modifier_bail(&mut self) -> R<()> {
        if let Some(atom) = self.ident_atom()
            && (self.is_ident_named(atom, "static")
                || self.is_ident_named(atom, "get")
                || self.is_ident_named(atom, "set")
                || self.is_ident_named(atom, "async"))
        {
            let next = self.peek()?;
            if !matches!(next.kind, Tk::Punct(P::LParen)) {
                return Err(());
            }
        }
        Ok(())
    }

    fn compile_class_into(&mut self, dst: u8, span: Span) -> R<()> {
        let parent = self.cur_func;
        let parent_strict = self.funcs[parent].strict;
        let saved_strict = self.strict;
        self.strict = true;
        let class_mark = self.temp_mark();
        self.expect_p(P::LBrace)?;
        let mut ctor: Option<ChunkId> = None;
        if let Some(atom) = self.ident_atom()
            && self.is_ident_named(atom, "constructor")
        {
            let next = self.peek()?;
            if matches!(next.kind, Tk::Punct(P::LParen)) {
                let mspan = self.cur_span();
                self.bump()?;
                let child = self.compile_function_chunk(
                    parent,
                    Atom::INVALID,
                    true,
                    ChunkFlags::CONSTRUCTOR,
                    mspan,
                )?;
                ctor = Some(child);
            }
        }
        let ctor_id = match ctor {
            Some(id) => id,
            None => self.compile_empty_constructor(parent, parent_strict, span)?,
        };
        let ctor_idx = self.push_child_chunk(parent, ctor_id)?;
        let payload = u32::from(ctor_idx) | (0xFFFFu32 << 16);
        self.emit_ext(ExtOp::CreateClass, u16::from(dst), payload, span);
        let proto = self.alloc_temp()?;
        let prototype = self.atom_prototype;
        if let Some(slot) = self.ic_slot(prototype) {
            self.emit_abc(Opcode::GetPropIc, proto, dst, slot, span);
        } else {
            let mark = self.temp_mark();
            let key = self.alloc_temp()?;
            self.emit_atom_key_const(prototype, key, span)?;
            self.emit_abc(Opcode::GetElem, proto, dst, key, span);
            self.free_temps(mark);
        }
        while !self.at_p(P::RBrace) {
            if self.eat_p(P::Semicolon)? {
                continue;
            }
            if self.at_p(P::LBracket) || self.at_p(P::Ellipsis) {
                return Err(());
            }
            self.method_modifier_bail()?;
            let mstart = self.cur.start;
            let key = self.class_key()?;
            if self.is_ident_named(key, "constructor") {
                return Err(());
            }
            if !self.at_p(P::LParen) {
                return Err(());
            }
            let mspan = Span::new(mstart, self.cur.start);
            let method_mark = self.temp_mark();
            let value = self.alloc_temp()?;
            let child = self.compile_function_chunk(
                parent,
                Atom::INVALID,
                true,
                ChunkFlags::METHOD,
                mspan,
            )?;
            self.emit_new_closure(parent, value, child, mspan)?;
            let idx = self.chunk_atom_idx(key)?;
            let payload = u32::from(proto) | (u32::from(value) << 8) | (u32::from(idx) << 16);
            self.emit_ext(ExtOp::DefineDataProp, 0, payload, mspan);
            self.free_temps(method_mark);
        }
        self.expect_p(P::RBrace)?;
        self.strict = saved_strict;
        self.free_temps(class_mark);
        Ok(())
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
