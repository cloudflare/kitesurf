use super::PhysicalRect;

#[test]
fn pixel_snapping_rounds_edges_and_keeps_thin_boxes_visible() {
    let snap = |x, width| {
        let rect = PhysicalRect {
            x,
            y: 0.0,
            width,
            height: 1.0,
        }
        .pixel_snapped();
        (rect.x, rect.width)
    };
    // A 20.3px box at 10.4 covers 21 columns, and a 20px one at 10.5 covers 20.
    assert_eq!(snap(10.4, 20.3), (10.0, 21.0));
    assert_eq!(snap(10.5, 20.0), (11.0, 20.0));
    assert_eq!(snap(-0.5, 1.0), (0.0, 1.0));
    assert_eq!(snap(10.1, 0.2), (10.0, 1.0));
    assert_eq!(snap(10.1, 0.0), (10.0, 0.0));
}
