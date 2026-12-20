// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compile-time engine backend seam (`blitz` default vs. `engine-ks`).

// Seam types stay unused on the default `blitz` path when `engine-ks` is disabled.
#![allow(dead_code)]

#[cfg(all(test, feature = "engine-ks"))]
mod parity_tests;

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

/// Complete clean-room engine instance owning DOM, text, layout, and paint state.
#[cfg(feature = "engine-ks")]
pub(crate) struct KsEngineState {
    pub(crate) dom: ks_dom::Document,
    pub(crate) text: ks_text::TextContext,
    pub(crate) layout: ks_layout::LayoutEngine,
    pub(crate) paint: ks_paint::DisplayListBuilder,
}

#[cfg(feature = "engine-ks")]
impl KsEngineState {
    /// Construct an empty `about:blank` engine instance.
    pub(crate) fn new() -> Self {
        Self {
            dom: ks_dom::Document::new(),
            text: ks_text::TextContext::new(),
            layout: ks_layout::LayoutEngine::new(),
            paint: ks_paint::DisplayListBuilder::new(),
        }
    }

    /// Parse an HTML document at `base_url` with the given viewport dimensions.
    pub(crate) fn from_html(html: &str, base_url: &str, width: f32, height: f32) -> Self {
        let url =
            url::Url::parse(base_url).unwrap_or_else(|_| url::Url::parse("about:blank").unwrap());
        let viewport = ks_dom::Viewport {
            width,
            height,
            hidpi_scale: 1.0,
        };
        Self {
            dom: ks_dom::Document::parse_html(html, url, viewport),
            text: ks_text::TextContext::new(),
            layout: ks_layout::LayoutEngine::new(),
            paint: ks_paint::DisplayListBuilder::new(),
        }
    }

    /// Resolve styles (Stylo 0.25) and run CSS layout into the fragment tree.
    pub(crate) fn resolve_layout(&mut self) {
        self.dom.resolve_styles();
        self.layout.layout_document(&self.dom, &mut self.text);
    }

    /// Query the first descendant element matching `selector`.
    pub(crate) fn query_selector(&self, selector: &str) -> Result<Option<ks_dom::NodeId>, String> {
        self.dom.query_selector(self.dom.root(), selector)
    }

    /// Query all descendant elements matching `selector`.
    pub(crate) fn query_selector_all(&self, selector: &str) -> Result<Vec<ks_dom::NodeId>, String> {
        self.dom.query_selector_all(self.dom.root(), selector)
    }

    /// Return viewport-space bounding client rect `(x, y, width, height)` for `node`.
    pub(crate) fn bounding_rect(&self, node: ks_dom::NodeId) -> Option<(f32, f32, f32, f32)> {
        self.layout
            .bounding_client_rect(node)
            .map(|r| (r.x, r.y, r.width, r.height))
    }

    /// Encode the current viewport into a KSC0 v19 binary scene stream.
    pub(crate) fn render_ksc0_scene(&mut self, emit_parts: bool) -> Vec<u8> {
        let vp = self.dom.viewport();
        let clip = ks_layout::geometry::PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: vp.width,
            height: vp.height,
        };
        let mut sink = ks_paint::ksc0_sink::Ksc0Sink::new(
            vp.width.max(1.0) as u32,
            vp.height.max(1.0) as u32,
            emit_parts,
        );
        self.paint.paint_document(
            &self.dom,
            self.layout.fragments(),
            self.layout.scroll(),
            clip,
            &mut sink,
        );
        sink.finish().to_vec()
    }

    /// Release transient scratch memory across all four sub-engines.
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
        state.release_scratch();
    }
}
