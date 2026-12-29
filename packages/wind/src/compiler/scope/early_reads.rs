use crate::parser::ast::visit::{AstVisitor, walk_expr, walk_pat, walk_stmt};
impl AstVisitor for Flow<'_> {
    fn visit_stmt(&mut self, arena: &AstArena, id: StmtId) {
        if id.is_none() || self.early == UNREACHED {
            return;
        }
        // A function exists before the statements above it. A `let` hides a variable in all
        // cases of a `switch`, and the next case can start with less than this one ends with.
        let declares = matches!(
            arena.stmt(id).kind,
            StmtKind::FunctionDecl { .. } | StmtKind::ClassDecl { .. } | StmtKind::VarDecl { .. }
        );
        if declares || !self.is_settled() {
            self.deeper(|flow| flow.stmt_kind(id));
        }
    }

    fn visit_expr(&mut self, arena: &AstArena, id: ExprId) {
        if id.is_none() || self.is_settled() {
            return;
        }
        match arena.expr(id).kind {
            ExprKind::Identifier(atom) => self.read(atom),
            ExprKind::Number(_) | ExprKind::String(_) | ExprKind::This => {}
            _ => {
                self.deeper(|flow| flow.expr_kind(id));
            }
        }
    }

    fn visit_function(&mut self, _: &AstArena, func: FnId) {
        self.closure(func);
    }

    fn visit_class(&mut self, arena: &AstArena, class: ClassId) {
        let node = &arena.classes[class.0 as usize];
        self.expr(node.heritage);
        for elem in arena.class_elems(node.elems) {
            match elem {
                ClassElementAst::Method { key, func, .. } => {
                    self.key(key);
                    self.closure(*func);
                }
                ClassElementAst::Field { key, value, .. } => {
                    self.key(key);
                    self.maybe(|flow| flow.expr(*value));
                }
                ClassElementAst::StaticBlock { body, .. } => {
                    self.maybe(|flow| flow.stmts(*body));
                }
            }
        }
    }

    fn visit_pat(&mut self, arena: &AstArena, id: PatId) {
        if id.is_none() {
            return;
        }
        match &arena.pat(id).kind {
            PatKind::Object { props } => {
                for prop in arena.pat_props(*props) {
                    match prop {
                        PatProp::KeyValue { key, value } => {
                            self.key(key);
                            self.visit_pat(arena, *value);
                        }
                        PatProp::Shorthand { init, .. } => self.maybe(|flow| flow.expr(*init)),
                        PatProp::Rest(rest) => self.visit_pat(arena, *rest),
                    }
                }
            }
            PatKind::Default { pat, init } => {
                self.maybe(|flow| flow.expr(*init));
                self.visit_pat(arena, *pat);
            }
            _ => walk_pat(self, arena, id),
        }
    }
}

    fn stmt(&mut self, id: StmtId) {
        let arena = self.arena;
        self.visit_stmt(arena, id);
    }

    fn expr(&mut self, id: ExprId) {
        let arena = self.arena;
        self.visit_expr(arena, id);
    }

        self.deeper(|flow| {
            let arena = flow.arena;
            let id = unwrap_paren(arena, id);
            match arena.expr(id).kind {
                ExprKind::Unary {
                    op: UnaryOp::Not,
                    arg,
                } => {
                    let (yes, no) = flow.condition(arg);
                    (no, yes)
                }
                ExprKind::Logical { op, left, right } if op != LogicalOp::Nullish => {
                    let (yes, no) = flow.condition(left);
                    let and = op == LogicalOp::And;
                    flow.written = if and { yes } else { no };
                    let (then_yes, then_no) = flow.condition(right);
                    if and {
                        (then_yes, no & then_no)
                    } else {
                        (yes & then_yes, then_no)
                    }
                }
                ExprKind::Boolean(true) => (flow.written, UNREACHED),
                ExprKind::Number(number) if number >= 1.0 => (flow.written, UNREACHED),
                _ => {
                    flow.expr(id);
                    (flow.written, flow.written)
        })
        .unwrap_or((0, 0))
    #[optimize(size)]
                for &arg in arena.expr_items(*args) {
                    self.expr(arg);
                }
            _ => walk_expr(self, arena, id),
        self.visit_pat(arena, pat);
    #[optimize(size)]
                self.for_head_init(left);
                self.visit_class(arena, *class);
            _ => walk_stmt(self, arena, id),
    /// An Annex B `for (var x = init in o)` runs `init` before the object expression.
    fn for_head_init(&mut self, head: &ForHead) {
        if let ForHead::Var(_, decls) = head {
            for decl in self.arena.declarators(*decls) {
                self.expr(decl.init);
            }
        }
    }

