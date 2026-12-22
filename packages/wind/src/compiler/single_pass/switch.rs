// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `switch` with each test emitted right before its clause, since clauses are parsed once.
//! A failed test jumps to the next test, and a clause that falls through jumps past it.

use crate::compiler::case_table::MIN_TABLE_CASES;
use crate::error::Span;
use crate::value::Value;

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
    /// Whether literal cases wait for each other, and the ones that wait. One instruction tests
    /// them all behind their clauses, because only there every one of them is known.
    gathers: bool,
    waiting: Vec<(Value, usize)>,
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
            gathers: self.has_many_literal_cases(),
            waiting: Vec::new(),
        };
        if switch.gathers {
            self.start_with_tests(&mut switch);
        }
        while !self.eat_p(P::RBrace)? {
            match self.cur.kind {
                Tk::Keyword(Kw::Case) => self.parse_case(&mut switch)?,
                Tk::Keyword(Kw::Default) => self.parse_default(&mut switch)?,
                _ => return Err(()),
            }
            switch.falls_through = self.parse_clause_body()?;
        }
        self.ctx_mut().break_stack.pop();
        self.finish_switch(&switch, end);
        Ok(())
    }

    /// Reads ahead until enough literal cases follow each other to look them up in a table. A
    /// regular expression can end the search early, which only costs the table.
    fn has_many_literal_cases(&mut self) -> bool {
        let start = self.checkpoint();
        let found = self.find_literal_cases();
        self.restore(start);
        found.unwrap_or(false)
    }

    fn find_literal_cases(&mut self) -> R<bool> {
        let (mut depth, mut count) = (0u32, 0);
        while count < MIN_TABLE_CASES {
            match self.bump()?.kind {
                Tk::Eof => return Ok(false),
                Tk::Punct(P::LBrace | P::LParen | P::LBracket) => depth += 1,
                Tk::Punct(P::RBrace | P::RParen | P::RBracket) if depth == 0 => return Ok(false),
                Tk::Punct(P::RBrace | P::RParen | P::RBracket) => depth -= 1,
                Tk::Keyword(Kw::Case) if depth == 0 => {
                    count = if self.at_literal_case()? {
                        count + 1
                    } else {
                        0
                    };
                }
                _ => {}
            }
        }
        Ok(true)
    }

    fn at_literal_case(&mut self) -> R<bool> {
        let literal = matches!(
            self.cur.kind,
            Tk::Number(_) | Tk::Str | Tk::Keyword(Kw::True | Kw::False | Kw::Null)
        );
        Ok(literal && matches!(self.peek()?.kind, Tk::Punct(P::Colon)))
    }

    fn start_with_tests(&mut self, switch: &mut Switch) {
        let tests = self.new_label();
        self.emit_jmp_label(tests, switch.span);
        switch.miss = Some(tests);
    }

    fn parse_case(&mut self, switch: &mut Switch) -> R<()> {
        self.bump()?;
        switch.default_is_last = false;
        if !switch.gathers || !self.at_literal_case()? {
            return self.parse_case_test(switch);
        }
        let test = self.parse_sequence()?;
        let constant = self.strict_constant(&test).ok_or(())?;
        let body = self.new_label();
        self.bind_label(body);
        switch.waiting.push((constant, body));
        Ok(())
    }

    fn parse_case_test(&mut self, switch: &mut Switch) -> R<()> {
        let body = self.new_label();
        if let Some(miss) = switch.miss {
            if switch.falls_through {
                self.emit_jmp_label(body, switch.span);
            }
            self.bind_label(miss);
        }
        // The cases that wait stand above this one, whose test may run code only after theirs
        // have all failed.
        if !switch.waiting.is_empty() {
            let next = self.new_label();
            self.test_waiting(switch, next);
            self.bind_label(next);
            switch.waiting.clear();
        }
        let miss = self.new_label();
        let mark = self.temp_mark();
        let test = self.parse_sequence()?;
        let subject = Ev::Temp(switch.subject);
        self.emit_fused_compare(subject, Op::StrictEq, test, miss, switch.span)?;
        self.free_temps(mark);
        self.bind_label(body);
        switch.miss = Some(miss);
        Ok(())
    }

    /// Tests the cases that wait. A value that is none of them goes on at `miss`, or behind the
    /// tests if this returns true.
    fn test_waiting(&mut self, switch: &Switch, miss: usize) -> bool {
        let strings = &mut self.heap.strings;
        self.funcs[self.cur_func].emit_constant_cases(
            strings,
            switch.subject,
            &switch.waiting,
            miss,
            switch.span,
        )
    }

    fn parse_default(&mut self, switch: &mut Switch) -> R<()> {
        self.bump()?;
        if switch.default.is_some() {
            return Err(());
        }
        if switch.miss.is_none() {
            self.start_with_tests(switch);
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
        let Some(miss) = switch.miss else {
            self.bind_label(end);
            return;
        };
        let otherwise = switch.default.unwrap_or(end);
        if switch.waiting.is_empty() && switch.default_is_last {
            let labels = &mut self.ctx_mut().labels;
            labels[miss] = labels[otherwise];
        } else {
            let tests_follow = !switch.waiting.is_empty() || switch.default.is_some();
            if switch.falls_through && tests_follow {
                self.emit_jmp_label(end, switch.span);
            }
            self.bind_label(miss);
            if self.test_waiting(switch, otherwise) && otherwise != end {
                self.emit_jmp_label(otherwise, switch.span);
            }
        }
        self.bind_label(end);
    }
}
