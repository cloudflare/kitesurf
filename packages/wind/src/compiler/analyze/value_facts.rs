use crate::cold_sort::cold_sort_indices;
use crate::compiler::scope::BindingKind;
use super::walk::{self as analysis, Facts};
pub(crate) struct Fact {
    pub(crate) kind: Kind,
    pub(crate) entry: Kind,
    pub(crate) ready: u32,
    pub(crate) const VARIABLE: Self = Self {
    pub(crate) const PARAMETER: Self = Self {
    pub(crate) open_handlers: u32,
        let inside = |span: crate::error::Span| func.span.contains(span);
        let last =
            id.0.checked_sub(1)
                .and_then(|i| arena.functions.get(i as usize));
    /// Returns the cached facts of function `id`, walking it when needed.
    pub(crate) fn facts_for(&mut self, id: FnId) -> Rc<Facts> {
        if let Some(facts) = self.facts.get(&id) {
            return Rc::clone(facts);
        }
        let facts = Rc::new(self.build_facts(id));
        self.facts.insert(id, Rc::clone(&facts));
        facts
    }

    fn build_facts(&self, id: FnId) -> Facts {
        let arena = self.arena;
        let mut facts =
            analysis::function_facts(arena, id, self.atom_eval, self.atom_arguments, None);
        if let Some(collector) = facts.collector.take() {
            let kinds = if collector.has_with {
                FxHashMap::default()
            } else {
                let mut table = collector.facts;
                for atom in &collector.unknown {
                    if let Some(fact) = table.get_mut(atom) {
                        fact.kind = Kind::Any;
                    }
                }
                let func = &arena.functions[id.0 as usize];
                settle(arena, table, &collector.writes)
            };
            facts.kinds = Some(kinds);
        }
        facts
    }

        let kind = kind_of(arena, expr, &Read::Any, 0);
        let Some(owner) = self.ctx().locals.owner else {
        if kind == Kind::Int {
            return kind;
        }
        if !self.facts.contains_key(&owner) && kind_of(arena, expr, &Read::Int, 0) == kind {
        let facts = self.facts_for(owner);
        let read = match facts.kinds.as_ref() {
            Some(kinds) => Read::Facts(kinds, Some(self)),
            None => Read::Any,
        kind_of(arena, expr, &read, 0)
        let names = analysis::names_in(self.arena, expr, self.atom_eval);
    /// Counts how often each tracked variable runs, with loops counting for more.
    pub(crate) fn use_weights(
        &self,
        id: FnId,
        variables: &[(Atom, BindingKind)],
    ) -> FxHashMap<Atom, u64> {
        // Only these names count, because the function can contain a whole library.
        // A weight for each name in there would take longer than compiling it.
        analysis::function_facts(
            self.arena,
            id,
            self.atom_eval,
            self.atom_arguments,
            Some(variables),
        )
        .uses
        .unwrap_or_default()
    }

        let weights_map = self.use_weights(id, variables);
            .map(|&(atom, _)| weights_map.get(&atom).copied().unwrap_or(0))
        let mut order: Vec<usize> = (0..variables.len()).collect();
        cold_sort_indices(&mut order, &mut |left, right| {
                .then_with(|| left.cmp(&right))
        });
        let ordered: Vec<_> = order.iter().map(|&index| variables[index]).collect();
        for (slot, variable) in variables.iter_mut().zip(ordered) {
            *slot = variable;
        }
        analysis::makes_closures(self.arena, expr, self.atom_eval)
/// Where `kind_of` reads the kind of a variable. An enum keeps one copy of the recursive walk.
enum Read<'a, 'b> {
    Any,
    Int,
    Facts(&'a FxHashMap<Atom, Fact>, Option<&'a Compiler<'b>>),
impl Read<'_, '_> {
    fn get(&self, atom: Atom, at: u32) -> Kind {
        let (facts, filter) = match self {
            Self::Any => return Kind::Any,
            Self::Int => return Kind::Int,
            Self::Facts(facts, filter) => (*facts, *filter),
        let Some(fact) = facts.get(&atom) else {
            return Kind::Any;
        if let Some(compiler) = filter {
            let variable = compiler.local_binding(atom).is_some_and(|binding| {
                matches!(
                    binding.kind,
                    BindingKind::Var | BindingKind::Let | BindingKind::Const | BindingKind::Param
                ) && !binding.global
            });
            if !variable {
                return Kind::Any;
        fact.at(at)
            let kind = old.max(kind_of(arena, value, &Read::Facts(&facts, None), 0));
            } => mark_decls(arena, *decls, facts),
fn mark_decls(arena: &AstArena, decls: Range, facts: &mut FxHashMap<Atom, Fact>) {
    for decl in arena.declarators(decls) {
        mark_assigned(arena, decl.init, facts);
        if let PatKind::Ident(atom) = arena.pat(decl.pat).kind {
            mark_from(arena, atom, decl.init, facts);
        }
    }
}

#[optimize(size)]
fn kind_of(arena: &AstArena, expr: ExprId, read: &Read<'_, '_>, depth: u32) -> Kind {
        ExprKind::Identifier(atom) => read.get(*atom, node.span.start),
