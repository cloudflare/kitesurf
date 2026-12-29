use super::{Ctx, is_iteration_stmt};
        StmtKind::Labeled { body, .. } => is_iteration_stmt(&arena.stmt(*body).kind),
        kind => is_iteration_stmt(kind),
    /// Compiles top-level script or eval statements and returns their completion value.
    #[optimize(size)]
    pub(crate) fn compile_completion_body(&mut self, stmts: &[StmtId]) -> Result<(), JsError> {
                let mut ctx = Ctx::default();
                self.compile_stmt_with(stmt, &mut ctx)?;
