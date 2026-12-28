// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Writes single Wasm instructions.
use super::*;

impl B<'_, '_> {
    // ------------------------------------------------------------ bytes
    pub(super) fn e(&mut self, bytes: &[u8]) {
        self.blocks[self.cur].code.extend_from_slice(bytes);
    }
    pub(super) fn op1(&mut self, op: u8, n: u32) {
        let c = &mut self.blocks[self.cur].code;
        c.push(op);
        uleb(c, u64::from(n));
    }
    pub(super) fn get(&mut self, l: u32) {
        self.op1(0x20, l);
    }
    pub(super) fn set(&mut self, l: u32) {
        self.op1(0x21, l);
    }
    pub(super) fn tee(&mut self, l: u32) {
        self.op1(0x22, l);
    }
    pub(super) fn i32c(&mut self, v: i32) {
        let c = &mut self.blocks[self.cur].code;
        c.push(0x41);
        sleb(c, i64::from(v));
    }
    pub(super) fn i64c(&mut self, v: u64) {
        let c = &mut self.blocks[self.cur].code;
        c.push(0x42);
        sleb(c, v as i64);
    }
    pub(super) fn mem(&mut self, op: u8, align: u8, off: u32) {
        let c = &mut self.blocks[self.cur].code;
        c.extend([op, align]);
        uleb(c, u64::from(off));
    }
    pub(super) fn load32(&mut self, off: u32) {
        self.mem(0x28, 2, off);
    }
    pub(super) fn load64(&mut self, off: u32) {
        self.mem(0x29, 3, off);
    }
    pub(super) fn load8(&mut self, off: u32) {
        self.mem(0x2D, 0, off);
    }
    pub(super) fn store32(&mut self, off: u32) {
        self.mem(0x36, 2, off);
    }
    pub(super) fn store64(&mut self, off: u32) {
        self.mem(0x37, 3, off);
    }
    pub(super) fn abs32(&mut self, addr: u32) {
        self.i32c(0);
        self.load32(addr);
    }
    pub(super) fn call(&mut self, helper_name: &str) {
        *self.made.entry(helper_name.to_owned()).or_default() += 1;
        self.op1(0x10, helper(helper_name));
    }
    pub(super) fn local(&mut self, t: u8) -> u32 {
        self.locals.push(t);
        self.nparams + self.locals.len() as u32 - 1
    }
    pub(super) fn if_(&mut self, t: u8) {
        self.e(&[0x04, t]);
        self.nest += 1;
    }
    pub(super) fn else_(&mut self) {
        self.e(&[0x05]);
    }
    pub(super) fn end(&mut self) {
        self.e(&[0x0B]);
        self.nest -= 1;
    }
    /// Tells the optimizer that the condition on the stack holds.
    pub(super) fn assume(&mut self) {
        self.e(&[crate::opt::ASSUME]);
    }
    /// Lets the optimizer answer question `question` about the value of a local when it saw the
    /// answer before: opens an `if` for the case that it did not, for which `noted` closes.
    pub(super) fn unless_noted(&mut self, question: u32, about: u32, out: u32) {
        self.get(about);
        self.op1(crate::opt::KNOWN, question);
        self.if_(VOID);
        self.get(about);
        self.op1(crate::opt::RECALL, question);
        self.set(out);
        self.else_();
    }
    pub(super) fn noted(&mut self, question: u32, about: u32, out: u32) {
        self.end();
        self.get(about);
        self.get(out);
        self.op1(crate::opt::NOTE, question);
    }
    /// Tells the optimizer that this way knows less than others that it meets.
    pub(super) fn spoiled(&mut self) {
        self.e(&[crate::opt::SPOILED]);
    }
    /// Leaves for a stub when the condition on the stack holds.
    pub(super) fn leave_if(&mut self, stub: u32) {
        let nest = self.nest;
        let b = &mut self.blocks[self.cur];
        b.code.push(0x0D);
        b.far.push((b.code.len(), stub, nest));
    }
    pub(super) fn leave(&mut self, stub: u32) {
        let nest = self.nest;
        let b = &mut self.blocks[self.cur];
        b.code.push(0x0C);
        b.far.push((b.code.len(), stub, nest));
    }
}
