use super::*;

#[test]
fn path_commands_print_absolute() {
    let mut out = String::new();
    let commands = parse_d_path("m 9 18 l 6 -6 c 1 2 3 4 5 6 z").expect("valid");
    write_d_path(&commands, &mut out);
    assert_eq!(out, "path(\"M 9 18 L 15 12 C 16 14 18 16 20 18 Z\")");
    let mut out = String::new();
    let commands = parse_d_path("m5 5v3h2l1 1zl1 1m1 1h1").expect("valid");
    write_d_path(&commands, &mut out);
    let expected = "path(\"M 5 5 V 8 H 7 L 8 9 Z L 6 6 M 7 7 H 8\")";
    assert_eq!(out, expected);
}

fn clip(input: &str) -> Option<ClipPathSpec> {
    let mut pool = StylePool::new();
    parse_clip_path(
        input,
        &EvalContext::default(),
        &StyleLimits::default(),
        &mut pool,
    )
}

#[test]
fn path_hash_covers_command_values() {
    let hash = |path: &str| {
        let commands = parse_d_path(path).expect("valid path");
        let mut state = crate::hash::KeyedHasher::default();
        hash_shape_commands(&commands, &mut state);
        state.finish()
    };
    assert_ne!(hash("M1 2L3 4"), hash("M1 2L3 5"));
    assert_eq!(hash("M1 2L3 4"), hash("M1 2l2 2"));
    assert_ne!(hash("M1 2L3 4"), hash("M1 2l3 4"));
    assert_eq!(hash("M0 2L3 4"), hash("M-0 2L3 4"));
}

fn ws_split(input: &str) -> Option<Vec<&str>> {
    let limits = StyleLimits::default();
    let parts = split_tokens(input, Sep::Whitespace, &limits, false)?;
    Some(parts.as_slice().to_vec())
}

#[test]
fn splits_adjacent_tokens_without_whitespace() {
    let cases: [(&str, &[&str]); 12] = [
        ("blur(5px)contrast(1.5)", &["blur(5px)", "contrast(1.5)"]),
        ("grayscale()invert()", &["grayscale()", "invert()"]),
        ("1px solid#000", &["1px", "solid", "#000"]),
        ("0 2px 4px#000", &["0", "2px", "4px", "#000"]),
        ("#fff", &["#fff"]),
        ("url(a.png)no-repeat", &["url(a.png)", "no-repeat"]),
        (
            "12px/1.5\"Helvetica Neue\",sans-serif",
            &["12px/1.5", "\"Helvetica Neue\",sans-serif"],
        ),
        ("1px-2px", &["1px-2px"]),
        ("10px-webkit-x", &["10px-webkit-x"]),
        ("url(a#b)", &["url(a#b)"]),
        ("\\#x", &["\\#x"]),
        ("U+26-ff", &["U+26-ff"]),
    ];
    for (input, want) in cases {
        assert_eq!(ws_split(input).as_deref(), Some(want), "{input}");
    }
}

#[test]
fn parses_clip_path_shapes() {
    assert_eq!(clip("none"), Some(ClipPathSpec::None));
    let inset = clip("inset(10px 20% 30px 40% round 5px)").unwrap();
    assert!(matches!(
        inset,
        ClipPathSpec::Inset { edges, round: Some(BorderRadius { widths, heights }), box_: None }
            if edges[0] == LengthPct::Px(10.0) && edges[1] == LengthPct::Pct(20.0)
                && edges[2] == LengthPct::Px(30.0) && edges[3] == LengthPct::Pct(40.0)
                && widths == [LengthPct::Px(5.0); 4] && heights == widths
    ));
    assert!(matches!(
        clip("circle(50%)"),
        Some(ClipPathSpec::Circle {
            radius: ShapeRadius::Length(LengthPct::Pct(50.0)),
            position: None,
            box_: None
        })
    ));
    let polygon = clip("polygon(0 0, 100% 0, 100% 100%)").unwrap();
    assert!(
        matches!(polygon, ClipPathSpec::Polygon { fill: FillRule::Nonzero, points, box_: None } if points.len() == 3)
    );
    assert!(matches!(
        clip("rect(0 0 0 0)"),
        Some(ClipPathSpec::Inset {
            edges: [
                LengthPct::Px(0.0),
                LengthPct::Pct(100.0),
                LengthPct::Pct(100.0),
                LengthPct::Px(0.0)
            ],
            round: None,
            box_: None,
        })
    ));
    assert!(matches!(
        clip("polygon(50% 0, 100% 50%, 50% 100%)"),
        Some(ClipPathSpec::Polygon { points, .. }) if points.len() == 3
            && points[0] == (LengthPct::Pct(50.0), LengthPct::Px(0.0))
    ));
    assert!(clip("inset(0px round 1% 2% 3% 4% 5%)").is_none());
    assert!(clip("inset(10px round -20px)").is_none());
    assert!(clip("rect(0px 1% auto)").is_none());
    assert!(clip("circle(at)").is_none());
    assert!(clip("ellipse(3%)").is_none());
    assert!(clip("ellipse(farthest-side at)").is_none());
    assert!(clip("polygon(, 0 0, 1px 1px)").is_none());
}

#[test]
fn parses_clip_path_positions_boxes_and_serialization() {
    let mut pool = StylePool::new();
    let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
    let spec = parse_clip_path("circle(4% at top right)", &ctx, &limits, &mut pool).unwrap();
    assert_eq!(write_clip_path(&pool, Some(&spec)), "circle(4% at 100% 0%)");
    let spec = parse_clip_path("circle(7% at 8% 9%) border-box", &ctx, &limits, &mut pool).unwrap();
    assert_eq!(write_clip_path(&pool, Some(&spec)), "circle(7% at 8% 9%)");
    let spec = parse_clip_path("padding-box", &ctx, &limits, &mut pool).unwrap();
    assert_eq!(write_clip_path(&pool, Some(&spec)), "padding-box");
    let spec = parse_clip_path(
        "xywh(0px 1% 2px 0.5em round 0px 1px 2em)",
        &ctx,
        &limits,
        &mut pool,
    )
    .unwrap();
    assert_eq!(
        write_clip_path(&pool, Some(&spec)),
        "inset(1% calc(100% - 2px) calc(99% - 8px) 0px round 0px 1px 32px)"
    );
    let spec = parse_clip_path(
        "xywh(calc(0px) calc(1px + 1%) calc(2px + 2%) calc(3px + 3%))",
        &ctx,
        &limits,
        &mut pool,
    )
    .unwrap();
    assert_eq!(
        write_clip_path(&pool, Some(&spec)),
        "inset(calc(1% + 1px) calc(98% - 2px) calc(96% - 4px) 0px)"
    );
    let spec = parse_clip_path("rect(0 1% 2px 0.5em)", &ctx, &limits, &mut pool).unwrap();
    assert_eq!(
        write_clip_path(&pool, Some(&spec)),
        "inset(0px 99% calc(100% - 2px) 8px)"
    );
    let spec = parse_clip_path("url(https://example.com/)", &ctx, &limits, &mut pool).unwrap();
    assert_eq!(
        write_clip_path(&pool, Some(&spec)),
        "url(\"https://example.com/\")"
    );
    assert_eq!(
        parse_position("top right", &ctx, &limits, &mut pool),
        Some((LengthPct::Pct(100.0), LengthPct::Pct(0.0)))
    );
    assert_eq!(
        parse_geometry_box("content-box"),
        Some(GeometryBox::ContentBox)
    );
}

#[test]
fn parses_and_writes_shape_and_path_functions() {
    let mut pool = StylePool::new();
    let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
    let cases = [
            ("shape(from 0 0, line to 100% 100%)", "shape(from 0px 0px, line to 100% 100%)"),
            ("shape(evenodd from 20px 40px, move by 10px 5px, hline to left, vline to 5rem, curve to 50px 20px with 10px 30px from end / 12px 32px from start, smooth to center 20%, arc by 20px 20px of 10% 20% cw large rotate 0.52rad, close)", "shape(evenodd from 20px 40px, move by 10px 5px, hline to 0%, vline to 80px, curve to 50px 20px with 10px 30px from end / 12px 32px from start, smooth to 50% 20%, arc by 20px 20px of 10% 20% cw large rotate 29.7938deg, close)"),
            ("path(nonzero, 'M20,20h60 v60 h-60z M30,30 h40 v40 h-40z')", "path(\"M 20 20 H 80 V 80 H 20 Z M 30 30 H 70 V 70 H 30 Z\")"),
        ];
    for (input, expected) in cases {
        let spec = parse_clip_path(input, &ctx, &limits, &mut pool).unwrap();
        assert_eq!(write_clip_path(&pool, Some(&spec)), expected, "{input}");
    }
    let spec = parse_basic_shape("circle(4% at top right)", &ctx, &limits, &mut pool).unwrap();
    let mut out = String::new();
    assert!(write_basic_shape(&pool, &spec, &mut out));
    assert_eq!(out, "circle(4% at 100% 0%)");
}

#[test]
fn shape_positions_reject_lone_side_offsets() {
    let mut pool = StylePool::new();
    let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
    for input in [
        "shape(from left 10px top, line to left top)",
        "shape(from left top 10px, line to left top)",
    ] {
        assert!(
            parse_clip_path(input, &ctx, &limits, &mut pool).is_none(),
            "{input}"
        );
    }
    for input in [
        "circle(at left 10px top)",
        "circle(at center top 10px)",
        "circle(at left 10px center)",
    ] {
        assert!(
            parse_basic_shape(input, &ctx, &limits, &mut pool).is_none(),
            "{input}"
        );
    }
    assert!(
        parse_offset_path_value("ray(45deg at left 10px top)", &ctx, &limits, &mut pool).is_none()
    );
    let spec = parse_clip_path(
        "shape(from left 10px top 20px, line to left top)",
        &ctx,
        &limits,
        &mut pool,
    )
    .unwrap();
    assert_eq!(
        write_clip_path(&pool, Some(&spec)),
        "shape(from 10px 20px, line to 0% 0%)"
    );
    let spec =
        parse_basic_shape("circle(at left 10px top 20px)", &ctx, &limits, &mut pool).unwrap();
    let mut out = String::new();
    assert!(write_basic_shape(&pool, &spec, &mut out));
    assert_eq!(out, "circle(at 10px 20px)");
    assert_eq!(
        parse_position("left 10px", &ctx, &limits, &mut pool),
        Some((LengthPct::Pct(0.0), LengthPct::Px(10.0)))
    );
    assert_eq!(parse_position("top 10px", &ctx, &limits, &mut pool), None);
}

#[test]
fn parses_clip_path_math_expressions() {
    let mut pool = StylePool::new();
    let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
    let input = "polygon(0 0, 0 100%, 100% 100%, 100% 0, min(100%, 50% + 1em / 2) 0, 50% calc(-1 * .5em), max(0%, 50% - 1em / 2) 0)";
    let Some(ClipPathSpec::Polygon { points, .. }) =
        parse_clip_path(input, &ctx, &limits, &mut pool)
    else {
        panic!("polygon expression should parse");
    };
    assert_eq!(points.len(), 7);
    let LengthPct::Expr(id) = points[4].0 else {
        panic!("min should be an expression");
    };
    assert!((pool.resolve_calc_expr(id, 100.0) - 58.0).abs() < 1e-3);
    assert_eq!(points[5].1, LengthPct::Px(-8.0));
    let LengthPct::Expr(id) = points[6].0 else {
        panic!("max should be an expression");
    };
    assert!((pool.resolve_calc_expr(id, 100.0) - 42.0).abs() < 1e-3);
    assert!(matches!(
        parse_clip_path("circle(min(10px, 50%))", &ctx, &limits, &mut pool),
        Some(ClipPathSpec::Circle {
            radius: ShapeRadius::Length(LengthPct::Expr(_)),
            ..
        })
    ));
    assert!(matches!(
        parse_clip_path(
            "ellipse(min(10px, 50%) max(10px, 50%))",
            &ctx,
            &limits,
            &mut pool
        ),
        Some(ClipPathSpec::Ellipse {
            rx: ShapeRadius::Length(LengthPct::Expr(_)),
            ry: ShapeRadius::Length(LengthPct::Expr(_)),
            ..
        })
    ));
    assert!(
        matches!(parse_clip_path("inset(min(10px, 50%) 0 round max(10px, 5%))", &ctx, &limits, &mut pool), Some(ClipPathSpec::Inset { edges: [LengthPct::Expr(_), LengthPct::Px(0.0), _, _], round: Some(BorderRadius { widths, .. }), .. }) if matches!(widths[0], LengthPct::Expr(_)))
    );
    let negative = "circle(min(10px, 50% - 100px))";
    let Some(ClipPathSpec::Circle {
        radius: ShapeRadius::Length(LengthPct::Expr(id)),
        ..
    }) = parse_clip_path(negative, &ctx, &limits, &mut pool)
    else {
        panic!("mixed radius should be an expression");
    };
    assert_eq!(pool.resolve_calc_expr(id, 100.0), -50.0);
    assert!(parse_clip_path("circle(min(10px, 5))", &ctx, &limits, &mut pool).is_none());
}

#[test]
fn keeps_calc_radii_expressions_unclamped() {
    let mut pool = StylePool::new();
    let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
    let cases = [
        ("circle(calc(-10% + 5px))", "circle(calc(-10% + 5px))"),
        (
            "ellipse(calc(-10% + 5px) calc(5px - 10%))",
            "ellipse(calc(-10% + 5px) calc(-10% + 5px))",
        ),
        (
            "inset(0 round calc(-10% + 5px))",
            "inset(0px round calc(-10% + 5px))",
        ),
        ("circle(calc(10px - 20px))", "circle(0px)"),
        ("ellipse(calc(-10%) 10px)", "ellipse(0% 10px)"),
        ("inset(0 round calc(-10%) 1px)", "inset(0px round 0% 1px)"),
    ];
    for (input, expected) in cases {
        let spec = parse_clip_path(input, &ctx, &limits, &mut pool).unwrap();
        assert_eq!(write_clip_path(&pool, Some(&spec)), expected, "{input}");
    }
    let invalid = ["circle(-5px)", "ellipse(-5px 10px)", "inset(0 round -5px)"];
    for input in invalid {
        assert!(
            parse_clip_path(input, &ctx, &limits, &mut pool).is_none(),
            "{input}"
        );
    }
}

fn split_tokens_reference<'a>(
    input: &'a str,
    sep: Sep,
    limits: &StyleLimits,
    keep_empty: bool,
) -> Option<Vec<&'a str>> {
    let bytes = input.as_bytes();
    let max_depth = usize::from(limits.max_nesting_depth);
    let ws = matches!(sep, Sep::Whitespace);
    let (mut out, mut depth, mut start, mut i) = (Vec::new(), 0usize, None, 0usize);
    let push = |out: &mut Vec<&'a str>, begin: Option<usize>, end: usize| {
        if let Some(b) = begin {
            out.extend(input.get(b..end));
        } else if keep_empty {
            out.extend(Some(""));
        }
    };
    while i < bytes.len() {
        let byte = bytes[i];
        if byte == b'(' {
            depth += 1;
            if depth > max_depth {
                return None;
            }
            start.get_or_insert(i);
            i += 1;
        } else if byte == b')' {
            depth = depth.checked_sub(1)?;
            start.get_or_insert(i);
            i += 1;
            if ws && depth == 0 && next_starts_token(bytes, i) {
                push(&mut out, start.take(), i);
            }
        } else if depth == 0 && sep.hit(byte) {
            push(&mut out, start.take(), i);
            i += 1;
        } else if ws && depth == 0 && matches!(byte, b'"' | b'\'') {
            if let Some(begin) = start.take() {
                out.extend(input.get(begin..i));
            }
            let begin = i;
            i = skip_quoted(bytes, i);
            if next_starts_token(bytes, i) {
                out.extend(input.get(begin..i));
            } else {
                start = Some(begin);
            }
        } else if ws && depth == 0 && start.is_some() && byte == b'#' {
            push(&mut out, start.take(), i);
            start = Some(i);
            i += 1;
        } else {
            start.get_or_insert(i);
            i = if matches!(byte, b'"' | b'\'' | b'\\') {
                skip_quoted(bytes, i)
            } else if depth > 0 {
                skip_plain(bytes, i, *b"()\"'\\").max(i + 1)
            } else {
                i + 1
            };
        }
    }
    if depth != 0 {
        return None;
    }
    push(&mut out, start, bytes.len());
    Some(out)
}

fn assert_split_matches(input: &str, limits: &StyleLimits) {
    for (sep, name) in [(Sep::Comma, "comma"), (Sep::Whitespace, "ws")] {
        for keep_empty in [false, true] {
            let fast = split_tokens(input, sep, limits, keep_empty).map(|v| v.to_vec());
            let slow = split_tokens_reference(input, sep, limits, keep_empty);
            assert_eq!(fast, slow, "{name} {keep_empty} {input:?}");
        }
    }
}

#[test]
fn split_tokens_swar_matches_reference() {
    let limits = StyleLimits::default();
    let cases = [
        "",
        "a",
        ",",
        "a,",
        ",a",
        "a,,b",
        "fn(a, b(c, d)) e",
        "  a\t\n\r\x0c b ",
        "a\x0bb",
        "aé,b",
        "a,(b,c),d,",
        "a)b",
        "((",
        "url(https://example.com/a,b)",
        "token_longer_than_thirty_two_bytes_0123456789_abcdefghij",
        "polygon(0 0, 100% 0, 100% 100%)",
        "f(g(h(i(1, 2), 3), 4), 5)",
    ];
    for input in cases {
        assert_split_matches(input, &limits);
    }
    fn comma(s: &str, keep: bool) -> Option<Vec<&str>> {
        split_tokens(s, Sep::Comma, &StyleLimits::default(), keep).map(|v| v.to_vec())
    }
    assert_eq!(comma("a,,b", false), Some(vec!["a", "b"]));
    assert_eq!(comma("a,,b", true), Some(vec!["a", "", "b"]));
    assert_eq!(comma("a,", true), Some(vec!["a", ""]));
    assert_eq!(comma("", true), Some(vec![""]));
    assert_eq!(comma("a)b", false), None);
    assert_eq!(
        comma("fn(a, b(c, d)) e", false),
        Some(vec!["fn(a, b(c, d)) e"])
    );
    assert_eq!(
        split_tokens("fn(a, b(c, d)) e", Sep::Whitespace, &limits, false).map(|v| v.to_vec()),
        Some(vec!["fn(a, b(c, d))", "e"])
    );
    let nested = StyleLimits {
        max_nesting_depth: 1,
        ..StyleLimits::default()
    };
    assert_eq!(split_tokens("(a(b))", Sep::Comma, &nested, false), None);
    assert_eq!(comma("(a(b))", false), Some(vec!["(a(b))"]));
    assert_eq!(
        comma(r#"f(")"),url(a\,\)),"(""#, false),
        Some(vec![r#"f(")")"#, r"url(a\,\))", r#""(""#])
    );
    assert_eq!(
        comma(r#"f("aaaaaaaaaaaaaaaaaa)", "\")"),b"#, false),
        Some(vec![r#"f("aaaaaaaaaaaaaaaaaa)", "\")")"#, "b"])
    );
    let alphabet = [
        "a", "b", "1", "e", ",", " ", "(", ")", "\t", "\n", "\r", "\x0b", "é", "/", "#", "+", ".",
        "\"", "'", "\\",
    ];
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut buf = String::new();
    for _ in 0..2000 {
        buf.clear();
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let len = (state >> 32) as usize % 24;
        for _ in 0..len {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            buf.push_str(alphabet[(state >> 32) as usize % alphabet.len()]);
        }
        assert_split_matches(&buf, &limits);
    }
}

#[test]
fn split_tokens_keeps_quoted_and_escaped_separators() {
    let limits = StyleLimits::default();
    let ws = split_tokens(r#""a b.png" 1x"#, Sep::Whitespace, &limits, false).map(|v| v.to_vec());
    assert_eq!(ws, Some(vec![r#""a b.png""#, "1x"]));
    let comma = split_tokens(r#""a, b.png", red"#, Sep::Comma, &limits, false).map(|v| v.to_vec());
    assert_eq!(comma, Some(vec![r#""a, b.png""#, " red"]));
    let escaped = split_tokens(r"a\,b,c", Sep::Comma, &limits, false).map(|v| v.to_vec());
    assert_eq!(escaped, Some(vec![r"a\,b", "c"]));
}

#[test]
fn polygon_vertices_keep_items_above_the_old_cap_and_url_serialization_escapes() {
    let ctx = EvalContext::default();
    let limits = StyleLimits::default();
    let count = 16_385;
    let over = format!("polygon({})", vec!["0 0"; count].join(","));
    let mut pool = StylePool::new();
    let spec = parse_clip_path(&over, &ctx, &limits, &mut pool).expect("many vertices");
    let ClipPathSpec::Polygon { points, .. } = spec else {
        panic!("expected polygon");
    };
    assert_eq!(points.len(), count);
    let plain = write_clip_path(
        &pool,
        Some(&ClipPathSpec::Url("https://example.com/".into())),
    );
    assert_eq!(plain, "url(\"https://example.com/\")");
    let escaped = write_clip_path(&pool, Some(&ClipPathSpec::Url("x\\\n); }".into())));
    assert!(!escaped.contains('\n'));
}

#[test]
fn url_escapes_decode_once_and_round_trip() {
    let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
    let mut pool = StylePool::new();
    let spec = parse_clip_path("url(\"a\\62 c\")", &ctx, &limits, &mut pool).expect("url");
    let ClipPathSpec::Url(url) = &spec else {
        panic!("expected a url");
    };
    assert_eq!(url, "abc");
    let text = write_clip_path(&pool, Some(&spec));
    assert_eq!(text, "url(\"abc\")");
    let again = parse_clip_path(&text, &ctx, &limits, &mut pool).expect("url");
    assert_eq!(again, spec);
    // Unquoted escapes are accepted and decoded.
    let unquoted = parse_clip_path("url(a\\62 c)", &ctx, &limits, &mut pool).expect("url");
    assert_eq!(unquoted, ClipPathSpec::Url("abc".into()));
    let spaced = parse_clip_path("url(a\\ b)", &ctx, &limits, &mut pool).expect("url");
    assert_eq!(spaced, ClipPathSpec::Url("a b".into()));
    // An unescaped space or an unterminated string stays invalid.
    assert!(parse_clip_path("url(a b)", &ctx, &limits, &mut pool).is_none());
    assert!(parse_clip_path("url(\"a\\\")", &ctx, &limits, &mut pool).is_none());
}

#[test]
fn parse_url_does_not_strip_escaped_closing_paren() {
    assert_eq!(parse_url("url(a\\)").as_deref(), Some("a)"));
    assert_eq!(parse_url("url(a\\ )").as_deref(), Some("a "));
    assert_eq!(parse_url("url(\"a\" \"b\")"), None);
    assert_eq!(parse_url("url(a)").as_deref(), Some("a"));
}

#[test]
fn hundred_minus_stays_bounded_and_split_tokens_keeps_items() {
    let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
    let mut pool = StylePool::new();
    let spec =
        parse_clip_path("xywh(3e38px 0 3e38px 0)", &ctx, &limits, &mut pool).expect("xywh parses");
    let ClipPathSpec::Inset { edges, round, box_ } = spec else {
        panic!("expected inset");
    };
    for edge in edges {
        if let LengthPct::Calc { px, pct } = edge {
            assert!(px.is_finite() && pct.is_finite(), "edge {px}, {pct}");
        }
    }
    let text = write_clip_path(&pool, Some(&ClipPathSpec::Inset { edges, round, box_ }));
    assert!(!text.contains("infinity"), "text={text}");
    let count = 16_385;
    let over = vec!["a"; count].join(",");
    assert_eq!(
        split_tokens(&over, Sep::Comma, &limits, true).map(|v| v.len()),
        Some(count)
    );
    assert!(parse_clip_path("xywh(1px 2px 3px 4px)", &ctx, &limits, &mut pool).is_some());
}

#[test]
fn parse_angle_deg_accepts_inverse_trig_and_rejects_spaced_units() {
    let (ctx, limits) = (EvalContext::default(), StyleLimits::default());
    assert_eq!(parse_angle_deg("atan(1)", &ctx, &limits), Some(45.0));
    assert_eq!(parse_angle_deg("asin(0.5)", &ctx, &limits), Some(30.0));
    assert_eq!(parse_angle_deg("45deg", &ctx, &limits), Some(45.0));
    assert_eq!(parse_angle_deg("90 deg", &ctx, &limits), None);
}
