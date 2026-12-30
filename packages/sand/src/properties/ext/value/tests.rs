use crate::properties::ext::{render_text, row};
use crate::properties::PropertyId;

#[test]
fn linear_percentages_stay_finite() {
    let row = row(PropertyId::AnimationTimingFunction).unwrap();
    let text = render_text(row, "linear(0, 1 3.4028234e38%)").unwrap();
    assert!(
        !text.contains("infinity") && !text.contains("NaN"),
        "{text}"
    );
    assert_eq!(
        render_text(row, "linear(0, 1 50%)").as_deref(),
        Some("linear(0 0%, 1 50%)")
    );
}
