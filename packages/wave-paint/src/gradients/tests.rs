use super::*;

fn assert_close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1e-3,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn normalize_stops_preserves_out_of_range_offsets_and_keeps_all() {
    let red = Rgba8::new(255, 0, 0, 255);
    let blue = Rgba8::new(0, 0, 255, 255);
    let stops = normalize_stops(vec![(Some(0.0), red), (Some(2.0), blue)]);
    assert_eq!(stops.len(), 2);
    assert_close(stops[0].offset, 0.0);
    assert_close(stops[1].offset, 2.0);
    let negative = normalize_stops(vec![(Some(-0.5), red), (Some(0.5), blue)]);
    assert_close(negative[0].offset, -0.5);
    assert_close(negative[1].offset, 0.5);
    let many: Vec<(Option<f32>, Rgba8)> = (0..300)
        .map(|index| (Some(index as f32 / 300.0), red))
        .collect();
    assert_eq!(normalize_stops(many).len(), 300);
}
