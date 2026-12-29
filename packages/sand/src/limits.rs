// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Limits on recursion depth and on the size of one expanded value.

/// Bounds that keep recursion within the stack and one `var()` expansion within memory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StyleLimits {
    /// Maximum nested block/function/parenthesis depth while parsing.
    pub max_nesting_depth: u16,
    /// Maximum nested selector depth (:is/:not/:where/:has).
    pub max_selector_depth: u16,
    /// Maximum custom property var() substitution recursion depth.
    pub max_var_depth: u16,
    /// Maximum bytes produced by var() expansion per property, one per call.
    pub max_var_bytes: usize,
}

impl Default for StyleLimits {
    fn default() -> Self {
        Self {
            max_nesting_depth: 256,
            max_selector_depth: 128,
            max_var_depth: 256,
            max_var_bytes: 2 * 1024 * 1024,
        }
    }
}

impl StyleLimits {
    /// Limits with nesting and selector depth reduced by `depth` levels already used.
    #[inline]
    pub(crate) fn reduced_by(self, depth: u16) -> Self {
        Self {
            max_nesting_depth: self.max_nesting_depth.saturating_sub(depth),
            max_selector_depth: self
                .max_selector_depth
                .min(self.max_nesting_depth.saturating_sub(depth)),
            ..self
        }
    }
}

/// Extra retained bytes allowed above a fresh pool base before a reset.
pub(crate) const RETAINED_POOL_GROWTH_BYTES: usize = 16 * 1024 * 1024;

/// Host-injected configuration for a Sand style engine instance.
#[derive(Clone, Debug, Default)]
pub struct SandConfig {
    pub limits: StyleLimits,
    /// Optional host-supplied user-agent stylesheet text.
    pub ua_stylesheet: String,
}

#[cfg(test)]
mod tests {
    use super::StyleLimits;

    #[test]
    fn reduced_by_keeps_selector_depth_until_nesting_runs_out() {
        let limits = StyleLimits::default();
        let nested = limits.reduced_by(128);
        assert_eq!(nested.max_nesting_depth, 128);
        assert_eq!(nested.max_selector_depth, 128);
        assert_eq!(limits.reduced_by(200).max_selector_depth, 56);
        assert_eq!(limits.reduced_by(300).max_selector_depth, 0);
    }
}
