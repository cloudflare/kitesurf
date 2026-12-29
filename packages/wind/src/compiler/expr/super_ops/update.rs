/// The step that an update operator applies to the numeric value.
pub(crate) fn update_imm(op: UpdateOp) -> i8 {
    match op {
        UpdateOp::Increment => 1,
        UpdateOp::Decrement => -1,
    }
}

    #[optimize(size)]
        let imm = update_imm(op);
        if self.call_target_throws(target, span)? {
            return Ok(());
        }

    pub(crate) fn emit_update_discard_maybe(
        &mut self,
        op: UpdateOp,
        arg: ExprId,
        span: Span,
    ) -> Result<bool, JsError> {
        if let Some(reg) = self.writable_local(arg)? {
            self.emit_abci(Opcode::UpdateNumeric, reg, reg, update_imm(op), span);
            return Ok(true);
        }
        Ok(false)
    }
