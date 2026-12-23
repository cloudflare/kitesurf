// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parser-side lazy metadata: reference collection and function flags.

use rustc_hash::FxHashSet;

use crate::atom::Atom;
use crate::parser::ast::{ExprId, ExprKind, LazyBits};
use crate::parser::Parser;

pub(crate) struct LazyRefs {
    pub(crate) refs: Vec<Atom>,
    pub(crate) seen_stack: Vec<FxHashSet<Atom>>,
}

impl LazyRefs {
    fn new() -> Self {
        Self {
            refs: Vec::new(),
            seen_stack: Vec::new(),
        }
    }
}

impl Parser<'_> {
    pub(crate) fn enter_lazy_scope(&mut self) {
        self.lazy_depth = self.lazy_depth.saturating_add(1);
        let state = self
            .lazy_refs
            .get_or_insert_with(|| Box::new(LazyRefs::new()));
        state.seen_stack.push(FxHashSet::default());
    }

    pub(crate) fn finish_lazy_scope(
        &mut self,
        saved_depth: u32,
        saved_refs_len: usize,
        inner_is_arrow: bool,
    ) -> Vec<Atom> {
        let refs = if let Some(state) = self.lazy_refs.as_deref_mut() {
            let refs = state.refs.split_off(saved_refs_len);
            state.seen_stack.truncate(saved_depth as usize);
            refs
        } else {
            Vec::new()
        };
        self.lazy_depth = saved_depth;
        if saved_depth == 0 {
            return refs;
        }
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return refs;
        };
        for &atom in &refs {
            if !inner_is_arrow
                && matches!(
                    self.atoms.resolve(atom),
                    Some("this" | "arguments" | "new.target")
                )
            {
                continue;
            }
            let added = state
                .seen_stack
                .last_mut()
                .is_none_or(|seen| seen.insert(atom));
            if added {
                state.refs.push(atom);
            }
        }
        refs
    }

    pub(crate) fn note_lazy_ref(&mut self, atom: Atom) {
        if self.lazy_depth == 0 {
            return;
        }
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        if let Some(seen) = state.seen_stack.last_mut()
            && seen.insert(atom)
        {
            state.refs.push(atom);
        }
    }

    pub(crate) fn lazy_refs_len(&self) -> u32 {
        self.lazy_refs.as_ref().map_or(0, |state| state.refs.len()) as u32
    }

    pub(crate) fn lazy_flags(&self) -> u8 {
        u8::from(self.has_dynamic)
            | (u8::from(self.has_with) << 1)
            | (u8::from(self.has_private) << 2)
    }

    pub(crate) fn checkpoint_lazy_len(&self) -> u32 {
        self.lazy_refs_len()
    }

    pub(crate) fn restore_lazy_checkpoint(&mut self, depth: u32, refs_len: usize) {
        let current_depth = self.lazy_depth;
        if let Some(state) = self.lazy_refs.as_deref_mut() {
            if current_depth == depth {
                let removed = state.refs.split_off(refs_len);
                if let Some(seen) = state.seen_stack.last_mut() {
                    for atom in removed {
                        seen.remove(&atom);
                    }
                }
            } else {
                state.refs.truncate(refs_len);
            }
            state.seen_stack.truncate(depth as usize);
        }
        self.lazy_depth = depth;
    }

    pub(crate) fn mark_immediate_callee(&mut self, mut callee: ExprId) -> bool {
        while let ExprKind::Paren { inner } = self.arena.expr(callee).kind {
            callee = inner;
        }
        let func = match self.arena.expr(callee).kind {
            ExprKind::Function(func) | ExprKind::Arrow(func) => func,
            _ => return false,
        };
        self.arena.functions[func.0 as usize]
            .lazy
            .set(LazyBits::IMMEDIATE);
        true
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
