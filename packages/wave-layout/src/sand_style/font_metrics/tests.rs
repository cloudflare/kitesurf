use super::*;

#[test]
fn default_metrics_keep_todays_ratios() {
    use sand::computed::{FontStyle, WritingMode};
    let request = FontRequest {
        families: &[],
        size: 16.0,
        weight: 400.0,
        stretch: 100.0,
        style: FontStyle::Normal,
        writing_mode: WritingMode::HorizontalTb,
    };
    let metrics = sand::dom::DefaultFontMetrics.relative_metrics(request);
    assert_eq!(metrics, FontRelativeMetrics::default());
}
