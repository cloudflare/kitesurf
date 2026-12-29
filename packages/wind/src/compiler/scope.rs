// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Two-pass scope resolution, TDZ tracking, and Lua-style upvalue capture.
//! Pass 1 hoists var/function and block lexical bindings with init spans; pass 2
//! resolves identifiers while emitting and chains upvalue descriptors through parents.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::UpvalueDesc;
use crate::compiler::emit::FuncCtx;
use crate::parser::PError as JsError;
use crate::error::{ErrorKind, Span};
use crate::parser::ast::*;

mod refscan;
pub(crate) mod small_collections;

pub(crate) use small_collections::UpvalueCache;

pub(crate) use crate::compiler::analyze::walk::visit_stmt;
pub(crate) use refscan::{
    analyze_for_decl_lexicals, analyze_lexicals, analyze_params, analyze_switch_lexicals,
    expr_references_any, reads_class_name_early,
};

/// Bound name with its source span.
pub(crate) type NameList = SmallVec<[(Atom, Span); 8]>;

fn internal_error(message: &'static str) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
}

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
}

/// One name bound in a function register or a script/module global slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    atoms: SmallVec<[Atom; 8]>,
    index: Option<FxHashMap<Atom, u32>>,
    ids: Option<FxHashMap<u32, u32>>,
    pub start_reg: u8,
    /// True when this frame is a catch clause with a simple identifier parameter.
    pub simple_catch: bool,
    /// True when the frame belongs to the function whose `var`s an eval extends.
    pub own_vars: bool,
}

}


        Self {
            bindings: SmallVec::new(),
            atoms: SmallVec::new(),
            index: None,
            ids: None,
            start_reg,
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
            if let Some(ids) = &mut self.ids {
                ids.entry(binding.id).or_insert(slot);
            }
        } else if self.bindings.len() > SCOPE_INDEX_THRESHOLD {
            self.build_index();
        }
    }

    #[cold]
    #[inline(never)]
    fn build_index(&mut self) {
        let mut index = FxHashMap::default();
        let mut ids = FxHashMap::default();
        index.reserve(self.bindings.len() * 2);
        ids.reserve(self.bindings.len() * 2);
        for (i, entry) in self.bindings.iter().enumerate() {
            index.entry(entry.atom).or_insert(i as u32);
            ids.entry(entry.id).or_insert(i as u32);
        }
        self.index = Some(index);
        self.ids = Some(ids);
    }

    fn find_binding_mut(&mut self, atom: Atom) -> Option<&mut Binding> {
        let slot = if let Some(index) = &self.index {
            *index.get(&atom)? as usize
        } else {
            self.bindings.iter().position(|b| b.atom == atom)?
        };
        self.bindings.get_mut(slot)
    }

        let Some(binding) = self.find_binding_mut(atom) else {
        };
        let Some(binding) = self.find_binding_mut(atom) else {
            return false;
        };
        true
    }

    fn find_id_slow(&self, id: u32) -> Option<u32> {
        let mut slot = None;
        for (pos, binding) in self.bindings.iter().enumerate() {
            #[cfg(test)]
            small_collections::bump_capture_binding_probes();
            if binding.id == id {
                slot = Some(pos as u32);
                break;
            }
        }
        slot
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
}

fn push_lex(out: &mut LexDecls, atom: Atom, kind: BindingKind, init_pos: u32) {
    out.push(LexDecl {
        atom,
        kind,
        init_pos,
        needs_tdz: false,
    });
}

    let init_pos = arena.pat(pat).span.end;
    for &(atom, _) in &names {
        push_lex(out, atom, kind, init_pos);
    }
/// One direct lexical declaration in a statement list.
struct DirectDecl {
    atom: Atom,
    kind: BindingKind,
    init_pos: u32,
    stmt: StmtId,
}

/// Walks the direct lexical declarations of a statement list.
#[optimize(size)]
fn scan_direct_decls(
    arena: &AstArena,
    include_functions: bool,
    mut visit: impl FnMut(DirectDecl),
) {
    let mut names = NameList::new();
        if stmt_id.is_none() {
            continue;
        }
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
                    names.clear();
                    pattern_names(arena, decl.pat, &mut names);
                    for &(atom, _) in &names {
                        visit(DirectDecl {
                            atom,
                            kind: binding_kind,
                            init_pos,
                            stmt: stmt_id,
                        });
                    }
                }
            }
            StmtKind::ClassDecl { class } => {
                let node = &arena.classes[class.0 as usize];
                if let Some(atom) = node.name {
                    let init_pos = node.span.end;
                    visit(DirectDecl {
                        atom,
                        kind: BindingKind::Class,
                        init_pos,
                        stmt: stmt_id,
                    });
                }
            }
            StmtKind::FunctionDecl { func } if include_functions => {
                let node = &arena.functions[func.0 as usize];
                if let Some(atom) = node.name {
                    visit(DirectDecl {
                        atom,
                        kind: BindingKind::Function,
                        init_pos: 0,
                        stmt: stmt_id,
                    });
                }
            }
            _ => {}
        }
    }
}

/// Collects direct block-level lexical declarations.
pub(crate) fn collect_block_lexicals(arena: &AstArena, stmts: &[StmtId]) -> LexDecls {
    let mut out = LexDecls::new();
        push_lex(&mut out, decl.atom, decl.kind, decl.init_pos);
    });
    out
}

type BlockerList = SmallVec<[(Atom, StmtId); 8]>;

enum AnnexTask {
    Stmt(StmtId),
    StmtList { range: Range, index: u32 },
    SwitchList { cases: Range, case: u32 },
    RootList { index: u32 },
    IfBranch(StmtId),
    CatchBody { param: PatId, body: StmtId },
    TruncateAncestors(usize),
    PopBlocker,
}

const _: () = assert!(core::mem::size_of::<AnnexTask>() <= 16);

struct AnnexBWalker<'a, 'b> {
    arena: &'a AstArena,
    sloppy: bool,
    out: &'a mut SmallVec<[(Atom, BindingKind); 8]>,
    ancestors: SmallVec<[Atom; 8]>,
    /// Direct declarations of each enclosing statement list, outermost first.
    blockers: SmallVec<[BlockerList; 2]>,
    tasks: SmallVec<[AnnexTask; 8]>,
    root: &'b [StmtId],
}

    }

    fn drain(&mut self) {
        while let Some(task) = self.tasks.pop() {
            self.step(task);
        }
    }

    #[optimize(size)]
    fn step(&mut self, task: AnnexTask) {
        let arena = self.arena;
        match task {
            AnnexTask::Stmt(id) => self.step_stmt(arena, id),
            AnnexTask::StmtList { range, index } => self.step_list(arena, range, index),
            AnnexTask::SwitchList { cases, case } => {
                self.step_switch_list(arena, cases, case);
            }
            AnnexTask::RootList { index } => self.step_root_list(index),
            AnnexTask::IfBranch(stmt_id) => {
                if stmt_id.is_none() {
                    return;
                }
                if let StmtKind::FunctionDecl { func } = arena.stmt(stmt_id).kind {
                    if self.sloppy {
                        self.function_decl(func, false, false);
                    }
                } else {
                }
            }
            AnnexTask::CatchBody { param, body } => {
                let base = self.ancestors.len();
                if self.sloppy
                    && !param.is_none()
                    && !matches!(arena.pat(param).kind, PatKind::Ident(_))
                {
                    let mut names = NameList::new();
                    pattern_names(arena, param, &mut names);
                    for &(atom, _) in &names {
                        self.ancestors.push(atom);
                    }
                }
            }
            AnnexTask::TruncateAncestors(base) => self.ancestors.truncate(base),
            AnnexTask::PopBlocker => {
                self.blockers.pop();
            }
        }
    }

    #[optimize(size)]
    fn step_stmt(&mut self, arena: &'a AstArena, stmt_id: StmtId) {
        if stmt_id.is_none() {
            return;
        }
        match &arena.stmt(stmt_id).kind {
            StmtKind::Block { body } => self.push_list(*body),
            StmtKind::VarDecl {
                kind: VarKind::Var,
                decls,
            } => self.head_names(VarKind::Var, *decls),
            StmtKind::If {
                consequent,
                alternate,
                ..
            } => {
                if !alternate.is_none() {
                }
            }
            StmtKind::For { init, body, .. } => {
                let base = self.ancestors.len();
                if let ForInit::Var(kind, decls) = init {
                    self.head_names(*kind, *decls);
                }
            }
            StmtKind::ForIn { left, body, .. } | StmtKind::ForOf { left, body, .. } => {
                let base = self.ancestors.len();
                if let ForHead::Var(kind, decls) = left {
                    self.head_names(*kind, *decls);
                }
            }
            StmtKind::While { body, .. } | StmtKind::DoWhile { body, .. } => {
            }
            StmtKind::Labeled { .. } => {
                let mut cur = stmt_id;
                while let StmtKind::Labeled { body, .. } = arena.stmt(cur).kind {
                    cur = body;
                }
                if !matches!(arena.stmt(cur).kind, StmtKind::FunctionDecl { .. }) {
                }
            }
            StmtKind::Switch { cases, .. } => self.push_switch_list(*cases),
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                if let Some(clause) = handler {
                        param: clause.param,
                        body: clause.body,
                    });
                }
            }
            _ => {}
        }
    }

    fn step_list(&mut self, arena: &'a AstArena, range: Range, index: u32) {
        let stmts = arena.stmt_items(range);
            return;
        };
                range,
            });
        }
    }

    fn step_root_list(&mut self, index: u32) {
        let stmts = self.root;
            return;
        };
        }
    }

    fn step_switch_list(&mut self, arena: &'a AstArena, cases: Range, case: u32) {
        let list = arena.cases(cases);
        let Some(case_ast) = list.get(case as usize) else {
            return;
        };
        if (case as usize) + 1 < list.len() {
                cases,
                case: case + 1,
            });
        }
        if case_ast.consequent.len != 0 {
                range: case_ast.consequent,
                index: 0,
            });
        }
    }

        if !self.sloppy {
            return;
        }
        let arena = self.arena;
        self.blockers.push(SmallVec::new());
        if let Some(list) = self.blockers.last_mut() {
            scan_direct_decls(arena, stmts, functions, |decl| {
                list.push((decl.atom, decl.stmt));
            });
        }
    }

    fn push_list(&mut self, range: Range) {
        let arena = self.arena;
        if range.len != 0 {
        }
    }

    fn push_switch_list(&mut self, cases: Range) {
        let arena = self.arena;
        if cases.len != 0 {
        }
    }

    fn start_root(&mut self) {
        let stmts = self.root;
        if !stmts.is_empty() {
        }
    }

    /// True when an enclosing catch param, for-head or list declares `atom`.
    #[optimize(size)]
    fn shadowed(&self, atom: Atom, skip_last: bool) -> bool {
        if self.ancestors.contains(&atom) {
            return true;
        }
        let end = self.blockers.len().saturating_sub(usize::from(skip_last));
        self.blockers[..end]
            .iter()
            .any(|list| list.iter().any(|&(name, _)| name == atom))
    }

    /// True when the current statement list declares `atom` as a lexical name.
    #[optimize(size)]
    fn blocked_by_list(&self, atom: Atom) -> bool {
        let Some(list) = self.blockers.last() else {
            return false;
        };
        list.iter().any(|&(name, stmt)| {
            name == atom && !matches!(self.arena.stmt(stmt).kind, StmtKind::FunctionDecl { .. })
        })
    }

    #[optimize(size)]
    fn function_decl(&mut self, func: FnId, root: bool, direct: bool) {
        let node = &self.arena.functions[func.0 as usize];
        let Some(atom) = node.name else { return };
        if root {
            self.out.push((atom, BindingKind::Function));
            return;
        }
        if node.is_generator || node.is_async || !self.sloppy {
            return;
        }
        // A direct declaration also sees the list's lexical names; an if-branch body has none.
        let blocked = if direct {
            self.blocked_by_list(atom) || self.shadowed(atom, true)
        } else {
            self.shadowed(atom, false)
        };
        if blocked {
            return;
        }
        self.out.push((atom, BindingKind::Var));
    }

    #[optimize(size)]
    fn head_names(&mut self, kind: VarKind, decls: Range) {
        if kind != VarKind::Var && !self.sloppy {
            return;
        }
        let arena = self.arena;
        let mut names = NameList::new();
        for decl in arena.declarators(decls) {
            pattern_names(arena, decl.pat, &mut names);
        }
        if kind == VarKind::Var {
            self.out
                .extend(names.iter().map(|&(atom, _)| (atom, BindingKind::Var)));
        } else {
            self.ancestors.extend(names.iter().map(|&(atom, _)| atom));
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
    if !list_needs_annex_b(arena, stmts) {
        return out;
    }
    let mut walker = AnnexBWalker {
        arena,
        sloppy,
        out: &mut out,
        ancestors: SmallVec::new(),
        blockers: SmallVec::new(),
        tasks: SmallVec::new(),
        root: stmts,
    };
    walker.start_root();
    walker.drain();
    drop(walker);
    out
}

/// Cheaply rules out statement lists the Annex B walker cannot change.
fn list_needs_annex_b(arena: &AstArena, stmts: &[StmtId]) -> bool {
    stmts.iter().any(|&stmt| {
        !stmt.is_none()
            && !matches!(
                &arena.stmt(stmt).kind,
                StmtKind::Empty
                    | StmtKind::Break { .. }
                    | StmtKind::Continue { .. }
                    | StmtKind::Debugger
                    | StmtKind::Expr { .. }
                    | StmtKind::Throw { .. }
                    | StmtKind::Return { .. }
                    | StmtKind::ClassDecl { .. }
                    | StmtKind::VarDecl {
                        kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                        ..
                    }
            )
    })
}

/// Finds `atom` in the innermost scope frame of `ctx`.
#[inline]
fn find_in_scopes(ctx: &FuncCtx, atom: Atom) -> Option<(Binding, usize)> {
        if let Some(binding) = frame.find(atom) {
            return Some((binding, frame_idx));
        }
    }
    None
}

impl<'a> crate::compiler::emit::Compiler<'a> {
    #[inline]
    pub(crate) fn lookup_binding(&self, func_idx: usize, atom: Atom) -> Option<(Binding, usize)> {
        find_in_scopes(self.funcs.get(func_idx)?, atom)
    }

    #[inline(always)]
    pub(crate) fn find_in_func_scopes(&self, func_idx: usize, atom: Atom) -> Option<Binding> {
        self.lookup_binding(func_idx, atom)
            .map(|(binding, _)| binding)
    }

    pub(crate) fn mark_captured(&mut self, owner: usize, id: u32) {
        let Some(ctx) = self.funcs.get_mut(owner) else {
            return;
        };
        let mut events = ctx.capture_events;
        for frame in ctx.scopes.iter_mut().rev() {
            if frame.mark_captured(id) {
                events = events.wrapping_add(1);
                break;
            }
        }
        ctx.capture_events = events;
    }

    #[optimize(size)]
    pub(crate) fn ensure_upvalue(
        &mut self,
        func_idx: usize,
        owner: usize,
        binding_id: u32,
        reg: u16,
    ) -> Result<u16, JsError> {
        if let Some(ctx) = self.funcs.get(func_idx)
            && let Some(idx) = ctx.upvalue_cache.get(binding_id)
        {
            return Ok(idx);
        }
        if let Some((plan_idx, _)) = self.lazy_plan.as_deref()
            && *plan_idx == func_idx
        {
            return Err(internal_error("lazy upvalue plan missed capture"));
        }
        let parent = self
            .funcs
            .get(func_idx)
            .and_then(|ctx| ctx.parent)
            .ok_or_else(|| internal_error("upvalue capture without parent"))?;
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
        let ctx = self
            .funcs
            .get_mut(func_idx)
            .ok_or_else(|| internal_error("missing compiler frame for capture"))?;
        if ctx.upvalues.len() >= u16::MAX as usize {
            return Err(internal_error("upvalue table overflow"));
        }
        let idx = ctx.upvalues.len() as u16;
        ctx.upvalues.push(desc);
        ctx.upvalue_cache.insert(binding_id, idx);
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
        let mut owner = Some(cur);
        while let Some(func_idx) = owner {
            let Some(ctx) = self.funcs.get(func_idx) else {
                break;
            };
            owner = ctx.parent;
                continue;
            };
            if func_idx == cur {
                    return Err(internal_error("local binding from foreign frame"));
                }
                    Some(slot) => Resolved::WideLocal {
                        slot,
                    },
                    None => Resolved::Local {
                    },
                });
            }
            return Ok(Resolved::Upval {
                index,
            });
        }
        Ok(Resolved::Global)
    }

    /// Marks the current scope frame as a catch clause with a simple parameter.
    pub(crate) fn set_current_catch_simple(&mut self, simple: bool) {
        if let Some(ctx) = self.funcs.get_mut(self.cur)
            && let Some(frame) = ctx.scopes.last_mut()
        {
            frame.simple_catch = simple;
        }
    }

    fn block_function(&self, atom: Atom) -> Option<(&FuncCtx, usize, Binding)> {
        let ctx = self.funcs.get(self.cur)?;
        let scope_idx = ctx.scopes.len().checked_sub(1)?;
        if scope_idx == ctx.func_scope {
            return None;
        }
        let candidate = ctx.scopes[scope_idx].find(atom)?;
        if candidate.kind != BindingKind::Function {
            return None;
        }
        Some((ctx, scope_idx, candidate))
    }

    /// Resolves an Annex B function declaration's outer var write, if eligible.
    pub(crate) fn annex_b_outer_write(&self, atom: Atom) -> Option<AnnexBWrite> {
        let (ctx, scope_idx, candidate) = self.block_function(atom)?;
        let target = ctx.scopes.get(ctx.func_scope)?.find(atom)?;
        if !matches!(
            target.kind,
            BindingKind::Var | BindingKind::Function | BindingKind::Arguments
        ) {
            return None;
        }
        for (index, frame) in ctx.scopes.iter().enumerate() {
                if binding.atom != atom || (index == scope_idx && binding.id == candidate.id) {
                    continue;
                }
                match binding.kind {
                    BindingKind::Var | BindingKind::Arguments => {}
                    BindingKind::Function if index == ctx.func_scope || index == scope_idx => {}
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
        let (ctx, scope_idx, candidate) = self.block_function(atom)?;
        for (index, frame) in ctx.scopes.iter().enumerate() {
            if index == scope_idx {
                continue;
            }
                if binding.atom == atom
                    && !(binding.kind == BindingKind::Catch && frame.simple_catch)
                {
                    return None;
                }
            }
        }
        Some(candidate)
    }

    /// Returns the current active binding for `atom` if local to this frame.
    pub(crate) fn local_binding(&self, atom: Atom) -> Option<Binding> {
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
mod tests;
