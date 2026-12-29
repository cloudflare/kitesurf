use std::mem::size_of;

use super::*;

fn box_id(index: u32) -> BoxId {
    BoxId::from_index(index).expect("box id")
}

#[test]
fn marks_are_bits_and_follow_their_boxes() {
    let mut marks = Marks::default();
    assert!(marks.is_empty());
    marks.set(box_id(1));
    marks.set(box_id(70));
    assert!(marks.is_set(box_id(1)));
    assert!(marks.is_set(box_id(70)));
    assert!(!marks.is_set(box_id(2)));
    marks.clear(box_id(1));
    assert!(!marks.is_set(box_id(1)));
    assert!(marks.is_set(box_id(70)));
    marks.keep_boxes(|id| match id.index() {
        70 => Some(box_id(3)),
        _ => None,
    });
    assert!(!marks.is_set(box_id(70)));
    assert!(marks.is_set(box_id(3)));
    assert!(!marks.is_set(box_id(1)));
}

#[test]
fn a_request_keeps_only_what_it_asks() {
    assert!(size_of::<Request>() <= 24);
}
