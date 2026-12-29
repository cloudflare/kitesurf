use super::CounterStyleKind as Style;
use super::{format_counter_value, AuthorCounterStyles, MarkerStyle};
use wave_dom::Document;

#[test]
fn predefined_styles_and_ranges() {
    assert_eq!(format_counter_value(1, Style::Armenian), "Ա");
    assert_eq!(format_counter_value(11, Style::Armenian), "ԺԱ");
    assert_eq!(format_counter_value(10_000, Style::Armenian), "10000");
    assert_eq!(format_counter_value(2, Style::Georgian), "ბ");
    assert_eq!(format_counter_value(10, Style::Georgian), "ი");
    assert_eq!(format_counter_value(400, Style::Georgian), "ჳ");
    assert_eq!(format_counter_value(10_000, Style::Georgian), "ჵ");
    assert_eq!(format_counter_value(19_999, Style::Georgian), "ჵჰშჟთ");
    assert_eq!(format_counter_value(20_000, Style::Georgian), "20000");
    assert_eq!(format_counter_value(24, Style::LowerGreek), "ω");
    assert_eq!(format_counter_value(25, Style::LowerGreek), "αα");
    assert_eq!(format_counter_value(0, Style::LowerGreek), "0");
}

#[test]
fn generated_counter_text_joins_every_value() {
    let mut resolver = super::CounterResolver::new();
    for value in 0..1000 {
        resolver.counters.push(super::ActiveCounter {
            name: Box::from("c"),
            value,
            depth: value as u32,
            reversed: false,
            is_own: true,
        });
    }
    let out = resolver.format_counters("c", "é|", |value| value.to_string());
    let expected = (0..1000)
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join("é|");
    assert_eq!(out, expected);
    let short = super::CounterResolver::new();
    assert_eq!(
        short.format_counters("c", "|", |value| value.to_string()),
        "0"
    );
    let mut two = super::CounterResolver::new();
    for (depth, value) in [(0, 1), (1, 2)] {
        two.counters.push(super::ActiveCounter {
            name: Box::from("c"),
            value,
            depth,
            reversed: false,
            is_own: true,
        });
    }
    assert_eq!(
        two.format_counters("c", "|", |value| value.to_string()),
        "1|2"
    );
}

#[test]
fn undefined_names_mark_items_in_decimal() {
    let style = MarkerStyle::from_name("not-a-counter-style");
    let doc = Document::new();
    let text = super::format_marker(&style, 5, &mut AuthorCounterStyles::new(&doc));
    assert_eq!(text.as_deref(), Some("5. "));
}
