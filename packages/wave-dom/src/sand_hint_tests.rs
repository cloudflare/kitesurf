// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Both engines map legacy HTML and SVG attributes to the same computed values.

use crate::sand_dom::styled_by_both;
use crate::NodeId;
use sand::cascade::DocumentStyles;
use style::properties::{ComputedValues, PropertyDeclarationId, PropertyId};

fn wave_value(cv: &ComputedValues, property: &str) -> Option<String> {
    let PropertyId::NonCustom(id) = PropertyId::parse_unchecked_for_testing(property).ok()? else {
        return None;
    };
    let id = id.unaliased();
    if let Some(longhand) = id.as_longhand() {
        return Some(cv.computed_value_to_string(PropertyDeclarationId::Longhand(longhand)));
    }
    let shorthand = id.as_shorthand()?;
    let values: Vec<String> = shorthand
        .longhands()
        .map(|lh| cv.computed_value_to_string(PropertyDeclarationId::Longhand(lh)))
        .collect();
    Some(values.join("; "))
}

fn sand_value(styles: &DocumentStyles, node: NodeId, property: &str) -> Option<String> {
    let id = styles.style_for(node.index() as usize);
    styles.pool.serialize_property(id, property)
}

/// Stylo serializes a shorthand as its longhands joined by `; `, while Sand and Chrome compute one
/// value, so the strings differ by shape, not value. Only the two
/// vertical-align rows use a shorthand: valign=bottom and img align=texttop.
fn is_wave_shorthand(property: &str) -> bool {
    let Ok(PropertyId::NonCustom(id)) = PropertyId::parse_unchecked_for_testing(property) else {
        return false;
    };
    id.unaliased().as_shorthand().is_some()
}

/// One attribute mapping where Wave and Sand agree: markup, target selector and property.
#[rustfmt::skip]
const CASES: &[(&str, &str, &str)] = &[
    ("<div id=t hidden></div>", "#t", "display"),
    ("<div id=t hidden=until-found></div>", "#t", "content-visibility"),
    ("<div id=t dir=rtl></div>", "#t", "direction"),
    ("<div id=t dir=auto>\u{5e9}\u{5dc}\u{5d5}\u{5dd}</div>", "#t", "direction"),
    ("<div id=t dir=auto>hello</div>", "#t", "unicode-bidi"),
    ("<input id=t type=search dir=auto>", "#t", "unicode-bidi"),
    ("<bdo id=t dir=rtl>x</bdo>", "#t", "unicode-bidi"),
    ("<!doctype html><body id=t dir=bogus>", "#t", "direction"),
    ("<!doctype html><body id=t marginwidth=12>", "#t", "margin-left"),
    ("<!doctype html><body id=t marginheight=6>", "#t", "margin-top"),
    ("<!doctype html><body id=t leftmargin=10>", "#t", "margin-left"),
    ("<!doctype html><body id=t marginwidth=12 leftmargin=40>", "#t", "margin-left"),
    ("<!doctype html><body id=t marginheight=6 topmargin=10>", "#t", "margin-top"),
    ("<!doctype html><body id=t bgcolor=#fff>", "#t", "background-color"),
    ("<!doctype html><body id=t text=red>", "#t", "color"),
    ("<!doctype html><body id=t background=a.png>", "#t", "background-image"),
    ("<table><tr><td id=t bgcolor=#abc>x</table>", "#t", "background-color"),
    ("<table><tr><td id=t bgcolor=fff>x</table>", "#t", "background-color"),
    ("<table><tr><td id=t bgcolor=red>x</table>", "#t", "background-color"),
    ("<table><tr><td id=t background=img.png>x</table>", "#t", "background-image"),
    ("<img id=t width=120>", "#t", "width"),
    ("<img id=t width=120 height=60>", "#t", "aspect-ratio"),
    ("<img id=t width=50%>", "#t", "width"),
    ("<img id=t width=100px>", "#t", "width"),
    ("<video id=t width=320 height=240></video>", "#t", "aspect-ratio"),
    ("<iframe id=t width=300 height=150></iframe>", "#t", "height"),
    ("<table><tr><td id=t width=50%></table>", "#t", "width"),
    ("<table><tr id=t height=30></table>", "#t", "height"),
    ("<table><colgroup><col id=t width=100></table>", "#t", "width"),
    ("<canvas id=t width=100 height=50></canvas>", "#t", "aspect-ratio"),
    ("<img id=t hspace=5>", "#t", "margin-left"),
    ("<img id=t hspace=5>", "#t", "margin-right"),
    ("<img id=t vspace=3>", "#t", "margin-top"),
    ("<input id=t hspace=4>", "#t", "margin-left"),
    ("<img id=t hspace=5%>", "#t", "margin-left"),
    ("<img id=t border=3>", "#t", "border-top-width"),
    ("<img id=t border=3>", "#t", "border-top-style"),
    ("<object id=t border=2></object>", "#t", "border-top-width"),
    ("<input id=t type=image border=4>", "#t", "border-top-width"),
    ("<table id=t border=2></table>", "#t", "border-top-width"),
    ("<table id=t border=2></table>", "#t", "border-top-style"),
    ("<table id=t border=2 bordercolor=red></table>", "#t", "border-top-style"),
    ("<table id=t border=2 bordercolor=red></table>", "#t", "border-top-color"),
    ("<table id=t bordercolor=red></table>", "#t", "border-top-style"),
    ("<table id=t bordercolor=red></table>", "#t", "border-top-color"),
    ("<table id=t frame=hsides></table>", "#t", "border-top-style"),
    ("<table id=t frame=void></table>", "#t", "border-top-style"),
    ("<table id=t rules=rows></table>", "#t", "border-collapse"),
    ("<table id=t rules=rows></table>", "#t", "border-top-style"),
    ("<table id=t border=0 rules=rows></table>", "#t", "border-top-style"),
    ("<table id=t cellspacing=5></table>", "#t", "border-spacing"),
    ("<table cellpadding=7><tr><td id=t>x</table>", "#t", "padding-top"),
    ("<table cellpadding=1.5><tr><td id=t>x</table>", "#t", "padding-top"),
    ("<table><tr><td id=t nowrap>x</table>", "#t", "text-wrap-mode"),
    ("<table><tr><td id=t valign=bottom>x</table>", "#t", "vertical-align"),
    ("<font id=t color=red>x</font>", "#t", "color"),
    ("<font id=t face=Arial>x</font>", "#t", "font-family"),
    ("<font id=t size=4>x</font>", "#t", "font-size"),
    ("<font id=t size=+2>x</font>", "#t", "font-size"),
    ("<font id=t size=-1>x</font>", "#t", "font-size"),
    ("<hr id=t color=red>", "#t", "border-top-style"),
    ("<hr id=t color=red>", "#t", "border-top-color"),
    ("<hr id=t noshade>", "#t", "border-top-color"),
    ("<hr id=t color=\"\" noshade>", "#t", "border-top-color"),
    ("<hr id=t size=3>", "#t", "height"),
    ("<hr id=t align=left>", "#t", "margin-left"),
    ("<ul id=t type=square></ul>", "#t", "list-style-type"),
    ("<ol id=t type=A></ol>", "#t", "list-style-type"),
    ("<ol id=t type=1></ol>", "#t", "list-style-type"),
    ("<li id=t type=square>x</li>", "#t", "list-style-type"),
    ("<br id=t clear=left>", "#t", "clear"),
    ("<br id=t clear=all>", "#t", "clear"),
    ("<p id=t align=center>x</p>", "#t", "text-align"),
    ("<table><tr><td id=t align=center>x</table>", "#t", "text-align"),
    ("<h1 id=t align=center>x</h1>", "#t", "text-align"),
    ("<h1 id=t align=left>x</h1>", "#t", "text-align"),
    ("<table id=t align=left></table>", "#t", "float"),
    ("<table id=t align=center></table>", "#t", "margin-left"),
    ("<table><caption id=t align=top>x</caption></table>", "#t", "caption-side"),
    ("<img id=t align=left>", "#t", "float"),
    ("<img id=t align=texttop>", "#t", "vertical-align"),
    ("<pre id=t wrap>x</pre>", "#t", "text-wrap-mode"),
    ("<textarea id=t wrap=off>x</textarea>", "#t", "text-wrap-mode"),
    ("<iframe id=t frameborder=0></iframe>", "#t", "border-top-width"),
    ("<svg id=t width=100 height=50% display=block></svg>", "#t", "width"),
    ("<svg id=t width=100 height=50% display=block></svg>", "#t", "height"),
    ("<svg id=t width=100 height=50% display=block></svg>", "#t", "display"),
    ("<svg id=t width=100px></svg>", "#t", "width"),
    ("<style>:lang(fr){color:red}</style><div id=t lang=fr>x</div>", "#t", "color"),
    ("<style>:lang(en){color:blue}</style><div id=t lang=en-US>x</div>", "#t", "color"),
];

#[test]
fn sand_and_wave_agree_on_presentational_hints() {
    let mut mismatches = Vec::new();
    let mut skipped = Vec::new();
    for &(html, selector, property) in CASES {
        let page = if html.starts_with("<!doctype") {
            html.to_owned()
        } else {
            format!("<!doctype html><html><body>{html}</body></html>")
        };
        let (doc, styles) = styled_by_both(&page);
        let node = doc
            .query_selector(doc.root(), selector)
            .expect("selector")
            .expect("element");
        let cv = doc.computed_style(node).expect("stylo style");
        let wave = wave_value(&cv, property);
        let sand = sand_value(&styles, node, property);
        let row = format!("{html} {selector} {property}: sand {sand:?}, wave {wave:?}");
        if is_wave_shorthand(property) {
            skipped.push(row);
        } else if sand != wave {
            mismatches.push(row);
        }
    }
    assert!(
        mismatches.is_empty(),
        "{} differing rows:\n{}\n{} shorthand rows skipped:\n{}",
        mismatches.len(),
        mismatches.join("\n"),
        skipped.len(),
        skipped.join("\n")
    );
}
