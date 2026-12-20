// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

//! Paint sink scaffolding for the Kitesurf engine.

use ks_dom::NodeId;
use ks_layout::geometry::PhysicalRect;

/// Eight-bit red, green, blue, and alpha color.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Rgba8(pub [u8; 4]);

/// Kind of node part being painted.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum PaintPartKind {
    #[default]
    Background,
    Border,
    Text,
    Image,
    Svg,
    FormControl,
    Canvas,
}

/// Clip region applied to subsequent paint operations.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClipShape {
    Rect(PhysicalRect),
    RoundedRect { rect: PhysicalRect, radii: [f32; 4] },
}

/// Target receiving paint commands.
pub trait PaintSink {
    fn push_transform(&mut self, matrix: [f64; 6]);
    fn pop_transform(&mut self);
    fn push_clip(&mut self, clip: ClipShape);
    fn pop_clip(&mut self);
    fn push_opacity(&mut self, alpha: f32);
    fn pop_opacity(&mut self);
    fn fill_rect(&mut self, rect: PhysicalRect, color: Rgba8);
    fn begin_part(&mut self, node: NodeId, part: PaintPartKind);
    fn end_part(&mut self);
}

/// Paint sink that discards every command.
#[derive(Clone, Copy, Debug, Default)]
pub struct NullSink;

impl NullSink {
    /// Create a null sink.
    pub fn new() -> Self {
        Self
    }
}

impl PaintSink for NullSink {
    fn push_transform(&mut self, _matrix: [f64; 6]) {}
    fn pop_transform(&mut self) {}
    fn push_clip(&mut self, _clip: ClipShape) {}
    fn pop_clip(&mut self) {}
    fn push_opacity(&mut self, _alpha: f32) {}
    fn pop_opacity(&mut self) {}
    fn fill_rect(&mut self, _rect: PhysicalRect, _color: Rgba8) {}
    fn begin_part(&mut self, _node: NodeId, _part: PaintPartKind) {}
    fn end_part(&mut self) {}
}

/// Display list builder stub.
#[derive(Clone, Copy, Debug, Default)]
pub struct DisplayListBuilder;

impl DisplayListBuilder {
    /// Create an empty display list builder.
    pub fn new() -> Self {
        Self
    }

    /// Release transient builder scratch storage.
    pub fn release_scratch(&mut self) {}
}

impl PaintSink for DisplayListBuilder {
    fn push_transform(&mut self, _matrix: [f64; 6]) {}
    fn pop_transform(&mut self) {}
    fn push_clip(&mut self, _clip: ClipShape) {}
    fn pop_clip(&mut self) {}
    fn push_opacity(&mut self, _alpha: f32) {}
    fn pop_opacity(&mut self) {}
    fn fill_rect(&mut self, _rect: PhysicalRect, _color: Rgba8) {}
    fn begin_part(&mut self, _node: NodeId, _part: PaintPartKind) {}
    fn end_part(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::{ClipShape, DisplayListBuilder, NullSink, PaintPartKind, PaintSink, Rgba8};
    use ks_dom::NodeId;
    use ks_layout::geometry::PhysicalRect;

    #[derive(Clone, Debug, PartialEq)]
    enum Event {
        PushTransform([f64; 6]),
        PopTransform,
        PushClip(ClipShape),
        PopClip,
        PushOpacity(f32),
        PopOpacity,
        FillRect(PhysicalRect, Rgba8),
        BeginPart(NodeId, PaintPartKind),
        EndPart,
    }

    #[derive(Default)]
    struct RecordingSink {
        events: Vec<Event>,
    }

    impl PaintSink for RecordingSink {
        fn push_transform(&mut self, matrix: [f64; 6]) {
            self.events.push(Event::PushTransform(matrix));
        }

        fn pop_transform(&mut self) {
            self.events.push(Event::PopTransform);
        }

        fn push_clip(&mut self, clip: ClipShape) {
            self.events.push(Event::PushClip(clip));
        }

        fn pop_clip(&mut self) {
            self.events.push(Event::PopClip);
        }

        fn push_opacity(&mut self, alpha: f32) {
            self.events.push(Event::PushOpacity(alpha));
        }

        fn pop_opacity(&mut self) {
            self.events.push(Event::PopOpacity);
        }

        fn fill_rect(&mut self, rect: PhysicalRect, color: Rgba8) {
            self.events.push(Event::FillRect(rect, color));
        }

        fn begin_part(&mut self, node: NodeId, part: PaintPartKind) {
            self.events.push(Event::BeginPart(node, part));
        }

        fn end_part(&mut self) {
            self.events.push(Event::EndPart);
        }
    }

    fn exercise_sink(sink: &mut dyn PaintSink, node: NodeId, rect: PhysicalRect) {
        sink.push_transform([1.0, 0.0, 0.0, 1.0, 5.0, 6.0]);
        sink.push_clip(ClipShape::Rect(rect));
        sink.push_opacity(0.5);
        sink.begin_part(node, PaintPartKind::Text);
        sink.fill_rect(rect, Rgba8([1, 2, 3, 4]));
        sink.end_part();
        sink.pop_opacity();
        sink.pop_clip();
        sink.pop_transform();
    }

    #[test]
    fn recording_sink_observes_calls_in_order() {
        let node = NodeId::from_index(0).expect("zero index maps to a node id");
        let rect = PhysicalRect {
            x: 1.0,
            y: 2.0,
            width: 30.0,
            height: 40.0,
        };
        let color = Rgba8([1, 2, 3, 4]);
        let mut sink = RecordingSink::default();
        sink.push_transform([1.0, 0.0, 0.0, 1.0, 5.0, 6.0]);
        sink.push_clip(ClipShape::Rect(rect));
        sink.push_clip(ClipShape::RoundedRect {
            rect,
            radii: [1.0, 2.0, 3.0, 4.0],
        });
        sink.push_opacity(0.5);
        sink.begin_part(node, PaintPartKind::Background);
        sink.fill_rect(rect, color);
        sink.end_part();
        sink.pop_opacity();
        sink.pop_clip();
        sink.pop_clip();
        sink.pop_transform();
        let expected = vec![
            Event::PushTransform([1.0, 0.0, 0.0, 1.0, 5.0, 6.0]),
            Event::PushClip(ClipShape::Rect(rect)),
            Event::PushClip(ClipShape::RoundedRect {
                rect,
                radii: [1.0, 2.0, 3.0, 4.0],
            }),
            Event::PushOpacity(0.5),
            Event::BeginPart(node, PaintPartKind::Background),
            Event::FillRect(rect, color),
            Event::EndPart,
            Event::PopOpacity,
            Event::PopClip,
            Event::PopClip,
            Event::PopTransform,
        ];
        assert_eq!(sink.events, expected);
    }

    #[test]
    fn null_sink_and_builder_accept_paint_calls() {
        let node = NodeId::from_index(1).expect("index maps to a node id");
        let rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 20.0,
        };
        let mut null = NullSink::new();
        exercise_sink(&mut null, node, rect);
        let mut builder = DisplayListBuilder::new();
        exercise_sink(&mut builder, node, rect);
        builder.release_scratch();
    }
}
