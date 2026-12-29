use super::StyleLimits;

#[test]
fn reduced_by_keeps_selector_depth_until_nesting_runs_out() {
    let limits = StyleLimits::default();
    let nested = limits.reduced_by(128);
    assert_eq!(nested.max_nesting_depth, 128);
    assert_eq!(nested.max_selector_depth, 128);
    assert_eq!(limits.reduced_by(200).max_selector_depth, 56);
    assert_eq!(limits.reduced_by(300).max_selector_depth, 0);
}
