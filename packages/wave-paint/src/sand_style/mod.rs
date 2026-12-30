// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Reads what paint needs from a style that Sand computed.
#![allow(dead_code)]

pub mod backgrounds;
pub mod borders;
pub mod box_styles;
pub mod canvas;
pub mod clip_path;
pub mod effects;
pub mod filters_text;
pub mod form_controls;
pub mod highlight;
pub mod host_geometry;
pub mod host_paint;
pub mod inline_boxes;
pub mod inline_text;
pub mod interaction;
pub mod masks;
pub mod replaced;
pub mod stacking;
pub mod svg;
pub mod tables;
pub mod text_clip;
pub mod text_runs;

use sand::computed::{ColorRef, LengthPct, StyleId, StylePool};

use crate::Rgba8;

/// The 8-bit color of `color`, where `currentcolor` is the `color` of `style`.
pub(crate) fn resolve_color(pool: &StylePool, style: StyleId, color: ColorRef) -> Rgba8 {
    let color = if color == ColorRef::CURRENT {
        current_color(pool, style)
    } else {
        color
    };
    Rgba8(pool.color_rgba8(color).0)
}

/// The `color` value of `style`.
pub fn current_color(pool: &StylePool, style: StyleId) -> ColorRef {
    pool.paint(pool.get(style).paint).color
}

/// `value` in px, with percentages taken of `basis`.
pub(crate) fn resolve_length(pool: &StylePool, value: LengthPct, basis: f32) -> f32 {
    match value {
        LengthPct::Px(px) => px,
        LengthPct::Pct(pct) => basis * pct / 100.0,
        LengthPct::Calc { px, pct } => px + basis * pct / 100.0,
        LengthPct::Expr(id) => pool.resolve_calc_expr(id, basis),
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use sand::cascade::resolve_document;
    use sand::computed::{StyleId, StylePool};
    use sand::dom::{DefaultFontMetrics, DefaultMediaEnv, TestDom};
    use sand::{DomView, SandConfig};
    use style::properties::ComputedValues;
    use style::servo_arc::Arc;
    use wave_dom::Document;

    /// One `<div style="declarations">` styled by Sand, passed to `read`.
    pub fn with_sand<R>(declarations: &str, read: impl FnOnce(&StylePool, StyleId) -> R) -> R {
        let mut dom = TestDom::new();
        let div = dom.create_element("div");
        dom.set_attr(div, "style", declarations);
        dom.append_child(dom.root(), div);
        let config = SandConfig::default();
        let media = DefaultMediaEnv::default();
        let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[]);
        read(&styles.pool, styles.style_for(1))
    }

    /// The same `<div>` styled by Stylo, with its document.
    pub fn stylo(declarations: &str) -> (Document, Arc<ComputedValues>) {
        use markup5ever::LocalName;
        use wave_dom::element::NamespaceId;
        let mut doc = Document::new();
        let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let attr = LocalName::from("style");
        doc.set_attr(div, attr, NamespaceId::None, None, declarations);
        doc.append_child(doc.root(), div);
        doc.resolve_styles();
        let computed = doc.computed_style(div).expect("computed style");
        (doc, computed)
    }
}
