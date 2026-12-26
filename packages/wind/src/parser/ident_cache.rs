// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::atom::Atom;
use crate::error::Span;
use crate::parser::Parser;

pub(crate) const IDENT_CACHE_LEN: usize = 512;
pub(crate) const IDENT_CACHE_MIN_SOURCE: usize = 2048;

#[derive(Clone, Copy)]
pub(crate) struct IdentCacheEntry {
    start: u32,
    len: u32,
    head: u32,
    atom: Atom,
}

impl IdentCacheEntry {
    pub(crate) const EMPTY: Self = Self {
        start: 0,
        len: 0,
        head: 0,
        atom: Atom::INVALID,
    };
}

#[inline(always)]
fn ident_head_u32(bytes: &[u8], start: usize, len: u32) -> u32 {
    if len >= 4
        && let Some(chunk) = bytes.get(start..start + 4)
        && let Ok(arr) = <[u8; 4]>::try_from(chunk)
    {
        return u32::from_le_bytes(arr);
    }
    let b0 = u32::from(bytes[start]);
    let b1 = u32::from(bytes[start + 1]);
    let b2 = if len == 3 {
        u32::from(bytes[start + 2])
    } else {
        0
    };
    b0 | (b1 << 8) | (b2 << 16)
}

impl Parser<'_> {
    #[inline(always)]
    pub(crate) fn intern_plain_ident(&mut self, span: Span) -> Atom {
        let len = span.end - span.start;
        if len == 1
            && let Some(atom) = self
                .atoms
                .ascii_byte_atom(self.source.as_bytes()[span.start as usize])
        {
            return atom;
        }
        if len >= 2 {
            return self.intern_ident_multi(span);
        }
        self.atoms.intern(self.slice(span))
    }

    #[inline(never)]
    pub(crate) fn intern_ident_multi(&mut self, span: Span) -> Atom {
        let len = span.end - span.start;
        if self.ident_cache.len() == IDENT_CACHE_LEN {
            let bytes = self.source.as_bytes();
            let start = span.start as usize;
            let end = span.end as usize;
            let head = ident_head_u32(bytes, start, len);
            let last = u32::from(bytes[end - 1]);
            let hash =
                (head ^ (last << 24) ^ len.wrapping_mul(0x9E37_79B1)).wrapping_mul(0x85EB_CA6B);
            let slot = (hash >> 23) as usize;
            let entry = self.ident_cache[slot];
            if entry.len == len && entry.head == head {
                if len <= 4 {
                    return entry.atom;
                }
                let es = entry.start as usize;
                if let (Some(a), Some(b)) = (
                    bytes.get(es + 4..es + len as usize),
                    bytes.get(start + 4..end),
                ) && crate::atom::bytes_equal(a, b)
                {
                    return entry.atom;
                }
            }
            let atom = self.atoms.intern_multi(self.slice(span));
            self.ident_cache[slot] = IdentCacheEntry {
                start: span.start,
                len,
                head,
                atom,
            };
            return atom;
        }
        self.atoms.intern_multi(self.slice(span))
    }
}

#[cfg(test)]
mod tests {
    use crate::atom::AtomTable;
    use crate::parser::ast::{FunctionAst, LazyBits, Program};
    use crate::parser::{parse_script, parse_script_with_lazy};

    fn forced_engine() -> crate::Engine {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.enable_lazy_compilation_forced();
        engine
    }

    fn fn_free_names<'a>(
        prog: &'a Program,
        atoms: &AtomTable,
        name: &str,
    ) -> (&'a FunctionAst, Vec<String>) {
        let func = prog
            .arena
            .functions
            .iter()
            .find(|f| f.name.and_then(|a| atoms.resolve(a)) == Some(name))
            .expect(name);
        let mut names: Vec<String> = prog
            .arena
            .names(func.free_refs)
            .iter()
            .filter_map(|&a| atoms.resolve(a).map(str::to_owned))
            .collect();
        names.sort();
        (func, names)
    }

    #[test]
    fn ident_cache_matches_atom_table_across_lengths_and_collisions() {
        let body = "function testCache() {
            let a = 1, ab = 2, abc = 3, prop = 4, propA = 5, propB = 6, prop1234 = 7, prop1235 = 8;
            let veryLongIdentAlpha = 9, veryLongIdentBeta = 10;
            let o = {
                prop: 11, propA: 12, propB: 13, prop1234: 14, prop1235: 15,
                veryLongIdentAlpha: 16, veryLongIdentBeta: 17,
            };
            return a + ab + abc + prop + propA + propB + prop1234 + prop1235
                + veryLongIdentAlpha + veryLongIdentBeta
                + o.prop + o.propA + o.propB + o.prop1234 + o.prop1235
                + o.veryLongIdentAlpha + o.veryLongIdentBeta;
        }
        testCache()";
        let padded = format!("// {}\n{body}", "x".repeat(2200));
        for src in [body, padded.as_str()] {
            assert_eq!(crate::eval_fresh(src).expect("eager"), "153");
            assert_eq!(forced_engine().eval_script(src).expect("lazy"), "153");
            let mut standalone = AtomTable::new();
            parse_script(src, &mut standalone, false).expect("standalone eager");
            parse_script_with_lazy(src, &mut standalone, false, true, 1).expect("standalone lazy");
        }
    }

    #[test]
    fn merged_param_body_scopes_and_decl_marks_preserve_free_refs() {
        let src = "(function testScopes() {
            let outerX = 10, outerY = 20;
            function manyLocals(p1, p2, p3, p4) {
                var v1 = 1, v2 = 2, v3 = 3, v4 = 4, v5 = 5, v6 = 6, v7 = 7, v8 = 8,
                    v9 = 9, v10 = 10, v11 = 11, v12 = 12, v13 = 13, v14 = 14, v15 = 15, v16 = 16;
                let sum = p1 + p2 + p3 + p4 + v1 + v2 + v3 + v4 + v5 + v6 + v7 + v8
                    + v9 + v10 + v11 + v12 + v13 + v14 + v15 + v16;
                if (outerX > 0) {
                    if (outerY > 0) {
                        sum += outerX + outerY;
                    }
                }
                let inner = function(k) { return k + outerX; };
                let arrow = (k) => k + outerY;
                return sum + inner(1) + arrow(2);
            }
            function defShadow(a = outerX) {
                var outerX = 99;
                return a + outerX;
            }
            let obj = {
                v: 40,
                m: function methodM() {
                    let getThis = () => this.v;
                    return this.v + getThis();
                },
            };
            class C {
                x = 5;
                y = this.x + outerX;
                static s = 7;
                static t;
                static { this.t = this.s + outerY; }
            }
            let c = new C();
            let seq = (outerX, outerY);
            return [manyLocals(1, 2, 3, 4), defShadow(), obj.m(), c.y, C.t, seq].join(',');
        }
        )()";
        let mut full_atoms = AtomTable::new();
        let full = parse_script_with_lazy(src, &mut full_atoms, false, true, 0).expect("full");
        let mut prep_atoms = AtomTable::new();
        let prep = parse_script_with_lazy(src, &mut prep_atoms, false, true, 1).expect("prep");
        for (name, expected) in [
            ("manyLocals", &["outerX", "outerY"][..]),
            ("defShadow", &["outerX"][..]),
            ("methodM", &[][..]),
        ] {
            let (_, full_refs) = fn_free_names(&full, &full_atoms, name);
            let (pf, prep_refs) = fn_free_names(&prep, &prep_atoms, name);
            assert_eq!(full_refs, expected, "full {name}");
            assert_eq!(prep_refs, expected, "prep {name}");
            assert!(!pf.lazy.has(LazyBits::NO_REFS), "{name}");
            assert!(pf.lazy.has(LazyBits::PREPARSED), "{name}");
        }
        assert_eq!(
            crate::eval_fresh(src).expect("eager"),
            "209,109,80,15,27,20"
        );
        assert_eq!(
            forced_engine().eval_script(src).expect("lazy"),
            "209,109,80,15,27,20"
        );
    }
}
