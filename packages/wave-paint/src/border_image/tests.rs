use super::{non_positive, tile_axis, RepeatMode};

#[test]
fn non_finite_axis_and_rects_are_rejected() {
    assert!(non_positive(f32::NAN));
    assert!(non_positive(f32::INFINITY));
    assert!(non_positive(0.0));
    assert!(!non_positive(1.0));
    assert_eq!(tile_axis(RepeatMode::Repeat, 0.0, f32::NAN, 10.0).count, 0);
    assert_eq!(tile_axis(RepeatMode::Repeat, 0.0, 100.0, f32::NAN).count, 1);
    assert_eq!(tile_axis(RepeatMode::Repeat, 0.0, 100.0, 10.0).count, 10);
}
