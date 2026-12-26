// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parser-side lazy metadata: free references and function flags.

use rustc_hash::FxHashSet;
use smallvec::SmallVec;

use crate::atom::{Atom, AtomTable};
use crate::compiler::scope::{NameList, collect_block_lexicals, collect_function_vars, pattern_names};
use crate::error::{JsError, Span};
use crate::parser::ast::{
    AstArena, ExprId, ExprKind, FnId, ForHead, ForInit, LazyBits, MemberProp, PatId, Program,
    Range, StmtId, StmtKind, SwitchCase, VarKind,
};
use crate::parser::lexer::Lexer;
use crate::parser::{EvalRules, FuncContext, PError, PResult, Parser, decl_scope, preparse};

/// One open scope of the free-reference stack. `start`, `declared_start` and `var_start` are
/// offsets into the pools on `LazyRefs`.
struct LazyScope {
    user: u32,
    start: usize,
    declared_start: usize,
    var_start: usize,
    is_fn_body: bool,
    has_block_fn: bool,
    merged_body: bool,
}

/// The names that the current function refers to outside its own scopes. Each scope keeps the
/// names it declares and the names it could refer to freely; the atom table remembers which scope
/// used a name last, so the reference log holds each name once per scope.
pub(crate) struct LazyRefs {
    refs: Vec<(Atom, u32)>,
    declared_pool: Vec<Atom>,
    var_pool: Vec<Atom>,
    scopes: Vec<LazyScope>,
    scratch_free: Vec<Atom>,
    own_names: [Atom; 3],
}

impl LazyRefs {
    pub(crate) fn clear_for_reuse(&mut self) {
        fn clear_bounded<T>(v: &mut Vec<T>) {
            let bytes = v.capacity().saturating_mul(core::mem::size_of::<T>());
            if bytes > 32 * 1024 {
                *v = Vec::new();
            } else {
                v.clear();
            }
        }
        clear_bounded(&mut self.refs);
        clear_bounded(&mut self.declared_pool);
        clear_bounded(&mut self.var_pool);
        clear_bounded(&mut self.scopes);
        clear_bounded(&mut self.scratch_free);
    }
}

pub(crate) fn parse_script_rules_with_scratch(
    source: &str,
    atoms: &mut AtomTable,
    strict: bool,
    rules: EvalRules,
    arena: Option<AstArena>,
    lazy_refs: &mut Option<Box<LazyRefs>>,
) -> Result<Program, JsError> {
    let _nesting = crate::nesting::start();
    let mut parser = Parser::new_with_scratch(
        source,
        atoms,
        strict,
        rules.is_module,
        arena,
        lazy_refs.take(),
    )
    .map_err(PError::into_inner)?;
    parser.ctx.allow_super = rules.allow_super;
    parser.ctx.allow_super_call = rules.allow_super_call;
    parser.ctx.in_function = rules.allow_new_target || rules.class_init;
    parser.ctx.class_init = rules.class_init;
    parser.ctx.await_reserved |= rules.await_reserved;
    parser.ctx.yield_reserved |= rules.yield_reserved;
    parser.preparse_min_bytes = preparse::entry_min_bytes(&rules, source.len(), false);
    parser.preparse_nested_only = false;
    parser.eval_privates = rules.privates;
    parser.decode_surrogates = rules.decode_surrogates;
    parser.proposals = rules.proposals;
    parser.skip_lazy_blocks = rules.skip_lazy_blocks;
    parser.skip_lazy_refs = rules.skip_lazy_refs;
    parser.in_direct_eval = rules.in_direct_eval;
    let (result, refs) = parser.into_script_program();
    *lazy_refs = refs;
    result.map_err(PError::into_inner)
}

pub(crate) fn parse_dynamic_function_with_scratch(
    source: &str,
    atoms: &mut AtomTable,
    proposals: bool,
    expected_body_open: u32,
    skip_lazy_refs: bool,
    arena: Option<AstArena>,
    lazy_refs: &mut Option<Box<LazyRefs>>,
) -> Result<(Program, FnId), JsError> {
    let _nesting = crate::nesting::start();
    let mut parser = Parser::new_with_scratch(source, atoms, false, false, arena, lazy_refs.take())
        .map_err(PError::into_inner)?;
    parser.proposals = proposals;
    parser.skip_lazy_refs = skip_lazy_refs;
    parser.skip_lazy_blocks = skip_lazy_refs;
    let (result, refs) = parser.into_dynamic_function_program(expected_body_open);
    *lazy_refs = refs;
    result.map_err(PError::into_inner)
}

impl<'a> Parser<'a> {
    pub(crate) fn new_with_scratch(
        source: &'a str,
        atoms: &'a mut AtomTable,
        strict: bool,
        is_module: bool,
        arena: Option<AstArena>,
        lazy_refs: Option<Box<LazyRefs>>,
    ) -> PResult<Self> {
        if source.len() > u32::MAX as usize {
            let span = Span::new(0, 0);
            return Err(PError::syntax(
                "Source exceeds maximum parser input size",
                span,
            ));
        }
        atoms.reserve(source.len() / 256);
        let mut lexer = if is_module {
            Lexer::new_module(source)
        } else {
            Lexer::new(source)
        };
        let cur = lexer.next_token()?;
        let ctx = FuncContext {
            allow_await: is_module,
            await_reserved: is_module,
            yield_reserved: strict || is_module,
            ..FuncContext::default()
        };
        let mut lazy_refs = lazy_refs;
        if let Some(state) = lazy_refs.as_deref_mut() {
            state.own_names = [
                atoms.known_or_intern(Atom::THIS, "this"),
                atoms.known_or_intern(Atom::ARGUMENTS, "arguments"),
                atoms.known_or_intern(Atom::NEW_TARGET, "new.target"),
            ];
        }
        let floor = crate::nesting::stage_floor_limit();
        let initial_safe = crate::nesting::stage_initial_safe();
        Ok(Self {
            source,
            atoms,
            lexer,
            cur,
            prev_end: 0,
            arena: arena.unwrap_or_else(|| AstArena::with_source_hint(source.len())),
            strict: strict || is_module,
            is_module,
            module_top_level: true,
            ctx,
            allow_in: true,
            depth: 0,
            safe_depth: floor,
            floor,
            initial_safe,
            labels: SmallVec::new(),
            label_names: FxHashSet::default(),
            mentions_arguments: false,
            mentions_new_target: false,
            mentions_super: false,
            has_direct_eval: false,
            has_var: false,
            eval_privates: Vec::new(),
            failed_arrows: FxHashSet::default(),
            no_arrow_range: (0, 0),
            decode_surrogates: false,
            proposals: false,
            skip_lazy_blocks: false,
            skip_lazy_refs: false,
            preparse_min_bytes: 0,
            preparse_nested_only: false,
            in_direct_eval: false,
            lazy_refs,
            lazy_depth: 0,
            lazy_user: 0,
            ident_cache_epoch: crate::parser::ident_cache::next_ident_cache_epoch(),
            has_dynamic: false,
            has_with: false,
            has_private: false,
            private_uses: Vec::new(),
            pending_obj_errors: Vec::new(),
            pending_scope_error: None,
            var_scopes: decl_scope::VarScopeTracker::default(),
        })
    }

    pub(crate) fn enter_lazy_scope(&mut self) {
        if self.skip_lazy_refs {
            return;
        }
        self.lazy_depth = self.lazy_depth.saturating_add(1);
        let atoms = &mut *self.atoms;
        let state = self.lazy_refs.get_or_insert_with(|| {
            Box::new(LazyRefs {
                refs: Vec::new(),
                declared_pool: Vec::new(),
                var_pool: Vec::new(),
                scopes: Vec::new(),
                scratch_free: Vec::new(),
                own_names: [
                    atoms.known_or_intern(Atom::THIS, "this"),
                    atoms.known_or_intern(Atom::ARGUMENTS, "arguments"),
                    atoms.known_or_intern(Atom::NEW_TARGET, "new.target"),
                ],
            })
        });
        let user = atoms.new_user();
        state.scopes.push(LazyScope {
            user,
            start: state.refs.len(),
            declared_start: state.declared_pool.len(),
            var_start: state.var_pool.len(),
            is_fn_body: false,
            has_block_fn: false,
            merged_body: false,
        });
        self.lazy_user = user;
    }

    /// Pushes a scope inside a function. Top-level code records no references, so it skips this.
    pub(crate) fn push_lazy_scope(&mut self) -> u32 {
        let saved_depth = self.lazy_depth;
        if saved_depth == 0 || self.skip_lazy_blocks {
            return saved_depth;
        }
        let atoms = &mut *self.atoms;
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return saved_depth;
        };
        self.lazy_depth = saved_depth.saturating_add(1);
        let user = atoms.new_user();
        state.scopes.push(LazyScope {
            user,
            start: state.refs.len(),
            declared_start: state.declared_pool.len(),
            var_start: state.var_pool.len(),
            is_fn_body: false,
            has_block_fn: false,
            merged_body: false,
        });
        self.lazy_user = user;
        saved_depth
    }

    pub(crate) fn push_lazy_body_scope(&mut self) {
        if self.lazy_depth == 0 {
            return;
        }
        let atoms = &mut *self.atoms;
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        self.lazy_depth = self.lazy_depth.saturating_add(1);
        if let Some(top) = state.scopes.last_mut()
            && !top.is_fn_body
            && state.refs.len() == top.start
        {
            top.is_fn_body = true;
            top.merged_body = true;
            return;
        }
        let user = atoms.new_user();
        state.scopes.push(LazyScope {
            user,
            start: state.refs.len(),
            declared_start: state.declared_pool.len(),
            var_start: state.var_pool.len(),
            is_fn_body: true,
            has_block_fn: false,
            merged_body: false,
        });
        self.lazy_user = user;
    }

    pub(crate) fn declare_lazy_name(&mut self, atom: Atom) {
        if self.lazy_depth == 0 || self.skip_lazy_blocks {
            return;
        }
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        if state.scopes.is_empty() {
            return;
        }
        state.declared_pool.push(atom);
    }

    pub(crate) fn declare_lazy_param_name(&mut self, atom: Atom) {
        if self.lazy_depth == 0 {
            return;
        }
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        if state.scopes.is_empty() {
            return;
        }
        state.declared_pool.push(atom);
    }

    /// Records a `var` name in the innermost enclosing function body scope.
    pub(crate) fn declare_lazy_var(&mut self, atom: Atom) {
        if self.lazy_depth == 0 {
            return;
        }
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        if !state.scopes.iter().any(|scope| scope.is_fn_body) {
            return;
        }
        state.var_pool.push(atom);
    }

    pub(crate) fn declare_lazy_specials(&mut self, include_arguments: bool) {
        if self.lazy_depth == 0 {
            return;
        }
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        let own = state.own_names;
        if state.scopes.is_empty() {
            return;
        }
        state.declared_pool.push(own[0]);
        state.declared_pool.push(own[2]);
        if include_arguments {
            state.declared_pool.push(own[1]);
        }
    }

    /// Marks a nested function declaration for Annex B hoisting, or declares a body-level one.
    pub(crate) fn note_lazy_function_decl(&mut self, name: Option<Atom>) {
        if self.lazy_depth == 0 || self.skip_lazy_blocks {
            return;
        }
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        let Some(body_idx) = state.scopes.iter().rposition(|scope| scope.is_fn_body) else {
            return;
        };
        if body_idx + 1 == state.scopes.len() {
            if let Some(atom) = name {
                state.declared_pool.push(atom);
            }
        } else {
            state.scopes[body_idx].has_block_fn = true;
        }
    }

    pub(crate) fn declare_lazy_block_lexicals(&mut self, stmts: &[StmtId]) {
        if self.lazy_depth == 0 || self.skip_lazy_blocks {
            return;
        }
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        if state.scopes.is_empty() {
            return;
        }
        push_direct_lexicals(state, &self.arena, stmts);
    }

    fn lazy_pattern_names(&self, pat: PatId) -> NameList {
        let mut names = NameList::new();
        pattern_names(&self.arena, pat, &mut names);
        names
    }

    pub(crate) fn declare_lazy_pattern_names(&mut self, pat: PatId) {
        if self.lazy_depth == 0 || self.skip_lazy_blocks {
            return;
        }
        let names = self.lazy_pattern_names(pat);
        for (atom, _) in names {
            self.declare_lazy_name(atom);
        }
    }

    pub(crate) fn declare_lazy_pattern_var(&mut self, pat: PatId) {
        if self.lazy_depth == 0 {
            return;
        }
        let names = self.lazy_pattern_names(pat);
        for (atom, _) in names {
            self.declare_lazy_var(atom);
        }
    }

    pub(crate) fn declare_lazy_switch_lexicals(&mut self, cases: &[SwitchCase]) {
        if self.lazy_depth == 0 || self.skip_lazy_blocks {
            return;
        }
        let atoms = {
            let mut atoms: SmallVec<[Atom; 8]> = SmallVec::new();
            for case in cases {
                let stmts = self.arena.stmt_items(case.consequent);
                for decl in collect_block_lexicals(&self.arena, stmts) {
                    atoms.push(decl.atom);
                }
            }
            atoms
        };
        for atom in atoms {
            self.declare_lazy_name(atom);
        }
    }

    pub(crate) fn declare_lazy_for_lexicals(&mut self, stmt: StmtId) {
        if self.lazy_depth == 0 || self.skip_lazy_blocks {
            return;
        }
        let decls = {
            let arena = &self.arena;
            match &arena.stmt(stmt).kind {
                StmtKind::For {
                    init: ForInit::Var(kind, decls),
                    ..
                } if *kind != VarKind::Var => Some(*decls),
                StmtKind::ForIn {
                    left: ForHead::Var(kind, decls),
                    ..
                }
                | StmtKind::ForOf {
                    left: ForHead::Var(kind, decls),
                    ..
                } if *kind != VarKind::Var => Some(*decls),
                _ => None,
            }
        };
        let Some(decls) = decls else {
            return;
        };
        let names = {
            let mut names = NameList::new();
            for decl in self.arena.declarators(decls) {
                pattern_names(&self.arena, decl.pat, &mut names);
            }
            names
        };
        for (atom, _) in names {
            self.declare_lazy_name(atom);
        }
    }

    pub(crate) fn pop_lazy_scope(&mut self, saved_depth: u32) {
        if self.lazy_depth <= saved_depth {
            return;
        }
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        if let Some(top) = state.scopes.last_mut()
            && top.merged_body
        {
            top.merged_body = false;
            self.lazy_depth -= 1;
            return;
        }
        self.pop_lazy_frame(false, None, false);
    }

    pub(crate) fn finish_lazy_function_scope(
        &mut self,
        saved_depth: u32,
        body: Range,
        sloppy: bool,
        own_name: Option<Atom>,
        is_arrow: bool,
    ) -> Range {
        if self.skip_lazy_refs {
            return Range::EMPTY;
        }
        let has_block_fn = self
            .lazy_refs
            .as_ref()
            .and_then(|state| state.scopes.last())
            .is_some_and(|scope| scope.has_block_fn);
        let merged = self
            .lazy_refs
            .as_ref()
            .and_then(|state| state.scopes.last())
            .is_some_and(|scope| scope.merged_body);
        if let Some(state) = self.lazy_refs.as_deref_mut()
            && let Some(scope) = state.scopes.last()
            && scope.is_fn_body
        {
            let vars = &state.var_pool[scope.var_start..];
            state.declared_pool.extend_from_slice(vars);
        }
        if !self.skip_lazy_blocks && body.len != 0 {
            if sloppy && has_block_fn {
                let extra = collect_function_vars(&self.arena, self.arena.stmt_items(body), true);
                if let Some(state) = self.lazy_refs.as_deref_mut() {
                    state
                        .declared_pool
                        .extend(extra.into_iter().map(|(atom, _)| atom));
                }
            }
            if let Some(state) = self.lazy_refs.as_deref_mut() {
                push_direct_lexicals(state, &self.arena, self.arena.stmt_items(body));
            }
        }
        if !merged {
            self.pop_lazy_frame(false, None, false);
        }
        self.pop_lazy_frame(!is_arrow, own_name, true);
        let names = match self.lazy_refs.as_deref() {
            Some(state) => self.arena.append_names(state.scratch_free.iter().copied()),
            None => self.arena.append_names(std::iter::empty()),
        };
        self.lazy_depth = saved_depth;
        names
    }

    fn pop_lazy_frame(&mut self, skip_specials: bool, own_name: Option<Atom>, collect_free: bool) {
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        let Some(frame) = state.scopes.pop() else {
            if collect_free {
                state.scratch_free.clear();
            }
            self.lazy_user = 0;
            return;
        };
        self.lazy_user = state.scopes.last().map_or(0, |scope| scope.user);
        self.lazy_depth = self.lazy_depth.saturating_sub(1);
        pop_lazy_frame_in_place(
            self.atoms,
            state,
            &frame,
            skip_specials,
            own_name,
            collect_free,
        );
    }

    #[inline]
    pub(crate) fn note_lazy_special(&mut self, index: usize) {
        if self.lazy_depth == 0 {
            return;
        }
        let Some(state) = self.lazy_refs.as_deref() else {
            return;
        };
        let atom = state.own_names[index];
        self.note_lazy_ref(atom);
    }

    #[inline(always)]
    pub(crate) fn note_lazy_ref(&mut self, atom: Atom) {
        let user = self.lazy_user;
        if user == 0 || atom.is_invalid() || self.atoms.last_user_eq(atom, user) {
            return;
        }
        self.note_lazy_ref_slow(atom, user);
    }

    #[inline(never)]
    pub(crate) fn note_lazy_ref_slow(&mut self, atom: Atom, user: u32) {
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        let before = self.atoms.set_last_user(atom, user);
        if before != user {
            state.refs.push((atom, before));
        }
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

    pub(crate) fn lazy_lens(&self) -> (u16, u32, u32, u32, u8) {
        self.lazy_refs.as_ref().map_or((0, 0, 0, 0, 0), |state| {
            let top_flags = state.scopes.last().map_or(0, |scope| {
                u8::from(scope.is_fn_body)
                    | (u8::from(scope.merged_body) << 1)
                    | (u8::from(scope.has_block_fn) << 2)
            });
            (
                state.scopes.len() as u16,
                state.refs.len() as u32,
                state.declared_pool.len() as u32,
                state.var_pool.len() as u32,
                top_flags,
            )
        })
    }

    pub(crate) fn restore_lazy_checkpoint(
        &mut self,
        depth: u32,
        scopes_len: usize,
        refs_len: usize,
        declared_len: usize,
        vars_len: usize,
        top_flags: u8,
    ) {
        let mut user = 0u32;
        if let Some(state) = self.lazy_refs.as_deref_mut() {
            let last_users = self.atoms.last_users_mut();
            for (atom, before) in state.refs.drain(refs_len..).rev() {
                if let Some(slot) = last_users.get_mut(atom.0 as usize) {
                    *slot = before;
                }
            }
            state.declared_pool.truncate(declared_len);
            state.var_pool.truncate(vars_len);
            state.scopes.truncate(scopes_len);
            if let Some(top) = state.scopes.last_mut() {
                top.is_fn_body = top_flags & 1 != 0;
                top.merged_body = top_flags & 2 != 0;
                top.has_block_fn = top_flags & 4 != 0;
                user = top.user;
            }
        }
        self.lazy_depth = depth;
        self.lazy_user = if depth == 0 { 0 } else { user };
    }

    #[inline(always)]
    pub(crate) fn lazy_refs_len(&self) -> usize {
        self.lazy_refs
            .as_deref()
            .map_or(0, |state| state.refs.len())
    }

    #[inline(never)]
    pub(crate) fn filter_block_lazy_refs(&mut self, refs_start: usize, lex: &[(Atom, Span)]) {
        let user = self.lazy_user;
        if user == 0 || lex.is_empty() {
            return;
        }
        let Some(state) = self.lazy_refs.as_deref_mut() else {
            return;
        };
        if state.refs.len() <= refs_start {
            return;
        }
        let marked_user = user | AtomTable::USER_DECL_BIT;
        let last_users = self.atoms.last_users_mut();
        for &(atom, _) in lex {
            if let Some(slot) = last_users.get_mut(atom.0 as usize)
                && *slot == user
            {
                *slot = marked_user;
            }
        }
        let mut kept = refs_start;
        let refs_len = state.refs.len();
        for i in refs_start..refs_len {
            let (atom, before) = state.refs[i];
            let Some(slot) = last_users.get_mut(atom.0 as usize) else {
                continue;
            };
            if *slot == marked_user {
                *slot = before;
                continue;
            }
            state.refs[kept] = (atom, before);
            kept += 1;
        }
        state.refs.truncate(kept);
        for &(atom, _) in lex {
            if let Some(slot) = last_users.get_mut(atom.0 as usize)
                && *slot == marked_user
            {
                *slot = user;
            }
        }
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

    pub(crate) fn clear_immediate_function(&mut self, mut expr: ExprId) {
        let func = loop {
            match self.arena.expr(expr).kind {
                ExprKind::Paren { inner } => expr = inner,
                ExprKind::Sequence { items } => {
                    let Some(&last) = self.arena.expr_items(items).last() else {
                        return;
                    };
                    expr = last;
                }
                ExprKind::Function(func) | ExprKind::Arrow(func) => break func,
                _ => return,
            }
        };
        let lazy = &mut self.arena.functions[func.0 as usize].lazy;
        lazy.0 &= !LazyBits::IMMEDIATE;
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

fn push_direct_lexicals(state: &mut LazyRefs, arena: &AstArena, stmts: &[StmtId]) {
    let mut names = NameList::new();
    for &stmt_id in stmts {
        if stmt_id.is_none() {
            continue;
        }
        match &arena.stmt(stmt_id).kind {
            StmtKind::VarDecl { kind, decls } if *kind != VarKind::Var => {
                for decl in arena.declarators(*decls) {
                    names.clear();
                    pattern_names(arena, decl.pat, &mut names);
                    state
                        .declared_pool
                        .extend(names.iter().map(|&(atom, _)| atom));
                }
            }
            StmtKind::ClassDecl { class } => {
                if let Some(atom) = arena.classes[class.0 as usize].name {
                    state.declared_pool.push(atom);
                }
            }
            StmtKind::FunctionDecl { func } => {
                if let Some(atom) = arena.functions[func.0 as usize].name {
                    state.declared_pool.push(atom);
                }
            }
            _ => {}
        }
    }
}

#[inline]
fn pop_empty_lazy_refs(
    last_users: &mut [u32],
    refs: &mut [(Atom, u32)],
    start: usize,
    parent_user: Option<u32>,
) -> usize {
    let mut kept = start;
    for i in start..refs.len() {
        let (atom, before) = refs[i];
        let Some(slot) = last_users.get_mut(atom.0 as usize) else {
            continue;
        };
        if let Some(pu) = parent_user {
            *slot = pu;
            if before != pu {
                refs[kept] = (atom, before);
                kept += 1;
            }
        } else {
            *slot = before;
        }
    }
    kept
}

fn pop_lazy_frame_in_place(
    atoms: &mut AtomTable,
    state: &mut LazyRefs,
    frame: &LazyScope,
    skip_specials: bool,
    own_name: Option<Atom>,
    collect_free: bool,
) {
    let start = frame.start;
    if collect_free {
        state.scratch_free.clear();
    }
    if state.refs.len() == start {
        state.declared_pool.truncate(frame.declared_start);
        if frame.is_fn_body {
            state.var_pool.truncate(frame.var_start);
        }
        return;
    }
    let declared_len = state.declared_pool.len() - frame.declared_start;
    if declared_len == 0 && !collect_free && !skip_specials && own_name.is_none() {
        let parent_user = state.scopes.last().map(|scope| scope.user);
        let kept = pop_empty_lazy_refs(atoms.last_users_mut(), &mut state.refs, start, parent_user);
        state.refs.truncate(kept);
        state.declared_pool.truncate(frame.declared_start);
        if frame.is_fn_body {
            state.var_pool.truncate(frame.var_start);
        }
        return;
    }
    let frame_user = frame.user;
    let marked_user = frame_user | AtomTable::USER_DECL_BIT;
    let parent_user = state.scopes.last().map(|scope| scope.user);
    let LazyRefs {
        refs,
        declared_pool,
        var_pool,
        scratch_free,
        own_names,
        ..
    } = state;
    let last_users = atoms.last_users_mut();
    for &atom in &declared_pool[frame.declared_start..] {
        if let Some(slot) = last_users.get_mut(atom.0 as usize)
            && *slot == frame_user
        {
            *slot = marked_user;
        }
    }
    let mut kept = start;
    let refs_len = refs.len();
    for i in start..refs_len {
        let (atom, before) = refs[i];
        let Some(slot) = last_users.get_mut(atom.0 as usize) else {
            continue;
        };
        if *slot == marked_user {
            *slot = before;
            continue;
        }
        if collect_free {
            scratch_free.push(atom);
        }
        let propagate = !(skip_specials && own_names.contains(&atom)) && Some(atom) != own_name;
        if propagate && let Some(pu) = parent_user {
            *slot = pu;
            if before != pu {
                refs[kept] = (atom, before);
                kept += 1;
            }
        } else {
            *slot = before;
        }
    }
    refs.truncate(kept);
    declared_pool.truncate(frame.declared_start);
    if frame.is_fn_body {
        var_pool.truncate(frame.var_start);
    }
}
