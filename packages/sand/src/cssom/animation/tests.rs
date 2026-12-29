use super::*;

#[test]
fn parses_keyframes_with_lists_and_aliases() {
    let limits = StyleLimits::default();
    let src = "@keyframes spin { from { opacity: 0; } 50%, 75% { opacity: 0.5; } \
                   to { opacity: 1 !important; } } @media screen { .x { color: red; } }";
    let rules = parse_keyframes(src, &limits);
    assert_eq!(rules.len(), 1);
    let keyframes = &rules[0];
    assert_eq!(keyframes.name, "spin");
    assert_eq!(keyframes.stops.len(), 4);
    let offsets: Vec<f32> = keyframes.stops.iter().map(|s| s.offset).collect();
    assert_eq!(offsets, vec![0.0, 0.5, 0.75, 1.0]);
    assert_eq!(
        keyframes.stops[0].decls.as_ref(),
        [("opacity".to_string(), "0".to_string())].as_slice()
    );
    assert_eq!(
        keyframes.stops[3].decls.as_ref(),
        [("opacity".to_string(), "1".to_string())].as_slice()
    );
}

#[test]
fn keeps_many_repeated_keyframe_offsets_and_shares_decls() {
    let limits = StyleLimits::default();
    let count = 4096 + 128;
    let offsets = vec!["0%"; count].join(", ");
    let src = format!("@keyframes dup {{ {offsets} {{ opacity: 0; }} }}");
    let rules = parse_keyframes(&src, &limits);
    assert_eq!(rules.len(), 1);
    let stops = &rules[0].stops;
    assert_eq!(stops.len(), count);
    assert!(stops.iter().all(|stop| stop.offset == 0.0));
    let decls = &stops[0].decls;
    assert!(stops.iter().all(|stop| Arc::ptr_eq(decls, &stop.decls)));
    assert_eq!(
        decls.as_ref(),
        [("opacity".to_string(), "0".to_string())].as_slice()
    );
}

#[test]
fn keyframe_unquote_preserves_escaped_trailing_quote() {
    let limits = StyleLimits::default();
    let rules = parse_keyframes(
        "@keyframes \"\\\"foo\\\"\" { from { opacity: 0; } }",
        &limits,
    );
    assert_eq!(rules[0].name, "\"foo\"");
    let quoted = parse_keyframes("@keyframes \"Arial\" { from { opacity: 0; } }", &limits);
    assert_eq!(quoted[0].name, "Arial");
}

#[test]
fn keyframe_name_is_decoded_and_values_are_stored_closed() {
    let limits = StyleLimits::default();
    let rules = parse_keyframes("@keyframes \"a\\\"b\" { from { opacity: 0; } }", &limits);
    assert_eq!(rules[0].name, "a\"b");
    let closed = parse_keyframes("@keyframes k { from { opacity: \"a; } }", &limits);
    assert_eq!(closed[0].stops[0].decls[0].1, "\"a; } }\"");
    let invalid = parse_keyframes("@keyframes k { from { opacity: calc(1 } }", &limits);
    assert!(invalid[0].stops[0].decls.is_empty());
    let valid = parse_keyframes("@keyframes k { from { opacity: calc(1); } }", &limits);
    assert_eq!(valid[0].stops[0].decls[0].1, "calc(1)");
}

#[test]
fn keyframe_offsets_skip_comment_commas() {
    let limits = StyleLimits::default();
    let rules = parse_keyframes("@keyframes k { 50% /* , */, 75% { opacity: 0; } }", &limits);
    let offsets: Vec<f32> = rules[0].stops.iter().map(|s| s.offset).collect();
    assert_eq!(offsets, vec![0.5, 0.75]);
    let bad = parse_keyframes(
        "@keyframes k { 50% /* , */, bogus { opacity: 0; } }",
        &limits,
    );
    assert!(bad[0].stops.is_empty());
}

#[test]
fn keyframes_reject_out_of_range_spaced_pct_and_invalid_lists() {
    let limits = StyleLimits::default();
    let bad = parse_keyframes(
        "@keyframes k { -10% { opacity: 0; } 150% { opacity: 1; } 50 % { opacity: 0.5; } \
             from, bogus { opacity: 0; } 50% { opacity: 0.25; } }",
        &limits,
    );
    assert_eq!(bad[0].stops.len(), 1);
    assert_eq!(bad[0].stops[0].offset, 0.5);
    assert_eq!(bad[0].stops[0].decls[0].1, "0.25");
}
