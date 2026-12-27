// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Unified ingestion gate for untrusted CSS input and resource budgets.

#![forbid(unsafe_code)]

use crate::limits::StyleLimits;

/// One auditable gate for stylesheet bytes, rules, declarations and selectors.
#[derive(Clone, Copy, Debug)]
pub struct IngestGate<'a> {
    limits: &'a StyleLimits,
    pub rules_used: usize,
    pub decls_used: usize,
    pub bytes_used: usize,
}

impl<'a> IngestGate<'a> {
    pub fn new(limits: &'a StyleLimits) -> Self {
        Self {
            limits,
            rules_used: 0,
            decls_used: 0,
            bytes_used: 0,
        }
    }

    /// Bounds a stylesheet to the byte budget, truncating on a char boundary.
    pub fn bound_sheet<'s>(&mut self, css: &'s str) -> &'s str {
        let cap = self.limits.max_stylesheet_bytes();
        let bounded = if css.len() <= cap {
            css
        } else {
            let mut end = cap;
            while end > 0 && !css.is_char_boundary(end) {
                end -= 1;
            }
            css.get(..end).unwrap_or("")
        };
        self.bytes_used = self.bytes_used.saturating_add(bounded.len());
        bounded
    }

    pub fn try_rule(&mut self) -> bool {
        if self.rules_used >= self.limits.max_rules() {
            return false;
        }
        self.rules_used += 1;
        true
    }

    pub fn try_decl(&mut self) -> bool {
        if self.decls_used >= self.limits.max_decls() {
            return false;
        }
        self.decls_used += 1;
        true
    }

    pub fn try_nesting(&self, depth: usize) -> bool {
        depth < self.limits.max_nesting_depth as usize
    }

    pub fn try_selector_bytes(&self, len: usize) -> bool {
        len <= self.limits.max_selector_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(tokens: usize, selector_ops: usize, nesting: u16) -> StyleLimits {
        StyleLimits {
            max_tokens: tokens,
            max_selector_ops: selector_ops,
            max_nesting_depth: nesting,
            ..StyleLimits::default()
        }
    }

    #[test]
    fn bound_sheet_truncates_oversized_on_char_boundary() {
        let limits = limits(1, 4, 8);
        let mut gate = IngestGate::new(&limits);
        assert_eq!(gate.bound_sheet("abc\u{1f600}"), "abc");
        assert_eq!(gate.bytes_used, 3);
        assert_eq!(gate.bound_sheet("\u{e9}\u{e9}"), "\u{e9}\u{e9}");
        assert_eq!(gate.bytes_used, 7);
        assert_eq!(gate.bound_sheet("abc"), "abc");
        assert_eq!(gate.bytes_used, 10);
    }

    #[test]
    fn rule_and_decl_caps_reject_overflow() {
        let limits = limits(2, 4, 8);
        let mut gate = IngestGate::new(&limits);
        assert!(gate.try_rule());
        assert!(gate.try_rule());
        assert!(!gate.try_rule());
        assert_eq!(gate.rules_used, 2);
        for _ in 0..8 {
            assert!(gate.try_decl());
        }
        assert!(!gate.try_decl());
        assert_eq!(gate.decls_used, 8);
    }

    #[test]
    fn nesting_and_selector_caps_reject_overflow() {
        let limits = limits(1, 1, 2);
        let gate = IngestGate::new(&limits);
        assert!(gate.try_nesting(0));
        assert!(gate.try_nesting(1));
        assert!(!gate.try_nesting(2));
        assert!(gate.try_selector_bytes(4));
        assert!(!gate.try_selector_bytes(5));
    }
}
