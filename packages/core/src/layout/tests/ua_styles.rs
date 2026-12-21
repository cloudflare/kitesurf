// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! User-agent and presentational styles, with the values Chrome 159 computes.
//! https://html.spec.whatwg.org/multipage/rendering.html

use crate::DomHandle;

/// Each `(markup, property, value)`: the computed value of the element marked `x`.
fn assert_computed(doctype: &str, cases: &[(&str, &str, &str)]) {
    for (markup, property, expected) in cases {
        let dom = DomHandle::new(
            &format!("{doctype}<body>{markup}"),
            "https://test.example/dir/page",
        );
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        let id = crate::test_support::query_selector_id(&dom, "[x]");
        let value = dom.computed_style_value(id, property);
        assert_eq!(value.as_deref(), Some(*expected), "{property} of {markup}");
    }
}

#[test]
fn ua_sheet_matches_chrome() {
    assert_computed(
        "<!DOCTYPE html>",
        &[
            ("<ul><li><ul x></ul></ul>", "margin-top", "0px"),
            ("<ul x></ul>", "margin-top", "16px"),
            ("<menu x></menu>", "padding-left", "40px"),
            ("<ol><li><menu x></menu></ol>", "list-style-type", "circle"),
            ("<b><b x>a</b></b>", "font-weight", "900"),
            ("<big x>a</big>", "font-size", "19.2px"),
            ("<nobr x>a</nobr>", "text-wrap-mode", "nowrap"),
            ("<a x href=y>a</a>", "cursor", "pointer"),
            ("<a x>a</a>", "cursor", "auto"),
            ("<noframes x></noframes>", "display", "none"),
            ("<audio x></audio>", "display", "none"),
            ("<progress x></progress>", "width", "160px"),
            ("<meter x></meter>", "width", "80px"),
            ("<hr x>", "overflow-x", "hidden"),
            ("<hr x>", "border-top-color", "rgb(128, 128, 128)"),
            ("<fieldset x></fieldset>", "padding-top", "5.6px"),
            ("<fieldset x></fieldset>", "border-top-style", "groove"),
            ("<dialog x open></dialog>", "position", "absolute"),
            ("<dialog x></dialog>", "display", "none"),
            ("<video x></video>", "object-fit", "contain"),
            ("<table><tr><th x>a</table>", "text-align", "center"),
            (
                "<div style='text-align:right'><table><tr><th x>a</table></div>",
                "text-align",
                "right",
            ),
        ],
    );
}

#[test]
fn quirks_tables_reset_inherited_text_styles() {
    let table = "<div style='text-align:right;font-weight:bold'><table x><tr><td>a</table></div>";
    assert_computed(
        "",
        &[
            (table, "text-align", "start"),
            (table, "font-weight", "400"),
        ],
    );
    assert_computed(
        "<!DOCTYPE html>",
        &[
            (table, "text-align", "right"),
            (table, "font-weight", "700"),
        ],
    );
}

#[test]
fn table_border_attributes_reach_the_cells() {
    assert_computed(
        "<!DOCTYPE html>",
        &[
            (
                "<table border><tr><td x>a</table>",
                "border-top-width",
                "1px",
            ),
            (
                "<table border=5><tr><td x>a</table>",
                "border-top-width",
                "1px",
            ),
            (
                "<table border=5><tr><td x>a</table>",
                "border-top-style",
                "inset",
            ),
            (
                "<table border=0><tr><td x>a</table>",
                "border-top-width",
                "0px",
            ),
            ("<table><tr><td x>a</table>", "border-top-width", "0px"),
            ("<table x border=abc></table>", "border-top-width", "1px"),
            (
                "<table rules=cols><tr><td x>a</table>",
                "border-left-style",
                "solid",
            ),
            (
                "<table rules=cols><tr><td x>a</table>",
                "border-top-style",
                "none",
            ),
            ("<table x rules=all></table>", "border-collapse", "collapse"),
            ("<table x frame=above></table>", "border-top-style", "solid"),
            (
                "<table x frame=above></table>",
                "border-left-style",
                "hidden",
            ),
            (
                "<table bordercolor=red border><tr><td x>a</table>",
                "border-top-color",
                "rgb(255, 0, 0)",
            ),
        ],
    );
}

#[test]
fn presentational_attributes_match_chrome() {
    assert_computed(
        "<!DOCTYPE html>",
        &[
            ("<img x align=left>", "float", "left"),
            ("<img x align=center>", "float", "none"),
            ("<img x hspace=5>", "margin-left", "5px"),
            ("<img x border=3>", "border-top-width", "3px"),
            (
                "<iframe x frameborder=0></iframe>",
                "border-top-width",
                "0px",
            ),
            ("<iframe x></iframe>", "border-top-width", "2px"),
            ("<br x clear=all>", "clear", "both"),
            ("<ol x type=a></ol>", "list-style-type", "lower-alpha"),
            ("<ol x type=A></ol>", "list-style-type", "upper-alpha"),
            ("<ul x type=square></ul>", "list-style-type", "square"),
            ("<font x size='+1'>a</font>", "font-size", "18px"),
            ("<font x size='-1'>a</font>", "font-size", "13px"),
            ("<font x size=9>a</font>", "font-size", "48px"),
            ("<font x size=big>a</font>", "font-size", "16px"),
            ("<hr x noshade>", "border-top-style", "solid"),
            ("<hr x size=5>", "height", "3px"),
            ("<hr x align=left width=50>", "margin-left", "0px"),
            (
                "<table><caption x align=bottom>a</caption></table>",
                "caption-side",
                "bottom",
            ),
            ("<li x align=center>a</li>", "text-align", "center"),
            (
                "<table><tr><td x background='a\"b.png'>a</table>",
                "background-image",
                "url(\"https://test.example/dir/a%22b.png\")",
            ),
            // A canvas's attributes set its natural size, not its CSS size.
            (
                "<canvas x width=100 height=50 style='height:30px'></canvas>",
                "width",
                "60px",
            ),
        ],
    );
}
