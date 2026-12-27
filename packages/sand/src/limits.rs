// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Security and resource bounds for parsing, selector matching, and cascade.

/// Hard resource caps enforced on untrusted CSS input to prevent DoS and OOM.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StyleLimits {
    /// Maximum nested block/function/parenthesis depth while parsing.
    pub max_nesting_depth: u16,
    /// Maximum tokens scanned per stylesheet or inline declaration list.
    pub max_tokens: usize,
    /// Maximum bytecode ops per compiled selector.
    pub max_selector_ops: usize,
    /// Maximum nested selector depth (:is/:not/:where/:has).
    pub max_selector_depth: u16,
    /// Maximum custom property var() substitution recursion depth.
    pub max_var_depth: u16,
    /// Maximum total tokens produced by var() expansion per property.
    pub max_var_tokens: usize,
    /// Maximum calc() expression tree nodes per value.
    pub max_calc_nodes: usize,
}

impl Default for StyleLimits {
    fn default() -> Self {
        Self {
            max_nesting_depth: 128,
            max_tokens: 2_000_000,
            max_selector_ops: 4_096,
            max_selector_depth: 64,
            max_var_depth: 64,
            max_var_tokens: 65_536,
            max_calc_nodes: 1_024,
        }
    }
}

/// Maximum stylesheet source bytes accepted by the ingest gate.
pub(crate) const MAX_STYLESHEET_BYTES: usize = 8 * 1024 * 1024;

impl StyleLimits {
    /// Maximum stylesheet source bytes accepted by the ingest gate.
    #[inline]
    pub const fn max_stylesheet_bytes(&self) -> usize {
        let cap = self.max_tokens.saturating_mul(4);
        if cap > MAX_STYLESHEET_BYTES {
            MAX_STYLESHEET_BYTES
        } else {
            cap
        }
    }

    /// Maximum rules accepted per stylesheet.
    #[inline]
    pub const fn max_rules(&self) -> usize {
        self.max_tokens
    }

    /// Maximum declarations accepted per stylesheet.
    #[inline]
    pub const fn max_decls(&self) -> usize {
        self.max_tokens.saturating_mul(4)
    }

    /// Maximum selector source bytes accepted per selector.
    #[inline]
    pub const fn max_selector_bytes(&self) -> usize {
        self.max_selector_ops.saturating_mul(4)
    }
}

/// Maximum total grid tracks expanded from one grid-template list.
pub(crate) const MAX_GRID_TRACKS: usize = 1024;
/// Maximum bytes produced by var() across all custom properties of one element.
pub(crate) const MAX_CUSTOM_PROP_ELEMENT_VAR_BYTES: usize = 1024 * 1024;
/// Maximum new expanded text kept in the pool during one style pass.
pub(crate) const MAX_EXPANDED_TEXT_PER_PASS: usize = 16 * 1024 * 1024;
/// Maximum text produced by var() during one style pass.
pub(crate) const MAX_VAR_PRODUCED_PER_PASS: usize = 256 * 1024 * 1024;

/// Host-injected configuration for a Sand style engine instance.
#[derive(Clone, Debug, Default)]
pub struct SandConfig {
    pub limits: StyleLimits,
    /// Optional host-supplied user-agent stylesheet text.
    pub ua_stylesheet: String,
    /// Whether quirks mode parsing/matching rules are active.
    pub quirks_mode: bool,
}
