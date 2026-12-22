// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Two-pass scope resolution, TDZ tracking, and Lua-style upvalue capture.
//! Pass 1 hoists var/function and block lexical bindings with init spans; pass 2
//! resolves identifiers while emitting and chains upvalue descriptors through parents.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::UpvalueDesc;
use crate::parser::PError as JsError;
use crate::error::{ErrorKind, Span};
use crate::parser::ast::*;

mod refscan;

pub(crate) use refscan::{analyze_lexicals, analyze_params, analyze_switch_lexicals};

/// Bound name with its source span.
pub(crate) type NameList = SmallVec<[(Atom, Span); 8]>;

/// Lexical binding category used for TDZ and Annex B decisions.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BindingKind {
    Var,
    Let,
    Const,
    /// A named function expression's immutable inner name; sloppy writes are ignored.
    FunctionName,
    Class,
    Function,
    Param,
    Catch,
    Arguments,
}

impl BindingKind {
    /// Returns `true` when the binding has a temporal dead zone before init.
    #[inline]
    pub(crate) fn is_lexical(self) -> bool {
        matches!(
            self,
            Self::Let | Self::Const | Self::FunctionName | Self::Class | Self::Function
        )
    }

    /// Returns `true` when a `needs_tdz` binding of this kind can be read before init.
    /// Parameters qualify when an earlier or their own parameter expression reads them.
    #[inline]
    pub(crate) fn has_tdz(self) -> bool {
        self.is_lexical() || self == Self::Param
    }
}

/// One name bound in a function register or a script/module global slot.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Binding {
    pub atom: Atom,
    pub reg: u8,
    pub wide_slot: Option<u16>,
    pub id: u32,
    pub owner: usize,
    pub kind: BindingKind,
    pub global: bool,
    /// Byte offset where the binding becomes initialized (0 means entry).
    pub init_pos: u32,
    /// True when any syntactic reference occurs before `init_pos`.
    pub needs_tdz: bool,
    /// Set once a nested chunk captures this register.
    pub captured: bool,
}

/// One active lexical scope belonging to a function frame.
#[derive(Clone, Debug)]
pub(crate) struct ScopeFrame {
    pub bindings: SmallVec<[Binding; 8]>,
    atoms: SmallVec<[Atom; 8]>,
    index: Option<FxHashMap<Atom, u32>>,
    pub start_reg: u8,
    pub wide_start: u16,
    /// True when this frame is a catch clause with a simple identifier parameter.
    pub simple_catch: bool,
    /// True when the frame belongs to the function whose `var`s an eval extends.
    pub own_vars: bool,
}

const SCOPE_INDEX_THRESHOLD: usize = 12;

impl ScopeFrame {
    pub(crate) fn new(start_reg: u8, wide_start: u16) -> Self {
        Self {
            bindings: SmallVec::new(),
            atoms: SmallVec::new(),
            index: None,
            start_reg,
            wide_start,
            simple_catch: false,
            own_vars: false,
        }
    }

    #[inline(always)]
    pub(crate) fn push_binding(&mut self, binding: Binding) {
        let slot = self.bindings.len() as u32;
        self.atoms.push(binding.atom);
        self.bindings.push(binding);
        if let Some(index) = &mut self.index {
            index.entry(binding.atom).or_insert(slot);
        } else if self.bindings.len() > SCOPE_INDEX_THRESHOLD {
            self.build_index();
        }
    }

    #[cold]
    #[inline(never)]
    fn build_index(&mut self) {
        let mut index = FxHashMap::default();
        index.reserve(self.bindings.len() * 2);
        for (i, entry) in self.bindings.iter().enumerate() {
            index.entry(entry.atom).or_insert(i as u32);
        }
        self.index = Some(index);
    }

    #[inline(always)]
    pub(crate) fn find(&self, atom: Atom) -> Option<Binding> {
        if let Some(index) = &self.index {
            return index
                .get(&atom)
                .and_then(|&slot| self.bindings.get(slot as usize))
                .copied();
        }
        let pos = self.atoms.iter().position(|&entry| entry == atom)?;
        self.bindings.get(pos).copied()
    }
}

/// Resolution result for an identifier or `this` reference.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Resolved {
    Local {
        reg: u8,
        kind: BindingKind,
        init_pos: u32,
        needs_tdz: bool,
    },
    WideLocal {
        slot: u16,
        kind: BindingKind,
        init_pos: u32,
        needs_tdz: bool,
    },
    Upval {
        index: u16,
        kind: BindingKind,
        init_pos: u32,
        needs_tdz: bool,
    },
    Global,
    Dynamic {
        depth: u8,
    },
}

/// Lexical declaration collected by the hoisting pass.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LexDecl {
    pub atom: Atom,
    pub kind: BindingKind,
    pub init_pos: u32,
    /// Set when a reference to `atom` occurs before `init_pos`.
    pub needs_tdz: bool,
}

/// Block-scope lexical declarations collected in source order.
pub(crate) type LexDecls = SmallVec<[LexDecl; 8]>;

/// Resolved Annex B outer var write for a block-level function declaration.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AnnexBWrite {
    pub target: Binding,
    pub source_reg: u8,
    pub source_wide: Option<u16>,
}

/// Collects identifier names bound by a pattern.
pub(crate) fn pattern_names(arena: &AstArena, pat: PatId, out: &mut NameList) {
    if pat.is_none() {
        return;
    }
    let node = arena.pat(pat);
    match &node.kind {
        PatKind::Ident(atom) => out.push((*atom, node.span)),
        PatKind::Array { elems } => {
            for &elem in arena.pat_items(*elems) {
                pattern_names(arena, elem, out);
            }
        }
        PatKind::Object { props } => {
            for prop in arena.pat_props(*props) {
                match prop {
                    PatProp::KeyValue { value, .. } => pattern_names(arena, *value, out),
                    PatProp::Shorthand { name, .. } => out.push((*name, node.span)),
                    PatProp::Rest(rest) => pattern_names(arena, *rest, out),
                }
            }
        }
        PatKind::Default { pat, .. } => pattern_names(arena, *pat, out),
        PatKind::Rest(inner) => pattern_names(arena, *inner, out),
    }
}

/// Collects direct block-level lexical declarations.
pub(crate) fn collect_block_lexicals(arena: &AstArena, stmts: &[StmtId]) -> LexDecls {
    let mut out = LexDecls::new();
    let mut names = NameList::new();
    for &stmt_id in stmts {
        let stmt = arena.stmt(stmt_id);
        match &stmt.kind {
            StmtKind::VarDecl { kind, decls } if *kind != VarKind::Var => {
                let binding_kind = match kind {
                    VarKind::Const | VarKind::Using | VarKind::AwaitUsing => BindingKind::Const,
                    _ => BindingKind::Let,
                };
                for decl in arena.declarators(*decls) {
                    let init_pos = if decl.init.is_none() {
                        stmt.span.end
                    } else {
                        arena.expr(decl.init).span.end
                    };
                    if let PatKind::Ident(atom) = arena.pat(decl.pat).kind {
                        out.push(LexDecl {
                            atom,
                            kind: binding_kind,
                            init_pos,
                            needs_tdz: false,
                        });
                        continue;
                    }
                    names.clear();
                    pattern_names(arena, decl.pat, &mut names);
                    for &(atom, _) in &names {
                        out.push(LexDecl {
                            atom,
                            kind: binding_kind,
                            init_pos,
                            needs_tdz: false,
                        });
                    }
                }
            }
            StmtKind::ClassDecl { class } => {
                let node = &arena.classes[class.0 as usize];
                if let Some(atom) = node.name {
                    out.push(LexDecl {
                        atom,
                        kind: BindingKind::Class,
                        init_pos: node.span.end,
                        needs_tdz: false,
                    });
                }
            }
            StmtKind::FunctionDecl { func } => {
                let node = &arena.functions[func.0 as usize];
                if let Some(atom) = node.name {
                    out.push(LexDecl {
                        atom,
                        kind: BindingKind::Function,
                        init_pos: 0,
                        needs_tdz: false,
                    });
                }
            }
            _ => {}
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnnexBListKind {
    Root,
    Block,
    Case,
}

/// Collects direct lexical declarations in a statement list for Annex B checks.
fn collect_lexical_blockers(
    arena: &AstArena,
    stmts: &[StmtId],
    include_functions: bool,
    out: &mut SmallVec<[(Atom, StmtId); 8]>,
) {
    let mut names = NameList::new();
    for &stmt_id in stmts {
        if stmt_id.is_none() {
            continue;
        }
        let stmt = arena.stmt(stmt_id);
        match &stmt.kind {
            StmtKind::VarDecl { kind, decls } if *kind != VarKind::Var => {
                for decl in arena.declarators(*decls) {
                    names.clear();
                    pattern_names(arena, decl.pat, &mut names);
                    for &(atom, _) in &names {
                        out.push((atom, stmt_id));
                    }
                }
            }
            StmtKind::ClassDecl { class } => {
                if let Some(atom) = arena.classes[class.0 as usize].name {
                    out.push((atom, stmt_id));
                }
            }
            StmtKind::FunctionDecl { func } if include_functions => {
                if let Some(atom) = arena.functions[func.0 as usize].name {
                    out.push((atom, stmt_id));
                }
            }
            _ => {}
        }
    }
}

struct AnnexBWalker<'a> {
    arena: &'a AstArena,
    sloppy: bool,
    out: &'a mut SmallVec<[(Atom, BindingKind); 8]>,
}

impl AnnexBWalker<'_> {
    fn walk_list(
        &mut self,
        stmts: &[StmtId],
        ancestors: &mut SmallVec<[Atom; 8]>,
        kind: AnnexBListKind,
    ) {
        let include_functions = kind != AnnexBListKind::Root;
        let mut blockers: SmallVec<[(Atom, StmtId); 8]> = SmallVec::new();
        collect_lexical_blockers(self.arena, stmts, include_functions, &mut blockers);
        for &stmt_id in stmts {
            if stmt_id.is_none() {
                continue;
            }
            self.walk_list_item(stmt_id, kind, ancestors, &blockers);
        }
    }

    fn walk_list_item(
        &mut self,
        stmt_id: StmtId,
        kind: AnnexBListKind,
        ancestors: &mut SmallVec<[Atom; 8]>,
        blockers: &[(Atom, StmtId)],
    ) {
        let function = match &self.arena.stmt(stmt_id).kind {
            StmtKind::FunctionDecl { func } => {
                let node = &self.arena.functions[func.0 as usize];
                (node.name, node.is_generator || node.is_async)
            }
            _ => return self.walk_descendant(stmt_id, ancestors, blockers),
        };
        let (atom, is_async_or_gen) = function;
        let Some(atom) = atom else { return };
        if kind == AnnexBListKind::Root {
            self.out.push((atom, BindingKind::Function));
            return;
        }
        if is_async_or_gen || !self.sloppy || ancestors.contains(&atom) {
            return;
        }
        if blockers
            .iter()
            .any(|&(name, id)| name == atom && id != stmt_id)
        {
            return;
        }
        self.out.push((atom, BindingKind::Var));
    }

    fn walk_descendant(
        &mut self,
        stmt_id: StmtId,
        ancestors: &mut SmallVec<[Atom; 8]>,
        blockers: &[(Atom, StmtId)],
    ) {
        let base = ancestors.len();
        for &(atom, _) in blockers {
            ancestors.push(atom);
        }
        self.walk_stmt(stmt_id, ancestors);
        ancestors.truncate(base);
    }

    fn walk_if_branch(&mut self, stmt_id: StmtId, ancestors: &mut SmallVec<[Atom; 8]>) {
        if stmt_id.is_none() {
            return;
        }
        let function = match &self.arena.stmt(stmt_id).kind {
            StmtKind::FunctionDecl { func } => Some(*func),
            _ => None,
        };
        if let Some(func) = function {
            let node = &self.arena.functions[func.0 as usize];
            if self.sloppy
                && !node.is_generator
                && !node.is_async
                && let Some(atom) = node.name
                && !ancestors.contains(&atom)
            {
                self.out.push((atom, BindingKind::Var));
            }
            return;
        }
        self.walk_stmt(stmt_id, ancestors);
    }

    fn push_var_names(&mut self, decls: Range) {
        let arena = self.arena;
        let mut names = NameList::new();
        for decl in arena.declarators(decls) {
            names.clear();
            pattern_names(arena, decl.pat, &mut names);
            for &(atom, _) in &names {
                self.out.push((atom, BindingKind::Var));
            }
        }
    }

    fn walk_stmt(&mut self, stmt_id: StmtId, ancestors: &mut SmallVec<[Atom; 8]>) {
        if stmt_id.is_none() {
            return;
        }
        let arena = self.arena;
        match &arena.stmt(stmt_id).kind {
            StmtKind::Block { body } => {
                let stmts = arena.stmt_items(*body);
                self.walk_list(stmts, ancestors, AnnexBListKind::Block);
            }
            StmtKind::VarDecl {
                kind: VarKind::Var,
                decls,
            } => self.push_var_names(*decls),
            StmtKind::If {
                consequent,
                alternate,
                ..
            } => {
                self.walk_if_branch(*consequent, ancestors);
                self.walk_if_branch(*alternate, ancestors);
            }
            StmtKind::For { init, body, .. } => {
                let base = ancestors.len();
                match init {
                    ForInit::Var(VarKind::Var, decls) => self.push_var_names(*decls),
                    ForInit::Var(_, decls) => push_head_blockers(arena, *decls, ancestors),
                    ForInit::Expr(_) | ForInit::None => {}
                }
                self.walk_stmt(*body, ancestors);
                ancestors.truncate(base);
            }
            StmtKind::ForIn { left, body, .. } | StmtKind::ForOf { left, body, .. } => {
                let base = ancestors.len();
                match left {
                    ForHead::Var(VarKind::Var, decls) => self.push_var_names(*decls),
                    ForHead::Var(_, decls) => push_head_blockers(arena, *decls, ancestors),
                    ForHead::Expr(_) => {}
                }
                self.walk_stmt(*body, ancestors);
                ancestors.truncate(base);
            }
            StmtKind::While { body, .. }
            | StmtKind::DoWhile { body, .. }
            | StmtKind::With { body, .. } => self.walk_stmt(*body, ancestors),
            StmtKind::Labeled { body, .. } => {
                if !matches!(arena.stmt(*body).kind, StmtKind::FunctionDecl { .. }) {
                    self.walk_stmt(*body, ancestors);
                }
            }
            StmtKind::Switch { cases, .. } => {
                let case_list: SmallVec<[StmtId; 8]> = arena
                    .cases(*cases)
                    .iter()
                    .flat_map(|case| arena.stmt_items(case.consequent).iter().copied())
                    .collect();
                self.walk_list(&case_list, ancestors, AnnexBListKind::Case);
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                self.walk_stmt(*block, ancestors);
                if let Some(clause) = handler {
                    let base = ancestors.len();
                    let simple = !clause.param.is_none()
                        && matches!(arena.pat(clause.param).kind, PatKind::Ident(_));
                    if !clause.param.is_none() && !simple {
                        let mut names = NameList::new();
                        pattern_names(arena, clause.param, &mut names);
                        for &(atom, _) in &names {
                            ancestors.push(atom);
                        }
                    }
                    self.walk_stmt(clause.body, ancestors);
                    ancestors.truncate(base);
                }
                self.walk_stmt(*finalizer, ancestors);
            }
            _ => {}
        }
    }
}

fn push_head_blockers(arena: &AstArena, decls: Range, out: &mut SmallVec<[Atom; 8]>) {
    let mut names = NameList::new();
    for decl in arena.declarators(decls) {
        names.clear();
        pattern_names(arena, decl.pat, &mut names);
        for &(atom, _) in &names {
            out.push(atom);
        }
    }
}

/// Collects `var` and function declarations hoisted to a function root.
pub(crate) fn collect_function_vars(
    arena: &AstArena,
    stmts: &[StmtId],
    sloppy: bool,
) -> SmallVec<[(Atom, BindingKind); 8]> {
    let mut out = SmallVec::new();
    let mut ancestors = SmallVec::new();
    let mut walker = AnnexBWalker {
        arena,
        sloppy,
        out: &mut out,
    };
    walker.walk_list(stmts, &mut ancestors, AnnexBListKind::Root);
    out
}

/// Returns true when an Annex B function candidate with `atom` is present.
pub(crate) fn has_annex_b_function(arena: &AstArena, stmts: &[StmtId], atom: Atom) -> bool {
    collect_function_vars(arena, stmts, true)
        .iter()
        .any(|&(name, kind)| name == atom && kind == BindingKind::Var)
}

impl<'a> crate::compiler::emit::Compiler<'a> {
    pub(crate) fn lookup_binding(&self, func_idx: usize, atom: Atom) -> Option<(Binding, usize)> {
        let ctx = self.funcs.get(func_idx)?;
        for (frame_idx, frame) in ctx.scopes.iter().enumerate().rev() {
            if let Some(binding) = frame.find(atom) {
                return Some((binding, frame_idx));
            }
        }
        None
    }

    #[inline(always)]
    pub(crate) fn find_in_func_scopes(&self, func_idx: usize, atom: Atom) -> Option<Binding> {
        self.lookup_binding(func_idx, atom)
            .map(|(binding, _)| binding)
    }

    pub(crate) fn mark_captured(&mut self, owner: usize, id: u32) {
        if let Some(ctx) = self.funcs.get_mut(owner) {
            for frame in ctx.scopes.iter_mut().rev() {
                if let Some(binding) = frame.bindings.iter_mut().find(|b| b.id == id) {
                    binding.captured = true;
                    return;
                }
            }
        }
    }

    pub(crate) fn ensure_upvalue(
        &mut self,
        func_idx: usize,
        owner: usize,
        binding_id: u32,
        reg: u16,
    ) -> Result<u16, JsError> {
        if let Some(ctx) = self.funcs.get(func_idx)
            && let Some(&(_, idx)) = ctx.upvalue_cache.iter().find(|(id, _)| *id == binding_id)
        {
            return Ok(idx);
        }
        let parent = self
            .funcs
            .get(func_idx)
            .and_then(|ctx| ctx.parent)
            .ok_or_else(|| {
                JsError::new(ErrorKind::InternalError, "upvalue capture without parent")
            })?;
        let desc = if parent == owner {
            self.mark_captured(owner, binding_id);
            UpvalueDesc {
                is_local: true,
                index: reg,
            }
        } else {
            let parent_slot = self.ensure_upvalue(parent, owner, binding_id, reg)?;
            UpvalueDesc {
                is_local: false,
                index: parent_slot,
            }
        };
        let ctx = self.funcs.get_mut(func_idx).ok_or_else(|| {
            JsError::new(
                ErrorKind::InternalError,
                "missing compiler frame for capture",
            )
        })?;
        if ctx.upvalues.len() >= u16::MAX as usize {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "upvalue table overflow",
            ));
        }
        let idx = ctx.upvalues.len() as u16;
        ctx.upvalues.push(desc);
        ctx.upvalue_cache.push((binding_id, idx));
        Ok(idx)
    }

    /// Resolves an identifier, searching dynamic scopes before lexical bindings.
    pub(crate) fn resolve_name(&mut self, atom: Atom) -> Result<Resolved, JsError> {
        if !self.has_dynamic_scopes() {
            return self.resolve_static(atom);
        }
        if atom == self.atom_this || atom == self.atom_new_target {
            return self.resolve_static(atom);
        }
        let depth = self.dynamic_depth(atom);
        if depth == 0 {
            return self.resolve_static(atom);
        }
        if self
            .atoms
            .resolve(atom)
            .is_some_and(|text| text.starts_with('\0'))
        {
            return self.resolve_static(atom);
        }
        Ok(Resolved::Dynamic { depth })
    }

    /// Resolves an identifier against current and enclosing lexical scopes only.
    pub(crate) fn resolve_static(&mut self, atom: Atom) -> Result<Resolved, JsError> {
        let cur = self.cur;
        if let Some((binding, _)) = self.lookup_binding(cur, atom) {
            return self.resolved_from_binding(cur, binding);
        }
        let mut parent = self.funcs.get(cur).and_then(|ctx| ctx.parent);
        while let Some(owner) = parent {
            if let Some((binding, _)) = self.lookup_binding(owner, atom) {
                if binding.global {
                    return Ok(Resolved::Global);
                }
                let slot = binding.wide_slot.unwrap_or(u16::from(binding.reg));
                let index = self.ensure_upvalue(cur, binding.owner, binding.id, slot)?;
                return Ok(Resolved::Upval {
                    index,
                    kind: binding.kind,
                    init_pos: binding.init_pos,
                    needs_tdz: binding.needs_tdz,
                });
            }
            parent = self.funcs.get(owner).and_then(|ctx| ctx.parent);
        }
        Ok(Resolved::Global)
    }

    fn resolved_from_binding(&self, cur: usize, binding: Binding) -> Result<Resolved, JsError> {
        if binding.global {
            return Ok(Resolved::Global);
        }
        if binding.owner != cur {
            let index = binding.id;
            let _ = index;
            return Err(JsError::new(
                ErrorKind::InternalError,
                "local binding from foreign frame",
            ));
        }
        if let Some(slot) = binding.wide_slot {
            return Ok(Resolved::WideLocal {
                slot,
                kind: binding.kind,
                init_pos: binding.init_pos,
                needs_tdz: binding.needs_tdz,
            });
        }
        Ok(Resolved::Local {
            reg: binding.reg,
            kind: binding.kind,
            init_pos: binding.init_pos,
            needs_tdz: binding.needs_tdz,
        })
    }

    /// Retypes a hoisted root `var arguments` binding as the arguments object.
    pub(crate) fn retype_root_var_as_arguments(&mut self) -> Option<(u8, Option<u16>)> {
        let atom = self.atom_arguments;
        let ctx = self.funcs.get_mut(self.cur)?;
        let scope = ctx.func_scope;
        let frame = ctx.scopes.get_mut(scope)?;
        let binding = frame
            .bindings
            .iter_mut()
            .find(|binding| binding.atom == atom)?;
        if binding.global || binding.kind != BindingKind::Var {
            return None;
        }
        binding.kind = BindingKind::Arguments;
        Some((binding.reg, binding.wide_slot))
    }

    /// Marks the current scope frame as a catch clause with a simple parameter.
    pub(crate) fn set_current_catch_simple(&mut self, simple: bool) {
        if let Some(ctx) = self.funcs.get_mut(self.cur)
            && let Some(frame) = ctx.scopes.last_mut()
        {
            frame.simple_catch = simple;
        }
    }

    /// Resolves an Annex B function declaration's outer var write, if eligible.
    pub(crate) fn annex_b_outer_write(&self, atom: Atom) -> Option<AnnexBWrite> {
        let ctx = self.funcs.get(self.cur)?;
        let scope_idx = ctx.scopes.len().checked_sub(1)?;
        if scope_idx == ctx.func_scope {
            return None;
        }
        let candidate = ctx.scopes[scope_idx].find(atom)?;
        if candidate.kind != BindingKind::Function {
            return None;
        }
        let target_frame = ctx.scopes.get(ctx.func_scope)?;
        let target = target_frame.find(atom)?;
        if !matches!(target.kind, BindingKind::Var | BindingKind::Function) {
            return None;
        }
        for (index, frame) in ctx.scopes.iter().enumerate() {
            for binding in &frame.bindings {
                if binding.atom != atom {
                    continue;
                }
                if index == scope_idx && binding.id == candidate.id {
                    continue;
                }
                match binding.kind {
                    BindingKind::Var => {}
                    BindingKind::Function if index == ctx.func_scope => {}
                    BindingKind::Catch if frame.simple_catch => {}
                    _ => return None,
                }
            }
        }
        Some(AnnexBWrite {
            target,
            source_reg: candidate.reg,
            source_wide: candidate.wide_slot,
        })
    }

    /// Returns the block function binding an eval's var declaration can update directly.
    pub(crate) fn eval_annex_b_write(&self, atom: Atom) -> Option<Binding> {
        let ctx = self.funcs.get(self.cur)?;
        let scope_idx = ctx.scopes.len().checked_sub(1)?;
        if scope_idx == ctx.func_scope {
            return None;
        }
        let candidate = ctx.scopes[scope_idx].find(atom)?;
        if candidate.kind != BindingKind::Function {
            return None;
        }
        for (index, frame) in ctx.scopes.iter().enumerate() {
            if index == scope_idx {
                continue;
            }
            for binding in &frame.bindings {
                if binding.atom != atom {
                    continue;
                }
                match binding.kind {
                    BindingKind::Catch if frame.simple_catch => {}
                    _ => return None,
                }
            }
        }
        Some(candidate)
    }

    /// Returns the start register of a scope frame.
    pub(crate) fn scope_start_reg(&self, scope_idx: usize) -> u8 {
        self.funcs
            .get(self.cur)
            .and_then(|ctx| ctx.scopes.get(scope_idx))
            .map_or(0, |frame| frame.start_reg)
    }

    /// Returns the current active binding for `atom` if local to this frame.
    pub(crate) fn local_binding(&self, atom: Atom) -> Option<Binding> {
        self.find_in_func_scopes(self.cur, atom)
    }

    /// Emits a TDZ check for a wide local when the reference precedes init.
    pub(crate) fn check_wide_local_tdz(
        &mut self,
        slot: u16,
        kind: BindingKind,
        init_pos: u32,
        needs_tdz: bool,
        at: u32,
        span: Span,
    ) -> Result<(), JsError> {
        if needs_tdz && kind.has_tdz() && at < init_pos {
            let mark = self.temp_mark();
            let tmp = self.alloc_temp(span)?;
            self.emit_get_wide_local(tmp, slot, span);
            self.emit_check_tdz(tmp, span);
            self.free_temps(mark);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU32;

    use crate::DefaultHost;
    use crate::compiler::{compile_script, verify_chunk};
    use crate::error::{ErrorKind, JsError};
    use crate::parser::parse_script;
    use crate::realm::Realm;
    use crate::value::{ChunkId, Value};

    fn eval_ast(source: &str) -> Result<Value, JsError> {
        let mut realm = Realm::new().expect("realm");
        let vm = &mut realm.vm;
        let program = parse_script(source, &mut vm.atoms, false)?;
        let id = compile_script(&program, &mut vm.heap, &mut vm.atoms, &mut vm.chunks, false)?;
        for index in 1..=vm.chunks.len() {
            let raw = NonZeroU32::new(index as u32).expect("nonzero chunk id");
            let body = vm
                .chunks
                .get(ChunkId::new(raw))
                .and_then(|chunk| chunk.as_resident())
                .expect("resident chunk");
            verify_chunk(body).expect("emitted chunk verifies");
        }
        let this = vm
            .global_object
            .map_or(Value::UNDEFINED, Value::from_object);
        let mut host = DefaultHost;
        vm.execute_chunk(id, this, &[], &mut host)
    }

    fn is_undefined(source: &str) -> bool {
        matches!(eval_ast(source), Ok(value) if value.is_undefined())
    }

    fn is_true(source: &str) -> bool {
        matches!(eval_ast(source), Ok(value) if value.as_bool() == Some(true))
    }

    fn throws_reference_error(source: &str) -> bool {
        matches!(eval_ast(source), Err(error) if error.kind == ErrorKind::ReferenceError)
    }

    fn with_wide_locals(body: &str) -> String {
        let locals: String = (0..300)
            .map(|index| format!("let v{index} = {index};"))
            .collect();
        format!("(() => {{ {locals} {body} }})()")
    }

    #[test]
    fn uninitialized_let_initializes_to_undefined_at_declaration() {
        assert!(is_undefined("let x; x"));
        assert!(is_undefined("function f() { let x; return x; } f()"));
        assert!(is_undefined("function f() { { let x; return x; } } f()"));
        assert!(is_undefined(
            "function f() { { if (false) x; let x; return x; } } f()"
        ));
        assert!(is_undefined(
            "function f() { const g = () => x; let x; return g(); } f()"
        ));
        assert!(is_undefined("let g = () => x; let x; g()"));
        assert!(is_true(
            "function f() { let x, y; return x === undefined && y === undefined; } f()"
        ));
        assert!(is_true(
            "function f() { var out = []; \
             for (var i = 0; i < 2; i++) { let x; out.push(x === undefined); if (i === 0) x = 5; } \
             return out[0] && out[1]; } f()"
        ));
    }

    #[test]
    fn uninitialized_let_keeps_tdz_before_declaration() {
        assert!(throws_reference_error("x; let x;"));
        assert!(throws_reference_error("{ x; let x; }"));
        assert!(throws_reference_error(
            "function f() { return x; } f(); let x;"
        ));
        assert!(throws_reference_error("function f() { x; let x; } f()"));
        assert!(throws_reference_error("function f() { { x; let x; } } f()"));
        assert!(throws_reference_error("function f() { let x = x; } f()"));
        assert!(throws_reference_error(
            "function f() { const g = () => x; g(); let x; } f()"
        ));
    }

    #[test]
    fn annex_b_block_functions_hoist_and_update_outer_var() {
        assert!(is_true(
            "var init, after; (function() { init = f; { function f() { return 1; } } \
             after = typeof f; }()); init === undefined && after === 'function'"
        ));
        assert!(is_true(
            "var seen; (function() { { function f() { return 1; } } \
             if (true) function f() { return 2; } seen = f(); }()); seen === 2"
        ));
        assert!(is_true(
            "(function() { if (true) function f() { return 3; } return f(); }()) === 3"
        ));
        assert!(is_true(
            "(function() { if (false) function f() {} return typeof f; }()) === 'undefined'"
        ));
    }

    #[test]
    fn annex_b_block_functions_respect_strict_early_errors_and_params() {
        assert!(throws_reference_error(
            "\"use strict\"; { function f() {} } f;"
        ));
        assert!(is_true(
            "(function() { let f = 1; { function f() {} } return f === 1; }())"
        ));
        assert!(is_true(
            "(function() { { function f() { return 1; } { function f() { return 2; } } \
             return f() === 1; } }())"
        ));
        assert!(is_true(
            "(function(f) { { function f() {} } return f === 7; }(7))"
        ));
        assert!(is_true(
            "(function() { try { throw 1; } catch ({ f }) { \
             if (true) function f() {} } return typeof f === 'undefined'; }())"
        ));
        assert!(is_true(
            "(function() { try { throw 1; } catch (f) { \
             if (true) function f() {} } return typeof f === 'function'; }())"
        ));
        assert!(is_true(
            "(function() { let f = 5; if (true) function f() {} return f === 5; }())"
        ));
        assert!(is_true(
            "(function() { var after; if (true) function f() { return 1; } \
             after = f(); var f = 2; return after === 1; }())"
        ));
    }

    #[test]
    fn wide_scope_close_leaves_outer_captured_wide_locals_open() {
        assert!(is_true(&with_wide_locals(
            "let x = 0, get = null, keep, n = 0; \
             while (n < 2) { { let y = n; keep = () => y; } \
             if (get === null) get = () => x; n = n + 1; x = n * 10; } \
             return get() === 20 && keep() === 1;"
        )));
    }

    #[test]
    fn wide_loop_bindings_stay_per_iteration_beside_captured_wide_locals() {
        assert!(is_true(&with_wide_locals(
            "const g = () => v299, fs = []; \
             for (let i = 0; i < 2; i = i + 1) fs.push(() => i); \
             for (const k of ['a', 'b']) fs.push(() => k); \
             return fs.map((f) => f()).join() + g() === '0,1,a,b299';"
        )));
    }

    #[test]
    fn wide_named_function_expressions_reuse_their_name_temps() {
        let pushes: String = (0..64)
            .map(|index| format!("out.push(function f{index}() {{ return f{index}; }});"))
            .collect();
        assert!(is_true(&with_wide_locals(&format!(
            "const g = () => v299, out = []; {pushes} \
             return out.length === 64 && out.every((f) => f() === f) && g() === 299;"
        ))));
    }
}
