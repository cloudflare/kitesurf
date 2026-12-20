// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compile-time engine backend seam (`blitz` default vs. `engine-wave`).

// Seam types stay unused on the default `blitz` path when `engine-wave` is disabled.
#![allow(dead_code)]

#[cfg(all(test, feature = "engine-wave"))]
mod parity_tests;

/// Identifies which DOM/layout/paint backend was compiled into this binary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EngineBackend {
    #[cfg(feature = "blitz")]
    Blitz,
    #[cfg(feature = "engine-wave")]
    Wave,
}

impl EngineBackend {
    /// Returns the active backend for this build.
    #[cfg(all(feature = "blitz", not(feature = "engine-wave")))]
    pub(crate) const ACTIVE: Self = Self::Blitz;

    /// Returns the active backend when `engine-wave` is selected.
    #[cfg(feature = "engine-wave")]
    pub(crate) const ACTIVE: Self = Self::Wave;

    /// Short diagnostic name exposed for parity and benchmark reporting.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            #[cfg(feature = "blitz")]
            Self::Blitz => "blitz",
            #[cfg(feature = "engine-wave")]
            Self::Wave => "wave",
        }
    }
}

/// Complete clean-room engine instance owning DOM, text, layout, and paint state.
#[cfg(feature = "engine-wave")]
pub(crate) struct WaveEngineState {
    pub(crate) dom: wave_dom::Document,
    pub(crate) text: wave_text::TextContext,
    pub(crate) layout: wave_layout::LayoutEngine,
    pub(crate) paint: wave_paint::DisplayListBuilder,
}

#[cfg(feature = "engine-wave")]
impl WaveEngineState {
    /// Construct an empty `about:blank` engine instance.
    pub(crate) fn new() -> Self {
        Self {
            dom: wave_dom::Document::new(),
            text: wave_text::TextContext::new(),
            layout: wave_layout::LayoutEngine::new(),
            paint: wave_paint::DisplayListBuilder::new(),
        }
    }

    /// Parse an HTML document at `base_url` with the given viewport dimensions.
    pub(crate) fn from_html(html: &str, base_url: &str, width: f32, height: f32) -> Self {
        let url =
            url::Url::parse(base_url).unwrap_or_else(|_| url::Url::parse("about:blank").unwrap());
        let viewport = wave_dom::Viewport {
            width,
            height,
            hidpi_scale: 1.0,
        };
        Self {
            dom: wave_dom::Document::parse_html(html, url, viewport),
            text: wave_text::TextContext::new(),
            layout: wave_layout::LayoutEngine::new(),
            paint: wave_paint::DisplayListBuilder::new(),
        }
    }

    /// Resolve styles (Stylo 0.25) and run CSS layout into the fragment tree.
    pub(crate) fn resolve_layout(&mut self) {
        self.dom.resolve_styles();
        self.layout.layout_document(&self.dom, &mut self.text);
    }

    /// Query the first descendant element matching `selector`.
    pub(crate) fn query_selector(
        &self,
        selector: &str,
    ) -> Result<Option<wave_dom::NodeId>, String> {
        self.dom.query_selector(self.dom.root(), selector)
    }

    /// Query all descendant elements matching `selector`.
    pub(crate) fn query_selector_all(
        &self,
        selector: &str,
    ) -> Result<Vec<wave_dom::NodeId>, String> {
        self.dom.query_selector_all(self.dom.root(), selector)
    }

    /// Return viewport-space bounding client rect `(x, y, width, height)` for `node`.
    pub(crate) fn bounding_rect(&self, node: wave_dom::NodeId) -> Option<(f32, f32, f32, f32)> {
        self.layout
            .bounding_client_rect(node)
            .map(|r| (r.x, r.y, r.width, r.height))
    }

    /// Encode the current viewport into a KSC0 v19 binary scene stream.
    pub(crate) fn render_ksc0_scene(&mut self, emit_parts: bool) -> Vec<u8> {
        let vp = self.dom.viewport();
        let clip = wave_layout::geometry::PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: vp.width,
            height: vp.height,
        };
        let mut sink = wave_paint::ksc0_sink::Ksc0Sink::new(
            vp.width.max(1.0) as u32,
            vp.height.max(1.0) as u32,
            emit_parts,
        );
        let default_font = self
            .text
            .fonts
            .resolve(
                &[],
                wave_text::fonts::GenericFamily::Serif,
                400.0,
                wave_text::fonts::FontStyle::Normal,
                None,
            )
            .or_else(|| wave_text::fonts::FontId::from_index(0));
        if let Some(font_id) = default_font {
            if let Some((bytes, face_index)) = self.text.fonts.font_data(font_id) {
                sink.set_form_control_font(font_id.index(), bytes.to_vec(), face_index);
            }
        }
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
        #[cfg(feature = "engine-wave")]
        assert_eq!(EngineBackend::ACTIVE.as_str(), "wave");
        #[cfg(all(feature = "blitz", not(feature = "engine-wave")))]
        assert_eq!(EngineBackend::ACTIVE.as_str(), "blitz");
    }

    #[cfg(feature = "engine-wave")]
    #[test]
    fn wave_engine_state_initializes_and_releases_scratch() {
        let mut state = super::WaveEngineState::new();
        state.release_scratch();
    }
}
