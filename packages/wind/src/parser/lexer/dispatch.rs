// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Single-byte punctuator table, extended operator helpers, and fused property scanners.
//! Keeping non-primary byte cases here avoids jump-table splits in `next_token_into`.

use super::{ident, Lexer, Punct, Token, TokenKind};
use crate::error::Span;
use crate::parser::PError as JsError;

const fn simple_punct_lut() -> [Option<Punct>; 256] {
    let mut table = [None; 256];
    table[b'{' as usize] = Some(Punct::LBrace);
    table[b'}' as usize] = Some(Punct::RBrace);
    table[b'(' as usize] = Some(Punct::LParen);
    table[b')' as usize] = Some(Punct::RParen);
    table[b'[' as usize] = Some(Punct::LBracket);
    table[b']' as usize] = Some(Punct::RBracket);
    table[b';' as usize] = Some(Punct::Semicolon);
    table[b',' as usize] = Some(Punct::Comma);
    table[b':' as usize] = Some(Punct::Colon);
    table[b'~' as usize] = Some(Punct::Tilde);
    table
}

pub(super) static SIMPLE_PUNCT: [Option<Punct>; 256] = simple_punct_lut();

pub(super) enum OtherOutcome {
    Token(TokenKind, usize),
    Trivia,
    Written,
}

#[inline(always)]
fn try_emit_after_prop(bytes: &[u8], pos: usize, lexer_pos: &mut u32, out: &mut Token) -> bool {
    let Some(&next) = bytes.get(pos) else {
        return false;
    };
    let punct = if let Some(p) = SIMPLE_PUNCT[next as usize] {
        p
    } else if next == b'=' && !matches!(bytes.get(pos + 1), Some(b'=' | b'>')) {
        Punct::Assign
    } else {
        return false;
    };
    let end = (pos + 1) as u32;
    *lexer_pos = end;
    *out = Token {
        span: Span::new(pos as u32, end),
        kind: punct,
        line_terminator_before: false,
    };
    true
}

#[inline(always)]
pub(super) fn lex_punct_ext_fast(bytes: &[u8], start: usize, b: u8) -> Option<(Punct, usize)> {
    let next = bytes.get(start + 1).copied();
    match b {
        b'!' => Some(match next {
            Some(b'=') if bytes.get(start + 2) == Some(&b'=') => (Punct::NeqEq, 3),
            Some(b'=') => (Punct::Neq, 2),
            _ => (Punct::Not, 1),
        }),
        b'+' => Some(match next {
            Some(b'+') => (Punct::PlusPlus, 2),
            Some(b'=') => (Punct::PlusAssign, 2),
            _ => (Punct::Plus, 1),
        }),
        b'&' => match next {
            Some(b'&') if bytes.get(start + 2) != Some(&b'=') => Some((Punct::AndAnd, 2)),
            Some(b'&' | b'=') => None,
            _ => Some((Punct::BitAnd, 1)),
        },
        b'|' => match next {
            Some(b'|') if bytes.get(start + 2) != Some(&b'=') => Some((Punct::OrOr, 2)),
            Some(b'|' | b'=') => None,
            _ => Some((Punct::BitOr, 1)),
        },
        b'>' => match next {
            Some(b'>') if !matches!(bytes.get(start + 2), Some(b'>' | b'=')) => {
                Some((Punct::Shr, 2))
            }
            Some(b'=') => Some((Punct::Ge, 2)),
            Some(b'>') => None,
            _ => Some((Punct::Gt, 1)),
        },
        b'*' => (!matches!(next, Some(b'*' | b'='))).then_some((Punct::Star, 1)),
        b'%' => Some(if next == Some(b'=') {
            (Punct::PercentAssign, 2)
        } else {
            (Punct::Percent, 1)
        }),
        b'^' => Some(if next == Some(b'=') {
            (Punct::BitXorAssign, 2)
        } else {
            (Punct::BitXor, 1)
        }),
        _ => (!matches!(next, Some(b'?' | b'.'))).then_some((Punct::Question, 1)),
    }
}

#[inline(always)]
pub(super) fn punct_ext_base(b: u8) -> Punct {
    match b {
        b'&' => Punct::BitAnd,
        b'|' => Punct::BitOr,
        b'>' => Punct::Gt,
        b'*' => Punct::Star,
        _ => Punct::Question,
    }
}

impl Lexer<'_> {
    #[inline(always)]
    pub(super) fn lex_other_byte(
        &mut self,
        bytes: &[u8],
        start: usize,
        b: u8,
        line_terminator_before: bool,
        out: &mut Token,
    ) -> Result<OtherOutcome, JsError> {
        match b {
            b'/' => match bytes.get(start + 1) {
                Some(b'/' | b'*') => {
                    self.skip_trivia_slow_from(start, line_terminator_before)?;
                    Ok(OtherOutcome::Trivia)
                }
                Some(b'=') => Ok(OtherOutcome::Token(Punct::SlashAssign, start + 2)),
                _ => Ok(OtherOutcome::Token(Punct::Slash, start + 1)),
            },
            b'-' => match bytes.get(start + 1) {
                Some(b'-') if bytes.get(start + 2) == Some(&b'>') => {
                    self.skip_trivia_slow_from(start, line_terminator_before)?;
                    if self.pos as usize != start {
                        return Ok(OtherOutcome::Trivia);
                    }
                    Ok(OtherOutcome::Token(Punct::MinusMinus, start + 2))
                }
                Some(b'-') => Ok(OtherOutcome::Token(Punct::MinusMinus, start + 2)),
                Some(b'=') => Ok(OtherOutcome::Token(Punct::MinusAssign, start + 2)),
                _ => Ok(OtherOutcome::Token(Punct::Minus, start + 1)),
            },
            b'<' => match bytes.get(start + 1) {
                Some(b'!') if bytes.get(start..start + 4) == Some(b"<!--") => {
                    self.skip_trivia_slow_from(start, line_terminator_before)?;
                    if self.pos as usize != start {
                        return Ok(OtherOutcome::Trivia);
                    }
                    Ok(OtherOutcome::Token(Punct::Lt, start + 1))
                }
                Some(b'=') => Ok(OtherOutcome::Token(Punct::Le, start + 2)),
                Some(b'<') => {
                    self.lex_punct_slow_into(start, Punct::Lt, line_terminator_before, out);
                    Ok(OtherOutcome::Written)
                }
                _ => Ok(OtherOutcome::Token(Punct::Lt, start + 1)),
            },
            b'#' => {
                if start == 0 && bytes.get(1) == Some(&b'!') {
                    self.skip_trivia_slow_from(start, line_terminator_before)?;
                    return Ok(OtherOutcome::Trivia);
                }
                self.lex_token_slow_into(start, line_terminator_before, out)?;
                Ok(OtherOutcome::Written)
            }
            b'!' | b'+' | b'&' | b'|' | b'>' | b'*' | b'%' | b'^' | b'?' => {
                match lex_punct_ext_fast(bytes, start, b) {
                    Some((p, w)) => Ok(OtherOutcome::Token(p, start + w)),
                    None => {
                        self.lex_punct_slow_into(
                            start,
                            punct_ext_base(b),
                            line_terminator_before,
                            out,
                        );
                        Ok(OtherOutcome::Written)
                    }
                }
            }
            b if b >= 0x80 => {
                self.skip_trivia_slow_from(start, line_terminator_before)?;
                if self.pos as usize != start {
                    return Ok(OtherOutcome::Trivia);
                }
                self.lex_token_slow_into(start, line_terminator_before, out)?;
                Ok(OtherOutcome::Written)
            }
            _ => {
                self.lex_token_slow_into(start, line_terminator_before, out)?;
                Ok(OtherOutcome::Written)
            }
        }
    }

    #[inline(never)]
    pub(crate) fn skip_dot_chain_into(&mut self, out: &mut Token) -> Result<bool, JsError> {
        let bytes = self.bytes();
        let len = bytes.len();
        let mut pos = self.pos as usize;
        let mut committed = pos;
        let mut consumed = false;
        while let Some(&first) = bytes.get(pos) {
            if !ident::is_ascii_ident_start(first) {
                break;
            }
            let (end, slow) = ident::scan_ascii_ident_end(bytes, pos);
            if slow {
                break;
            }
            consumed = true;
            committed = end;
            if end + 1 < len && bytes[end] == b'.' && ident::is_ascii_ident_start(bytes[end + 1]) {
                pos = end + 1;
                continue;
            }
            break;
        }
        if !consumed {
            return Ok(false);
        }
        if try_emit_after_prop(bytes, committed, &mut self.pos, out) {
            return Ok(true);
        }
        self.pos = committed as u32;
        self.next_token_into(out)?;
        Ok(true)
    }

    #[inline(never)]
    pub(crate) fn lex_ascii_prop_then_next(
        &mut self,
        out: &mut Token,
        prev_end: &mut u32,
    ) -> Result<Option<Span>, JsError> {
        let bytes = self.bytes();
        let start = self.pos as usize;
        let Some(&first) = bytes.get(start) else {
            return Ok(None);
        };
        if !ident::is_ascii_ident_start(first) {
            return Ok(None);
        }
        let (end, slow) = ident::scan_ascii_ident_end(bytes, start);
        if slow {
            return Ok(None);
        }
        *prev_end = end as u32;
        if !try_emit_after_prop(bytes, end, &mut self.pos, out) {
            self.pos = end as u32;
            self.next_token_into(out)?;
        }
        Ok(Some(Span::new(start as u32, end as u32)))
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::ast::LazyBits;
    use super::super::super::{parse_script, parse_script_with_lazy};
    use super::super::{Kw, Lexer, Punct, TokenKind};
    use crate::atom::AtomTable;
    use crate::error::Span;

    fn forced_engine() -> crate::Engine {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.enable_lazy_compilation_forced();
        engine
    }

    fn parse_lazy_err(source: &str) -> String {
        let mut atoms = AtomTable::new();
        parse_script_with_lazy(source, &mut atoms, false, true, 1)
            .expect_err(source)
            .message
            .to_string()
    }

    #[test]
    fn swar_ident_boundaries_and_adjacent_bytes() {
        for pad_len in 0..=9 {
            let base = "a".repeat(pad_len + 1);
            for (tail, expected) in [("$%", Punct::Percent), ("_^", Punct::BitXor)] {
                let src = format!("{base}{tail}1");
                let mut lexer = Lexer::new(&src);
                let id = lexer.next_token().ok().expect("ident");
                let id_end = (pad_len + 2) as u32;
                assert_eq!(id.kind, TokenKind::Ident, "{src}");
                assert_eq!(id.span, Span::new(0, id_end), "{src}");
                let op = lexer.next_token().ok().expect("punct");
                assert_eq!(op.kind, expected, "{src}");
                let num = lexer.next_token().ok().expect("num");
                assert_eq!(num.kind, TokenKind::Number);
                assert_eq!(lexer.number_value, 1.0);
            }
        }
        for esc in [
            "a\\u0062",
            "ab\\u0063",
            "abcdefghi\\u006a",
            "abcdefghij\\u006b",
            "this\\u0073",
        ] {
            let tok = Lexer::new(esc).next_token().ok().expect(esc);
            assert_eq!(tok.kind, TokenKind::IdentEsc, "{esc}");
            assert_eq!(tok.span, Span::new(0, esc.len() as u32), "{esc}");
        }
        for uni in ["aé", "abé", "abcdefghié", "abcdefghijé"] {
            let tok = Lexer::new(uni).next_token().ok().expect(uni);
            assert_eq!(tok.kind, TokenKind::Ident, "{uni}");
            assert_eq!(tok.span, Span::new(0, uni.len() as u32), "{uni}");
        }
        let quoted = "ab\"café\"";
        let mut lexer = Lexer::new(quoted);
        let t1 = lexer.next_token().ok().expect("ident before utf8 string");
        assert_eq!(t1.kind, TokenKind::Ident);
        assert_eq!(t1.span, Span::new(0, 2));
        let t2 = lexer.next_token().ok().expect("utf8 string");
        assert_eq!(t2.kind, TokenKind::String);
        assert_eq!(t2.span, Span::new(2, quoted.len() as u32));
        assert_eq!(
            Lexer::new("this").next_token().ok().expect("this").kind,
            Kw::This
        );
        assert_eq!(
            Lexer::new("true").next_token().ok().expect("true").kind,
            Kw::True
        );
        for non_kw in ["this_", "thi"] {
            assert_eq!(
                Lexer::new(non_kw).next_token().ok().expect(non_kw).kind,
                TokenKind::Ident
            );
        }
        let eval_src = "let a$ = 10, a_ = 20, abcdefgh$ = 30, abcdefgh_ = 40; \
            (a$%7) + (a_^3) + (abcdefgh$%7) + (abcdefgh_^3)";
        assert_eq!(crate::eval_fresh(eval_src).expect("borrow eval"), "71");
    }

    #[test]
    fn single_digit_numbers_and_inline_operators() {
        for d in 0u8..=9 {
            let s = d.to_string();
            let mut lexer = Lexer::new(&s);
            let tok = lexer.next_token().ok().expect(&s);
            assert_eq!(tok.kind, TokenKind::Number);
            assert_eq!(lexer.number_value, f64::from(d));
        }
        for (src, octal, expected) in [
            ("07", true, 7.0),
            ("08", true, 8.0),
            ("0x10", false, 16.0),
            ("0b11", false, 3.0),
            ("0o10", false, 8.0),
            ("1.5", false, 1.5),
            ("1.", false, 1.0),
            ("1e2", false, 100.0),
        ] {
            let mut lexer = Lexer::new(src);
            let tok = lexer.next_token().ok().expect(src);
            assert_eq!(
                tok.kind,
                if octal {
                    TokenKind::NumberLegacyOctal
                } else {
                    TokenKind::Number
                },
                "{src}"
            );
            assert_eq!(lexer.number_value, expected, "{src}");
        }
        assert_eq!(
            Lexer::new("0n").next_token().ok().expect("0n").kind,
            TokenKind::BigInt
        );
        for bad in ["1a", "1$", "1\\u0061", "1é", "0_1"] {
            assert!(Lexer::new(bad).next_token().is_err(), "{bad}");
        }
        let ops = "let x = 1; x = 1 + 2; x += 3; x -= 1; x *= 2; x /= 2; x %= 4; \
            x ^= 5; x |= 2; x &= 7; x <<= 1; x >>= 1; x >>>= 0; x **= 2; \
            let y = (0 + 9) + (1 === 1 && 2 !== 3 && 2 != 3 && 2 == 2 && 1 <= 2 \
            && 3 >= 2 && (8 >> 1) === 4 && (8 >>> 1) === 4 ? 1 : 0); \
            let z = null; z ??= 4; let w = 1; w &&= 2; w ||= 9; \
            [x, y, z, w, (1?.5:9)].join(',')";
        assert_eq!(crate::eval_fresh(ops).expect("ops"), "36,10,4,2,0.5");
        assert!(parse_script("a..b", &mut AtomTable::new(), false).is_err());
    }

    #[test]
    fn dotted_property_chains_full_and_preparsed() {
        let src = "function run() {
            let o = {
                a: {
                    b: {
                        c: { d: 1 },
                        class: { return: { default: 2 } },
                        veryLongPropertyName123: 3,
                        café: 4,
                        bc: 5,
                    },
                },
                eval: () => 9,
                café: 6,
            };
            o.a.b.c.d = 7;
            let r = o.a.b.c.d
                + o.a.b.class.return.default
                + o.a.b.veryLongPropertyName123
                + o.a.b.café
                + o.a.b.b\\u0063
                + o.eval()
                + o.café
                + (o.a.b.c.d === 7 ? 1 : 0)
                + (o.a.b.c.d == 7 ? 1 : 0);
            let c = 5;
            o.a.b.c.d
            ++c;
            o.a.b.c.d++;
            class Base { get a() { return { b: 11 }; } }
            class Sub extends Base { m() { return super.a.b; } }
            return [r, c, o.a.b.c.d, new Sub().m(), o.a?.b?.c?.d].join(',');
        }
        run()";
        let mut atoms = AtomTable::new();
        let prog = parse_script_with_lazy(src, &mut atoms, false, true, 1).expect("preparse");
        assert!(prog.arena.functions[0].lazy.has(LazyBits::PREPARSED));
        assert_eq!(crate::eval_fresh(src).expect("eager"), "38,6,8,11,8");
        assert_eq!(
            forced_engine().eval_script(src).expect("lazy"),
            "38,6,8,11,8"
        );
        let priv_src = "function run() {
            class Base { get a() { return { b: 11 }; } }
            class Sub extends Base { #x = 12; m() { return super.a.b + this.#x; } }
            return new Sub().m();
        }
        run()";
        assert_eq!(crate::eval_fresh(priv_src).expect("priv eager"), "23");
        assert_eq!(
            forced_engine().eval_script(priv_src).expect("priv lazy"),
            "23"
        );
        for bad in [
            "function f() { return o.1; }",
            "function f() { return o..a; }",
            "function f() { return o.a..b; }",
            "function f() { return o.a \"unterminated; }",
            "o.",
        ] {
            assert!(
                parse_script(bad, &mut AtomTable::new(), false).is_err(),
                "{bad}"
            );
            assert!(
                parse_script_with_lazy(bad, &mut AtomTable::new(), false, true, 1).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn preparsed_unfinished_await_and_short_ident_guards() {
        let await_msg =
            "await is only valid in async functions and the top level bodies of modules";
        assert_eq!(
            parse_lazy_err("function f() { var x = 1; await 2; }"),
            await_msg
        );
        assert_eq!(
            parse_lazy_err("function f() { var x = 1; await /* pad */ 2; }"),
            await_msg
        );
        assert_eq!(
            parse_lazy_err("function f() { var x = 1; o.await 2; }"),
            "Unexpected number"
        );
        let src = "function f() {
            'use strict';
            let a = 1, e = 2, i = 3, s = 4, p = 5, l = 6, y = 7, as = 8, is = 9;
            let g = x=>x+1;
            let h = x => x+2;
            let k = x/*c*/=>x+3;
            return a+e+i+s+p+l+y+as+is + g(1) + h(2) + k(3);
        }
        f()";
        let mut atoms = AtomTable::new();
        let prog = parse_script_with_lazy(src, &mut atoms, false, true, 1).expect("preparse");
        assert!(prog.arena.functions[0].lazy.has(LazyBits::PREPARSED));
        assert_eq!(crate::eval_fresh(src).expect("eager"), "57");
        assert_eq!(forced_engine().eval_script(src).expect("lazy"), "57");
        for bad in [
            "function f() { 'use strict'; return let; }",
            "function f() { 'use strict'; return yield; }",
            "function f() { 'use strict'; eval = 1; }",
            "function f() { 'use strict'; arguments = 1; }",
            "function f() { return x\n=> 1; }",
        ] {
            assert!(
                parse_script_with_lazy(bad, &mut AtomTable::new(), false, true, 1).is_err(),
                "{bad}"
            );
        }
    }
    #[test]
    fn token_kind_is_one_byte_and_range_helpers_cover_boundaries() {
        assert_eq!(core::mem::size_of::<TokenKind>(), 1);
        assert_eq!(core::mem::size_of::<Option<TokenKind>>(), 1);
        assert!(!Punct::MinusMinus.is_keyword());
        assert!(Kw::Break.is_keyword());
        assert!(Kw::With.is_keyword());
        assert!(!TokenKind::Ident.is_keyword());
        assert!(!Kw::With.is_ident());
        assert!(TokenKind::Ident.is_ident());
        assert!(TokenKind::IdentEsc.is_ident());
        assert!(!TokenKind::PrivateIdent.is_ident());
        assert!(!Punct::MinusMinus.is_ident_or_keyword());
        assert!(Kw::Break.is_ident_or_keyword());
        assert!(TokenKind::IdentEsc.is_ident_or_keyword());
        assert!(!TokenKind::PrivateIdent.is_ident_or_keyword());
        assert!(!Punct::Tilde.is_compound_assign());
        assert!(Punct::PlusAssign.is_compound_assign());
        assert!(Punct::NullishAssign.is_compound_assign());
        assert!(!Punct::QuestionQuestion.is_compound_assign());
        assert!(!Punct::Assign.is_compound_assign());
        assert!(!Punct::NullishAssign.is_binary_op(true));
        assert!(Punct::QuestionQuestion.is_binary_op(false));
        assert!(Punct::StarStar.is_binary_op(false));
        assert!(!Punct::Dot.is_binary_op(true));
        assert!(Kw::Instanceof.is_binary_op(false));
        assert!(!Kw::In.is_binary_op(false));
        assert!(Kw::In.is_binary_op(true));
        for (src, msg) in [
            ("enum", "Unexpected reserved word"),
            ("return", "Illegal return statement"),
            (")", "Unexpected token ')'"),
            ("1 x", "Unexpected identifier 'x'"),
            ("var 1", "Unexpected number"),
            ("{", "Unexpected end of input"),
        ] {
            let err = parse_script(src, &mut AtomTable::new(), false)
                .expect_err(src)
                .message
                .to_string();
            assert_eq!(err, msg, "{src}");
        }
    }
}
