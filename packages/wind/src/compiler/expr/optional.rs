// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Optional chains: `a?.b.c`, `f?.(...args)`, and calls through a parenthesized chain.

use super::ops::unwrap_paren;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;

/// With fewer temporaries in use than this, a call in a chain gets its own window, which starts
/// where its result belongs. The first calls of a very long chain share one and copy instead.
const OWN_WINDOWS: u16 = 16;

impl Compiler<'_> {
    pub(crate) fn chain_needs_optional(&self, expr: ExprId) -> bool {
        let mut id = expr;
        loop {
            match &self.arena.expr(id).kind {
                ExprKind::Member {
                    object, optional, ..
                } => {
                    if *optional {
                        return true;
                    }
                    id = *object;
                }
                ExprKind::Call {
                    callee, optional, ..
                } => {
                    if *optional || self.is_parenthesized_member(*callee) {
                        return true;
                    }
                    id = *callee;
                }
                _ => return false,
            }
        }
    }

    /// The parser keeps parentheses around a callee only when an optional chain ends in them.
    pub(crate) fn is_parenthesized_member(&self, callee: ExprId) -> bool {
        let inner = unwrap_paren(self.arena, callee);
        inner != callee && matches!(self.arena.expr(inner).kind, ExprKind::Member { .. })
    }

    pub(crate) fn emit_optional_chain(&mut self, expr: ExprId, dst: u8) -> Result<(), JsError> {
        let fail = self.new_label();
        let done = self.new_label();
        self.emit_chain_node(expr, dst, None, fail)?;
        self.emit_jmp_label(done, self.arena.expr(expr).span);
        self.bind_label(fail);
        let span = self.arena.expr(expr).span;
        self.emit_undefined(dst, span);
        self.bind_label(done);
        Ok(())
    }

    /// Emits one link of a chain. A nullish `?.` base jumps to `fail`. `pair` is the start of the
    /// caller's function and receiver registers. A call here reuses them if no register follows,
    /// because the caller fills them only afterwards.
    pub(crate) fn emit_chain_node(
        &mut self,
        expr: ExprId,
        dst: u8,
        pair: Option<u8>,
        fail: usize,
    ) -> Result<(), JsError> {
        let _guard = crate::nesting::guard()?;
        let node = self.arena.expr(expr);
        let span = node.span;
        match node.kind {
            ExprKind::Member {
                object,
                property,
                optional,
            } if !matches!(self.arena.expr(object).kind, ExprKind::Super) => {
                self.emit_chain_node(object, dst, pair, fail)?;
                if optional {
                    self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, dst, fail, span);
                }
                self.emit_member_on_reg(dst, dst, property, span)
            }
            ExprKind::Call {
                callee,
                args,
                optional,
            } if !matches!(self.arena.expr(callee).kind, ExprKind::Super) => {
                let arg_ids = self.arena.expr_items(args);
                let mark = self.temp_mark();
                let next = self.ctx().locals_next + mark;
                let base = match pair {
                    _ if u16::from(dst) + 1 == next && mark < OWN_WINDOWS => {
                        self.alloc_temp(span)?;
                        dst
                    }
                    Some(base) if u16::from(base) + 2 == next => base,
                    _ => self.alloc_temps(2, span)?,
                };
                self.emit_chain_call(callee, arg_ids, optional, base, fail, span)?;
                self.emit_mov(dst, base, span);
                self.free_temps(mark);
                Ok(())
            }
            _ => self.compile_expr_to(expr, dst),
        }
    }

    /// Calls with the function and receiver in `base` and `base + 1`, the last live temporaries.
    /// The result replaces the function.
    fn emit_chain_call(
        &mut self,
        callee: ExprId,
        arg_ids: &[ExprId],
        optional: bool,
        base: u8,
        fail: usize,
        span: Span,
    ) -> Result<(), JsError> {
        let (locals, wide) = (self.ctx().locals_next, self.ctx().wide_locals_next);
        self.emit_chain_callee(callee, base, fail, span)?;
        self.restore_locals(locals, wide);
        if optional {
            self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, base, fail, span);
        }
        let has_spread = arg_ids
            .iter()
            .any(|&id| matches!(self.arena.expr(id).kind, ExprKind::Spread { .. }));
        let argc = u8::try_from(arg_ids.len())
            .ok()
            .filter(|&argc| !has_spread && self.temps_fit(u16::from(argc)));
        let mark = self.temp_mark();
        if let Some(argc) = argc {
            self.fill_window(base + 2, arg_ids, span)?;
            self.emit_abc(Opcode::Call, base, argc, 0, span);
        } else {
            let first = self.alloc_temp(span)?;
            debug_assert_eq!(first, base + 2);
            self.emit_argument_array(first, arg_ids, span)?;
            let payload = u32::from(first) | (1u32 << 8) | (1u32 << 16);
            self.emit_ext(ExtOp::CallSpread, base as u16, payload, span);
        }
        self.free_temps(mark);
        Ok(())
    }

    /// Puts the function into `base` and its receiver into `base + 1`.
    fn emit_chain_callee(
        &mut self,
        callee: ExprId,
        base: u8,
        fail: usize,
        span: Span,
    ) -> Result<(), JsError> {
        if self.is_parenthesized_member(callee) {
            return self.emit_parenthesized_callee(callee, base, span);
        }
        let ExprKind::Member {
            object,
            property,
            optional,
        } = self.arena.expr(callee).kind
        else {
            return self.emit_chain_plain_callee(callee, base, fail, span);
        };
        if matches!(self.arena.expr(object).kind, ExprKind::Super) {
            return self.emit_super_callee(base, property, span);
        }
        self.emit_chain_node(object, base + 1, Some(base), fail)?;
        if optional {
            self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, base + 1, fail, span);
        }
        self.emit_member_on_reg(base, base + 1, property, span)
    }

    /// `(a?.b)(x)`: the parentheses end the chain, so a nullish `a` makes the function undefined
    /// instead of skipping the call, while `b` still receives `a` as `this`.
    pub(crate) fn emit_parenthesized_callee(
        &mut self,
        callee: ExprId,
        base: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let inner = unwrap_paren(self.arena, callee);
        let fail = self.new_label();
        let done = self.new_label();
        self.emit_chain_callee(inner, base, fail, span)?;
        self.emit_jmp_label(done, span);
        self.bind_label(fail);
        self.emit_undefined(base, span);
        self.bind_label(done);
        Ok(())
    }

    fn emit_chain_plain_callee(
        &mut self,
        callee: ExprId,
        base: u8,
        fail: usize,
        span: Span,
    ) -> Result<(), JsError> {
        let inner = unwrap_paren(self.arena, callee);
        if self.is_dynamic_name(inner)? {
            return self.emit_callee(inner, base, span);
        }
        self.emit_chain_node(callee, base, Some(base), fail)?;
        self.emit_undefined(base + 1, span);
        Ok(())
    }

    pub(super) fn emit_member_on_reg(
        &mut self,
        dst: u8,
        obj: u8,
        property: MemberProp,
        span: Span,
    ) -> Result<(), JsError> {
        match property {
            MemberProp::Ident(atom) => {
                if let Some(slot) = self.ic_slot(atom) {
                    self.emit_abc(Opcode::GetPropIc, dst, obj, slot, span);
                    return Ok(());
                }
                let mark = self.temp_mark();
                let key = self.alloc_temp(span)?;
                self.emit_atom_key_const(atom, key, span)?;
                self.emit_abc(Opcode::GetElem, dst, obj, key, span);
                self.free_temps(mark);
                Ok(())
            }
            MemberProp::Private(atom) => self.emit_private_get(dst, obj, atom, span),
            MemberProp::Expr(key_expr) => {
                let mark = self.temp_mark();
                let key = self.alloc_temp(span)?;
                self.compile_expr_to(key_expr, key)?;
                self.emit_abc(Opcode::GetElem, dst, obj, key, span);
                self.free_temps(mark);
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::eval_fresh;

    fn check(setup: &str, cases: &[(&str, &str)]) {
        for (source, expected) in cases {
            let program =
                format!("{setup};var out;try{{out=String({source})}}catch(e){{out=e.name}}out");
            assert_eq!(eval_fresh(&program).expect(source), *expected, "{source}");
        }
    }

    const OBJECT: &str = "var z=null,n=0,o={m(a,b){return (this===o?'o':typeof this)+a+b},\
        f(){return o},n:{m(){return this===o.n}},F:function(v){this.v=v},c(){return arguments.length+','+(this===o)}};\
        var big=Array(300).fill(1)";

    #[test]
    fn parentheses_keep_the_receiver_of_a_method_call() {
        check(
            OBJECT,
            &[
                ("(o.m)(1,2)", "o12"),
                ("(o['m'])(1,2)", "o12"),
                ("((o.m))(1,2)", "o12"),
                ("(o.n.m)()", "true"),
                ("(o.m)(...[1,2])", "o12"),
                ("(o.m)`t`", "otundefined"),
                ("((o.f)().m)(1,2)", "o12"),
                ("(0,o.m)(1,2)", "object12"),
                ("(o.m||0)(1,2)", "object12"),
                ("new (o.F)(3).v", "3"),
            ],
        );
    }

    #[test]
    fn parentheses_end_an_optional_chain() {
        check(
            OBJECT,
            &[
                ("(o?.m)(1,2)", "o12"),
                ("(o?.f().m)(1,2)", "o12"),
                ("((o?.n).m)()", "true"),
                ("(o?.m)(...[1,2])", "o12"),
                ("(o?.m)`t`", "otundefined"),
                ("(o?.f)(1)?.x", "undefined"),
                ("(z?.m)(n++)", "TypeError"),
                ("(z?.m)(1)?.x", "TypeError"),
                ("(z?.m)?.(1)", "undefined"),
                ("(z?.a).b", "TypeError"),
                ("(z?.a).b?.c", "TypeError"),
                ("(z?.a.b)?.c", "undefined"),
                ("(z?.a)[0]?.b", "TypeError"),
            ],
        );
    }

    #[test]
    fn optional_calls_expand_spread_and_long_argument_lists() {
        let long = format!("o?.c({})", vec!["1"; 300].join(","));
        check(
            OBJECT,
            &[
                ("o?.m(...[1,2])", "o12"),
                ("o.m?.(...[1],2)", "o12"),
                ("o.c?.(...big,...big)", "600,true"),
                (&long, "300,true"),
                ("[z?.(...[n++]),n]", ",0"),
                ("[3,1,2]?.slice(...[1])?.map(...[x=>x+1]).join('-')", "2-3"),
                ("o?.c(...o?.c(...[1]).split(','))", "2,true"),
                (
                    "new (class C{#p(...a){return a.length}t(){return this?.#p(...[1,2,3])}})().t()",
                    "3",
                ),
                ("Function('o','with(o){return c?.(...[1,2])}')(o)", "2,true"),
            ],
        );
    }

    #[test]
    fn long_call_chains_reuse_their_registers() {
        let repeat = |start: &str, link: &str| format!("{start}{}===o", link.repeat(150));
        let setup = format!(
            "{OBJECT};o.n.up=function(){{return this===o.n?o:null}};function k(){{return k}}k.o=o"
        );
        check(
            &setup,
            &[
                (&repeat("o?.f()", ".f()"), "true"),
                (&repeat("o", "?.f()"), "true"),
                (&repeat("o?.f()", ".n.up().f(1,...[2])"), "true"),
                (&format!("k{}.o===o", "?.()()".repeat(150)), "true"),
                ("(o?.f().f().m)`t`", "otundefined"),
                ("(o?.f().f().m)(1,o?.f().c(1,2))", "o12,true"),
                ("(x=>{try{x=x?.n.m(x=3).y.z}catch{}return x})(o)", "3"),
                ("(x=>x=x?.n[x===o?'m':'q'])(o)===o.n.m", "true"),
                ("(x=>{try{x=x?.none.y}catch{}return x===o})(o)", "true"),
            ],
        );
    }

    #[test]
    fn optional_super_calls_use_the_parent_method_and_this() {
        check(
            "class A{m(a){return 'A'+this.id+(a||'')}get o(){return {k:7}}}\
             class B extends A{constructor(){super();this.id=1}m(){return 'B'}only(){return 'bad'}\
             a(){return super.m?.(2)}b(){return super.only?.()}c(){return super.o?.k}\
             d(){return super['m']?.(3)}e(){return super.m?.(...[4])}f(){return (super.m)(5)}\
             g(){return super.none?.x.y}h(){return super.m(6)?.length}i(){return super.m?.call(this,7)}\
             j(){return (()=>super.m?.(8))()}static s(){return super.none?.()}}var b=new B",
            &[
                ("b.a()", "A12"),
                ("b.b()", "undefined"),
                ("b.c()", "7"),
                ("b.d()", "A13"),
                ("b.e()", "A14"),
                ("b.f()", "A15"),
                ("b.g()", "undefined"),
                ("b.h()", "3"),
                ("b.i()", "A17"),
                ("b.j()", "A18"),
                ("B.s()", "undefined"),
            ],
        );
    }
}
