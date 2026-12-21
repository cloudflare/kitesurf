// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The completion value of a script. Only its last statement with a value is returned, and one
//! pass cannot know which that is, so loops drop the stores that turn out to be unused.

use crate::compiler::bytecode::{Opcode, decode_op};
use crate::error::Span;

use super::expr::Ev;
use super::lexer::{Kw, P, Tk};
use super::{R, SinglePass};

/// An instruction in a loop that exists only to store the completion value. `escapes` is the
/// outermost loop or switch that a later `break` or `continue` carried the value out to.
struct Store {
    at: usize,
    escapes: usize,
}

/// `stores` may still be returned and `unused` cannot. `list` is the first store made by the
/// current statement list, whose statements all run unless one of them jumps out.
#[derive(Default)]
pub(super) struct Completion {
    pub reg: u8,
    stores: Vec<Store>,
    list: usize,
    unused: Vec<usize>,
}

impl SinglePass<'_> {
    /// Clears the value before a statement that branches or loops. When its body stores none,
    /// such a statement returns `undefined` and not the previous statement's value.
    pub(super) fn reset_completion(&mut self) {
        let resets = matches!(
            self.cur.kind,
            Tk::Keyword(Kw::If | Kw::While | Kw::Do | Kw::For | Kw::Switch)
        );
        if !resets || !self.is_root_frame() {
            return;
        }
        self.replace_completion();
        let at = self.ctx().code.len();
        self.emit_undefined(self.completion.reg, Span::default());
        self.note_store(at);
    }

    pub(super) fn parse_expr_statement(&mut self) -> R<()> {
        if !self.is_root_frame() {
            return self.parse_expr_to(None);
        }
        self.replace_completion();
        let reg = self.completion.reg;
        let mark = self.temp_mark();
        let prev_dst = self.pending_dst.replace(reg);
        let prev_fresh = self.fresh_dst.replace(reg);
        let value = self.parse_sequence()?;
        self.pending_dst = prev_dst;
        self.fresh_dst = prev_fresh;
        // Any other value, such as a property, has to be read into some register even when
        // nothing uses it, because the read can run a getter or throw.
        let copied = matches!(
            value,
            Ev::Const(_)
                | Ev::This
                | Ev::Local { .. }
                | Ev::LocalValue(_)
                | Ev::Temp(_)
                | Ev::PostUpdate { .. }
        );
        let at = self.ctx().code.len();
        self.load_to(value, reg, Span::default())?;
        if copied && self.ctx().code.len() > at {
            self.note_store(at);
        }
        self.free_temps(mark);
        Ok(())
    }

    pub(super) fn parse_sequence(&mut self) -> R<Ev> {
        loop {
            let value = self.parse_assignment()?;
            if !self.at_p(P::Comma) {
                return Ok(value);
            }
            let span = self.cur_span();
            self.bump()?;
            self.finish(value, None, span)?;
        }
    }

    /// Starts statements that may run without the ones before them, and returns the list to
    /// restore afterwards. Their stores cannot make an earlier one unused.
    pub(super) fn open_completion_list(&mut self) -> usize {
        let start = self.completion.stores.len();
        std::mem::replace(&mut self.completion.list, start)
    }

    pub(super) fn close_completion_list(&mut self, outer: usize) {
        self.completion.list = outer;
    }

    /// Keeps the stores that a jump to the loop or switch at `target` carries out. Later stores
    /// never escape further than earlier ones, so the scan can stop early.
    pub(super) fn escape_completion(&mut self, target: usize) {
        if !self.is_root_frame() {
            return;
        }
        for store in self.completion.stores.iter_mut().rev() {
            if store.escapes <= target {
                break;
            }
            store.escapes = target;
        }
    }

    // Every path from an earlier store of this list reaches the coming one, except a path that
    // already jumped to an enclosing loop or switch.
    fn replace_completion(&mut self) {
        let enclosing = self.ctx().break_stack.len();
        let Completion {
            stores,
            list,
            unused,
            ..
        } = &mut self.completion;
        while stores.len() > *list
            && let Some(store) = stores.pop_if(|store| store.escapes >= enclosing)
        {
            unused.push(store.at);
        }
    }

    // Code outside loops runs once per script, so an unused store there costs less than
    // keeping track of it.
    fn note_store(&mut self, at: usize) {
        if !self.ctx().break_stack.is_empty() {
            let escapes = usize::MAX;
            self.completion.stores.push(Store { at, escapes });
        }
    }

    /// Returns the positions of the stores that no path can return, in order, once the code
    /// around them no longer needs them.
    pub(super) fn take_unused_stores(&mut self) -> Vec<usize> {
        let mut unused = std::mem::take(&mut self.completion.unused);
        unused.sort_unstable();
        let code = &mut self.ctx_mut().code;
        for &at in &unused {
            // A postfix update converts the old value into the store and steps from there;
            // without the store it has to convert the variable itself.
            if decode_op(code[at]) == Opcode::UpdateNumeric {
                code[at + 1] = (code[at + 1] & !0x00FF_0000) | (code[at] & 0x00FF_0000);
            }
        }
        unused
    }
}
