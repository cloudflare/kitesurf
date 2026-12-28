// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

// -- Statements ----------------------------------------------------------------------------

/// Most trips a constant `for` loop is unrolled for.
const MAX_UNROLL: usize = 16;
/// Most body tokens times trips every unrolled loop in one stage may compile together, so
/// nested constant loops share one budget instead of multiplying their own.
pub(super) const UNROLL_TOKEN_BUDGET: usize = 16_384;

/// A constant `for` loop to compile as straight-line copies of its body.
struct Unroll {
    name: String,
    kind: Kind,
    /// Trip values as raw bits: `f32` bits or two's-complement `i32` bits.
    values: [u32; MAX_UNROLL],
    count: usize,
    /// Token index of the body statement.
    body: usize,
    has_break: bool,
    has_continue: bool,
}

impl Compiler {
    pub(crate) fn block(&mut self) -> Result<(), String> {
        self.block_scoped(true)
    }

    /// A braced block that shares the enclosing scope, as a `for`/`while` body or a function
    /// body does with its loop declarations and parameters.
    pub(super) fn shared_block(&mut self) -> Result<(), String> {
        self.block_scoped(false)
    }

    fn block_scoped(&mut self, new_scope: bool) -> Result<(), String> {
        self.toks.expect(&Tok::LBrace)?;
        if new_scope {
            self.b.push_scope();
        }
        self.push_precision_scope();
        let mut gates = Vec::new();
        while *self.toks.peek() != Tok::RBrace && !self.toks.at_end() {
            let mark = self.cleared.len();
            self.stmt()?;
            if self.cleared.len() > mark && *self.toks.peek() != Tok::RBrace {
                let live = self.live_mask(mark)?;
                gates.push(self.b.begin_if(live));
            }
        }
        for gate in gates.into_iter().rev() {
            self.b.end_if(gate);
        }
        self.toks.expect(&Tok::RBrace)?;
        self.pop_precision_scope();
        if new_scope {
            self.b.pop_scope();
        }
        Ok(())
    }

    /// Lanes for which the flags cleared since `mark` all still hold.
    #[optimize(size)]
    fn live_mask(&mut self, mark: usize) -> Result<u16, String> {
        let mut flags = self.cleared.get(mark..).unwrap_or(&[]).to_vec();
        flags.sort_unstable();
        flags.dedup();
        // Inside a loop, a `return` also clears the loop's `looping` flag, and lanes that
        // returned before the loop are masked out by an enclosing gate.
        let loop_base = self.frames.last().map_or(0, |f| f.loop_base);
        let looping = self
            .loops
            .get(loop_base..)
            .and_then(|l| l.last())
            .and_then(|l| l.looping);
        let running = self.frames.last().and_then(|f| f.running);
        if let (Some(looping), Some(running)) = (looping, running) {
            if flags.contains(&looping) {
                flags.retain(|&f| f != running);
            }
        }
        let Some((&first, rest)) = flags.split_first() else {
            return Ok(self.b.const_bool(true).lane(0));
        };
        let mut live = self.b.flag_val(first);
        for &f in rest {
            let v = self.b.flag_val(f);
            live = self.b.and(&live, &v)?;
        }
        Ok(live.lane(0))
    }

    /// Ends a loop's exits: after the loop, its flags mask nothing.
    fn pop_loop(&mut self) {
        self.break_stack.pop();
        if let Some(l) = self.loops.pop() {
            self.cleared
                .retain(|&f| Some(f) != l.looping && Some(f) != l.iterating);
        }
    }

    #[optimize(size)]
    fn stmt(&mut self) -> Result<(), String> {
        self.b.check()?;
        self.enter_depth()?;
        let r = self.stmt_inner();
        self.leave_depth();
        r
    }

    fn stmt_inner(&mut self) -> Result<(), String> {
        let kind = match self.toks.peek() {
            Tok::LBrace => 1,
            Tok::Semi => 2,
            Tok::Ident(word) => match word.as_bytes() {
                b"if" => 3,
                b"for" => 4,
                b"while" => 5,
                b"do" => 6,
                b"switch" => 7,
                b"return" => 8,
                b"break" => 9,
                b"continue" => 10,
                b"discard" => 11,
                b"precision" => 12,
                b"struct" => 13,
                _ => 0,
            },
            _ => 0,
        };
        match kind {
            1 => self.block(),
            2 => {
                self.advance();
                Ok(())
            }
            3 => self.if_stmt(),
            4 => self.for_stmt(),
            5 => {
                self.require_es3("a while loop")?;
                self.while_stmt()
            }
            6 => {
                self.require_es3("a do-while loop")?;
                self.do_stmt()
            }
            7 => self.switch_stmt(),
            8 => self.return_stmt(),
            9 => self.loop_exit(true),
            10 => self.loop_exit(false),
            11 => {
                self.advance();
                self.toks.expect(&Tok::Semi)?;
                if self.stage != ShaderStage::Fragment {
                    return Err(err_discard_stage());
                }
                self.uses_discard = true;
                self.b.discard();
                Ok(())
            }
            12 => {
                self.advance();
                self.precision_declaration()
            }
            13 => self.struct_declaration(false),
            _ if self.is_declaration_start()? => self.declaration(false),
            _ => self.expr_stmt(),
        }
    }

    fn expr_stmt(&mut self) -> Result<(), String> {
        let constructor = match self.toks.peek() {
            Tok::Ident(word) if *self.toks.peek_at(1) == Tok::LParen => {
                self.try_type_named(word)?.is_some()
            }
            _ => false,
        };
        let start = self.toks.pos;
        let call = matches!(self.toks.tok(start), Tok::Ident(name)
            if *self.toks.tok(start + 1) == Tok::LParen
                && self.function_overloads(name).is_some());
        let v = self.expr()?;
        let assigned =
            (start..self.toks.pos).any(|i| super::expr::is_assignment_op(self.toks.tok(i)));
        if matches!(v.ty, Ty::Struct { .. }) && !assigned && !constructor && !call {
            return Err(format!(
                "a {} value cannot stand alone as a statement",
                v.ty
            ));
        }
        if let Ty::Array { elem, .. } = &v.ty {
            if matches!(**elem, Ty::Struct { .. }) && !assigned && !constructor && !call {
                return Err(format!(
                    "a {} value cannot stand alone as a statement",
                    v.ty
                ));
            }
        }
        self.toks.expect(&Tok::Semi)
    }

    fn is_declaration_start(&self) -> Result<bool, String> {
        let Tok::Ident(word) = self.toks.peek() else {
            return Ok(false);
        };
        if Self::is_qualifier(word.as_bytes(), self.version) {
            return Ok(true);
        }
        if self.try_type_named(word)?.is_none() {
            return Ok(false);
        }
        if matches!(self.toks.peek_at(1), Tok::Ident(_) | Tok::Semi | Tok::Comma) {
            return Ok(true);
        }
        if *self.toks.peek_at(1) == Tok::LBracket {
            let mut i = self.toks.pos + 1;
            let mut depth = 0i32;
            loop {
                match self.toks.tok(i) {
                    Tok::LBracket => depth += 1,
                    Tok::RBracket => {
                        depth -= 1;
                        if depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                    Tok::Eof => return Ok(false),
                    _ => {}
                }
                i += 1;
            }
            return Ok(matches!(
                self.toks.tok(i),
                Tok::Ident(_) | Tok::Semi | Tok::Comma
            ));
        }
        Ok(false)
    }

    /// `[const] type name [= init] {, name [= init]};`
    #[optimize(size)]
    pub(crate) fn declaration(&mut self, global: bool) -> Result<(), String> {
        let decl_pos = self.toks.pos;
        let quals = self.qualifiers()?;
        if quals.uniform || quals.input || quals.output || quals.attribute || quals.varying {
            return Err("storage qualifiers are only allowed at global scope".into());
        }
        if quals.invariant {
            return Err("'invariant' is only allowed on global shader outputs and varyings".into());
        }
        if self.toks.is_ident("struct") {
            let (_, ty) = self.struct_definition()?;
            if self.toks.eat(&Tok::Semi) {
                return Ok(());
            }
            return self.declare_struct_variables(&ty, quals.constant, global);
        }
        let (base, unsigned, signed_int) = match self.toks.peek() {
            Tok::Ident(type_name) => {
                let unsigned = Self::is_unsigned_name(type_name);
                let signed_int = Self::is_signed_int_name(type_name);
                let base = match self.type_named(type_name) {
                    Ok(base) => base,
                    Err(e) => {
                        self.advance();
                        return Err(e);
                    }
                };
                let _ = self.resolve_precision(type_name, &base, quals.precision)?;
                self.advance();
                (base, unsigned, signed_int)
            }
            _ => return self.toks.expect_ident().map(|_| ()),
        };
        let type_suffix = self.type_array_suffix()?;
        let leading_comma = self.toks.eat(&Tok::Comma);
        if !leading_comma && self.toks.eat(&Tok::Semi) {
            if type_suffix != ArraySuffix::None {
                return Err("a declaration needs a variable name".into());
            }
            return Ok(());
        }
        loop {
            let name = self.toks.expect_ident()?;
            if !self.in_prelude() {
                validate_user_ident(&name, self.version, self.ident_limit)?;
            }
            self.check_redeclare(&name)?;
            if global && self.function_name_taken(&name) {
                return Err(format!("'{name}' is already a function"));
            }
            let suffix = self.array_suffix()?;
            let needs_len = matches!(suffix, ArraySuffix::Unsized)
                || matches!(type_suffix, ArraySuffix::Unsized);
            let saved_sequence = self.sequence_non_const;
            self.sequence_non_const = false;
            let mut init_start = self.toks.pos;
            let init = if self.toks.eat(&Tok::Eq) {
                init_start = self.toks.pos;
                if global {
                    self.validate_global_initializer()?;
                }
                Some(self.assign()?)
            } else {
                None
            };
            let init_end = self.toks.pos;
            let saw_sequence = std::mem::replace(&mut self.sequence_non_const, saved_sequence);
            if quals.constant {
                if saw_sequence {
                    return Err(format!("const '{name}' needs a constant expression"));
                }
                if init.is_some() {
                    self.validate_const_initializer(init_start, init_end, &name)?;
                }
            }
            let (ty, _, _) =
                self.declarator_type(&base, type_suffix, suffix, init.as_ref(), &name)?;
            self.check_lanes(&ty, || format!("'{name}'"))?;
            if let Some(v) = &init {
                self.check_int_signedness(v, unsigned, &format!("'{name}'"))?;
            }
            let val = match init {
                Some(v) => self
                    .b
                    .coerce(&v, &ty)
                    .map_err(|e| format!("initializing '{name}': {e}"))?,
                None if needs_len => {
                    return Err(format!("'{name}': an unsized array needs an initializer"))
                }
                None if quals.constant => {
                    return Err(format!("const '{name}' needs an initializer"))
                }
                None => self.b.zero(&ty),
            };
            // A mutable declaration copies a non-fresh initializer into private registers, so
            // only an immutable alias of a shared constant must keep its signed tag.
            let mutable = !quals.constant;
            let owned = mutable || val.origin == Origin::Fresh;
            let binding = if global {
                self.b.declare_at(name, val, mutable, decl_pos)
            } else {
                self.b.declare(name, val, mutable)
            };
            if unsigned {
                if owned {
                    self.mark_unsigned(&binding.val);
                }
            } else if signed_int {
                self.clear_unsigned(&binding.val);
            }
            if !self.toks.eat(&Tok::Comma) {
                return self.toks.expect(&Tok::Semi);
            }
        }
    }

    fn condition(&mut self) -> Result<u16, String> {
        let c = self.paren_condition()?;
        self.b.truth(&c)
    }

    fn paren_condition(&mut self) -> Result<Val, String> {
        self.toks.expect(&Tok::LParen)?;
        let c = self.condition_value()?;
        self.toks.expect(&Tok::RParen)?;
        Ok(c)
    }

    /// A condition expression, or an ESSL 3.00 `bool name = init` condition declaration
    /// bound in the current scope.
    #[optimize(size)]
    fn condition_value(&mut self) -> Result<Val, String> {
        if self.version == Version::Essl300 && self.is_declaration_start()? {
            return self.condition_declaration();
        }
        let c = self.expr()?;
        if c.ty.kind() != Kind::Bool || !c.ty.is_scalar() {
            return Err(err_loop_condition(&c.ty));
        }
        Ok(c)
    }

    fn condition_declaration(&mut self) -> Result<Val, String> {
        let quals = self.qualifiers()?;
        if quals.uniform || quals.input || quals.output || quals.attribute || quals.varying {
            return Err("storage qualifiers are not allowed in a condition".into());
        }
        let type_name = self.toks.expect_ident()?;
        let base = self.type_named(&type_name)?;
        let _ = self.resolve_precision(&type_name, &base, quals.precision)?;
        let type_suffix = self.type_array_suffix()?;
        let name = self.toks.expect_ident()?;
        validate_user_ident(&name, self.version, self.ident_limit)?;
        self.check_redeclare(&name)?;
        let name_suffix = self.array_suffix()?;
        let (ty, _, _) = self.declarator_type(&base, type_suffix, name_suffix, None, &name)?;
        if ty.kind() != Kind::Bool || !ty.is_scalar() {
            return Err(err_loop_condition(&ty));
        }
        self.toks.expect(&Tok::Eq)?;
        let value = self.assign()?;
        if value.ty.kind() != Kind::Bool || !value.ty.is_scalar() {
            return Err(err_loop_condition(&value.ty));
        }
        let binding = self.b.declare(name, value, !quals.constant);
        Ok(binding.value())
    }

    fn loop_body(&mut self) -> Result<(), String> {
        if *self.toks.peek() == Tok::LBrace {
            self.shared_block()
        } else {
            self.stmt()
        }
    }

    fn if_stmt(&mut self) -> Result<(), String> {
        self.advance();
        let cond = self.condition()?;
        let mut branch = self.b.begin_if(cond);
        self.scoped_stmt()?;
        if self.toks.eat_ident("else") {
            self.b.begin_else(&mut branch);
            self.scoped_stmt()?;
        }
        self.b.end_if(branch);
        Ok(())
    }

    fn scoped_stmt(&mut self) -> Result<(), String> {
        self.b.push_scope();
        self.push_precision_scope();
        let r = self.stmt();
        self.pop_precision_scope();
        self.b.pop_scope();
        r
    }

    #[optimize(size)]
    fn for_stmt(&mut self) -> Result<(), String> {
        self.advance();
        self.toks.expect(&Tok::LParen)?;
        if let Some(unroll) = self.unroll_plan() {
            validate_user_ident(&unroll.name, self.version, self.ident_limit)?;
            return self.unrolled(unroll);
        }
        self.b.push_scope();
        let init_start = self.toks.pos;
        let has_init = !self.toks.eat(&Tok::Semi);
        if has_init {
            if self.is_declaration_start()? {
                self.declaration(false)?;
            } else {
                self.expr_stmt()?;
            }
        }
        let cond_at = self.toks.pos;
        self.skip_to_semi();
        let step_at = self.toks.pos;
        let close = self.closing_paren(step_at)?;
        let body_at = close + 1;
        let (looping, continues) = self.loop_flags(body_at)?;

        if self.version == Version::Essl100 {
            let loop_var = has_init
                .then(|| self.loop_index_name(init_start, cond_at.saturating_sub(1)))
                .flatten();
            self.validate_es1_loop_condition(
                cond_at,
                step_at.saturating_sub(1),
                loop_var.as_deref(),
            )?;
        }

        let top = self.b.loop_top();
        self.toks.pos = cond_at;
        let cond_reg_mark = self.b.reg_mark();
        let cond_gate = looping.map(|f| {
            let flag = self.b.flag_val(f).lane(0);
            self.b.begin_if(flag)
        });
        let cond = if *self.toks.peek() == Tok::Semi {
            None
        } else {
            Some(self.condition_value()?)
        };
        if let Some(gate) = cond_gate {
            self.b.end_if_elide_if_pure(gate, cond_reg_mark);
        }
        let l = self.begin_loop(top, cond, looping)?;
        let iterating = continues.then(|| self.b.new_flag(true));
        self.loops.push(LoopFrame { looping, iterating });
        self.break_stack.push(BreakScope::Loop);
        // Re-arm the `continue` flag every iteration: `continue` clears it for the rest of the
        // body, so a later trip would stay masked without this write at the loop's top.
        if let Some(flag) = iterating {
            self.b.rearm_flag(flag);
        }
        self.toks.pos = body_at;
        self.loop_body()?;
        self.pop_loop();
        if step_at < close {
            let after_body = self.toks.pos;
            self.toks.pos = step_at;
            // Lanes that broke out skip the step, unless it only writes variables declared in
            // the header: those end with the loop, and broken lanes never test it again.
            let gate = looping
                .filter(|_| !self.writes_only_header_locals(step_at, close))
                .map(|f| self.b.begin_if(f));
            self.expr()?;
            if let Some(g) = gate {
                self.b.end_if(g);
            }
            self.toks.pos = after_body;
        }
        self.b.end_loop(l);
        self.b.pop_scope();
        Ok(())
    }

    /// Name of the variable a `for` header initializes, for ESSL 1.00 loop checks.
    fn loop_index_name(&self, from: usize, to: usize) -> Option<String> {
        let mut i = from;
        while i < to {
            if let Tok::Ident(word) = self.toks.tok(i) {
                if matches!(
                    word.as_str(),
                    "const" | "highp" | "mediump" | "lowp" | "in" | "out" | "inout"
                ) {
                    i += 1;
                    continue;
                }
            }
            break;
        }
        if i >= to {
            return None;
        }
        let Tok::Ident(word) = self.toks.tok(i) else {
            return None;
        };
        if i + 1 < to {
            match self.toks.tok(i + 1) {
                Tok::Ident(name) => return Some(name.as_str().to_string()),
                Tok::Eq | Tok::PlusEq | Tok::MinusEq | Tok::StarEq | Tok::SlashEq => {
                    return Some(word.as_str().to_string());
                }
                _ => {}
            }
        }
        None
    }

    /// Strips parentheses that enclose the whole token range.
    fn strip_outer_parens(&self, mut start: usize, mut end: usize) -> (usize, usize) {
        while end > start + 1
            && matches!(self.toks.tok(start), Tok::LParen)
            && matches!(self.toks.tok(end - 1), Tok::RParen)
        {
            let mut depth = 0i32;
            let mut closes_at_end = false;
            for i in start..end {
                match self.toks.tok(i) {
                    Tok::LParen => depth += 1,
                    Tok::RParen => {
                        depth -= 1;
                        if depth == 0 {
                            closes_at_end = i == end - 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if !closes_at_end {
                break;
            }
            start += 1;
            end -= 1;
        }
        (start, end)
    }

    /// ESSL 1.00 loop conditions compare the loop index against a constant expression.
    fn validate_es1_loop_condition(
        &self,
        start: usize,
        end: usize,
        loop_var: Option<&str>,
    ) -> Result<(), String> {
        let (start, end) = self.strip_outer_parens(start, end);
        if start >= end {
            return Err(err_loop_condition_constant());
        }
        for i in start..end {
            if super::expr::is_assignment_op(self.toks.tok(i)) {
                return Err(err_loop_condition_constant());
            }
        }
        let mut depth = 0i32;
        let mut op = None;
        for i in start..end {
            match self.toks.tok(i) {
                Tok::LParen | Tok::LBracket | Tok::LBrace => depth += 1,
                Tok::RParen | Tok::RBracket | Tok::RBrace => depth = (depth - 1).max(0),
                Tok::Lt | Tok::Le | Tok::Gt | Tok::Ge | Tok::EqEq | Tok::NotEq if depth == 0 => {
                    if op.is_some() {
                        return Err(err_loop_condition_constant());
                    }
                    op = Some(i);
                }
                Tok::AndAnd | Tok::OrOr | Tok::XorXor | Tok::Question | Tok::Comma
                    if depth == 0 =>
                {
                    return Err(err_loop_condition_constant());
                }
                _ => {}
            }
        }
        let Some(op) = op else {
            return Err(err_loop_condition_constant());
        };
        if op == start || op + 1 >= end {
            return Err(err_loop_condition_constant());
        }
        let lhs = (start, op);
        let rhs = (op + 1, end);
        if (self.is_loop_index_side(lhs.0, lhs.1, loop_var) && self.is_const_expr(rhs.0, rhs.1))
            || (self.is_loop_index_side(rhs.0, rhs.1, loop_var) && self.is_const_expr(lhs.0, lhs.1))
        {
            return Ok(());
        }
        Err(err_loop_condition_constant())
    }

    fn is_loop_index_side(&self, start: usize, end: usize, loop_var: Option<&str>) -> bool {
        let (start, end) = self.strip_outer_parens(start, end);
        if end != start + 1 {
            return false;
        }
        let Tok::Ident(name) = self.toks.tok(start) else {
            return false;
        };
        match loop_var {
            Some(want) => name.as_str() == want,
            None => self
                .b
                .lookup_ref_at(name.as_str(), self.toks.pos)
                .is_some_and(|b| b.mutable),
        }
    }

    fn is_loop_const_ident(&self, name: &str) -> bool {
        if matches!(name, "true" | "false") {
            return true;
        }
        if super::decl::is_non_const_builtin(name) {
            return false;
        }
        let Some(binding) = self.b.lookup_ref_at(name, self.toks.pos) else {
            return false;
        };
        !binding.mutable && self.b.const_value(&binding.val).is_some()
    }

    fn is_const_expr(&self, start: usize, end: usize) -> bool {
        if start >= end {
            return false;
        }
        let mut prev_dot = false;
        for i in start..end {
            match self.toks.tok(i) {
                Tok::Ident(name) => {
                    if *self.toks.tok(i + 1) == Tok::LParen {
                        return false;
                    }
                    if !prev_dot && !self.is_loop_const_ident(name.as_str()) {
                        return false;
                    }
                }
                Tok::Dot => {}
                Tok::LParen
                | Tok::RParen
                | Tok::LBracket
                | Tok::RBracket
                | Tok::Plus
                | Tok::Minus
                | Tok::Star
                | Tok::Slash
                | Tok::Percent
                | Tok::Tilde
                | Tok::Amp
                | Tok::Pipe
                | Tok::Caret
                | Tok::Shl
                | Tok::Shr
                | Tok::Bang
                | Tok::Lt
                | Tok::Le
                | Tok::Gt
                | Tok::Ge
                | Tok::EqEq
                | Tok::NotEq
                | Tok::AndAnd
                | Tok::OrOr
                | Tok::XorXor
                | Tok::Question
                | Tok::Colon
                | Tok::Int(_)
                | Tok::Float(_) => {}
                _ => return false,
            }
            prev_dot = matches!(self.toks.tok(i), Tok::Dot);
        }
        true
    }

    /// Recognizes `for (T i = A; i <op> B; step)` with literal bounds and a literal step.
    fn unroll_plan(&mut self) -> Option<Unroll> {
        let at = self.toks.pos;
        let tok = |i: usize| self.toks.tok(i);
        let kind = match tok(at) {
            Tok::Ident(t) if t == "int" => Kind::Int,
            Tok::Ident(t) if t == "float" => Kind::Float,
            _ => return None,
        };
        let Tok::Ident(name) = tok(at + 1) else {
            return None;
        };
        let is_name = |i: usize| matches!(tok(i), Tok::Ident(s) if s == name);
        let literal = |i: usize| -> Option<(i64, f32, usize)> {
            let (neg, i) = if *tok(i) == Tok::Minus {
                (true, i + 1)
            } else {
                (false, i)
            };
            let (int_v, float_v) = match (tok(i), kind) {
                (Tok::Int(n), Kind::Int) => (*n, 0.0f32),
                (Tok::Float(f), Kind::Float) => (0i64, *f),
                (Tok::Ident(ident), _) => {
                    let binding = self.b.lookup_ref_at(ident, i)?;
                    if binding.mutable || binding.val.ty != Ty::Vec(kind, 1) {
                        return None;
                    }
                    match kind {
                        Kind::Int => (self.b.const_int(&binding.val)?, 0.0f32),
                        Kind::Float => (0i64, self.b.const_value(&binding.val)?),
                        Kind::Bool => return None,
                    }
                }
                _ => return None,
            };
            let (int_v, float_v) = if neg {
                (int_v.wrapping_neg(), -float_v)
            } else {
                (int_v, float_v)
            };
            Some((int_v, float_v, i + 1))
        };

        if *tok(at + 2) != Tok::Eq {
            return None;
        }
        let (start_i, start_f, i) = literal(at + 3)?;
        if *tok(i) != Tok::Semi || !is_name(i + 1) {
            return None;
        }
        let cmp = match tok(i + 2) {
            Tok::Lt => 1,
            Tok::Le => 2,
            Tok::Gt => 3,
            Tok::Ge => 4,
            Tok::NotEq => 5,
            _ => return None,
        };
        let (limit_i, limit_f, i) = literal(i + 3)?;
        if *tok(i) != Tok::Semi {
            return None;
        }
        let (step_i, step_f, close) = match (tok(i + 1), tok(i + 2)) {
            (Tok::Ident(_), Tok::PlusPlus) if is_name(i + 1) => (1i64, 1.0f32, i + 3),
            (Tok::Ident(_), Tok::MinusMinus) if is_name(i + 1) => (-1i64, -1.0f32, i + 3),
            (Tok::PlusPlus, Tok::Ident(_)) if is_name(i + 2) => (1i64, 1.0f32, i + 3),
            (Tok::MinusMinus, Tok::Ident(_)) if is_name(i + 2) => (-1i64, -1.0f32, i + 3),
            (Tok::Ident(_), op @ (Tok::PlusEq | Tok::MinusEq)) if is_name(i + 1) => {
                let (v_i, v_f, close) = literal(i + 3)?;
                if *op == Tok::PlusEq {
                    (v_i, v_f, close)
                } else {
                    (v_i.wrapping_neg(), -v_f, close)
                }
            }
            _ => return None,
        };
        let zero_step = if kind == Kind::Int {
            step_i == 0
        } else {
            step_f == 0.0
        };
        if *tok(close) != Tok::RParen || zero_step {
            return None;
        }

        let mut values = [0u32; MAX_UNROLL];
        let mut count = 0usize;
        if kind == Kind::Int {
            let mut v = start_i;
            loop {
                let enter = match cmp {
                    1 => v < limit_i,
                    2 => v <= limit_i,
                    3 => v > limit_i,
                    4 => v >= limit_i,
                    5 => v != limit_i,
                    _ => return None,
                };
                if !enter {
                    break;
                }
                if count == MAX_UNROLL {
                    return None;
                }
                values[count] = (v as i32) as u32;
                count += 1;
                v = v.wrapping_add(step_i);
            }
        } else {
            let mut v = start_f;
            loop {
                let enter = match cmp {
                    1 => v < limit_f,
                    2 => v <= limit_f,
                    3 => v > limit_f,
                    4 => v >= limit_f,
                    5 => v != limit_f,
                    _ => return None,
                };
                if !enter {
                    break;
                }
                if count == MAX_UNROLL {
                    return None;
                }
                values[count] = v.to_bits();
                count += 1;
                v += step_f;
            }
        }

        let body = close + 1;
        let end = self.statement_end(body);
        let mut has_break = false;
        let mut has_continue = false;
        let mut has_return = false;
        let mut has_index = false;
        for i in body..end {
            match tok(i) {
                Tok::LBracket => has_index = true,
                Tok::Ident(s) => match s.as_bytes() {
                    b"break" => has_break = true,
                    b"continue" => has_continue = true,
                    b"return" => has_return = true,
                    _ => {}
                },
                _ => {}
            }
        }
        let has_exits = has_break || has_continue || (has_return && !self.frames.is_empty());
        // Keep loops with control-flow exits rolled unless ESSL 1.00 needs constant-index
        // unrolling (e.g. sampler arrays or fragment-shader arrays indexed by the loop variable).
        let exits_blocked = has_exits && !(self.version == Version::Essl100 && has_index);
        let cost = (end - body).saturating_mul(count);
        let too_big = cost > self.unroll_tokens_remaining;
        if count == 0 || exits_blocked || too_big || self.may_write(body, end, name) {
            return None;
        }
        self.unroll_tokens_remaining -= cost;
        Some(Unroll {
            name: name.as_str().to_string(),
            kind,
            values,
            count,
            body,
            has_break: has_break || (has_return && !self.frames.is_empty()),
            has_continue,
        })
    }

    /// Compiles the body once per trip, with the loop variable as a constant.
    fn unrolled(&mut self, unroll: Unroll) -> Result<(), String> {
        self.unrolled_loop_vars.push(unroll.name.clone());
        let result = self.unrolled_inner(unroll);
        self.unrolled_loop_vars.pop();
        result
    }

    fn unrolled_inner(&mut self, mut unroll: Unroll) -> Result<(), String> {
        let needs_loop_frame = unroll.has_break || unroll.has_continue;
        let looping = unroll.has_break.then(|| self.b.new_flag(true));
        let iterating = unroll.has_continue.then(|| self.b.new_flag(true));
        if needs_loop_frame {
            self.loops.push(LoopFrame { looping, iterating });
            self.break_stack.push(BreakScope::Loop);
        }
        let mut result = Ok(());
        for i in 0..unroll.count {
            self.toks.pos = unroll.body;
            let gate = if i > 0 {
                looping.map(|flag| self.b.begin_if(self.b.flag_val(flag).lane(0)))
            } else {
                None
            };
            if let Some(flag) = iterating {
                self.b.rearm_flag(flag);
                self.cleared.retain(|&f| f != flag);
            }
            self.b.push_scope();
            let c = if unroll.kind == Kind::Int {
                self.b.const_i32(unroll.values[i] as i32)
            } else {
                self.b
                    .constant(unroll.kind, f32::from_bits(unroll.values[i]))
            };
            let name = if i + 1 == unroll.count {
                std::mem::take(&mut unroll.name)
            } else {
                unroll.name.clone()
            };
            self.b.declare(name, c, false);
            let r = self.scoped_stmt();
            self.b.pop_scope();
            if let Some(gate) = gate {
                self.b.end_if(gate);
            }
            if let Err(err) = r {
                result = Err(err);
                break;
            }
        }
        if needs_loop_frame {
            self.pop_loop();
        }
        result
    }

    fn while_stmt(&mut self) -> Result<(), String> {
        self.advance();
        let close = self.closing_paren(self.toks.pos + 1)?;
        let (looping, continues) = self.loop_flags(close + 1)?;
        self.b.push_scope();
        let top = self.b.loop_top();
        let cond_reg_mark = self.b.reg_mark();
        let cond_gate = looping.map(|f| {
            let flag = self.b.flag_val(f).lane(0);
            self.b.begin_if(flag)
        });
        let cond = self.paren_condition()?;
        if let Some(gate) = cond_gate {
            self.b.end_if_elide_if_pure(gate, cond_reg_mark);
        }
        let l = self.begin_loop(top, Some(cond), looping)?;
        let iterating = continues.then(|| self.b.new_flag(true));
        self.loops.push(LoopFrame { looping, iterating });
        self.break_stack.push(BreakScope::Loop);
        if let Some(flag) = iterating {
            self.b.rearm_flag(flag);
        }
        self.loop_body()?;
        self.pop_loop();
        self.b.end_loop(l);
        self.b.pop_scope();
        Ok(())
    }

    /// `do body while (cond);` runs as `go = true; while (go) { body; go = cond; }`.
    #[optimize(size)]
    fn do_stmt(&mut self) -> Result<(), String> {
        self.advance();
        let (looping, continues) = self.loop_flags(self.toks.pos)?;
        self.b.push_scope();
        let go = self.b.new_flag(true);
        let top = self.b.loop_top();
        let go_val = self.b.flag_val(go);
        let l = self.begin_loop(top, Some(go_val), looping)?;
        let iterating = continues.then(|| self.b.new_flag(true));
        self.loops.push(LoopFrame { looping, iterating });
        self.break_stack.push(BreakScope::Loop);
        if let Some(flag) = iterating {
            self.b.rearm_flag(flag);
        }
        self.loop_body()?;
        self.pop_loop();
        if !self.toks.eat_ident("while") {
            return Err("expected 'while' after the do body".into());
        }
        let cond_gate = looping.map(|f| {
            let flag = self.b.flag_val(f).lane(0);
            self.b.begin_if(flag)
        });
        let cond = self.paren_condition()?;
        let cond_val = cond;
        let go_val = self.b.flag_val(go);
        let place = self.b.place_of(&go_val);
        self.b.store(&place, &cond_val)?;
        if let Some(gate) = cond_gate {
            self.b.end_if(gate);
        }
        self.toks.expect(&Tok::Semi)?;
        self.b.end_loop(l);
        self.b.pop_scope();
        Ok(())
    }

    /// `switch (expr) { case C: ... default: ... }` lowered to per-lane flag masks, or to an
    /// `if`/`else` chain when every group ends in a `break` (no fallthrough).
    #[optimize(size)]
    fn switch_stmt(&mut self) -> Result<(), String> {
        self.require_es3("a switch statement")?;
        self.advance();
        self.toks.expect(&Tok::LParen)?;
        let scrutinee = self.expr()?;
        self.toks.expect(&Tok::RParen)?;
        if scrutinee.ty.kind() != Kind::Int || !scrutinee.ty.is_scalar() {
            return Err(format!(
                "switch needs a scalar integer, found {}",
                scrutinee.ty
            ));
        }
        let open = self.toks.pos;
        if *self.toks.peek() != Tok::LBrace {
            return Err("expected '{' after 'switch (...)'".into());
        }
        let close = self.skip_balanced_toks(&Tok::LBrace, &Tok::RBrace)?;
        let unsigned = self.is_unsigned(&scrutinee);
        self.toks.pos = open + 1;
        let labels = self.scan_cases(open, close, unsigned)?;
        self.toks.pos = open;
        self.toks.expect(&Tok::LBrace)?;
        self.b.push_scope();
        self.push_precision_scope();
        let result = if let Some(groups) = self.clean_switch_groups(&labels, close) {
            self.clean_switch(&labels, &scrutinee, groups, close)
        } else {
            let broken = self.b.new_flag(true);
            let entered = self.b.new_flag(false);
            self.break_stack.push(BreakScope::Switch);
            self.switch_frames.push(SwitchFrame { broken });
            let r = self.switch_groups(&labels, &scrutinee, entered, broken, open, close);
            self.switch_frames.pop();
            self.break_stack.pop();
            self.cleared.retain(|&f| f != broken);
            r
        };
        self.pop_precision_scope();
        self.b.pop_scope();
        result?;
        self.toks.pos = close + 1;
        Ok(())
    }

    /// Records every `case` / `default` label.
    #[optimize(size)]
    fn scan_cases(
        &mut self,
        open: usize,
        close: usize,
        unsigned: bool,
    ) -> Result<Vec<CaseLabel>, String> {
        let mut labels = Vec::new();
        let mut seen_values = std::collections::HashSet::new();
        let mut saw_default = false;
        let mut depth = 0i32;
        let mut i = open + 1;
        while i < close {
            if *self.toks.tok(i) == Tok::LBrace {
                depth += 1;
                i += 1;
            } else if *self.toks.tok(i) == Tok::RBrace {
                depth -= 1;
                i += 1;
            } else if matches!(self.toks.tok(i), Tok::Ident(s) if s == "case" || s == "default") {
                if depth != 0 {
                    // A nested switch or block owns this label; its own statement parses it.
                    i += 1;
                    continue;
                }
                if labels.is_empty() && i != open + 1 {
                    return Err("statements are not allowed before the first case label".into());
                }
                let is_default = matches!(self.toks.tok(i), Tok::Ident(s) if s == "default");
                self.toks.pos = i + 1;
                let value = if is_default {
                    if saw_default {
                        return Err("duplicate 'default' label in switch".into());
                    }
                    saw_default = true;
                    None
                } else {
                    let value = self.expr()?;
                    if !value.ty.is_scalar() || value.ty.kind() != Kind::Int {
                        return Err("case label must be a constant integer expression".into());
                    }
                    let Some(constant) = self.b.const_int_typed(&value, unsigned) else {
                        return Err("case label must be a constant integer expression".into());
                    };
                    if !seen_values.insert(constant) {
                        return Err(format!("duplicate case label {constant} in switch"));
                    }
                    Some(constant)
                };
                self.toks.expect(&Tok::Colon)?;
                let body_start = self.toks.pos;
                labels.push(CaseLabel {
                    label_pos: i,
                    body_start,
                    value,
                });
                i = body_start;
            } else {
                i += 1;
            }
        }
        if labels.is_empty() && open + 1 < close {
            return Err("statements are not allowed before the first case label".into());
        }
        if let Some(last) = labels.last() {
            if last.body_start == close {
                return Err("a switch label must be followed by a statement".into());
            }
        }
        Ok(labels)
    }

    /// Groups the labels of a `switch` that cannot fall through: each body must end with a
    /// standalone trailing `break`, or (for the last body only) have no `break` at all.
    fn clean_switch_groups(&self, labels: &[CaseLabel], close: usize) -> Option<Vec<SwitchGroup>> {
        if labels.is_empty() {
            return None;
        }
        let tok = |i: usize| self.toks.tok(i);
        let mut groups = Vec::new();
        let mut saw_default = false;
        let mut idx = 0;
        while idx < labels.len() {
            let start = idx;
            // Consecutive labels with nothing between them share one body.
            while idx + 1 < labels.len() && labels[idx].body_start == labels[idx + 1].label_pos {
                idx += 1;
            }
            let body_start = labels[idx].body_start;
            let body_end = labels.get(idx + 1).map_or(close, |next| next.label_pos);
            let defaults = labels[start..=idx]
                .iter()
                .filter(|l| l.value.is_none())
                .count();
            if defaults > 1 || (defaults == 1 && idx > start) || (defaults == 1 && saw_default) {
                return None;
            }
            let is_default = defaults == 1;
            saw_default |= is_default;
            let mut breaks = 0usize;
            let mut last_break = None;
            for i in body_start..body_end {
                if matches!(tok(i), Tok::Ident(s) if s == "break") {
                    breaks += 1;
                    last_break = Some(i);
                }
            }
            let trailing = last_break.filter(|&b| {
                Some(b + 1) == body_end.checked_sub(1)
                    && *tok(b + 1) == Tok::Semi
                    && (b == body_start
                        || matches!(tok(b - 1), Tok::Semi | Tok::LBrace | Tok::RBrace))
            });
            let break_at = if let Some(b) = trailing {
                if breaks != 1 {
                    return None;
                }
                Some(b)
            } else if body_end == close && breaks == 0 {
                None
            } else {
                return None;
            };
            groups.push(SwitchGroup {
                labels: start..idx + 1,
                body_start,
                body_end,
                break_at,
                is_default,
            });
            idx += 1;
        }
        Some(groups)
    }

    /// Lowers a fallthrough-free `switch` as `if / else if / else`, with `default` last.
    #[optimize(size)]
    fn clean_switch(
        &mut self,
        labels: &[CaseLabel],
        scrutinee: &Val,
        groups: Vec<SwitchGroup>,
        close: usize,
    ) -> Result<(), String> {
        let mut default = None;
        let mut cases = Vec::new();
        for group in groups {
            if group.is_default {
                default = Some(group);
            } else {
                cases.push(group);
            }
        }
        if cases.is_empty() {
            return match default {
                Some(group) => self.switch_group_body(&group),
                None => Ok(()),
            };
        }
        let mut branches = Vec::with_capacity(cases.len());
        for (i, group) in cases.iter().enumerate() {
            if i > 0 {
                if let Some(parent) = branches.last_mut() {
                    self.b.begin_else(parent);
                }
            }
            let cond = self.switch_group_cond(labels, scrutinee, group)?;
            branches.push(self.b.begin_if(cond.lane(0)));
            self.switch_group_body(group)?;
        }
        if let Some(group) = &default {
            if let Some(parent) = branches.last_mut() {
                self.b.begin_else(parent);
            }
            self.switch_group_body(group)?;
        }
        for branch in branches.into_iter().rev() {
            self.b.end_if(branch);
        }
        self.toks.pos = close + 1;
        Ok(())
    }

    /// The OR of a case group's `scrutinee == value` tests.
    fn switch_group_cond(
        &mut self,
        labels: &[CaseLabel],
        scrutinee: &Val,
        group: &SwitchGroup,
    ) -> Result<Val, String> {
        let mut cond: Option<Val> = None;
        for label in labels.get(group.labels.clone()).unwrap_or(&[]) {
            let Some(value) = label.value else { continue };
            let k = self.b.const_i32(value as i32);
            let hit = self.b.compare(Cmp::Eq, scrutinee, &k)?;
            cond = Some(match cond {
                Some(previous) => self.b.or(&previous, &hit)?,
                None => hit,
            });
        }
        cond.ok_or_else(|| "switch case group has no case".to_string())
    }

    /// Compiles one case group's statements, skipping its trailing `break`.
    fn switch_group_body(&mut self, group: &SwitchGroup) -> Result<(), String> {
        let limit = group.break_at.unwrap_or(group.body_end);
        self.toks.pos = group.body_start;
        let r = self.compile_statements(limit);
        if r.is_ok() {
            self.toks.pos = group.body_end;
        }
        r
    }

    /// Emits one gated mask per case group, with fallthrough and `break` handled by flags.
    #[optimize(size)]
    fn switch_groups(
        &mut self,
        labels: &[CaseLabel],
        scrutinee: &Val,
        entered: u16,
        broken: u16,
        open: usize,
        close: usize,
    ) -> Result<(), String> {
        if labels.is_empty() {
            // No label can match, so the body never runs; parse it under a false mask.
            let never = self.b.const_bool(false).lane(0);
            let gate = self.b.begin_if(never);
            self.toks.pos = open + 1;
            let r = self.compile_statements(close);
            self.b.end_if(gate);
            return r;
        }
        let hits: Vec<Option<Val>> = labels
            .iter()
            .map(|label| match label.value {
                Some(value) => {
                    let k = self.b.const_i32(value as i32);
                    self.b.compare(Cmp::Eq, scrutinee, &k).map(Some)
                }
                None => Ok(None),
            })
            .collect::<Result<_, _>>()?;
        let mut any_case: Option<Val> = None;
        if labels.iter().any(|label| label.value.is_none()) {
            for hit in hits.iter().flatten() {
                any_case = Some(match any_case {
                    Some(previous) => self.b.or(&previous, hit)?,
                    None => hit.clone(),
                });
            }
        }
        let switch_mark = self.cleared.len();
        for (i, label) in labels.iter().enumerate() {
            let limit = labels.get(i + 1).map_or(close, |next| next.label_pos);
            let case_hit = match &hits[i] {
                Some(hit) => hit.clone(),
                None => match &any_case {
                    Some(any) => self.b.not(any)?,
                    None => self.b.const_bool(true),
                },
            };
            // `live` is false for lanes that broke, returned, or discarded in earlier groups.
            let mut live = self.b.flag_val(broken);
            for &flag in self.cleared.get(switch_mark..).unwrap_or(&[]) {
                if flag != broken {
                    let still = self.b.flag_val(flag);
                    live = self.b.and(&live, &still)?;
                }
            }
            let entered_val = self.b.flag_val(entered);
            let hit = self.b.or(&entered_val, &case_hit)?;
            let enter = self.b.and(&hit, &live)?;
            let place = self.b.place_of(&entered_val);
            self.b.store(&place, &enter)?;
            let cond = self.b.flag_val(entered).lane(0);
            let branch = self.b.begin_if(cond);
            self.toks.pos = label.body_start;
            let body = self.compile_statements(limit);
            self.b.end_if(branch);
            body?;
        }
        Ok(())
    }

    /// Compiles statements up to token `limit`, gating the rest after a `break` / `return`.
    fn compile_statements(&mut self, limit: usize) -> Result<(), String> {
        let mut gates = Vec::new();
        while self.toks.pos < limit {
            let mark = self.cleared.len();
            self.stmt()?;
            if self.cleared.len() > mark && self.toks.pos < limit {
                let live = self.live_mask(mark)?;
                gates.push(self.b.begin_if(live));
            }
        }
        for gate in gates.into_iter().rev() {
            self.b.end_if(gate);
        }
        Ok(())
    }

    /// Emits the loop test: the condition (true when absent), limited to lanes still looping.
    #[optimize(size)]
    fn begin_loop(
        &mut self,
        top: u32,
        cond: Option<Val>,
        looping: Option<u16>,
    ) -> Result<crate::shader::codegen::Loop, String> {
        let cond = match (cond, looping) {
            (Some(c), _) if c.ty != Ty::BOOL => {
                return Err(err_loop_condition(&c.ty));
            }
            (Some(c), Some(f)) => {
                let flag = self.b.flag_val(f);
                self.b.and(&c, &flag)?
            }
            (Some(c), None) => c,
            (None, Some(f)) => self.b.flag_val(f),
            (None, None) => self.b.const_bool(true),
        };
        Ok(self.b.begin_loop(top, Some(cond.lane(0))))
    }

    /// The `looping` flag, if the body can `break`, and whether it can `continue`.
    fn loop_flags(&mut self, body_at: usize) -> Result<(Option<u16>, bool), String> {
        let end = self.statement_end(body_at);
        let mut has_break = false;
        let mut has_continue = false;
        let mut has_return = false;
        for i in body_at..end {
            if let Tok::Ident(s) = self.toks.tok(i) {
                match s.as_bytes() {
                    b"break" => has_break = true,
                    b"continue" => has_continue = true,
                    b"return" => has_return = true,
                    _ => {}
                }
            }
        }
        let breaks = has_break || (!self.frames.is_empty() && has_return);
        Ok((breaks.then(|| self.b.new_flag(true)), has_continue))
    }

    /// The token index just past the statement starting at `at`.
    fn statement_end(&self, at: usize) -> usize {
        let mut depth = 0i32;
        let mut i = at;
        loop {
            match self.toks.tok(i) {
                Tok::Eof => return i,
                Tok::LBrace | Tok::LParen | Tok::LBracket => depth += 1,
                Tok::RParen | Tok::RBracket => depth -= 1,
                Tok::RBrace => {
                    depth -= 1;
                    if depth <= 0 {
                        return i + 1;
                    }
                }
                Tok::Semi if depth == 0 => return i + 1,
                _ => {}
            }
            i += 1;
        }
    }

    /// True if the tokens in `from..to` call nothing and write only variables of the innermost
    /// scope (a `for` header's declarations).
    fn writes_only_header_locals(&self, from: usize, to: usize) -> bool {
        (from..to).all(|i| match self.toks.tok(i) {
            Tok::Ident(name) => {
                let written = matches!(
                    self.toks.tok(i + 1),
                    Tok::Eq
                        | Tok::PlusEq
                        | Tok::MinusEq
                        | Tok::StarEq
                        | Tok::SlashEq
                        | Tok::PercentEq
                        | Tok::PlusPlus
                        | Tok::MinusMinus
                ) || (i > from
                    && matches!(self.toks.tok(i - 1), Tok::PlusPlus | Tok::MinusMinus));
                let called = *self.toks.tok(i + 1) == Tok::LParen;
                !called && (!written || self.b.declared_in_innermost_scope(name))
            }
            Tok::Dot | Tok::LBracket => false,
            _ => true,
        })
    }

    /// The index of the first `)` at nesting depth 0 from `from`.
    fn closing_paren(&self, from: usize) -> Result<usize, String> {
        let mut depth = 0;
        let mut i = from;
        loop {
            match self.toks.tok(i) {
                Tok::LParen => depth += 1,
                Tok::RParen if depth == 0 => return Ok(i),
                Tok::RParen => depth -= 1,
                Tok::Eof => return Err("unclosed '('".into()),
                _ => {}
            }
            i += 1;
        }
    }

    fn loop_exit(&mut self, is_break: bool) -> Result<(), String> {
        let word = if is_break { "break" } else { "continue" };
        self.advance();
        self.toks.expect(&Tok::Semi)?;
        let break_base = self.frames.last().map_or(0, |f| f.break_base);
        let top = self
            .break_stack
            .get(break_base..)
            .and_then(|s| s.last())
            .copied();
        if is_break && top == Some(BreakScope::Switch) {
            let broken = self
                .switch_frames
                .last()
                .map(|f| f.broken)
                .ok_or("'break' flag missing")?;
            self.b.set_flag(broken, false);
            self.cleared.push(broken);
            return Ok(());
        }
        let loop_base = self.frames.last().map_or(0, |f| f.loop_base);
        let flag = {
            let l = self.loops.get(loop_base..).and_then(|l| l.last());
            let l = l.ok_or_else(|| err_loop_exit_outside(word))?;
            if is_break {
                l.looping
            } else {
                l.iterating
            }
        };
        let flag = flag.ok_or_else(|| err_loop_flag_missing(word))?;
        self.b.set_flag(flag, false);
        self.cleared.push(flag);
        Ok(())
    }

    fn return_stmt(&mut self) -> Result<(), String> {
        self.advance();
        let value = if *self.toks.peek() == Tok::Semi {
            None
        } else {
            Some(self.expr()?)
        };
        self.toks.expect(&Tok::Semi)?;
        if self.frames.is_empty() {
            // `return` from main: write the stage outputs and stop this lane.
            if value.is_some() {
                return Err("main cannot return a value".into());
            }
            self.store_stage_outputs()?;
            let single_zero = matches!(
                self.color_out.as_slice(),
                [out] if !out.is_array && out.location == 0
            );
            let retires =
                self.stage == ShaderStage::Fragment && single_zero && self.frag_data.is_empty();
            if !retires {
                let flag = match self.main_live {
                    Some(f) => f,
                    None => {
                        let f = self.b.new_flag(true);
                        self.main_live = Some(f);
                        f
                    }
                };
                self.b.set_flag(flag, false);
                self.cleared.push(flag);
            }
            return Ok(());
        }
        let ret_ty = self
            .frames
            .last()
            .ok_or("missing call frame")?
            .ret_ty
            .clone();
        let ret_unsigned = self.frames.last().is_some_and(|f| f.ret_unsigned);
        let value = match (value, &ret_ty) {
            (Some(v), Some(ty)) => {
                let name = self.frames.last().map_or("", |f| f.name.as_str());
                if ty.kind() == Kind::Int && self.is_unsigned(&v) != ret_unsigned {
                    return Err(format!(
                        "returning from '{name}' mixes signed and unsigned integer types"
                    ));
                }
                Some(
                    self.b
                        .coerce(&v, ty)
                        .map_err(|e| format!("returning from '{name}': {e}"))?,
                )
            }
            (None, None) => None,
            (Some(_), None) => {
                let name = self.frames.last().map_or("", |f| f.name.as_str());
                return Err(err_void_return_value(name));
            }
            (None, Some(ty)) => {
                let name = self.frames.last().map_or("", |f| f.name.as_str());
                return Err(err_missing_return(name, ty));
            }
        };
        let Some(running) = self.frames.last().and_then(|f| f.running) else {
            // The single closing `return`: its value is the call's result, with no copy.
            if let Some(frame) = self.frames.last_mut() {
                frame.result = value;
            }
            return Ok(());
        };
        if let (Some(v), Some(slot)) = (value, self.frames.last().and_then(|f| f.slot.as_ref())) {
            let place = self.b.place_of(slot);
            self.b.store(&place, &v)?;
        }
        self.b.set_flag(running, false);
        self.cleared.push(running);
        let loop_base = self.frames.last().map_or(0, |f| f.loop_base);
        for l in self.loops.get(loop_base..).unwrap_or(&[]) {
            if let Some(f) = l.looping {
                self.b.set_flag(f, false);
                self.cleared.push(f);
            }
        }
        Ok(())
    }
}
