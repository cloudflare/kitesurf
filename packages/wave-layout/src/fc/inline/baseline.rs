// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `vertical-align` offsets, accumulated through nested inline boxes.

use crate::style_extract::VerticalAlign;

/// Font metrics of the box an inline is aligned in.
#[derive(Clone, Copy, Default)]
pub(super) struct ParentMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub x_height: f32,
    pub font_size: f32,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum LineEdge {
    #[default]
    None,
    Top,
    Bottom,
}

/// How far a box's baseline sits below its line's root baseline.
/// `top` and `bottom` align against the finished line, so they start a new reference that the
/// box's descendants shift from.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct BaselineShift {
    shift: f32,
    /// Leading-inclusive extent of the `top` or `bottom` aligned box on that side.
    metric: f32,
    edge: LineEdge,
}

/// Leading-inclusive extents of an inline box above and below its baseline.
#[derive(Clone, Copy, Default)]
pub(super) struct BoxExtents {
    pub over: f32,
    pub under: f32,
    pub line_height: f32,
}

impl BaselineShift {
    /// The shift of a child box aligned in a box that has this shift.
    pub fn child(
        self,
        valign: VerticalAlign,
        extents: BoxExtents,
        parent: impl FnOnce() -> ParentMetrics,
    ) -> Self {
        let BoxExtents {
            over,
            under,
            line_height,
        } = extents;
        let own = match valign {
            VerticalAlign::Baseline => 0.0,
            VerticalAlign::Sub => parent().font_size / 5.0 + 1.0,
            VerticalAlign::Super => -(parent().font_size / 3.0 + 1.0),
            VerticalAlign::Length(px) => -px,
            VerticalAlign::Percent(pct) => -pct * line_height,
            VerticalAlign::Calc { px, pct } => -(px + pct * line_height),
            VerticalAlign::Middle => (over - under - parent().x_height) * 0.5,
            VerticalAlign::TextTop => over - parent().ascent,
            VerticalAlign::TextBottom => parent().descent - under,
            VerticalAlign::Top => return Self::at_line_edge(LineEdge::Top, over),
            VerticalAlign::Bottom => return Self::at_line_edge(LineEdge::Bottom, under),
        };
        Self {
            shift: self.shift + own,
            ..self
        }
    }

    fn at_line_edge(edge: LineEdge, metric: f32) -> Self {
        Self {
            shift: 0.0,
            metric,
            edge,
        }
    }

    /// The offset from the root baseline of a line with these extents.
    pub fn resolve(self, line_ascent: f32, line_descent: f32) -> f32 {
        match self.edge {
            LineEdge::None => self.shift,
            LineEdge::Top => self.shift + self.metric - line_ascent,
            LineEdge::Bottom => self.shift + line_descent - self.metric,
        }
    }
}

/// Extents of a line, grown by each box on it.
#[derive(Default)]
pub(super) struct LineExtents {
    baseline: Option<(f32, f32)>,
    top: f32,
    bottom: f32,
}

impl LineExtents {
    pub fn new(root: Option<(f32, f32)>) -> Self {
        Self {
            baseline: root,
            ..Self::default()
        }
    }

    pub fn add(&mut self, base: BaselineShift, over: f32, under: f32) {
        match base.edge {
            LineEdge::None => {
                let (over, under) = (over - base.shift, under + base.shift);
                let grown = self
                    .baseline
                    .map_or((over, under), |(a, d)| (a.max(over), d.max(under)));
                self.baseline = Some(grown);
            }
            LineEdge::Top => self.top = self.top.max(base.metric + under + base.shift),
            LineEdge::Bottom => self.bottom = self.bottom.max(base.metric + over - base.shift),
        }
    }

    /// The ascent and descent once the `top` and `bottom` aligned boxes fit as well.
    pub fn finish(self) -> (f32, f32) {
        let (mut ascent, mut descent) = self.baseline.unwrap_or_default();
        descent = descent.max(self.top - ascent);
        ascent = ascent.max(self.bottom - descent);
        (ascent, descent)
    }
}
