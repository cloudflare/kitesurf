// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compile-time engine backend seam (`blitz` default vs. `engine-ks`).

// Seam types stay unused on the default `blitz` path until Phase 1 wires `engine-ks`.
#![allow(dead_code)]

/// Identifies which DOM/layout/paint backend was compiled into this binary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EngineBackend {
    #[cfg(feature = "blitz")]
    Blitz,
    #[cfg(feature = "engine-ks")]
    Ks,
}

impl EngineBackend {
    /// Returns the active backend for this build.
    #[cfg(all(feature = "blitz", not(feature = "engine-ks")))]
    pub(crate) const ACTIVE: Self = Self::Blitz;

    /// Returns the active backend when `engine-ks` is selected.
    #[cfg(feature = "engine-ks")]
    pub(crate) const ACTIVE: Self = Self::Ks;

    /// Short diagnostic name exposed for parity and benchmark reporting.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            #[cfg(feature = "blitz")]
            Self::Blitz => "blitz",
            #[cfg(feature = "engine-ks")]
            Self::Ks => "ks",
        }
    }
}

#[cfg(feature = "engine-ks")]
pub(crate) struct KsEngineState {
    pub(crate) dom: ks_dom::Document,
    pub(crate) text: ks_text::TextContext,
    pub(crate) layout: ks_layout::LayoutEngine,
    pub(crate) paint: ks_paint::DisplayListBuilder,
}

#[cfg(feature = "engine-ks")]
impl KsEngineState {
    pub(crate) fn new() -> Self {
        Self {
            dom: ks_dom::Document::new(),
            text: ks_text::TextContext::new(),
            layout: ks_layout::LayoutEngine::new(),
            paint: ks_paint::DisplayListBuilder::new(),
        }
    }

    pub(crate) fn release_scratch(&mut self) {
        self.dom.release_scratch();
        self.text.release_scratch();
        self.layout.release_scratch();
        self.paint.release_scratch();
    }
}

#[cfg(test)]
mod tests {
    use super::EngineBackend;

    #[test]
    fn active_backend_name_matches_feature() {
        #[cfg(feature = "engine-ks")]
        assert_eq!(EngineBackend::ACTIVE.as_str(), "ks");
        #[cfg(all(feature = "blitz", not(feature = "engine-ks")))]
        assert_eq!(EngineBackend::ACTIVE.as_str(), "blitz");
    }

    #[cfg(feature = "engine-ks")]
    #[test]
    fn ks_engine_state_initializes_and_releases_scratch() {
        let mut state = super::KsEngineState::new();
        assert!(state.dom.links(state.dom.root()).is_some());
        state.release_scratch();
    }
}
