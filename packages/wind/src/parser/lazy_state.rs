// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parser-side lazy metadata: reference collection and function flags.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::parser::Parser;
use crate::parser::ast::{ExprId, ExprKind, LazyBits, MemberProp, Range};

/// The names that each function around the current place refers to, itself or in an inner one.
/// The atom table remembers which function used a name last, so there is no set per function.
pub(crate) struct LazyRefs {
    /// Each name with the function that had used it last before, which is what the atom table has
    /// to know again once this function ends.
    refs: Vec<(Atom, u32)>,
    open: Vec<u32>,
    own_names: [Atom; 3],
}

impl Parser<'_> {
    pub(crate) fn enter_lazy_scope(&mut self) {
        self.lazy_depth = self.lazy_depth.saturating_add(1);
        let atoms = &mut *self.atoms;
        let state = self.lazy_refs.get_or_insert_with(|| {
            Box::new(LazyRefs {
                refs: Vec::new(),
                open: Vec::new(),
                own_names: ["this", "arguments", "new.target"].map(|name| atoms.intern(name)),
            })
        });
        state.open.push(atoms.new_user());
    }

    pub(crate) fn finish_lazy_scope(
        &mut self,
        saved_depth: u32,
        saved_refs_len: usize,
        inner_is_arrow: bool,
    ) -> Range {
        self.lazy_depth = saved_depth;
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return Range::EMPTY;
        };
        for &(atom, before) in &state.refs[saved_refs_len..] {
            self.atoms.set_last_user(atom, before);
        }
        let inner = state.refs[saved_refs_len..].iter().map(|&(atom, _)| atom);
        let names = self.arena.append_names(inner);
        state.open.truncate(saved_depth as usize);
        let Some(&outer) = state.open.last() else {
            state.refs.truncate(saved_refs_len);
            return names;
        };
        let mut kept = saved_refs_len;
        for index in saved_refs_len..state.refs.len() {
            let (atom, _) = state.refs[index];
            if !inner_is_arrow && state.own_names.contains(&atom) {
                continue;
            }
            let before = self.atoms.set_last_user(atom, outer);
            if before != outer {
                state.refs[kept] = (atom, before);
                kept += 1;
            }
        }
        state.refs.truncate(kept);
        names
    }

    #[inline]
    pub(crate) fn note_lazy_ref(&mut self, atom: Atom) {
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        let Some(&user) = state.open.last() else {
            return;
        };
        let before = self.atoms.set_last_user(atom, user);
        if before != user {
            state.refs.push((atom, before));
        }
    }

    pub(crate) fn lazy_refs_len(&self) -> u32 {
        self.lazy_refs.as_ref().map_or(0, |state| state.refs.len()) as u32
    }

    pub(crate) fn lazy_flags(&self) -> u8 {
        u8::from(self.has_dynamic)
            | (u8::from(self.has_with) << 1)
            | (u8::from(self.has_private) << 2)
            | (u8::from(self.mentions_super) << 3)
    }

    pub(crate) fn restore_scope_flags(&mut self, saved: u8, inner_is_arrow: bool) {
        let inner_dynamic =
            self.has_dynamic || self.has_direct_eval || self.has_with || self.has_private;
        let inner_super = self.mentions_super || self.has_direct_eval;
        self.has_dynamic = (saved & 1 != 0) || inner_dynamic;
        self.has_with = (saved & 2 != 0) || self.has_with;
        self.has_private = (saved & 4 != 0) || self.has_private;
        self.mentions_super = (saved & 8 != 0) || (inner_is_arrow && inner_super);
    }

    pub(crate) fn restore_checkpoint_flags(&mut self, saved: u8) {
        self.has_dynamic = saved & 1 != 0;
        self.has_with = saved & 2 != 0;
        self.has_private = saved & 4 != 0;
        self.mentions_super = saved & 8 != 0;
    }

    pub(crate) fn checkpoint_lazy_len(&self) -> u32 {
        self.lazy_refs_len()
    }

    pub(crate) fn restore_lazy_checkpoint(&mut self, depth: u32, refs_len: usize) {
        if let Some(state) = self.lazy_refs.as_deref_mut() {
            for (atom, before) in state.refs.drain(refs_len..).rev() {
                self.atoms.set_last_user(atom, before);
            }
            state.open.truncate(depth as usize);
        }
        self.lazy_depth = depth;
    }

    pub(crate) fn mark_immediate_function(&mut self, mut expr: ExprId) -> bool {
        while let ExprKind::Paren { inner } = self.arena.expr(expr).kind {
            expr = inner;
        }
        let func = match self.arena.expr(expr).kind {
            ExprKind::Function(func) | ExprKind::Arrow(func) => func,
            _ => return false,
        };
        self.arena.functions[func.0 as usize]
            .lazy
            .set(LazyBits::IMMEDIATE);
        true
    }

    pub(crate) fn mark_immediate_args(&mut self, args: Range) {
        for offset in 0..args.len {
            let arg = self.arena.expr_items(args)[offset as usize];
            self.mark_immediate_function(arg);
        }
    }

    fn bind_target(&self, mut callee: ExprId) -> Option<ExprId> {
        loop {
            match self.arena.expr(callee).kind {
                ExprKind::Paren { inner } => callee = inner,
                ExprKind::Sequence { items } => {
                    callee = *self.arena.expr_items(items).last()?;
                }
                ExprKind::Member {
                    object,
                    property: MemberProp::Ident(atom),
                    ..
                } if self.atom_is(atom, "bind") => return Some(object),
                _ => return None,
            }
        }
    }

    pub(crate) fn mark_immediate_callee(&mut self, mut callee: ExprId) -> bool {
        let mut bind_args: SmallVec<[Range; 2]> = SmallVec::new();
        loop {
            match self.arena.expr(callee).kind {
                ExprKind::Paren { inner } => callee = inner,
                ExprKind::Sequence { items } => {
                    let Some(&last) = self.arena.expr_items(items).last() else {
                        return false;
                    };
                    callee = last;
                }
                ExprKind::Member {
                    object,
                    property: MemberProp::Ident(atom),
                    ..
                } if matches!(self.atom_text(atom), "call" | "apply") => {
                    callee = object;
                }
                ExprKind::Call {
                    callee: inner,
                    args,
                    ..
                } => {
                    let Some(object) = self.bind_target(inner) else {
                        return false;
                    };
                    bind_args.push(args);
                    callee = object;
                }
                ExprKind::Function(func) | ExprKind::Arrow(func) => {
                    self.arena.functions[func.0 as usize]
                        .lazy
                        .set(LazyBits::IMMEDIATE);
                    for args in bind_args {
                        self.mark_immediate_args(args);
                    }
                    return true;
                }
                _ => return false,
            }
        }
    }

    pub(crate) fn function_lazy_bits(&self, allowed: bool) -> LazyBits {
        let mut bits = LazyBits::default();
        if allowed {
            bits.set(LazyBits::ALLOWED);
        }
        if self.ctx.allow_super {
            bits.set(LazyBits::ALLOW_SUPER);
        }
        if self.ctx.allow_super_call {
            bits.set(LazyBits::ALLOW_SUPER_CALL);
        }
        if self.ctx.class_init {
            bits.set(LazyBits::CLASS_INIT);
        }
        if self.ctx.await_reserved {
            bits.set(LazyBits::AWAIT_RESERVED);
        }
        if self.ctx.yield_reserved {
            bits.set(LazyBits::YIELD_RESERVED);
        }
        if self.ctx.in_function {
            bits.set(LazyBits::IN_FUNCTION);
        }
        if self.is_module {
            bits.set(LazyBits::IS_MODULE);
        }
        if self.has_with || self.has_direct_eval || self.has_private || self.has_dynamic {
            bits.set(LazyBits::DYNAMIC);
        }
        bits
    }
}
