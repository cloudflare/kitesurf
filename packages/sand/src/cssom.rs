// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Dynamic CSSStyleSheet, CSSStyleDeclaration, and query evaluation seams.

/// Placeholder CSSOM stylesheet handle expanded in Phase 3.
#[derive(Clone, Debug, Default)]
pub struct CssStyleSheet {
    pub source: String,
    pub disabled: bool,
}

impl CssStyleSheet {
    pub fn new(source: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            disabled: false,
        }
    }
}
