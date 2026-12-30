use super::{rewrite_legacy_widget_pseudo_rules, SheetScan};

#[test]
fn repeated_thumb_pseudo_without_braces_stays_linear() {
    use std::time::Instant;
    let css = "::-webkit-slider-thumb".repeat(4_800);
    assert!(css.len() > 100_000);
    let scan = SheetScan::of(&css);
    assert_eq!(scan.thumb_at.len(), 4_800);
    let started = Instant::now();
    assert_eq!(
        rewrite_legacy_widget_pseudo_rules(&css, &scan.thumb_at),
        None
    );
    let elapsed = started.elapsed();
    assert!(elapsed.as_secs_f64() < 1.0, "brace scan took {elapsed:?}");
}

#[test]
fn thumb_rule_rewrite_is_preserved() {
    let css = "input::-webkit-slider-thumb { background-color: red; }";
    let scan = SheetScan::of(css);
    let out = rewrite_legacy_widget_pseudo_rules(css, &scan.thumb_at).expect("rewrite");
    assert!(out.ends_with("\ninput { accent-color: red; }"), "{out}");
    assert_eq!(
        rewrite_legacy_widget_pseudo_rules("a { color: red }", &[]),
        None
    );
}

#[test]
fn nested_thumb_rules_without_a_colour_add_nothing() {
    let css = "::-webkit-slider-thumb{".repeat(2_000) + "}";
    let scan = SheetScan::of(&css);
    assert_eq!(scan.thumb_at.len(), 2_000);
    assert_eq!(
        rewrite_legacy_widget_pseudo_rules(&css, &scan.thumb_at),
        None
    );
}

#[test]
fn thumb_rule_inside_media_is_rewritten() {
    let css = "@media (min-width: 1px) { input::-webkit-slider-thumb \
            { background-color: red; } }";
    let scan = SheetScan::of(css);
    let out = rewrite_legacy_widget_pseudo_rules(css, &scan.thumb_at).expect("rewrite");
    assert!(out.ends_with("\ninput { accent-color: red; }"), "{out}");
}
