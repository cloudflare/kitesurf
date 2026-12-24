// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Which locals an `await` or `yield` no longer needs. A waiting function keeps its registers, so
//! a value it read for the last time before then would stay alive until the function returns.

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::ChunkFlags;
use crate::compiler::emit::Compiler;
use crate::compiler::scope::BindingKind;
use crate::compiler::scope::analysis::{Visit, visit_function};
use crate::error::Span;
use crate::parser::ast::visit::{AstVisitor, walk_function, walk_stmt};
use crate::parser::ast::{
    AstArena, ClassId, ExprId, ExprKind, FnId, LazyBits, PatId, PatKind, StmtId, StmtKind,
    VarDeclarator,
};

/// Where a local is read or written, and the regions around each reference.
/// `last_end` is the farthest source position that can still read the local.
#[derive(Default)]
struct References {
    last_end: u32,
    regions: SmallVec<[u32; 2]>,
}

/// Code that need not run in source order: loops, switches and destructuring declarations.
/// A local referenced in one is live at every wait in the same one.
#[derive(Default)]
struct Regions(Vec<Region>);

struct Region {
    span: Span,
    is_loop: bool,
    /// A `for await` loop, which waits in every round without an `await` in its code.
    waits: bool,
}

impl Regions {
    fn around(&self, position: u32) -> SmallVec<[u32; 2]> {
        let inside = |(index, region): (usize, &Region)| {
            (region.span.start <= position && position < region.span.end).then_some(index as u32)
        };
        self.0.iter().enumerate().filter_map(inside).collect()
    }
}

impl AstVisitor for Regions {
    fn visit_stmt(&mut self, arena: &AstArena, id: StmtId) {
        if id.is_none() {
            return;
        }
        let node = arena.stmt(id);
        let is_loop = matches!(
            node.kind,
            StmtKind::For { .. }
                | StmtKind::ForIn { .. }
                | StmtKind::ForOf { .. }
                | StmtKind::While { .. }
                | StmtKind::DoWhile { .. }
        );
        if is_loop || matches!(node.kind, StmtKind::Switch { .. }) {
            self.0.push(Region {
                span: node.span,
                is_loop,
                waits: matches!(node.kind, StmtKind::ForOf { is_await: true, .. }),
            });
        }
        walk_stmt(self, arena, id);
    }

    fn visit_declarator(&mut self, arena: &AstArena, decl: &VarDeclarator) {
        let pattern = arena.pat(decl.pat);
        if !decl.init.is_none() && !matches!(pattern.kind, PatKind::Ident(_)) {
            self.0.push(Region {
                span: Span::new(pattern.span.start, arena.expr(decl.init).span.end),
                is_loop: false,
                waits: false,
            });
        }
    }

    // Statements are all that can hold a region. Inner functions run their own code.
    // Classes are walked for their methods, which are handled as inner functions.
    fn visit_expr(&mut self, _: &AstArena, _: ExprId) {}
    fn visit_pat(&mut self, _: &AstArena, _: PatId) {}
    fn visit_function(&mut self, _: &AstArena, _: FnId) {}
    fn visit_class(&mut self, _: &AstArena, _: ClassId) {}
}

/// Where a function waits and the references to its names, for a function whose locals no other
/// code can reach.
#[derive(Default)]
pub(crate) struct SuspendLiveness {
    references: FxHashMap<Atom, References>,
    /// For the start of each `await` and `yield`: where it stops, which is after its operand, and
    /// the regions around it.
    suspends: FxHashMap<u32, (u32, SmallVec<[u32; 2]>)>,
    regions: Regions,
    /// The starts of the loops with a wait in their own code.
    /// Only these loops clear their dead locals at the start.
    loops_with_waits: FxHashSet<u32>,
    /// Parameters named in the source. Hidden ones such as `this` have no references either.
    /// A parameter that the source never names is never read.
    parameters: SmallVec<[Atom; 4]>,
    /// Names that an inner function or class uses, which can read them at any later time.
    /// They are kept alive across every wait of the enclosing function.
    captured: SmallVec<[Atom; 4]>,
}

impl SuspendLiveness {
    /// Whether `atom` is neither read nor written from `stop` on, where `regions` are around that
    /// point. A parameter that the source never names is never read.
    fn is_dead(&self, atom: Atom, kind: BindingKind, stop: u32, regions: &[u32]) -> bool {
        if self.captured.contains(&atom) {
            return false;
        }
        let Some(references) = self.references.get(&atom) else {
            return kind == BindingKind::Param && self.parameters.contains(&atom);
        };
        references.last_end <= stop && !regions.iter().any(|id| references.regions.contains(id))
    }
}

struct Collector {
    liveness: SuspendLiveness,
    expression: Span,
    /// The `await`s and `yield`s in `expression`, outermost first.
    /// A reference inside one counts only until that wait stops.
    suspensions: SmallVec<[Span; 2]>,
    /// The identifier expression that the scanner reports next. Other reports name what inner
    /// functions use.
    identifier_at: Option<u32>,
    reachable_elsewhere: bool,
    arguments: Atom,
}

impl Visit for Collector {
    const NEEDS_EXPR: bool = true;

    // A reference counts until the outermost expression around it ends, since its register
    // may be read after an `await` inside it; in an `await` or `yield` operand, until that stops.
    fn expr(&mut self, arena: &AstArena, id: ExprId) {
        let node = arena.expr(id);
        if !self.expression.contains(node.span) {
            self.expression = node.span;
            self.suspensions.clear();
        }
        if matches!(node.kind, ExprKind::Identifier(_)) {
            self.identifier_at = Some(node.span.start);
        }
        if matches!(node.kind, ExprKind::Await { .. } | ExprKind::Yield { .. }) {
            let regions = self.liveness.regions.around(node.span.start);
            for &id in &regions {
                let region = &self.liveness.regions.0[id as usize];
                if region.is_loop {
                    self.liveness.loops_with_waits.insert(region.span.start);
                }
            }
            self.liveness
                .suspends
                .insert(node.span.start, (node.span.end, regions));
            self.suspensions.push(node.span);
        }
    }

    fn identifier(&mut self, atom: Atom, start: u32) {
        if atom == self.arguments {
            self.reachable_elsewhere = true;
        }
        if self.identifier_at.take() != Some(start) {
            if !self.liveness.captured.contains(&atom) {
                self.liveness.captured.push(atom);
            }
            return;
        }
        let regions = self.liveness.regions.around(start);
        let end = self
            .suspensions
            .iter()
            .rev()
            .find(|span| span.start <= start && start < span.end)
            .map_or(self.expression.end, |span| span.end);
        let references = self.liveness.references.entry(atom).or_default();
        references.last_end = references.last_end.max(end);
        for id in regions {
            if !references.regions.contains(&id) {
                references.regions.push(id);
            }
        }
    }

    fn eval_call(&mut self, _start: u32) {
        self.reachable_elsewhere = true;
    }

    fn with_statement(&mut self) {
        self.reachable_elsewhere = true;
    }
}

/// Returns the liveness of `id`'s locals, or `None` when `eval`, `with` or `arguments` could
/// reach them.
pub(crate) fn suspend_liveness(
    arena: &AstArena,
    id: FnId,
    eval_atom: Atom,
    arguments: Atom,
) -> Option<SuspendLiveness> {
    let func = &arena.functions[id.0 as usize];
    if func.has_direct_eval || func.mentions_arguments {
        return None;
    }
    let first =
        arena.functions[..id.0 as usize].partition_point(|inner| inner.span.end <= func.span.start);
    let inner_eval = arena.functions[first..id.0 as usize]
        .iter()
        .any(|inner| inner.has_direct_eval && func.span.contains(inner.span));
    if inner_eval {
        return None;
    }
    // Nested functions are not walked, since a skipped one has no body; use recorded free names.
    // A dynamic or skipped function with no recorded names could read any local, so give up.
    for inner in &arena.functions[first..id.0 as usize] {
        if !func.span.contains(inner.span) {
            continue;
        }
        let skipped = inner.expr_body.is_none()
            && inner.body.is_empty()
            && arena.names(inner.free_refs).is_empty();
        if inner.lazy.has(LazyBits::DYNAMIC) || skipped {
            return None;
        }
    }
    let mut regions = Regions::default();
    walk_function(&mut regions, arena, id);
    let loops_with_waits = regions.0.iter().filter(|region| region.waits);
    let loops_with_waits = loops_with_waits.map(|region| region.span.start).collect();
    let mut collector = Collector {
        liveness: SuspendLiveness {
            regions,
            loops_with_waits,
            ..SuspendLiveness::default()
        },
        expression: Span::default(),
        suspensions: SmallVec::new(),
        identifier_at: None,
        reachable_elsewhere: false,
        arguments,
    };
    for &param in arena.pat_items(func.params) {
        if let PatKind::Ident(atom) = arena.pat(param).kind {
            collector.liveness.parameters.push(atom);
        }
    }
    visit_function(arena, id, eval_atom, &mut collector);
    (!collector.reachable_elsewhere).then_some(collector.liveness)
}

impl Compiler<'_> {
    /// Clears the registers of locals that the `await` or `yield` at `span` and the code after it
    /// never use. In a loop the loop's start has done that already, once instead of every round.
    pub(crate) fn clear_dead_locals(&mut self, span: Span) {
        if self.ctx().flags & (ChunkFlags::ASYNC | ChunkFlags::GENERATOR) == 0 {
            return;
        }
        let Some(liveness) = self.suspend_liveness_of_current() else {
            return;
        };
        let Some((stop, regions)) = liveness.suspends.get(&span.start) else {
            return;
        };
        let in_loop = regions
            .iter()
            .any(|&id| liveness.regions.0[id as usize].is_loop);
        if !in_loop {
            self.clear_locals_dead_from(&liveness, *stop, regions, span);
        }
    }

    /// Clears the registers of locals that the loop at `span` and the code after it never use,
    /// when the loop waits. Its waits then need not clear them in every round.
    pub(crate) fn clear_locals_dead_in_loop(&mut self, span: Span) {
        if self.ctx().flags & (ChunkFlags::ASYNC | ChunkFlags::GENERATOR) == 0 {
            return;
        }
        let Some(liveness) = self.suspend_liveness_of_current() else {
            return;
        };
        if liveness.loops_with_waits.contains(&span.start) {
            let regions = liveness.regions.around(span.start);
            self.clear_locals_dead_from(&liveness, span.start, &regions, span);
        }
    }

    fn clear_locals_dead_from(
        &mut self,
        liveness: &SuspendLiveness,
        stop: u32,
        regions: &[u32],
        span: Span,
    ) {
        let mut cleared: SmallVec<[u8; 8]> = SmallVec::new();
        let mut seen: SmallVec<[Atom; 8]> = SmallVec::new();
        let ctx = self.ctx();
        let rest = ctx.virtual_rest.map(|rest| rest.atom);
        let innermost_first = ctx.scopes.iter().rev().flat_map(|frame| &frame.bindings);
        for binding in innermost_first {
            if seen.contains(&binding.atom) {
                continue;
            }
            seen.push(binding.atom);
            if matches!(
                binding.kind,
                BindingKind::Param | BindingKind::Var | BindingKind::Let | BindingKind::Const
            ) && !binding.global
                && !binding.captured
                && binding.wide_slot.is_none()
                && Some(binding.atom) != rest
                && liveness.is_dead(binding.atom, binding.kind, stop, regions)
            {
                cleared.push(binding.reg);
            }
        }
        for reg in cleared {
            self.emit_undefined(reg, span);
        }
    }

    fn suspend_liveness_of_current(&mut self) -> Option<std::rc::Rc<SuspendLiveness>> {
        if self.ctx().flags & (ChunkFlags::ASYNC | ChunkFlags::GENERATOR) == 0 {
            return None;
        }
        let id = self.ctx().locals.function?;
        if let Some(cached) = &self.ctx().locals.suspend {
            return cached.clone();
        }
        let computed = suspend_liveness(self.arena, id, self.atom_eval, self.atom_arguments)
            .map(std::rc::Rc::new);
        self.ctx_mut().locals.suspend = Some(computed.clone());
        computed
    }
}
