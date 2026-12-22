// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Dynamic scope lowering for `with` statements.

use crate::compiler::bytecode::{ChunkFlags, ExtOp, SCOPE_FROM_CLOSURE};
use crate::compiler::dynamic_scope::DynamicScope;
use crate::compiler::emit::Compiler;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;

use super::Ctx;

impl<'a> Compiler<'a> {
    pub(super) fn compile_with(
        &mut self,
        object: ExprId,
        body: StmtId,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let obj = self.alloc_temp(span)?;
        self.compile_expr_to(object, obj)?;
        let node = self.alloc_hidden_local(span)?;
        let parent = self.scope_source().unwrap_or(SCOPE_FROM_CLOSURE);
        let payload = u32::from(obj) | (u32::from(parent) << 8);
        self.emit_ext(ExtOp::PushScope, u16::from(node), payload, span);
        self.ctx_mut().flags |= ChunkFlags::HAS_DYNAMIC_ENV;
        let cur = self.cur;
        let frame = self.funcs[cur].scopes.len();
        self.funcs[cur]
            .dynamic_scopes
            .push(DynamicScope { reg: node, frame });
        self.funcs[cur].lazy_version = self.funcs[cur].lazy_version.wrapping_add(1);
        let result = self.compile_stmt_with(body, ctx);
        if let Some(func) = self.funcs.get_mut(cur) {
            func.dynamic_scopes.pop();
            func.lazy_version = func.lazy_version.wrapping_add(1);
        }
        self.free_temps(mark);
        result
    }
}
