// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Expression-side zero-AST preparser for deferred function bodies.
//! Unsupported expression forms bail out so the caller can fall back to a full parse.

use super::{
};
use crate::parser::PError as JsError;
impl Parser<'_> {
    #[inline]
            }
        }
    }

    #[inline]
        }
        let res = self.pp_assign_inner(pp, allow_in);
        res
    }

    #[cold]
    #[inline(never)]
        if self.at_ident() {
            if arrow_ahead {
                let enter = ScopeEnter {
                    is_arrow: true,
                    ..ScopeEnter::new(self.strict, false, false)
                };
            }
        } else if self.at_punct(Punct::LParen) {
            match paren_is_arrow(
                self.source.as_bytes(),
                self.cur.span.start as usize,
                &mut self.arrow_cache,
            ) {
                Some(true) => {
                    let enter = ScopeEnter {
                        is_arrow: true,
                        ..ScopeEnter::new(self.strict, false, false)
                    };
                }
                Some(false) => {}
            }
        }
    }

    #[inline(never)]
    #[optimize(size)]
            let enter = ScopeEnter {
                is_arrow: true,
                ..ScopeEnter::new(self.strict, true, false)
            };
        }
            match paren_is_arrow(
                self.source.as_bytes(),
                next.span.start as usize,
                &mut self.arrow_cache,
            ) {
                Some(true) => {
                    let enter = ScopeEnter {
                        is_arrow: true,
                        ..ScopeEnter::new(self.strict, true, false)
                    };
                }
                Some(false) => {}
            }
        }
    }

    #[inline(never)]
    #[optimize(size)]
        if !self.cur.line_terminator_before {
            }
            if self.token_starts_expression() {
            }
        }
    }

        }
        let mut was_cond = false;
            was_cond = true;
            }
            lhs = next;
        }
        }
    }

        self.pp_binary_rest(pp, allow_in, unary)
    }

    #[inline(never)]
        let (mut nullish, mut logic) = (false, false);
        loop {
            match self.cur.kind {
                    nullish = true;
                }
                    logic = true;
                }
                _ => {}
            }
            unary = u;
        }
    }

        match self.cur.kind {
            }
            _ => {}
        }
        };
        {
        }
    }

    // Iterative prefix scanning matches parse_unary_expression_inner so long chains never grow
    // the Wasm stack.
    #[inline(never)]
    #[optimize(size)]
        let mut first = true;
            if first {
                first = false;
    }

        loop {
            match self.cur.kind {
                    }
                    lhs = Lhs::Member;
                }
                    lhs = Lhs::Other;
                }
                    lhs = Lhs::Member;
                }
                    lhs = Lhs::Other;
                }
                TokenKind::TemplateNoSub | TokenKind::TemplateHead => {
                    lhs = Lhs::Other;
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
        } else {
        }
    }

    #[inline]
        loop {
            if self.at_eof() {
                break;
            }
                break;
            }
        }
    }

    #[inline]
    fn pp_dot_chain_member(&mut self, end: usize) -> Result<bool, JsError> {
        let bytes = self.source.as_bytes();
        if bytes.get(end) != Some(&b'.')
            || !bytes
                .get(end + 1)
                .is_some_and(|&b| super::super::lexer::is_ascii_ident_start(b))
        {
            return Ok(false);
        }
        let dot_after = (end + 1) as u32;
        self.lexer.pos = dot_after;
        self.lexer.skip_dot_chain_into(&mut self.cur)?;
        if self.lexer.pos != dot_after {
            return Ok(true);
        }
        self.lexer.pos = end as u32;
        Ok(false)
    }

        match self.cur.kind {
                match self.pp_dot_chain_member(end) {
                    Ok(true) => return Some(Lhs::Member),
                    Ok(false) => {}
                    Err(err) => return pp.fail_none(err),
            }
                match self.pp_dot_chain_member(end) {
                    Ok(true) => return Some(Lhs::Member),
                    Ok(false) => {}
                    Err(err) => return pp.fail_none(err),
            }
            TokenKind::String => {
                    &self.source.as_bytes()[sp.start as usize + 1..sp.end as usize - 1],
                    self.strict,
            }
            }
            }
                if self.at_async_keyword() {
                    }
                }
                } else {
                    let name = self.token_identifier_bytes(atom, sp, has_escape);
                    if name == b"eval" {
                        Lhs::Eval
                    } else if name == b"arguments" {
                        Lhs::Arguments
                    } else {
                        Lhs::Ident
            }
                }
            }
        }
    }

    #[inline(never)]
    #[optimize(size)]
        let pos = self.cur.span.start;
    }

    #[inline(never)]
    #[optimize(size)]
        self.mentions_super = true;
        let ok = if self.at_punct(Punct::LParen) {
            self.ctx.allow_super_call
        } else {
            self.at_punct(Punct::Dot) || self.at_punct(Punct::LBracket)
        };
    }

    #[inline(never)]
    #[optimize(size)]
            self.mentions_new_target = true;
        }
    }
}
