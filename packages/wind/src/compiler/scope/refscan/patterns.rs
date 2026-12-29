use super::{LexDecl, RefTracker, expr_references_any};
use crate::compiler::analyze::walk::visit_expr;
#[optimize(size)]
#[optimize(size)]
    if expr_references_any(arena, node.heritage, &[name], eval_atom) {
        return true;
    }
        if let ClassElementAst::Method { key, .. } | ClassElementAst::Field { key, .. } = elem
            && let PropKey::Computed(expr) = key
            && expr_references_any(arena, *expr, &[name], eval_atom)
        {
            return true;
    false
    #[optimize(size)]
    #[optimize(size)]
    #[optimize(size)]
        let mut tracker = RefTracker::new(names.iter().map(|&(atom, _)| atom));
        visit_expr(self.arena, value, self.eval_atom, &mut tracker);
            if tracker.min_start(*atom) != u32::MAX {
