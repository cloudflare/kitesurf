use super::*;
use std::num::NonZeroU32;

#[test]
fn next_from_terminates_at_huge_coordinates() {
    let mut doc = Document::from_html("<!doctype html><p>x</p>");
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    engine.layout_document(&doc, &mut text);
    let walk = Walk {
        mode: WritingMode::HorizontalTb,
        is_forward: true,
    };
    let from = Stop {
        line: None,
        holder: FragmentId(NonZeroU32::new(1).unwrap()),
        near: 1e8 - 30.0,
        far: 1e8,
        start: 0.0,
        end: 100.0,
    };
    assert!(engine.next_from(&doc, &walk, &from, 0.0).is_none());
    let infinite = Stop {
        far: f32::INFINITY,
        ..from
    };
    assert!(engine.next_from(&doc, &walk, &infinite, 0.0).is_none());
}
