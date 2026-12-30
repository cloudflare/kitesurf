use super::Easing;
use crate::limits::StyleLimits;

fn parse(text: &str) -> Option<Easing> {
    Easing::parse(text, &StyleLimits::default())
}

fn output(text: &str, progress: f64, before: bool) -> f64 {
    parse(text).expect(text).output(progress, before)
}

fn assert_close(got: f64, expected: f64) {
    assert!(
        (got - expected).abs() < 1e-3,
        "got {got}, expected {expected}"
    );
}

#[test]
fn easing_output_matches_css_easing() {
    assert_close(output("linear", 0.3, false), 0.3);
    assert_close(output("ease", 0.5, false), 0.8024);
    assert_close(output("ease-in", 0.5, false), 0.3154);
    assert_close(output("ease-out", 0.5, false), 0.6846);
    assert_close(output("ease-in-out", 0.5, false), 0.5);
    assert_close(output("cubic-bezier(0, 0, 1, 1)", 1.5, false), 1.5);
    assert_close(output("steps(4, jump-end)", 0.3, false), 0.25);
    assert_close(output("steps(4, jump-end)", 1.0, false), 1.0);
    assert_close(output("steps(4, jump-start)", 0.0, false), 0.25);
    assert_close(output("steps(4, jump-start)", 0.0, true), 0.0);
    assert_close(output("steps(2, jump-none)", 0.6, false), 1.0);
    assert_close(output("steps(1, jump-both)", 0.5, false), 0.5);
    assert_close(output("linear(0, 0.5 25%, 1)", 0.25, false), 0.5);
    assert_close(output("linear(0, 0.5 25%, 1)", 0.625, false), 0.75);
}

#[test]
fn invalid_easing_is_rejected() {
    assert!(parse("cubic-bezier(2, 0, 1, 1)").is_none());
    assert!(parse("steps(0)").is_none());
    assert!(parse("steps(1, jump-none)").is_none());
    assert!(parse("linear()").is_none());
}
