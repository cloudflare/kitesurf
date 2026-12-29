    #[optimize(size)]
        mut expr: ExprId,
        mut when: bool,
        loop {
            let id = unwrap_paren(self.arena, expr);
            match self.arena.expr(id).kind {
                ExprKind::Unary {
                    op: UnaryOp::Not,
                    arg,
                } => {
                    when = !when;
                    expr = arg;
                }
                _ => break,
            }
        }
                    && self.chain_length(id, super::chains::ChainLink::Logical)
                        <= CHAIN_LOOP_THRESHOLD =>
    #[optimize(size)]
    #[optimize(size)]
            let strict = test == CompareTest::StrictEq
                || matches!(
                    self.arena.expr(unwrap_paren(self.arena, value)).kind,
                    ExprKind::Unary {
                        op: UnaryOp::Typeof,
                        ..
                    }
                );
    #[optimize(size)]
    #[optimize(size)]
