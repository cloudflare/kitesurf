// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::wave_doc::{PendingFontFace, WaveDoc, FONT_TEXT_READS};
use html5ever::local_name;
use wave_dom::{Document, NamespaceId, Viewport};

mod changes;
mod markers;

const FONT_URL: &str = "https://fonts.test/subset";

struct FontDoc {
    doc: WaveDoc,
    requested: Vec<String>,
}

fn face_key(face: &PendingFontFace) -> (String, String, u16, u16, u8) {
    (
        face.family_lc.clone(),
        face.url.clone(),
        face.weight_min,
        face.weight_max,
        face.style_tag,
    )
}

fn record_removed(
    before: Vec<PendingFontFace>,
    after: &[PendingFontFace],
    requested: &mut Vec<String>,
) {
    let remaining: Vec<_> = after.iter().map(face_key).collect();
    for face in before {
        if !remaining.contains(&face_key(&face)) {
            requested.push(face.url);
        }
    }
}

impl FontDoc {
    fn new(markup: &str) -> Self {
        crate::style::cssom::init_style_prefs();
        let base = url::Url::parse("https://fonts.test/").expect("base url parses");
        let dom = Document::parse_html_parts_deferred(
            &[markup],
            base,
            Viewport {
                width: 800.0,
                height: 600.0,
                hidpi_scale: 1.0,
            },
            true,
        );
        let fonts = wave_text::fonts::FontRegistry::new();
        Self {
            doc: WaveDoc::from_document(dom, fonts),
            requested: Vec::new(),
        }
    }

    fn deliver_stylesheet(&mut self, url: &str, css: &str) {
        let link = self
            .doc
            .query_selector(self.doc.root(), "link")
            .expect("selector parses")
            .expect("link exists");
        self.doc.deliver_stylesheet(Some(link), url, css);
    }

    fn resolve_style(&mut self) {
        let before = self.doc.pending_font_faces.clone();
        let _ = self.doc.resolve_style_only(0.0);
        record_removed(before, &self.doc.pending_font_faces, &mut self.requested);
    }

    fn resolve(&mut self, passes: usize) {
        for _ in 0..passes {
            self.resolve_style();
        }
    }

    fn demand(&mut self, families: &[String], italic: bool, weight: u16, text: &str) {
        let before = self.doc.pending_font_faces.clone();
        self.doc.demand_font_faces(families, italic, weight, text);
        record_removed(before, &self.doc.pending_font_faces, &mut self.requested);
    }

    fn requests(&self) -> Vec<String> {
        self.requested.clone()
    }

    fn sorted_requests(&self) -> Vec<String> {
        let mut requests = self.requested.clone();
        requests.sort();
        requests
    }
}

fn document_with_stylesheet(stylesheet: &str, body: &str) -> FontDoc {
    let markup = format!(r#"<link rel="stylesheet" href="/style.css">{body}"#);
    let mut doc = FontDoc::new(&markup);
    doc.deliver_stylesheet("https://fonts.test/style.css", stylesheet);
    doc
}

fn fetch_requests(stylesheet: &str, body: &str) -> Vec<String> {
    let mut doc = document_with_stylesheet(stylesheet, body);
    doc.resolve(2);
    doc.requests()
}

// One `@font-face` for the "Subset" family at /subset, with an optional unicode-range.
fn face(unicode_range: Option<&str>) -> String {
    let range = unicode_range.map_or(String::new(), |r| format!("unicode-range: {r};"));
    format!(r#"@font-face {{ font-family: "Subset"; src: url("/subset"); {range} }}"#)
}

#[test]
fn same_url_font_faces_keep_distinct_unicode_ranges() {
    let latin = face(Some("U+0000-00FF"));
    let cyrillic = face(Some("U+0400-04FF"));
    for (faces, expected) in [
        (face(None), &[FONT_URL][..]),
        (latin.clone(), &[]),
        (cyrillic.clone(), &[FONT_URL]),
        (format!("{latin}\n{cyrillic}"), &[FONT_URL]),
    ] {
        let stylesheet = format!(r#"{faces} p {{ font-family: "Subset"; }}"#);
        assert_eq!(fetch_requests(&stylesheet, "<p>Ж</p>"), expected, "{faces}");
    }
}

#[test]
fn fonts_api_demand_fetches_only_matching_faces() {
    let stylesheet = r#"
        @font-face { font-family: "Used"; src: url("/used.woff2"); }
        @font-face { font-family: "Unused"; src: url("/unused.woff2"); }
        @font-face { font-family: "Subset"; src: url("/subset"); unicode-range: U+0370-03FF; }
        p { font-family: "Used"; }
    "#;
    // Lazy by default: only the face the styles use.
    assert_eq!(
        fetch_requests(stylesheet, "<p>hello</p>"),
        ["https://fonts.test/used.woff2"]
    );

    // Apply the stylesheet first so its @font-face rules are pending, then demand only "Unused".
    let mut doc = document_with_stylesheet(stylesheet, "<p>hello</p>");
    doc.resolve(1);
    doc.demand(&["Unused".to_string()], false, 400, " ");
    doc.resolve(2);
    let mut requests = doc.requests();
    requests.sort();
    assert_eq!(
        requests,
        [
            "https://fonts.test/unused.woff2",
            "https://fonts.test/used.woff2",
        ]
    );

    // A subset whose unicode-range does not cover the sample text stays unfetched until matched.
    doc.demand(&["Subset".to_string()], false, 400, " ");
    assert_eq!(doc.requests().len(), 2);
    doc.demand(&["Subset".to_string()], false, 400, "Ω");
    let mut requests = doc.requests();
    requests.sort();
    assert_eq!(
        requests,
        [
            "https://fonts.test/subset",
            "https://fonts.test/unused.woff2",
            "https://fonts.test/used.woff2",
        ]
    );
}

#[test]
fn fonts_api_demand_respects_weight_style_and_unicode_range_on_multi_slice_sheet() {
    // Google Fonts css2 shape: 2 families x 3 weights x 7 unicode-range slices = 42 faces.
    let slices = [
        ("latin", "U+0000-00FF"),
        ("latin-ext", "U+0100-02BA"),
        ("cyrillic", "U+0400-045F"),
        ("cyrillic-ext", "U+0460-052F"),
        ("greek", "U+0370-0377"),
        ("greek-ext", "U+1F00-1FFF"),
        ("vietnamese", "U+0102-0103"),
    ];
    let mut stylesheet = String::new();
    for family in ["Body", "Display"] {
        for weight in [400, 600, 700] {
            for (slice, range) in slices {
                stylesheet.push_str(&format!(
                    r#"@font-face {{ font-family: "{family}"; font-weight: {weight}; src: url("/{family}-{weight}-{slice}.woff2"); unicode-range: {range}; }}
"#
                ));
            }
        }
    }
    stylesheet.push_str(r#"p { font-family: "Body"; font-weight: 400; }"#);

    let mut doc = document_with_stylesheet(&stylesheet, "<p>hello</p>");
    doc.resolve(1);
    assert_eq!(doc.requests(), ["https://fonts.test/Body-400-latin.woff2"]);

    doc.demand(&["Display".to_string()], false, 700, " ");
    doc.resolve(2);
    let mut requests = doc.requests();
    requests.sort();
    assert_eq!(
        requests,
        [
            "https://fonts.test/Body-400-latin.woff2",
            "https://fonts.test/Display-700-latin.woff2",
        ]
    );
}

#[test]
fn template_text_does_not_trigger_a_font_subset_fetch() {
    let stylesheet = format!(
        r#"{} p {{ font-family: "Subset"; }}"#,
        face(Some("U+0370-03FF"))
    );
    let requests = fetch_requests(&stylesheet, "<p>Ж</p><template>Ω</template>");

    assert!(requests.is_empty());
}

#[test]
fn detached_text_triggers_a_subset_fetch_only_after_insertion() {
    let stylesheet = format!(
        r#"{} p {{ font-family: "Subset"; }}"#,
        face(Some("U+0370-03FF"))
    );
    let mut doc = document_with_stylesheet(&stylesheet, "<p>Ж</p>");
    doc.resolve(2);
    assert!(doc.requests().is_empty());

    let text_id = doc.doc.create_text("Ω");
    doc.resolve(1);
    assert!(doc.requests().is_empty());

    let root = doc.doc.root();
    doc.doc.append_child(root, text_id);
    doc.resolve(1);

    assert_eq!(doc.requests(), [FONT_URL]);
}

#[test]
fn generated_content_triggers_a_subset_fetch() {
    let stylesheet = format!(
        r#"{} p {{ font-family: "Subset"; }} p::before {{ content: "Ω"; }}"#,
        face(Some("U+0370-03FF"))
    );

    assert_eq!(fetch_requests(&stylesheet, "<p>x</p>"), [FONT_URL]);
}

#[test]
fn a_style_only_resolve_starts_the_font_fetch() {
    let stylesheet = format!(r#"{} p {{ font-family: "Subset"; }}"#, face(None));
    let mut doc = document_with_stylesheet(&stylesheet, "<p>x</p>");
    for _ in 0..2 {
        doc.resolve_style();
    }

    assert_eq!(doc.requests(), [FONT_URL]);
}

#[test]
fn unused_weights_styles_and_display_none_faces_are_deferred() {
    let stylesheet = r#"
        @font-face { font-family: "Multi"; src: url("/w100.woff2"); font-weight: 100; font-style: normal; }
        @font-face { font-family: "Multi"; src: url("/w400.woff2"); font-weight: 400; font-style: normal; }
        @font-face { font-family: "Multi"; src: url("/w700.woff2"); font-weight: 700; font-style: normal; }
        @font-face { font-family: "Multi"; src: url("/w400i.woff2"); font-weight: 400; font-style: italic; }
        @font-face { font-family: "HiddenOnly"; src: url("/hidden.woff2"); font-weight: 400; }
        p { font-family: "Multi"; font-weight: 400; }
        .gone { display: none; font-family: "HiddenOnly"; }
    "#;
    let requests = fetch_requests(stylesheet, r#"<p>hello</p><div class="gone">secret</div>"#);
    assert_eq!(requests, ["https://fonts.test/w400.woff2"]);
}

#[test]
fn css_weight_fallback_and_variable_fonts_select_expected_faces() {
    let stylesheet = r#"
        @font-face { font-family: "Mid"; src: url("/m300.woff2"); font-weight: 300; }
        @font-face { font-family: "Mid"; src: url("/m500.woff2"); font-weight: 500; }
        @font-face { font-family: "Mid"; src: url("/m700.woff2"); font-weight: 700; }
        @font-face { font-family: "Var"; src: url("/var.woff2"); font-weight: 100 900; }
        .a { font-family: "Mid"; font-weight: 450; }
        .b { font-family: "Var"; font-weight: 650; }
    "#;
    let mut requests = fetch_requests(stylesheet, r#"<p class="a">a</p><p class="b">b</p>"#);
    requests.sort();
    assert_eq!(
        requests,
        [
            "https://fonts.test/m500.woff2",
            "https://fonts.test/var.woff2",
        ]
    );
}

#[test]
fn fallback_family_is_deferred_while_primary_covers_or_is_pending() {
    const MONO: &[u8] = include_bytes!("../../../../engine/public/fonts/NotoSansMono.ttf");

    let stylesheet = r#"
        @font-face { font-family: "Primary"; src: url("/primary.woff2"); }
        @font-face { font-family: "Fallback"; src: url("/fallback.woff2"); }
        @font-face { font-family: "HiddenChild"; src: url("/hidden-child.woff2"); }
        @font-face { font-family: "Def"; src: url("/def-reg.woff2"); }
        @font-face { font-family: "Def"; src: url("/def-bold.woff2"); font-weight: 700; }
        .p { font-family: "Primary", "Fallback"; }
        .m { font-family: "NotInstalled", "Fallback"; }
        .gone { display: none; }
        .hc { font-family: "HiddenChild"; }
        .d { font-family: "Def"; }
    "#;

    let run = |body: &str, primary_bytes: &'static [u8]| -> Vec<String> {
        let mut doc = document_with_stylesheet(stylesheet, body);
        doc.resolve(1);
        if !primary_bytes.is_empty() {
            doc.doc.deliver_font("Primary", primary_bytes.to_vec());
        }
        doc.resolve(2);
        doc.sorted_requests()
    };

    // Primary covers Latin text: Fallback, HiddenChild, and unused Def bold stay deferred.
    assert_eq!(
        run(
            r#"<p class="p">hello</p><div class="gone"><span class="hc">secret</span></div><p class="d">reg</p>"#,
            MONO,
        ),
        [
            "https://fonts.test/def-reg.woff2",
            "https://fonts.test/primary.woff2",
        ]
    );

    // Primary loads but lacks Hangul glyph: Fallback is fetched on the follow-up pass.
    assert_eq!(
        run(r#"<p class="p">hello 한</p>"#, MONO),
        [
            "https://fonts.test/fallback.woff2",
            "https://fonts.test/primary.woff2",
        ]
    );

    // Primary fails (empty bytes): Fallback is fetched on recovery pass.
    assert_eq!(
        run(r#"<p class="p">hello</p>"#, b""),
        [
            "https://fonts.test/fallback.woff2",
            "https://fonts.test/primary.woff2",
        ]
    );

    // Uninstalled leading family falls through to Fallback immediately.
    assert_eq!(
        run(r#"<p class="m">hello</p>"#, MONO),
        ["https://fonts.test/fallback.woff2"]
    );

    // No text still loads the primary family: font-relative units (cap, ch, ex, ic) read
    // their metrics from it. Fallbacks need glyph coverage, so they stay deferred.
    assert_eq!(
        run(r#"<div class="p"></div>"#, MONO),
        ["https://fonts.test/primary.woff2"]
    );
}

#[test]
fn same_source_keeps_both_variable_weight_ranges() {
    let requests = fetch_requests(
        r#"
        @font-face { font-family: F; src: url("/var.woff2"); font-weight: 100 300; }
        @font-face { font-family: F; src: url("/var.woff2"); font-weight: 700 900; }
        @font-face { font-family: F; src: url("/w600.woff2"); font-weight: 600; }
        p { font-family: F; font-weight: 800; }
        "#,
        "<p>hello</p>",
    );
    assert_eq!(requests, ["https://fonts.test/var.woff2"]);
}

#[test]
fn matching_width_query_is_critical_and_print_or_disabled_are_not() {
    let make = |head_link: &str| {
        let html = format!("<head>{head_link}</head><p>hello</p>");
        crate::style::cssom::init_style_prefs();
        let base = url::Url::parse("https://fonts.test/").expect("base url parses");
        let dom = Document::parse_html_parts_deferred(
            &[&html],
            base,
            Viewport {
                width: 800.0,
                height: 600.0,
                hidpi_scale: 1.0,
            },
            true,
        );
        let provider = std::sync::Arc::new(crate::resources::net::KitesurfNetProvider::new());
        let mut doc = WaveDoc::from_document(dom, wave_text::fonts::FontRegistry::new());
        doc.net_provider = Some(provider.clone());
        doc.scan_initial_resources();
        let crit = doc.has_pending_critical_resources();
        let reqs: Vec<String> = provider
            .take_deliveries()
            .into_iter()
            .map(|delivery| delivery.url)
            .collect();
        (crit, reqs)
    };

    let (crit_mq, reqs_mq) = make(
        r#"<link rel="stylesheet" href="data:text/css,mq" media="screen and (min-width: 1px)">"#,
    );
    assert!(crit_mq, "matching media query must remain render-blocking");
    assert_eq!(reqs_mq, ["data:text/css,mq"]);

    let (crit_print, reqs_print) =
        make(r#"<link rel="stylesheet" href="data:text/css,print" media="print">"#);
    assert!(!crit_print, "print stylesheet must not block DCL");
    assert_eq!(reqs_print, ["data:text/css,print"]);

    let (crit_disabled, reqs_disabled) =
        make(r#"<link rel="stylesheet" href="data:text/css,off" disabled>"#);
    assert!(!crit_disabled, "disabled stylesheet must not block DCL");
    assert!(
        reqs_disabled.is_empty(),
        "disabled stylesheet is not fetched"
    );
}

#[test]
fn pseudo_element_icon_font_fetches_during_style_resolve_and_mixed_family_gates_fallback() {
    let css = r#"
        @font-face { font-family: "Icons"; src: url("/icons.woff2"); unicode-range: U+F000-F8FF; }
        @font-face { font-family: "Mixed"; src: url("/mixed-plain.woff2"); }
        @font-face { font-family: "Mixed"; src: url("/mixed-cjk.woff2"); unicode-range: U+4E00-9FFF; }
        @font-face { font-family: "Fallback"; src: url("/fallback.woff2"); }
        .ico::before { font-family: "Icons"; content: "\f002"; }
        p { font-family: "Mixed", "Fallback"; }
    "#;
    let mut doc = document_with_stylesheet(css, "<span class='ico'></span><p>hello</p>");
    doc.doc.handle_messages();
    doc.resolve_style();

    let reqs = doc.sorted_requests();
    assert_eq!(
        reqs,
        [
            "https://fonts.test/icons.woff2",
            "https://fonts.test/mixed-plain.woff2",
        ],
        "pseudo-element icon font must fetch on resolve_style and plain face must gate Fallback"
    );
}

#[test]
fn script_and_style_non_latin_text_does_not_bump_non_latin_writes() {
    let html = "<script>const s = '\u{4E2D}\u{6587}';</script><style>/* \u{65E5}\u{672C} */</style><p>ascii</p>";
    let doc = document_with_stylesheet("", html);
    assert_eq!(
        doc.doc.non_latin_text_writes(),
        0,
        "non-rendered script/style text must not bump non_latin_text_writes"
    );
}

#[test]
fn setting_disabled_on_loaded_link_unloads_stylesheet() {
    let css = "p { color: rgb(255, 0, 0); }";
    let mut doc = document_with_stylesheet(css, "<p id='p'>hi</p>");
    doc.doc.handle_messages();
    doc.resolve_style();

    let link = doc
        .doc
        .query_selector(doc.doc.root(), "link")
        .expect("selector")
        .expect("link");
    let p = doc
        .doc
        .query_selector(doc.doc.root(), "#p")
        .expect("selector")
        .expect("#p");
    let red = *doc.doc.primary_styles(p).expect("styled").get_color();
    assert_eq!(red.components.0, 1.0);
    assert_eq!(red.components.1, 0.0);
    assert_eq!(red.components.2, 0.0);

    doc.doc
        .set_attr(link, local_name!("disabled"), NamespaceId::None, None, "");
    doc.resolve_style();
    let after = *doc.doc.primary_styles(p).expect("styled").get_color();
    assert_ne!(
        (after.components.0, after.components.1, after.components.2),
        (1.0, 0.0, 0.0),
        "setting disabled on a loaded <link> must unload its stylesheet"
    );

    // Removing href after disabled unload must not panic on already-cleared special data.
    doc.doc
        .remove_attr(link, &local_name!("href"), NamespaceId::None);
    doc.resolve_style();
}

#[test]
fn dynamic_pseudo_content_fetches_subset_when_family_already_used_by_body() {
    let css = r#"
        @font-face { font-family: "Icons"; src: url("/icons.woff2"); unicode-range: U+E900-E9FF; }
        body { font-family: "Icons", sans-serif; }
        .ico::before { font-family: "Icons"; content: "\e900"; }
    "#;
    let mut doc = document_with_stylesheet(css, "<div id='host'>plain</div>");
    doc.doc.handle_messages();
    doc.resolve_style();
    assert!(
        doc.requests().is_empty(),
        "subset stays deferred without U+E900"
    );

    let host = doc
        .doc
        .query_selector(doc.doc.root(), "#host")
        .expect("selector")
        .expect("#host");
    let span = doc
        .doc
        .create_element(local_name!("span"), NamespaceId::Html, None);
    doc.doc
        .set_attr(span, local_name!("class"), NamespaceId::None, None, "ico");
    doc.doc.append_child(host, span);
    doc.resolve_style();

    assert_eq!(
        doc.requests(),
        ["https://fonts.test/icons.woff2"],
        "dynamically added ::before content must trigger subset fetch on resolve_style"
    );
}

#[test]
fn steady_state_restyle_does_not_scan_for_pending_faces() {
    let stylesheet = r#"
        @font-face { font-family: "Unused"; src: url("/unused.woff2"); }
        p { color: rgb(1, 2, 3); }
    "#;
    let mut doc = document_with_stylesheet(stylesheet, "<p id='p'>hello</p>");
    doc.resolve(2);
    assert!(doc.requests().is_empty(), "an unused face stays deferred");
    let pending = doc.doc.pending_font_faces.len();
    assert!(
        pending > 0,
        "the first flush must keep the unused face pending"
    );

    // A colour-only restyle keeps the element's font style struct, so it must not arm a scan.
    let p = doc
        .doc
        .query_selector(doc.doc.root(), "#p")
        .expect("selector")
        .expect("#p");
    doc.doc.set_attr(
        p,
        local_name!("style"),
        NamespaceId::None,
        None,
        "color: rgb(9, 9, 9)",
    );
    doc.resolve_style();

    assert_eq!(
        doc.doc.pending_font_faces.len(),
        pending,
        "a restyle that changes no font, display state, or text must not walk the flat tree"
    );
    assert!(doc.requests().is_empty());
}

#[test]
fn showing_a_hidden_element_fetches_its_pending_face() {
    let stylesheet = r#"
        @font-face { font-family: "Hidden"; src: url("/hidden.woff2"); }
        .gone { display: none; font-family: "Hidden"; }
        .shown { font-family: "Hidden"; }
    "#;
    let mut doc = document_with_stylesheet(stylesheet, "<div id='d' class='gone'>secret</div>");
    doc.resolve(2);
    assert!(
        doc.requests().is_empty(),
        "a display:none face stays deferred"
    );

    let d = doc
        .doc
        .query_selector(doc.doc.root(), "#d")
        .expect("selector")
        .expect("#d");
    doc.doc
        .set_attr(d, local_name!("class"), NamespaceId::None, None, "shown");
    doc.resolve_style();

    assert_eq!(
        doc.requests(),
        ["https://fonts.test/hidden.woff2"],
        "a display:none -> block change must fetch the newly visible face"
    );
}

#[test]
fn changing_font_family_fetches_the_pending_face() {
    let stylesheet = r#"
        @font-face { font-family: "Late"; src: url("/late.woff2"); }
        p { font-family: serif; }
    "#;
    let mut doc = document_with_stylesheet(stylesheet, "<p id='p'>hello</p>");
    doc.resolve(2);
    assert!(doc.requests().is_empty());

    let p = doc
        .doc
        .query_selector(doc.doc.root(), "#p")
        .expect("selector")
        .expect("#p");
    doc.doc.set_attr(
        p,
        local_name!("style"),
        NamespaceId::None,
        None,
        "font-family: \"Late\"",
    );
    doc.resolve_style();

    assert_eq!(
        doc.requests(),
        ["https://fonts.test/late.woff2"],
        "a font-family change must fetch the newly used face"
    );
}

#[test]
fn inserted_text_fetches_a_subset_face() {
    let stylesheet = format!(
        r#"{} p {{ font-family: "Subset"; }}"#,
        face(Some("U+0370-03FF"))
    );
    let mut doc = document_with_stylesheet(&stylesheet, "<p id='p'>hello</p>");
    doc.resolve(2);
    assert!(
        doc.requests().is_empty(),
        "a subset stays deferred until its codepoint appears"
    );

    let text_id = doc.doc.create_text("Ω");
    let p = doc
        .doc
        .query_selector(doc.doc.root(), "#p")
        .expect("selector")
        .expect("#p");
    doc.doc.append_child(p, text_id);
    doc.resolve_style();

    assert_eq!(
        doc.requests(),
        [FONT_URL],
        "inserted text must fetch the subset that covers it"
    );
}

#[test]
fn a_face_declared_after_steady_state_is_fetched() {
    // The face is declared after the document has settled, and the text already names the
    // family. Only the new @font-face can arm the scan, so this pins the queue_font_faces path.
    let mut doc =
        document_with_stylesheet("", r#"<p id='p' style='font-family: "Late"'>hello</p>"#);
    doc.resolve(2);
    assert!(
        doc.requests().is_empty(),
        "a family with no declared face fetches nothing"
    );

    let style = doc
        .doc
        .create_element(local_name!("style"), NamespaceId::Html, None);
    let text = doc
        .doc
        .create_text(r#"@font-face { font-family: "Late"; src: url("/late.woff2"); }"#);
    doc.doc.append_child(style, text);
    let head = doc
        .doc
        .query_selector(doc.doc.root(), "head")
        .expect("selector")
        .expect("head");
    doc.doc.append_child(head, style);
    doc.resolve_style();

    assert_eq!(
        doc.requests(),
        ["https://fonts.test/late.woff2"],
        "a dynamically declared face must arm the scan and fetch"
    );
}

#[test]
fn failed_font_face_skips_invalidation_only_when_family_is_unregistered() {
    const MONO: &[u8] = include_bytes!("../../../../engine/public/fonts/NotoSansMono.ttf");

    // Case 1: failed @font-face for a family with no registered faces skips inline invalidation.
    let mut doc = document_with_stylesheet(
        r#"
            @font-face { font-family: "GhostFace"; src: url("/ghost.woff2") format("woff2"); }
            p { font-family: "GhostFace", sans-serif; }
        "#,
        "<p>hello</p>",
    );
    doc.resolve(1);
    assert_eq!(doc.requests().len(), 1);
    doc.doc.deliver_font("GhostFace", Vec::new());
    doc.doc.handle_messages();
    assert!(
        !doc.doc.has_pending_font_invalidation(),
        "failed @font-face for an unregistered family must not invalidate inline contexts"
    );

    // Case 2 (negative control): failed @font-face for a family that already has a registered face
    // must still invalidate inline contexts so the existing face is unmasked.
    let mut doc2 = document_with_stylesheet(
        r#"
            @font-face { font-family: "DualFace"; font-weight: 400; src: url("/reg.ttf"); }
            @font-face { font-family: "DualFace"; font-weight: 700; src: url("/bold.woff2") format("woff2"); }
            .r { font-family: "DualFace"; font-weight: 400; }
            .b { font-family: "DualFace"; font-weight: 700; }
        "#,
        r#"<p class="r">a</p><p class="b">b</p>"#,
    );
    doc2.resolve(1);
    assert_eq!(doc2.requests().len(), 2);
    // Deliver regular face first and settle layout, then fail bold face.
    doc2.doc.deliver_font("DualFace", MONO.to_vec());
    doc2.resolve(1);
    assert!(!doc2.doc.has_pending_font_invalidation());
    doc2.doc.deliver_font("DualFace", Vec::new());
    doc2.doc.handle_messages();
    assert!(
        doc2.doc.has_pending_font_invalidation(),
        "failed @font-face for an already-registered family must still invalidate inline contexts"
    );
}

const SYMBOLS: &[(u32, u32)] = &[(0x2100, 0x2BFF)];
const HAN: &[(u32, u32)] = &[(0x4E00, 0x9FFF)];

#[test]
fn generated_symbols_count_as_a_non_latin_write_once_laid_out() {
    for css in [
        r#"p::before { content: "\25B6"; }"#,
        "p::before { content: counter(x, circle); }",
        "p::after { content: counter(x, square); }",
        "p { display: list-item; list-style-type: square; }",
    ] {
        let mut doc = document_with_stylesheet(css, "<p>ascii</p>");
        doc.resolve_style();
        assert_eq!(doc.doc.non_latin_text_writes(), 0, "{css} before layout");
        assert!(!doc.doc.text_uses_codepoints(SYMBOLS), "{css} too early");

        doc.doc.resolve_layout(0.0);
        assert_eq!(doc.doc.non_latin_text_writes(), 1, "{css} after layout");
        assert!(doc.doc.text_uses_codepoints(SYMBOLS), "{css} after layout");
        assert!(!doc.doc.text_uses_codepoints(HAN), "{css} wants no Han");
    }
}

#[test]
fn generated_text_the_base_and_author_faces_cover_is_not_a_write() {
    let css = r#"
        p::before { content: "Note: "; }
        q::before { content: open-quote; }
        .icon::before { content: "\f002"; }
    "#;
    let body = "<p>a</p><q>b</q><i class='icon'></i><ul><li>c</li></ul>\
                <script>const s = '\u{4E2D}';</script><style>/* \u{65E5} */</style>";
    let mut doc = document_with_stylesheet(css, body);
    doc.doc.resolve_layout(0.0);

    for (generated, name) in [(0x2022, "bullet"), (0x201C, "quote"), (0xF002, "icon")] {
        assert!(
            doc.doc.text_uses_codepoints(&[(generated, generated)]),
            "the {name} was generated"
        );
    }
    assert_eq!(
        doc.doc.non_latin_text_writes(),
        0,
        "bullets, quotes, web-font icons and script text must not start a probe"
    );
    assert!(!doc.doc.text_uses_codepoints(SYMBOLS));
    assert!(
        doc.doc.text_uses_codepoints(&[(0x63, 0x63)]),
        "an ASCII range still reads ASCII text"
    );
}

#[test]
fn generated_text_counts_again_only_for_a_new_kind_of_face() {
    let css = r#"p::before { content: "\25B6"; } .han::before { content: "\6F22"; }"#;
    let mut doc = document_with_stylesheet(css, "<p id='p'>a</p><p>b</p>");
    doc.doc.resolve_layout(0.0);
    doc.doc.resolve_layout_full(0.0);
    assert_eq!(
        doc.doc.non_latin_text_writes(),
        1,
        "a rebuilt box tree with the same symbols must not count again"
    );

    let p = doc
        .doc
        .query_selector(doc.doc.root(), "#p")
        .expect("selector")
        .expect("#p");
    doc.doc
        .set_attr(p, local_name!("class"), NamespaceId::None, None, "han");
    doc.doc.resolve_layout_full(0.0);
    assert_eq!(doc.doc.non_latin_text_writes(), 2, "Han is a new face");
    assert!(doc.doc.text_uses_codepoints(HAN));

    doc.doc
        .remove_attr(p, &local_name!("class"), NamespaceId::None);
    doc.doc.resolve_layout_full(0.0);
    assert_eq!(doc.doc.non_latin_text_writes(), 2);
    assert!(
        !doc.doc.text_uses_codepoints(HAN),
        "generated text leaves with its box"
    );
}

#[test]
fn mixed_page_requests_the_same_faces() {
    let css = r#"
        @font-face { font-family: "Body"; src: url("/body-latin"); unicode-range: U+0-FF; }
        @font-face { font-family: "Body"; src: url("/body-greek"); unicode-range: U+370-3FF; }
        @font-face { font-family: "Display"; src: url("/display-latin"); unicode-range: U+0-FF; }
        @font-face { font-family: "Hidden"; src: url("/hidden"); }
        body { font-family: "Body"; }
        h1 { font-family: "Display"; }
        textarea { font-family: "Body"; }
        .gone { display: none; font-family: "Hidden"; }
        li::marker { font-family: "Body"; }
        p::before { content: "\3A9"; font-family: "Body"; }
    "#;
    let body = "<h1>Title</h1><p>text</p><textarea>edit</textarea>\
        <ul><li>item</li></ul><div class='gone'>secret</div>";
    let mut doc = document_with_stylesheet(css, body);
    doc.resolve(2);
    let mut requests = doc.requests();
    requests.sort();
    assert_eq!(
        requests,
        [
            "https://fonts.test/body-greek",
            "https://fonts.test/body-latin",
            "https://fonts.test/display-latin",
        ]
    );
}

#[test]
fn a_face_added_after_first_layout_requests_only_with_its_characters() {
    let cases: [(&str, &[&str]); 3] = [
        ("<p>hello</p>", &[]),
        ("<p>\u{3A9}</p>", &["https://fonts.test/late"]),
        ("<p style='font-family: \"Other\"'>\u{3A9}</p>", &[]),
    ];
    for (body, expected) in cases {
        let mut doc = document_with_stylesheet("p { font-family: \"Late\"; }", body);
        doc.resolve(2);
        let style = doc
            .doc
            .create_element(local_name!("style"), NamespaceId::Html, None);
        let rule = doc.doc.create_text(
            "@font-face { font-family: \"Late\"; src: url(\"/late\"); unicode-range: U+370-3FF; }",
        );
        doc.doc.append_child(style, rule);
        let head = doc
            .doc
            .query_selector(doc.doc.root(), "head")
            .expect("selector")
            .expect("head");
        doc.doc.append_child(head, style);
        doc.resolve_style();
        assert_eq!(doc.requests(), expected, "{body}");
    }
}

#[test]
fn added_text_requests_the_subset_that_holds_it() {
    let css = r#"
        @font-face { font-family: "Sub"; src: url("/greek"); unicode-range: U+370-3FF; }
        @font-face { font-family: "Sub"; src: url("/cyrillic"); unicode-range: U+400-4FF; }
        p { font-family: "Sub"; }
    "#;
    let mut doc = document_with_stylesheet(css, "<p id='p'>hello</p>");
    doc.resolve(2);
    assert!(doc.requests().is_empty());
    let p = doc
        .doc
        .query_selector(doc.doc.root(), "#p")
        .expect("selector")
        .expect("#p");
    let cyrillic = doc.doc.create_text("\u{416}");
    doc.doc.append_child(p, cyrillic);
    doc.resolve_style();
    assert_eq!(doc.requests(), ["https://fonts.test/cyrillic"]);
    let greek = doc.doc.create_text("\u{3A9}");
    doc.doc.append_child(p, greek);
    doc.resolve_style();
    let mut requests = doc.requests();
    requests.sort();
    assert_eq!(
        requests,
        ["https://fonts.test/cyrillic", "https://fonts.test/greek"]
    );
}

#[test]
fn a_page_reads_its_text_once_only_with_faces_on_hold() {
    let body = "<p>one</p><p>two</p><p>three</p>";
    let mut plain = document_with_stylesheet("p { font-family: \"Unused\"; }", body);
    FONT_TEXT_READS.set(0);
    plain.resolve_style();
    assert_eq!(FONT_TEXT_READS.get(), 0, "no pending face reads no text");

    let css = r#"
        @font-face { font-family: "Unused"; src: url("/unused"); unicode-range: U+E000-E0FF; }
        p { font-family: "Unused"; }
    "#;
    let mut faced = document_with_stylesheet(css, body);
    FONT_TEXT_READS.set(0);
    faced.resolve_style();
    assert_eq!(FONT_TEXT_READS.get(), 3, "each text is read once");
}
