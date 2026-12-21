// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `switch` with each test emitted right before its clause, since clauses are parsed once.
//! A failed test jumps to the next test, and a clause that falls through jumps past it.

use crate::error::Span;

use super::expr::Ev;
use super::lexer::{Kw, P, Tk};
use super::ops::Op;
use super::{R, SinglePass};

/// Progress through the clauses. `miss` is where a value that has matched no test continues,
/// and it stays unbound until the next test or the end.
struct Switch {
    subject: u8,
    span: Span,
    miss: Option<usize>,
    default: Option<usize>,
    default_is_last: bool,
    falls_through: bool,
}

impl SinglePass<'_> {
    pub(super) fn parse_switch(&mut self) -> R<()> {
        let span = self.expect_kw(Kw::Switch)?;
        let subject = self.alloc_hidden_local()?;
        self.expect_p(P::LParen)?;
        let prev_fresh = self.fresh_dst.replace(subject);
        self.parse_expr_to(Some(subject))?;
        self.fresh_dst = prev_fresh;
        self.expect_p(P::RParen)?;
        self.expect_p(P::LBrace)?;
        let end = self.new_label();
        self.ctx_mut().break_stack.push((None, end, usize::MAX));
        let mut switch = Switch {
            subject,
            span,
            miss: None,
            default: None,
            default_is_last: false,
            falls_through: false,
        };
        while !self.eat_p(P::RBrace)? {
            match self.cur.kind {
                Tk::Keyword(Kw::Case) => self.parse_case_test(&mut switch)?,
                Tk::Keyword(Kw::Default) => self.parse_default(&mut switch)?,
                _ => return Err(()),
            }
            switch.falls_through = self.parse_clause_body()?;
        }
        self.ctx_mut().break_stack.pop();
        self.finish_switch(&switch, end);
        Ok(())
    }

    fn parse_case_test(&mut self, switch: &mut Switch) -> R<()> {
        self.bump()?;
        let body = self.new_label();
        if let Some(miss) = switch.miss {
            if switch.falls_through {
                self.emit_jmp_label(body, switch.span);
            }
            self.bind_label(miss);
        }
        let miss = self.new_label();
        let mark = self.temp_mark();
        let test = self.parse_sequence()?;
        let subject = Ev::Temp(switch.subject);
        self.emit_fused_compare(subject, Op::StrictEq, test, miss, switch.span)?;
        self.free_temps(mark);
        self.bind_label(body);
        switch.miss = Some(miss);
        switch.default_is_last = false;
        Ok(())
    }

    fn parse_default(&mut self, switch: &mut Switch) -> R<()> {
        self.bump()?;
        if switch.default.is_some() {
            return Err(());
        }
        if switch.miss.is_none() {
            let miss = self.new_label();
            self.emit_jmp_label(miss, switch.span);
            switch.miss = Some(miss);
        }
        let body = self.new_label();
        self.bind_label(body);
        switch.default = Some(body);
        switch.default_is_last = true;
        Ok(())
    }

    /// Parses the statements of one clause and returns whether control can reach their end.
    /// Other clauses can read its declarations too early, so only the AST compiler takes them.
    fn parse_clause_body(&mut self) -> R<bool> {
        self.expect_p(P::Colon)?;
        let start_reg = self.ctx().locals_next as u8;
        self.enter_scope(start_reg);
        let outer = self.open_completion_list();
        let mut falls_through = true;
        loop {
            let jumps = match self.cur.kind {
                Tk::Punct(P::RBrace) | Tk::Keyword(Kw::Case | Kw::Default) => break,
                Tk::Keyword(Kw::Let | Kw::Const | Kw::Class) => return Err(()),
                Tk::Keyword(Kw::Break | Kw::Continue) => true,
                _ => false,
            };
            falls_through = !self.parse_list_statement()? && !jumps;
        }
        self.close_completion_list(outer);
        self.exit_scope();
        Ok(falls_through)
    }

    fn finish_switch(&mut self, switch: &Switch, end: usize) {
        match (switch.miss, switch.default) {
            (Some(miss), Some(default)) if switch.default_is_last => {
                let labels = &mut self.ctx_mut().labels;
                labels[miss] = labels[default];
            }
            (Some(miss), Some(default)) => {
                if switch.falls_through {
                    self.emit_jmp_label(end, switch.span);
                }
                self.bind_label(miss);
                self.emit_jmp_label(default, switch.span);
            }
            (Some(miss), None) => {
                self.bind_label(miss);
            }
            (None, _) => {}
        }
        self.bind_label(end);
    }
}
