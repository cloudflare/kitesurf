use super::*;

fn assert_close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1e-3,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn intrinsic_size_one_sided_and_cover_contain_match_css_backgrounds() {
    let area = [80.0, 100.0];
    let only_w = IntrinsicSize::from_provider(60.0, 0.0);
    assert_eq!(only_w.auto(area), [60.0, 100.0]);
    assert_eq!(only_w.cover_or_contain(area, false), [80.0, 100.0]);
    assert_eq!(only_w.cover_or_contain(area, true), [80.0, 100.0]);
    assert_close(only_w.explicit_auto_axis(50.0, false, area), 60.0);
    assert_close(only_w.explicit_auto_axis(50.0, true, area), 100.0);

    let only_h = IntrinsicSize::from_provider(0.0, 60.0);
    assert_eq!(only_h.auto(area), [80.0, 60.0]);
    assert_eq!(only_h.cover_or_contain(area, false), [80.0, 100.0]);
    assert_eq!(only_h.cover_or_contain(area, true), [80.0, 100.0]);
    assert_close(only_h.explicit_auto_axis(50.0, true, area), 60.0);
    assert_close(only_h.explicit_auto_axis(50.0, false, area), 80.0);

    let ratio = IntrinsicSize::from_provider(-(4.0 / 6.0), 0.0);
    let contain = ratio.cover_or_contain(area, false);
    assert_close(contain[0], 200.0 / 3.0);
    assert_close(contain[1], 100.0);
    let cover = ratio.cover_or_contain(area, true);
    assert_close(cover[0], 80.0);
    assert_close(cover[1], 120.0);
}
