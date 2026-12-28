// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-site static soundness proofs from an ahead-of-time type analyzer. Each bit certifies that
//! a guard category cannot fail at a specific `(fn, pc)` and may be omitted without changing JS
//! semantics, while leaving Tier 2 boundary guards intact.

use std::fmt::Write as _;

use rustc_hash::FxHashMap;

/// Bitflags for guard categories proven unreachable by static analysis (Tier 1).
pub mod proof {
    pub const TYPE: u16 = 1 << 0;
    pub const MAP: u16 = 1 << 1;
    pub const ARRAY_KIND: u16 = 1 << 2;
    pub const BOUNDS: u16 = 1 << 3;
    pub const NO_HOLE: u16 = 1 << 4;
    pub const NO_OVERFLOW: u16 = 1 << 5;
    pub const CALLEE: u16 = 1 << 6;
    pub const ALL: u16 = TYPE | MAP | ARRAY_KIND | BOUNDS | NO_HOLE | NO_OVERFLOW | CALLEE;
}

/// Static soundness hints for one function, parallel to `Profile::fns`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FnHints {
    /// Proven entry parameter types (`0` = `this`, `1..=param_count` = params); `0` = unverified.
    pub param_types: Vec<u16>,
    /// Per-PC `proof::*` bitmask proven safe to omit (absent or `0` = keep all guards).
    pub sites: FxHashMap<u32, u16>,
}

/// Static soundness hints for a compiled module, parallel to `Profile::fns`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hints {
    pub fns: Vec<FnHints>,
}

impl Hints {
    /// Returns the proven entry type mask for parameter `reg` of function `f`, if any.
    pub fn param_type(&self, f: usize, reg: usize) -> Option<u16> {
        let ty = self.fns.get(f)?.param_types.get(reg).copied().unwrap_or(0);
        (ty != 0).then_some(ty)
    }

    /// Whether guard `why` at `(f, pc)` is statically proven unreachable.
    pub fn allows_omit(&self, f: usize, pc: usize, why: &str) -> bool {
        let Some(flags) = self
            .fns
            .get(f)
            .and_then(|fun| fun.sites.get(&(pc as u32)).copied())
        else {
            return false;
        };
        let need = guard_bit(why);
        need != 0 && (flags & need) == need
    }

    /// Serializes hints into a line-oriented text format for Wasm FFI and tooling.
    pub fn to_text(&self) -> String {
        let mut out = String::from("wind-hints 1\n");
        for f in &self.fns {
            out.push('F');
            for &ty in &f.param_types {
                let _ = write!(out, " {ty}");
            }
            out.push('\n');
            let mut sites: Vec<(u32, u16)> = f
                .sites
                .iter()
                .filter(|&(_, &v)| v != 0)
                .map(|(&k, &v)| (k, v))
                .collect();
            sites.sort_unstable_by_key(|&(pc, _)| pc);
            for (pc, flags) in sites {
                let _ = writeln!(out, "{pc} {flags}");
            }
        }
        out
    }

    /// Parses text produced by `Hints::to_text`.
    pub fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        if lines.next()?.trim() != "wind-hints 1" {
            return None;
        }
        let mut out = Self::default();
        for line in lines {
            let mut parts = line.split_whitespace();
            let Some(head) = parts.next() else {
                continue;
            };
            if head == "F" {
                let mut param_types = Vec::new();
                for tok in parts {
                    param_types.push(tok.parse().ok()?);
                }
                out.fns.push(FnHints {
                    param_types,
                    sites: FxHashMap::default(),
                });
                continue;
            }
            let pc: u32 = head.parse().ok()?;
            let flags: u16 = parts.next()?.parse().ok()?;
            out.fns.last_mut()?.sites.insert(pc, flags);
        }
        Some(out)
    }
}

/// Maps a Gale guard reason string to its proof bit, or `0` if it may never be omitted.
fn guard_bit(why: &str) -> u16 {
    match why {
        "not an integer" | "not a number" | "not an object" | "not a string" => proof::TYPE,
        "other map" => proof::MAP,
        "array of another kind" => proof::ARRAY_KIND,
        "index past the array" | "index past the typed array" => proof::BOUNDS,
        "hole in the array" => proof::NO_HOLE,
        "integer overflow" | "-x leaves the integers" | "remainder of a negative number" => {
            proof::NO_OVERFLOW
        }
        // Never omit `"another callee"` or `"callee changed"`: Gale relies on them for
        // one-time lazy single-closure binding (`env + 4`) and upvalue invalidation.
        "callee is no closure" | "closure of another function" | "another native callee" => {
            proof::CALLEE
        }
        _ => 0,
    }
}
