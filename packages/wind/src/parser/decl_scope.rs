// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Declaration-scope early errors, checked as each construct closes.

use alloc::vec;
use alloc::vec::Vec;

use smallvec::SmallVec;

use crate::small_map::{SmallMap, SmallSet};

use super::ast::{
    AstArena, ExportDecl, ExprId, ImportSpecifier, ModuleItem, ModuleItemId, PatId, PatKind,
    PatProp, Range, StmtId, StmtKind, VarKind,
};
use super::messages::{redeclared, undeclared_private};
use super::pattern::BoundName;
use super::{ObjEarlyError, PError, Parser};
use crate::atom::{Atom, AtomTable};
use crate::error::Span;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScopeKind {
    TopLevel,
    Block,
    Module,
}

#[derive(Clone, Copy)]
struct LexName {
    atom: Atom,
    span: Span,
    is_function: bool,
    duplicate_ok: bool,
}

impl LexName {
    fn new(atom: Atom, span: Span, is_function: bool, duplicate_ok: bool) -> Self {
        Self {
            atom,
            span,
            is_function,
            duplicate_ok,
        }
    }
}

/// How many names of a scope are compared one by one. Most scopes have few names, and a table
/// would allocate for each of them.
pub(crate) const FEW_NAMES: usize = 16;

pub(crate) const RESOLVED_OBJ_SPAN: Span = Span::new(u32::MAX, u32::MAX);

/// Marks the object literal's deferred early error as resolved by assignment-target checking.
pub(crate) fn resolve_obj_error(errors: &mut [(ExprId, ObjEarlyError)], expr: ExprId) {
    let Ok(index) = errors.binary_search_by_key(&expr.0, |&(id, _)| id.0) else {
        return;
    };
    let (_, error) = &mut errors[index];
    match error {
        ObjEarlyError::CoverInit(span) | ObjEarlyError::DupProto(span) => {
            *span = RESOLVED_OBJ_SPAN;
        }
    }
}

/// Vars declared in one open scope. Small scopes avoid a hash table and an empty one is free.
pub(crate) enum VarBucket {
    Empty,
    Small(SmallVec<[(Atom, Span); 8]>),
    Map(SmallMap<Atom, Span>),
}

const SMALL_MAX: usize = 8;

fn keep_earliest(entry: &mut (Atom, Span), span: Span) {
    if span.start < entry.1.start {
        entry.1 = span;
    }
}

fn insert_var(map: &mut SmallMap<Atom, Span>, atom: Atom, span: Span) {
    if let Some(existing) = map.get_mut(&atom) {
        if span.start < existing.start {
            *existing = span;
        }
    } else {
        map.insert(atom, span);
    }
}

impl VarBucket {
    fn insert(&mut self, atom: Atom, span: Span) {
        match self {
            Self::Empty => {
                let mut small = SmallVec::new();
                small.push((atom, span));
                *self = Self::Small(small);
            }
            Self::Small(small) => {
                if let Some(index) = small.iter().position(|&(other, _)| other == atom) {
                    keep_earliest(&mut small[index], span);
                    return;
                }
                if small.len() >= SMALL_MAX {
                    let mut map: SmallMap<Atom, Span> = small.drain(..).collect();
                    insert_var(&mut map, atom, span);
                    *self = Self::Map(map);
                } else {
                    small.push((atom, span));
                }
            }
            Self::Map(map) => insert_var(map, atom, span),
        }
    }

    fn contains(&self, atom: Atom) -> bool {
        match self {
            Self::Empty => false,
            Self::Small(small) => small.iter().any(|&(other, _)| other == atom),
            Self::Map(map) => map.contains_key(&atom),
        }
    }

    fn merge(self, other: Self) -> Self {
        if matches!(&self, Self::Empty) {
            return other;
        }
        if matches!(&other, Self::Empty) {
            return self;
        }
        match (self, other) {
            (Self::Small(mut small), Self::Small(other_small)) => {
                if small.len() + other_small.len() > SMALL_MAX {
                    let mut map: SmallMap<Atom, Span> = small.drain(..).collect();
                    for (atom, span) in other_small {
                        insert_var(&mut map, atom, span);
                    }
                    Self::Map(map)
                } else {
                    for (atom, span) in other_small {
                        match small.iter().position(|&(other, _)| other == atom) {
                            Some(index) => keep_earliest(&mut small[index], span),
                            None => small.push((atom, span)),
                        }
                    }
                    Self::Small(small)
                }
            }
            (Self::Small(mut small), Self::Map(mut map)) => {
                for (atom, span) in small.drain(..) {
                    insert_var(&mut map, atom, span);
                }
                Self::Map(map)
            }
            (Self::Map(mut map), Self::Small(other_small)) => {
                for (atom, span) in other_small {
                    insert_var(&mut map, atom, span);
                }
                Self::Map(map)
            }
            (Self::Map(map), Self::Map(other_map)) => {
                let (mut big, small) = if other_map.len() > map.len() {
                    (other_map, map)
                } else {
                    (map, other_map)
                };
                for (atom, span) in small {
                    insert_var(&mut big, atom, span);
                }
                Self::Map(big)
            }
            (Self::Empty, _) | (_, Self::Empty) => Self::Empty,
        }
    }
}

/// Stack of open var scopes. Inner scopes merge into their parent as they close.
pub(crate) struct VarScopeTracker {
    frames: Vec<VarBucket>,
}

impl Default for VarScopeTracker {
    fn default() -> Self {
        let frames = vec![VarBucket::Empty];
        Self { frames }
    }
}

impl VarScopeTracker {
    pub(crate) fn push(&mut self) {
        self.frames.push(VarBucket::Empty);
    }

    pub(crate) fn pop_scope(&mut self) {
        if self.frames.len() > 1
            && let Some(child) = self.frames.pop()
            && let Some(parent) = self.frames.last_mut()
        {
            *parent = core::mem::replace(parent, VarBucket::Empty).merge(child);
        }
    }

    pub(crate) fn pop_boundary(&mut self) {
        if self.frames.len() > 1 {
            let _ = self.frames.pop();
        }
    }

    pub(crate) fn top_mut(&mut self) -> &mut VarBucket {
        let last = self.frames.len() - 1;
        &mut self.frames[last]
    }

    pub(crate) fn top(&self) -> &VarBucket {
        let last = self.frames.len() - 1;
        &self.frames[last]
    }

    pub(crate) fn record_pattern(&mut self, arena: &AstArena, pat: PatId) {
        let node = arena.pat(pat);
        if let PatKind::Ident(atom) = &node.kind {
            self.insert(*atom, node.span);
            return;
        }
        let mut names: SmallVec<[BoundName; 8]> = SmallVec::new();
        collect_pat_names(arena, pat, None, &mut names);
        for &(atom, span) in &names {
            self.insert(atom, span);
        }
    }

    fn insert(&mut self, atom: Atom, span: Span) {
        self.top_mut().insert(atom, span);
    }

    pub(crate) fn depth(&self) -> usize {
        self.frames.len()
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        self.frames.truncate(len);
    }
}

enum PatNameItem {
    Pat(PatId),
    Name(Atom, Span),
}

// Fast-paths plain identifier bindings without initializing a work stack, while
// walking nested destructuring patterns iteratively so deep inputs stay stack-safe.
#[optimize(size)]
pub(crate) fn collect_pat_names(
    arena: &AstArena,
    pat: PatId,
    span: Option<Span>,
    out: &mut SmallVec<[BoundName; 8]>,
) {
    if pat.is_none() {
        return;
    }
    let node = arena.pat(pat);
    if let PatKind::Ident(atom) = node.kind {
        out.push((atom, span.unwrap_or(node.span)));
        return;
    }
    collect_pat_names_compound(arena, pat, span, out);
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn collect_pat_names_compound(
    arena: &AstArena,
    pat: PatId,
    span: Option<Span>,
    out: &mut SmallVec<[BoundName; 8]>,
) {
    let mut pending: SmallVec<[PatNameItem; 8]> = SmallVec::new();
    pending.push(PatNameItem::Pat(pat));
    while let Some(item) = pending.pop() {
        let id = match item {
            PatNameItem::Name(atom, name_span) => {
                out.push((atom, name_span));
                continue;
            }
            PatNameItem::Pat(id) => id,
        };
        if id.is_none() {
            continue;
        }
        let node = arena.pat(id);
        let name_span = span.unwrap_or(node.span);
        match &node.kind {
            PatKind::Ident(atom) => out.push((*atom, name_span)),
            PatKind::Array { elems } => {
                for &elem in arena.pat_items(*elems).iter().rev() {
                    pending.push(PatNameItem::Pat(elem));
                }
            }
            PatKind::Object { props } => {
                for prop in arena.pat_props(*props).iter().rev() {
                    match prop {
                        PatProp::KeyValue { value, .. } => pending.push(PatNameItem::Pat(*value)),
                        PatProp::Shorthand { name, .. } => {
                            pending.push(PatNameItem::Name(*name, name_span));
                        }
                        PatProp::Rest(rest) => pending.push(PatNameItem::Pat(*rest)),
                    }
                }
            }
            PatKind::Default { pat: inner, .. } | PatKind::Rest(inner) => {
                pending.push(PatNameItem::Pat(*inner));
            }
        }
    }
}

#[optimize(size)]
fn collect_declarator_names(arena: &AstArena, decls: Range, out: &mut SmallVec<[Atom; 8]>) {
    let mut names: SmallVec<[BoundName; 8]> = SmallVec::new();
    for decl in arena.declarators(decls) {
        if let PatKind::Ident(atom) = arena.pat(decl.pat).kind {
            out.push(atom);
        } else {
            names.clear();
            collect_pat_names(arena, decl.pat, None, &mut names);
            out.extend(names.iter().map(|&(atom, _)| atom));
        }
    }
}

#[optimize(size)]
fn collect_direct_lexical(arena: &AstArena, stmts: &[StmtId], out: &mut Vec<LexName>) {
    let mut names: SmallVec<[BoundName; 8]> = SmallVec::new();
    for &stmt in stmts {
        let node = arena.stmt(stmt);
        match &node.kind {
            StmtKind::VarDecl { kind, decls } if *kind != VarKind::Var => {
                names.clear();
                for decl in arena.declarators(*decls) {
                    collect_pat_names(arena, decl.pat, Some(node.span), &mut names);
                }
                for &(atom, span) in &names {
                    out.push(LexName::new(atom, span, false, false));
                }
            }
            StmtKind::ClassDecl { class } => {
                if let Some(atom) = arena.classes[class.0 as usize].name {
                    out.push(LexName::new(atom, node.span, false, false));
                }
            }
            StmtKind::FunctionDecl { func } => {
                let function = &arena.functions[func.0 as usize];
                if let Some(atom) = function.name {
                    let ok = !function.is_async && !function.is_generator;
                    out.push(LexName::new(atom, node.span, true, ok));
                }
            }
            _ => {}
        }
    }
}

fn has_direct_lexical(arena: &AstArena, stmts: &[StmtId], include_functions: bool) -> bool {
    stmts.iter().any(|&stmt| {
        !stmt.is_none()
            && match &arena.stmt(stmt).kind {
                StmtKind::VarDecl { kind, .. } => *kind != VarKind::Var,
                StmtKind::ClassDecl { .. } => true,
                StmtKind::FunctionDecl { .. } => include_functions,
                _ => false,
            }
    })
}

/// Checks one declaration list for repeated or conflicting names.
#[allow(clippy::too_many_arguments)]
#[optimize(size)]
pub(crate) fn check_scope_list(
    arena: &AstArena,
    atoms: &AtomTable,
    vars: &mut VarBucket,
    stmts: &[StmtId],
    params: Range,
    extra_lexical: &[(Atom, Span)],
    strict: bool,
    kind: ScopeKind,
) -> Result<(), PError> {
    if extra_lexical.is_empty() && !has_direct_lexical(arena, stmts, kind != ScopeKind::TopLevel) {
        return Ok(());
    }
    let mut lexical: Vec<LexName> = Vec::new();
    collect_direct_lexical(arena, stmts, &mut lexical);
    if kind == ScopeKind::TopLevel {
        lexical.retain(|entry| !entry.is_function);
    }
    for &(atom, span) in extra_lexical {
        lexical.push(LexName::new(atom, span, false, false));
    }
    if lexical.is_empty() {
        return Ok(());
    }
    let mut param_names: SmallVec<[BoundName; 8]> = SmallVec::new();
    for &param in arena.pat_items(params) {
        collect_pat_names(arena, param, None, &mut param_names);
    }
    let param_set = (param_names.len() > FEW_NAMES).then(|| {
        let mut set: SmallSet<Atom> = SmallSet::default();
        for &(name, _) in &param_names {
            set.insert(name);
        }
        set
    });
    let many = lexical.len() > FEW_NAMES;
    let mut table: SmallMap<Atom, bool> = SmallMap::default();
    for (index, entry) in lexical.iter().enumerate() {
        let previous = if many {
            table.insert(entry.atom, entry.duplicate_ok)
        } else {
            let mut same = lexical[..index].iter().rev();
            let found = same.find(|other| other.atom == entry.atom);
            #[cfg(test)]
            crate::counters::add(
                crate::counters::Event::DeclScan,
                (index - same.len()) as u32,
            );
            found.map(|other| other.duplicate_ok)
        };
        let allowed = previous.is_none_or(|ok| ok && entry.duplicate_ok && !strict);
        let in_params = match &param_set {
            Some(set) => set.contains(&entry.atom),
            None => param_names.iter().any(|&(name, _)| name == entry.atom),
        };
        if !allowed || in_params {
            return Err(redeclared(atoms, entry.atom, entry.span));
        }
    }
    if kind == ScopeKind::TopLevel {
        for &stmt in stmts {
            if let StmtKind::FunctionDecl { func } = &arena.stmt(stmt).kind
                && let Some(atom) = arena.functions[func.0 as usize].name
            {
                vars.insert(atom, arena.stmt(stmt).span);
            }
        }
    }
    for entry in &lexical {
        if vars.contains(entry.atom) {
            return Err(redeclared(atoms, entry.atom, entry.span));
        }
    }
    Ok(())
}

/// Rejects a lexical `for` head whose names a `var` in the loop body repeats.
#[optimize(size)]
pub(crate) fn check_head_conflicts(
    arena: &AstArena,
    atoms: &AtomTable,
    vars: &VarBucket,
    kind: VarKind,
    decls: Range,
    body: StmtId,
) -> Result<(), PError> {
    if kind == VarKind::Var {
        return Ok(());
    }
    let mut lexical: SmallVec<[Atom; 8]> = SmallVec::new();
    collect_declarator_names(arena, decls, &mut lexical);
    for atom in lexical {
        if vars.contains(atom) {
            return Err(redeclared(atoms, atom, arena.stmt(body).span));
        }
    }
    Ok(())
}

#[optimize(size)]
pub(crate) fn catch_names(
    arena: &AstArena,
    atoms: &AtomTable,
    param: PatId,
) -> Result<SmallVec<[BoundName; 8]>, PError> {
    let mut names: SmallVec<[BoundName; 8]> = SmallVec::new();
    collect_pat_names(arena, param, None, &mut names);
    if names.len() <= FEW_NAMES {
        for (index, &(atom, _)) in names.iter().enumerate() {
            if names[..index].iter().any(|&(other, _)| other == atom) {
                return Err(redeclared(atoms, atom, arena.pat(param).span));
            }
        }
        return Ok(names);
    }
    let mut seen: SmallSet<Atom> = SmallSet::default();
    for &(atom, _) in &names {
        if !seen.insert(atom) {
            return Err(redeclared(atoms, atom, arena.pat(param).span));
        }
    }
    Ok(names)
}

#[optimize(size)]
pub(crate) fn check_catch_body(
    arena: &AstArena,
    atoms: &AtomTable,
    vars: &VarBucket,
    param: PatId,
    names: &[BoundName],
    body: StmtId,
) -> Result<(), PError> {
    if names.is_empty() {
        return Ok(());
    }
    let simple = matches!(arena.pat(param).kind, PatKind::Ident(_));
    // Annex B lets a `var` in the block have the name of a plain parameter, which old pages
    // do. The names of a pattern are not part of that exception.
    if !simple && names.iter().any(|&(name, _)| vars.contains(name)) {
        return Err(PError::syntax(
            "Identifier has already been declared",
            arena.pat(param).span,
        ));
    }
    if let StmtKind::Block { body: stmts } = &arena.stmt(body).kind {
        let mut lexical: Vec<LexName> = Vec::new();
        collect_direct_lexical(arena, arena.stmt_items(*stmts), &mut lexical);
        let name_set = (names.len() > FEW_NAMES).then(|| {
            let mut set: SmallSet<Atom> = SmallSet::default();
            for &(name, _) in names {
                set.insert(name);
            }
            set
        });
        for entry in &lexical {
            let conflict = match &name_set {
                Some(set) => set.contains(&entry.atom),
                None => names.iter().any(|&(name, _)| name == entry.atom),
            };
            if conflict {
                return Err(redeclared(atoms, entry.atom, entry.span));
            }
        }
    }
    Ok(())
}

#[optimize(size)]
pub(crate) fn collect_import_names(
    arena: &AstArena,
    specifiers: Range,
    span: Span,
    out: &mut SmallVec<[(Atom, Span); 8]>,
) {
    for spec in arena.import_specs(specifiers) {
        let atom = match spec {
            ImportSpecifier::Default(atom)
            | ImportSpecifier::Namespace(atom)
            | ImportSpecifier::Named { local: atom, .. } => *atom,
        };
        out.push((atom, span));
    }
}

/// Picks the earlier of the validator's scope error and the parser's expression error.
fn combine_program_errors(scope: Result<(), PError>, expr: Option<PError>) -> Result<(), PError> {
    let start = |error: &PError| error.0.span.map_or(u32::MAX, |span| span.start);
    match (scope, expr) {
        (Err(scope), Some(expr)) if start(&expr) < start(&scope) => Err(expr),
        (Err(scope), _) => Err(scope),
        (Ok(()), Some(expr)) => Err(expr),
        (Ok(()), None) => Ok(()),
    }
}

impl Parser<'_> {
    /// Records the earliest scope error of a construct that cannot return one, as an arrow body.
    #[optimize(size)]
    pub(crate) fn record_scope_error(&mut self, error: PError) {
        let start = |error: &PError| error.0.span.map_or(u32::MAX, |span| span.start);
        let earlier = self
            .pending_scope_error
            .as_ref()
            .is_none_or(|current| start(&error) < start(current));
        if earlier {
            self.pending_scope_error = Some(error);
        }
    }

    #[optimize(size)]
    pub(crate) fn take_pending_scope_error(&mut self) -> Option<PError> {
        self.pending_scope_error.take()
    }

    /// The earliest expression early error the parser recorded, ignoring resolved private uses.
    #[optimize(size)]
    pub(crate) fn take_pending_expr_error(&self, eval_privates: &[Atom]) -> Option<PError> {
        let eval_set = (eval_privates.len() > FEW_NAMES).then(|| {
            let mut set: SmallSet<Atom> = SmallSet::default();
            for &atom in eval_privates {
                set.insert(atom);
            }
            set
        });
        let mut best: Option<(u32, PError)> = None;
        for &(atom, span) in &self.private_uses {
            let allowed = match &eval_set {
                Some(set) => set.contains(&atom),
                None => eval_privates.contains(&atom),
            };
            if !allowed && best.as_ref().is_none_or(|(start, _)| span.start < *start) {
                let error = undeclared_private(&*self.atoms, atom, span);
                best = Some((span.start, error));
            }
        }
        for &(_, error) in &self.pending_obj_errors {
            let (span, message) = match error {
                ObjEarlyError::CoverInit(span) => (span, "Invalid shorthand property initializer"),
                ObjEarlyError::DupProto(span) => (
                    span,
                    "Duplicate __proto__ fields are not allowed in object literals",
                ),
            };
            if span.start == RESOLVED_OBJ_SPAN.start {
                continue;
            }
            if best.as_ref().is_none_or(|(start, _)| span.start < *start) {
                best = Some((span.start, PError::syntax(message, span)));
            }
        }
        best.map(|(_, error)| error)
    }

    /// Checks and closes a finished script or function body scope, keeping the earliest error.
    #[optimize(size)]
    pub(crate) fn check_top_level_scope(
        &mut self,
        stmts: &[StmtId],
        expr_error: Option<PError>,
    ) -> Result<(), PError> {
        let scope = check_scope_list(
            &self.arena,
            self.atoms,
            self.var_scopes.top_mut(),
            stmts,
            Range::EMPTY,
            &[],
            self.strict,
            ScopeKind::TopLevel,
        );
        let scope = combine_program_errors(scope, self.pending_scope_error.take());
        let result = combine_program_errors(scope, expr_error);
        self.var_scopes.pop_boundary();
        result
    }

    /// Checks and closes a finished module body scope, keeping the earliest error.
    #[optimize(size)]
    pub(crate) fn check_module_scope(
        &mut self,
        items: &[ModuleItemId],
        expr_error: Option<PError>,
    ) -> Result<(), PError> {
        let mut import_names: SmallVec<[(Atom, Span); 8]> = SmallVec::new();
        let mut stmts: SmallVec<[StmtId; 8]> = SmallVec::new();
        for &item_id in items {
            match &self.arena.module_items[item_id.0 as usize] {
                ModuleItem::Import(import) => {
                    let (specifiers, span) = (import.specifiers, import.span);
                    collect_import_names(&self.arena, specifiers, span, &mut import_names);
                }
                ModuleItem::Stmt(stmt) => stmts.push(*stmt),
                ModuleItem::Export(ExportDecl::Declaration(stmt)) => stmts.push(*stmt),
                ModuleItem::Export(_) => {}
            }
        }
        let scope = check_scope_list(
            &self.arena,
            self.atoms,
            self.var_scopes.top_mut(),
            &stmts,
            Range::EMPTY,
            &import_names,
            true,
            ScopeKind::Module,
        );
        let scope = combine_program_errors(scope, self.pending_scope_error.take());
        let result = combine_program_errors(scope, expr_error);
        self.var_scopes.pop_boundary();
        result
    }
}
