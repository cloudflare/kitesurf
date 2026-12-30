use super::*;

fn parse_grid_template_areas(input: &str) -> Option<Vec<GridTemplateArea>> {
    super::parse_grid_template_areas(input, &StyleLimits::default()).map(|(a, _, _)| a)
}

fn eval() -> (EvalContext, StyleLimits) {
    (EvalContext::default(), StyleLimits::default())
}

fn tracks(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Vec<TrackListItem> {
    match parse_track_list(input, ctx, limits) {
        Some(GridTrackList::Tracks(items)) => items,
        _ => Vec::new(),
    }
}

#[test]
fn parses_track_list_keywords_and_repeats() {
    let (c, l) = eval();
    assert_eq!(parse_track_list("none", &c, &l), Some(GridTrackList::None));
    assert_eq!(
        parse_track_list("subgrid", &c, &l),
        Some(GridTrackList::Subgrid)
    );
    let auto_fill = parse_track_list("repeat(auto-fill, minmax(100px, 1fr))", &c, &l);
    let repeated = vec![TrackSize::MinMax(
        GridTrackBreadth::Px(100.0),
        GridTrackBreadth::Fr(1.0),
    )];
    let expected = GridTrackList::Tracks(vec![TrackListItem::Repeat(
        TrackRepeatCount::AutoFill,
        repeated,
    )]);
    assert_eq!(auto_fill, Some(expected));
    let fixed = parse_track_list("repeat(2, 100px 1fr) 50%", &c, &l);
    let expected = GridTrackList::Tracks(vec![
        TrackListItem::Repeat(
            TrackRepeatCount::Count(2),
            vec![
                TrackSize::Single(GridTrackBreadth::Px(100.0)),
                TrackSize::Single(GridTrackBreadth::Fr(1.0)),
            ],
        ),
        TrackListItem::Track(TrackSize::Single(GridTrackBreadth::Pct(50.0))),
    ]);
    assert_eq!(fixed, Some(expected));
}

#[test]
fn parses_subgrid_with_line_names() {
    let (c, l) = eval();
    let named = parse_track_list("subgrid [a] [b]", &c, &l);
    assert_eq!(named, Some(GridTrackList::Subgrid));
    let repeated = parse_track_list("SUBGRID [a] [b] repeat(2, [c])", &c, &l);
    assert_eq!(repeated, Some(GridTrackList::Subgrid));
    let names = parse_track_list("subgrid repeat(2, [c] [d e]) [g]", &c, &l);
    assert_eq!(names, Some(GridTrackList::Subgrid));
    assert_eq!(parse_track_list("subgrid 1fr", &c, &l), None);
    assert_eq!(parse_track_list("subgrid repeat(2, 1fr)", &c, &l), None);
    assert_eq!(
        parse_track_list(
            "subgrid repeat(auto-fill, [c]) repeat(auto-fill, [d])",
            &c,
            &l
        ),
        None
    );
    assert_eq!(
        parse_track_list("subgrid repeat(auto-fit, [c])", &c, &l),
        None
    );
}

#[test]
fn subgrid_keeps_line_names_and_repeat_counts() {
    let (c, l) = eval();
    let (list, names) = parse_track_named("subgrid [a] [] [b]", &c, &l).unwrap();
    assert_eq!(list, GridTrackList::Subgrid);
    assert_eq!(names, ["a", "", "b"].map(str::to_owned));
    let (list, names) = parse_track_named("subgrid repeat(3, [x])", &c, &l).unwrap();
    assert_eq!(list, GridTrackList::Subgrid);
    assert_eq!(names, ["repeat(3, [x])"].map(str::to_owned));
    let (list, names) = parse_track_named("subgrid repeat(auto-fill, [x])", &c, &l).unwrap();
    assert_eq!(list, GridTrackList::Subgrid);
    assert_eq!(names, ["repeat(auto-fill, [x])"].map(str::to_owned));
}

#[test]
fn parses_fit_content_and_track_sizes() {
    let (c, l) = eval();
    let fit = parse_track_list("fit-content(50%)", &c, &l);
    let expected = GridTrackList::Tracks(vec![TrackListItem::Track(TrackSize::FitContent(
        TrackLength::Pct(50.0),
    ))]);
    assert_eq!(fit, Some(expected));
    let sizes = parse_track_list("auto min-content max-content 2em 3fr", &c, &l);
    let expected = GridTrackList::Tracks(vec![
        TrackListItem::Track(TrackSize::Single(GridTrackBreadth::Auto)),
        TrackListItem::Track(TrackSize::Single(GridTrackBreadth::MinContent)),
        TrackListItem::Track(TrackSize::Single(GridTrackBreadth::MaxContent)),
        TrackListItem::Track(TrackSize::Single(GridTrackBreadth::Px(32.0))),
        TrackListItem::Track(TrackSize::Single(GridTrackBreadth::Fr(3.0))),
    ]);
    assert_eq!(sizes, Some(expected));
    assert_eq!(parse_track_list("minmax(1fr, 10px)", &c, &l), None);
}

#[test]
fn clamps_calc_and_keeps_mixed_lengths() {
    let ctx = EvalContext {
        font_size: 40.0,
        ..EvalContext::default()
    };
    let limits = StyleLimits::default();
    let clamped = tracks("calc(-0.5em + 10px)", &ctx, &limits);
    assert_eq!(
        clamped,
        vec![TrackListItem::Track(TrackSize::Single(
            GridTrackBreadth::Px(0.0)
        ))]
    );
    let resolved = tracks("calc(0.5em + 10px)", &ctx, &limits);
    assert_eq!(
        resolved,
        vec![TrackListItem::Track(TrackSize::Single(
            GridTrackBreadth::Px(30.0)
        ))]
    );
    let mixed = tracks("calc(30% + 40px)", &ctx, &limits);
    assert_eq!(
        mixed,
        vec![TrackListItem::Track(TrackSize::Single(
            GridTrackBreadth::Calc(40.0, 30.0)
        ))]
    );
    let minmax = tracks("minmax(min-content, calc(-0.5em + 10px))", &ctx, &limits);
    assert_eq!(
        minmax,
        vec![TrackListItem::Track(TrackSize::MinMax(
            GridTrackBreadth::MinContent,
            GridTrackBreadth::Px(0.0)
        ))]
    );
    let fit = tracks("fit-content(calc(-0.5em + 10px))", &ctx, &limits);
    assert_eq!(
        fit,
        vec![TrackListItem::Track(TrackSize::FitContent(
            TrackLength::Px(0.0)
        ))]
    );
    assert_eq!(parse_track_list("-10px", &ctx, &limits), None);
    assert_eq!(parse_track_list("fit-content(-10px)", &ctx, &limits), None);
}

#[test]
fn auto_repeat_requires_fixed_tracks() {
    let (c, l) = eval();
    assert_eq!(parse_track_list("repeat(auto-fill, auto)", &c, &l), None);
    assert_eq!(
        parse_track_list("repeat(auto-fit, min-content)", &c, &l),
        None
    );
    let intrinsic = "1px [a] repeat(auto-fill, [b] fit-content(200px) [c]) [d] 3px";
    assert_eq!(parse_track_list(intrinsic, &c, &l), None);
    assert_eq!(
        parse_track_list("repeat(auto-fill, 10px) repeat(auto-fit, 20%)", &c, &l),
        None
    );
    assert_eq!(
        parse_track_list("auto repeat(auto-fill, 10px)", &c, &l),
        None
    );
    let valid = parse_track_list("repeat(auto-fill, minmax(30px, 5fr) [two])", &c, &l);
    let expected = GridTrackList::Tracks(vec![TrackListItem::Repeat(
        TrackRepeatCount::AutoFill,
        vec![TrackSize::MinMax(
            GridTrackBreadth::Px(30.0),
            GridTrackBreadth::Fr(5.0),
        )],
    )]);
    assert_eq!(valid, Some(expected));
    let fixed = parse_track_list("repeat(2, minmax(10px, auto)) [two] 30px", &c, &l);
    assert!(fixed.is_some());
}

#[test]
fn line_names_follow_the_track_grammar() {
    let (c, l) = eval();
    assert_eq!(parse_track_list("[one] 10px [two] [three]", &c, &l), None);
    assert_eq!(parse_track_list("[a] [b] 10px", &c, &l), None);
    assert_eq!(parse_track_list("[auto] 1px", &c, &l), None);
    let empty = parse_track_list("[] 150px [] 1fr []", &c, &l);
    let expected = GridTrackList::Tracks(vec![
        TrackListItem::Track(TrackSize::Single(GridTrackBreadth::Px(150.0))),
        TrackListItem::Track(TrackSize::Single(GridTrackBreadth::Fr(1.0))),
    ]);
    assert_eq!(empty, Some(expected));
}

#[test]
fn repeat_count_accepts_resolved_calc() {
    let (c, l) = eval();
    let items = tracks("repeat(calc(1 + 3 * sign(100em - 1px)), 150px)", &c, &l);
    let expected = vec![TrackListItem::Repeat(
        TrackRepeatCount::Count(4),
        vec![TrackSize::Single(GridTrackBreadth::Px(150.0))],
    )];
    assert_eq!(items, expected);
    assert_eq!(parse_track_list("repeat(2.5, 1fr)", &c, &l), None);
}

#[test]
fn parses_implicit_tracks() {
    let (c, l) = eval();
    assert_eq!(parse_implicit_tracks("auto", &c, &l), Some(Vec::new()));
    assert_eq!(parse_implicit_tracks("auto /**/", &c, &l), Some(Vec::new()));
    let two = parse_implicit_tracks("auto auto", &c, &l);
    assert_eq!(
        two,
        Some(vec![
            TrackSize::Single(GridTrackBreadth::Auto),
            TrackSize::Single(GridTrackBreadth::Auto),
        ])
    );
    let calc = parse_implicit_tracks("calc(2em + 3ex)", &c, &l);
    assert_eq!(
        calc,
        Some(vec![TrackSize::Single(GridTrackBreadth::Px(56.0))])
    );
    assert_eq!(parse_implicit_tracks("1px [a] 1px", &c, &l), None);
    assert_eq!(parse_implicit_tracks("[] 1px []", &c, &l), None);
}

#[test]
fn repeat_count_bounds_and_bad_syntax() {
    let (c, l) = eval();
    assert_eq!(parse_track_list("repeat(0, 1fr)", &c, &l), None);
    let expected = GridTrackList::Tracks(vec![TrackListItem::Repeat(
        TrackRepeatCount::Count(10_000_000),
        vec![TrackSize::Single(GridTrackBreadth::Fr(1.0))],
    )]);
    assert_eq!(
        parse_track_list("repeat(10000000, 1fr)", &c, &l),
        Some(expected.clone())
    );
    assert_eq!(
        parse_track_list("repeat(20000000, 1fr)", &c, &l),
        Some(expected.clone())
    );
    assert_eq!(
        parse_track_list("repeat(9999999999, 1fr)", &c, &l),
        Some(expected)
    );
    assert_eq!(parse_track_list("repeat(2, repeat(2, 1fr))", &c, &l), None);
    assert_eq!(parse_track_list("repeat(auto-fill, 1fr", &c, &l), None);
}

#[test]
fn grid_repeat_and_span_accept_values_above_u16_max() {
    let (c, l) = eval();
    assert!(parse_track_list("repeat(70000, 10px)", &c, &l).is_some());
    assert_eq!(parse_grid_line("span 70000"), Some(GridLine::Span(70000)));
    assert_eq!(
        parse_grid_line("span 9999999999"),
        Some(GridLine::Span(10_000_000))
    );
    assert_eq!(
        parse_grid_line("9999999999"),
        Some(GridLine::Number(10_000_000))
    );
    assert_eq!(
        parse_grid_line("-9999999999"),
        Some(GridLine::Number(-10_000_000))
    );
}

#[test]
fn neg_zero_fr_accepted() {
    let (c, l) = eval();
    assert_eq!(
        parse_track_list("-0fr", &c, &l),
        Some(GridTrackList::Tracks(vec![TrackListItem::Track(
            TrackSize::Single(GridTrackBreadth::Fr(-0.0))
        )]))
    );
}

#[test]
fn accepts_track_lists_over_the_old_cap() {
    let (c, l) = eval();
    let bomb = "repeat(10000, 1px) ".repeat(200);
    assert!(parse_track_list(&bomb, &c, &l).is_some());
    let many = vec!["1px"; 1025].join(" ");
    assert!(parse_track_list(&many, &c, &l).is_some());
    assert!(parse_track_list("repeat(1025, 1px)", &c, &l).is_some());
}

#[test]
fn repeat_serializes_compact() {
    let (c, l) = eval();
    let list = parse_track_list("repeat(3, 10px 20px)", &c, &l).unwrap();
    let pool = crate::computed::StylePool::new();
    let text = crate::computed::serialize::fmt_grid_tracks(&pool, &list, &[]);
    assert_eq!(text, "repeat(3, 10px 20px)");
    let huge = GridTrackList::Tracks(vec![TrackListItem::Repeat(
        TrackRepeatCount::Count(10_000),
        vec![TrackSize::Single(GridTrackBreadth::Px(1.0))],
    )]);
    let expanded = crate::computed::serialize::fmt_grid_tracks(&pool, &huge, &[]);
    assert_eq!(expanded, "repeat(10000, 1px)");
}

#[test]
fn parses_grid_lines_and_auto_flow() {
    assert_eq!(parse_grid_line("auto"), Some(GridLine::Auto));
    assert_eq!(parse_grid_line("3"), Some(GridLine::Number(3)));
    assert_eq!(parse_grid_line("0"), None);
    let named = Some(GridLine::Named("header-start".to_owned(), None));
    assert_eq!(parse_grid_line("header-start"), named);
    let named_two = Some(GridLine::Named("header-start".to_owned(), Some(2)));
    assert_eq!(parse_grid_line("2 header-start"), named_two);
    assert_eq!(parse_grid_line("span 2"), Some(GridLine::Span(2)));
    let spanned = Some(GridLine::SpanNamed(2, "header".to_owned()));
    assert_eq!(parse_grid_line("span 2 header"), spanned);
    assert_eq!(parse_grid_line("header 2 span"), spanned);
    assert_eq!(parse_grid_line("header span 2"), None);
    assert_eq!(parse_grid_line("span 0 header"), None);
    assert_eq!(
        parse_grid_line("\\31st"),
        Some(GridLine::Named("1st".to_owned(), None))
    );
    let calc_named = Some(GridLine::Named("-a-".to_owned(), Some(1)));
    assert_eq!(parse_grid_line("calc(1.1) -a-"), calc_named);
    assert_eq!(parse_grid_line("span calc(-2)"), Some(GridLine::Span(1)));
    assert_eq!(parse_grid_line("span min(-1, 6)"), Some(GridLine::Span(1)));
    assert_eq!(parse_grid_line("4 4"), None);
    assert_eq!(parse_grid_line("revert-rule"), None);
    assert_eq!(parse_grid_line("span first last"), None);
    assert_eq!(
        parse_grid_auto_flow("row dense"),
        Some(GridAutoFlow::RowDense)
    );
    assert_eq!(parse_grid_auto_flow("dense"), Some(GridAutoFlow::RowDense));
    assert_eq!(
        parse_grid_auto_flow("dense column"),
        Some(GridAutoFlow::ColumnDense)
    );
    assert_eq!(parse_grid_auto_flow("row column"), None);
}

#[test]
fn parses_rectangular_template_areas() {
    let areas = parse_grid_template_areas("\"a a\" \"b c\"").unwrap();
    assert_eq!(areas.len(), 3);
    let find = |name: &str| areas.iter().find(|a| a.name == name).unwrap().clone();
    assert_eq!(find("a").row_start, 1);
    assert_eq!(find("a").row_end, 2);
    assert_eq!(find("a").col_start, 1);
    assert_eq!(find("a").col_end, 3);
    assert_eq!(find("b").col_end, 2);
    assert_eq!(parse_grid_template_areas("\"a a\" \"a\""), None);
    assert_eq!(parse_grid_template_areas("\"a b\" \"b a\""), None);
    assert_eq!(parse_grid_template_areas("\"a .\" \"a a\""), None);
    assert_eq!(parse_grid_template_areas("none"), Some(Vec::new()));
    assert_eq!(parse_grid_template_areas("\" . \""), Some(Vec::new()));
    assert_eq!(parse_grid_template_areas(""), None);
    let digits = parse_grid_template_areas("\"1st 2nd 3rd\"").unwrap();
    assert_eq!(digits.len(), 3);
    assert_eq!(digits[0].name, "1st");
    assert_eq!(digits[2].col_end, 4);
    assert_eq!(parse_grid_template_areas("\"a b a\""), None);
    assert_eq!(parse_grid_template_areas("\"first\" \"\""), None);
}

#[test]
fn grid_template_areas_accept_line_numbers_above_u16_max() {
    let cols = 1025;
    let row = (0..cols)
        .map(|i| format!("a{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(parse_grid_template_areas(&format!("\"{row}\"")).is_some());
    let over = vec!["a"; usize::from(u16::MAX) + 1].join(" ");
    assert!(parse_grid_template_areas(&format!("\"{over}\"")).is_some());
    assert!(parse_grid_template_areas(&format!("\"{over}\" \"a\"")).is_none());
    let rows_at_cap = vec!["\"a\""; cols].join(" ");
    assert!(parse_grid_template_areas(&rows_at_cap).is_some());
    let rows_over = vec!["\"a\""; usize::from(u16::MAX) + 1].join(" ");
    assert!(parse_grid_template_areas(&rows_over).is_some());
}

#[test]
fn implicit_tracks_keep_lists_over_the_old_cap() {
    let (ctx, limits) = eval();
    let many = vec!["1px"; 1025].join(" ");
    assert_eq!(
        parse_implicit_tracks(&many, &ctx, &limits).map(|v| v.len()),
        Some(1025)
    );
}

#[test]
fn grid_template_areas_keeps_many_rows() {
    let limits = StyleLimits::default();
    let many_rows = vec!["\"a\""; 200].join(" ");
    assert_eq!(
        super::parse_grid_template_areas(&many_rows, &limits).map(|(areas, _, _)| areas.len()),
        Some(1)
    );
    assert!(super::parse_grid_template_areas("\"a a\" \"b c\"", &StyleLimits::default()).is_some());
}
