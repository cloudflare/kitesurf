// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

use crate::DomHandle;

#[test]
fn table_cellpadding_presentational_hints_are_not_poisoned_by_interning() {
    let html = r#"<!DOCTYPE html>
    <html><body>
        <table><tr><td id="plain">a</td></tr></table>
        <table cellpadding="12"><tr><td id="padded">b</td><th id="padded-th">c</th></tr></table>
    </body></html>"#;

    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    let plain_id = crate::test_support::query_selector_id(&dom, "#plain");
    let padded_id = crate::test_support::query_selector_id(&dom, "#padded");
    let padded_th_id = crate::test_support::query_selector_id(&dom, "#padded-th");

    assert_ne!(
        dom.computed_style_value(plain_id, "padding-top").as_deref(),
        Some("12px")
    );
    assert_eq!(
        dom.computed_style_value(padded_id, "padding-top")
            .as_deref(),
        Some("12px")
    );
    assert_eq!(
        dom.computed_style_value(padded_th_id, "padding-top")
            .as_deref(),
        Some("12px")
    );
}

#[test]
fn inline_button_input_keeps_atomic_box_sizing() {
    let html = r#"<!DOCTYPE html>
    <html><body>
        <p>before <input id="btn" type="submit" value="Go" style="display: inline; width: 120px; height: 40px;"> after</p>
    </body></html>"#;

    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    let btn_id = crate::test_support::query_selector_id(&dom, "#btn");
    let size = dom
        .doc
        .borrow()
        .get_node(crate::blitz_node_id(btn_id))
        .expect("button node")
        .final_layout()
        .size;
    // An `<input type="submit" style="display: inline">` still maps to an atomic
    // inline-block in inline layout, so explicit width/height apply.
    assert!(
        size.width >= 120.0 && size.height >= 40.0,
        "expected atomic inline-block button >= 120x40, got {size:?}"
    );
}

#[test]
fn id_ancestor_bloom_matches_short_and_long_ids() {
    let html = r#"<!DOCTYPE html>
    <html><head><style>
        #a .leaf { color: rgb(11, 22, 33); }
        #long-ancestor-identifier .leaf { background-color: rgb(44, 55, 66); }
    </style></head><body>
        <div id="a"><div id="long-ancestor-identifier"><span id="target" class="leaf">x</span></div></div>
        <div id="other"><span id="control" class="leaf">y</span></div>
    </body></html>"#;

    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    let target = crate::test_support::query_selector_id(&dom, "#target");
    let control = crate::test_support::query_selector_id(&dom, "#control");
    assert_eq!(
        dom.computed_style_value(target, "color").as_deref(),
        Some("rgb(11, 22, 33)")
    );
    assert_eq!(
        dom.computed_style_value(target, "background-color")
            .as_deref(),
        Some("rgb(44, 55, 66)")
    );
    assert_ne!(
        dom.computed_style_value(control, "color").as_deref(),
        Some("rgb(11, 22, 33)")
    );
}

#[test]
fn pseudo_element_list_item_gets_marker_and_escaped_counter_style_parses() {
    let html = r#"<!DOCTYPE html>
    <html><head><style>
        @\63ounter-style stars {
            system: cyclic;
            symbols: "*";
            suffix: " ";
        }
        #host::before {
            content: "item";
            display: list-item;
        }
        #li {
            list-style-type: stars;
        }
    </style></head><body>
        <div id="host"></div>
        <ul><li id="li">a</li></ul>
    </body></html>"#;

    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    let host_id = crate::test_support::query_selector_id(&dom, "#host");
    let li_id = crate::test_support::query_selector_id(&dom, "#li");
    let doc = dom.doc.borrow();
    let host = doc.get_node(crate::blitz_node_id(host_id)).expect("host");
    let before_id = host.before().expect("::before pseudo must exist");
    let before = doc.get_node(before_id).expect("before node");
    assert!(
        before
            .element_data()
            .and_then(|e| e.list_item_data())
            .is_some(),
        "pseudo-element with display: list-item must receive list_item_data"
    );
    let li = doc.get_node(crate::blitz_node_id(li_id)).expect("li");
    let li_marker = li
        .element_data()
        .and_then(|e| e.list_item_data())
        .map(|d| format!("{:?}", d.marker));
    assert!(
        li_marker.as_deref().is_some_and(|m| m.contains('*')),
        "escaped @counter-style must still be parsed, got {li_marker:?}"
    );
    drop(doc);
}

#[test]
fn auto_width_row_flex_stretch_keeps_consistent_box_sizing() {
    let html = r#"<!DOCTYPE html>
    <html><body style="margin: 0">
        <div style="display: inline-flex; height: 200px">
            <div id="item" style="box-sizing: content-box; width: 100px; padding: 10%; max-height: 80px; align-self: stretch"></div>
        </div>
    </body></html>"#;

    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    let item_id = crate::test_support::query_selector_id(&dom, "#item");
    let doc = dom.doc.borrow();
    let layout = doc
        .get_node(crate::blitz_node_id(item_id))
        .expect("item")
        .final_layout();
    // Auto-width container had indefinite width at item creation (padding 10% -> 0),
    // so content-box max-height: 80px must match the item's own resolved padding.
    assert!(
        (layout.size.height - (80.0 + layout.padding.top + layout.padding.bottom)).abs() <= 1.0,
        "unexpected stretched height {layout:?}"
    );
    drop(doc);
}

#[test]
fn ascii_line_break_fast_path_matches_icu_exhaustively() {
    let mut fcx = crate::resources::fonts::get_or_init_font_context();
    let mut lcx = parley::LayoutContext::<()>::new();
    let style = parley::TextStyle {
        white_space_collapse: parley::WhiteSpaceCollapse::Preserve,
        ..Default::default()
    };

    // When `force_icu` is true, appending `\n` (`0x0A`, non-printable) forces
    // `AsciiClass::Complex`, so the oracle runs the full ICU `LineSegmenter` rather than
    // `SimpleWords` or `Printable`. UAX #14 LB4/LB6 only affects breaks at/after `text.len()`.
    let mut line_starts = |text: &str, force_icu: bool| -> Vec<usize> {
        let mut layout = parley::Layout::new();
        let mut b = lcx.tree_builder(&mut fcx, 1.0, true, &style);
        b.set_skip_word_boundaries(!force_icu);
        if force_icu {
            let mut buf = String::with_capacity(text.len() + 1);
            buf.push_str(text);
            buf.push('\n');
            b.push_text(&buf);
        } else {
            b.push_text(text);
        }
        let _ = b.build_into(&mut layout);
        layout.break_all_lines(Some(0.0));
        layout
            .lines()
            .map(|l| l.text_range().start)
            .filter(|&start| !force_icu || start < text.len())
            .collect()
    };

    // Positive control: prove width 0.0 splits at soft wrap opportunities on both paths.
    assert_eq!(line_starts("a b", false), vec![0, 2]);
    assert_eq!(line_starts("a b", true), vec![0, 2]);

    let mut mismatches = Vec::new();
    let reps: &[u8] = b" a0,([{-/:;!?)]}_<=>~^@#&*|`\"'\\$%+";
    for &a in reps {
        for &b in reps {
            let s2 = [a, b];
            let s2 = std::str::from_utf8(&s2).unwrap();
            let (g, w) = (line_starts(s2, false), line_starts(s2, true));
            if g != w && mismatches.len() < 40 {
                mismatches.push(format!("2:{s2:?} got={g:?} want={w:?}"));
            }
        }
    }
    if !mismatches.is_empty() {
        panic!("mismatches:\n{}", mismatches.join("\n"));
    }
    let cls: &[u8] = b" a0,([{-/:;\"'";
    for &a in cls {
        for &b in cls {
            for &c in cls {
                let s3 = [a, b, c];
                let s3 = std::str::from_utf8(&s3).unwrap();
                assert_eq!(
                    line_starts(s3, false),
                    line_starts(s3, true),
                    "3-char mismatch on {s3:?}"
                );
            }
        }
    }
    let quad: &[u8] = b" a0,!)(-/:";
    for &a in quad {
        for &b in quad {
            for &c in quad {
                for &d in quad {
                    let s4 = [a, b, c, d];
                    let s4 = std::str::from_utf8(&s4).unwrap();
                    assert_eq!(
                        line_starts(s4, false),
                        line_starts(s4, true),
                        "4-char mismatch on {s4:?}"
                    );
                }
            }
        }
    }
    // Check every single printable ASCII byte `0x20..=0x7E` in key contexts.
    for x in 0x20u8..=0x7Eu8 {
        for sample in [
            [x, b'a', b' ', b'0'],
            [b'a', x, b' ', b'b'],
            [b'0', x, b'0', b'a'],
            [b'a', b' ', x, b'b'],
        ] {
            let s = std::str::from_utf8(&sample).unwrap();
            assert_eq!(
                line_starts(s, false),
                line_starts(s, true),
                "byte 0x{x:02x} mismatch on {s:?}"
            );
        }
    }
}
