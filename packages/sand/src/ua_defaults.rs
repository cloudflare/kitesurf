// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

//! Default HTML user-agent stylesheet for standalone Sand callers.

/// Default HTML user-agent stylesheet applied at the UserAgent origin.
pub static DEFAULT_HTML_UA_CSS: &str = r#"
@namespace url(http://www.w3.org/1999/xhtml);
@namespace mathml url(http://www.w3.org/1998/Math/MathML);
html, body, div, p, section, article, aside, header, footer, main, nav, figure, figcaption,
address, blockquote, details, dialog, fieldset, legend, form, hgroup, search,
h1, h2, h3, h4, h5, h6, ul, ol, dl, dt, dd, pre, hr, center, dir, menu, listing, plaintext, xmp,
optgroup, option, frame, frameset {
  display: block;
}
head, title, base, link, meta, style, script, template, param, datalist, area, basefont, noembed,
noframes {
  display: none;
}
[hidden] { display: none; }
input[type="hidden"] { display: none; }
slot { display: contents; }
summary { display: block; }
body { display: block; margin: 8px; }
p, blockquote, figure, ul, ol, dir, menu, dl, pre, listing, plaintext, xmp { margin-block: 1em; }
:is(ul, ol, dir, menu, dl) :is(ul, ol, dir, menu, dl) { margin-block: 0; }
blockquote, figure { margin-inline: 40px; }
center { text-align: center; }
dd { margin-inline-start: 40px; }
h1 { font-size: 2em; font-weight: bold; margin-block: 0.67em; }
h2 { font-size: 1.5em; font-weight: bold; margin-block: 0.83em; }
h3 { font-size: 1.17em; font-weight: bold; margin-block: 1em; }
h4 { font-weight: bold; margin-block: 1.33em; }
h5 { font-size: 0.83em; font-weight: bold; margin-block: 1.67em; }
h6 { font-size: 0.67em; font-weight: bold; margin-block: 2.33em; }
li { display: list-item; }
ul, ol, dir, menu { padding-inline-start: 40px; }
ul, dir, menu { list-style-type: disc; }
ol { list-style-type: decimal; }
:is(ul, ol, dir, menu) :is(ul, dir, menu) { list-style-type: circle; }
:is(ul, ol, dir, menu) :is(ul, ol, dir, menu) :is(ul, dir, menu) { list-style-type: square; }
b, strong { font-weight: bolder; }
optgroup { font-weight: bold; }
option { padding: 0 2px 1px; min-height: 1.2em; white-space: nowrap; }
optgroup > option { padding-left: 20px; }
i, em, cite, dfn, var, address { font-style: italic; }
u, ins { text-decoration-line: underline; }
s, strike, del { text-decoration-line: line-through; }
abbr[title], acronym[title] { text-decoration-line: underline; text-decoration-style: dotted; }
a:link { color: #0000EE; text-decoration-line: underline; }
nobr { white-space: nowrap; }
mark { background-color: yellow; color: black; }
small { font-size: smaller; }
big { font-size: larger; }
sub { vertical-align: sub; font-size: smaller; }
sup { vertical-align: super; font-size: smaller; }
code, kbd, samp, tt, pre, listing, plaintext, xmp { font-family: monospace; }
pre, listing, plaintext, xmp { white-space: pre; }
hr { color: gray; border: 1px inset; margin: 0.5em auto; overflow: hidden; }
fieldset {
  margin-inline: 2px;
  border: 2px groove #efefef;
  padding-block: 0.35em 0.625em;
  padding-inline: 0.75em;
}
legend { padding-inline: 2px; }
dialog {
  position: absolute;
  inset-inline: 0;
  width: fit-content;
  height: fit-content;
  margin: auto;
  border: solid;
  padding: 1em;
  color: CanvasText;
  background-color: Canvas;
}
table {
  display: table;
  border-collapse: separate;
  border-spacing: 2px;
  box-sizing: border-box;
  text-indent: 0;
}
caption { display: table-caption; text-align: center; }
colgroup { display: table-column-group; }
col { display: table-column; }
thead { display: table-header-group; }
tbody { display: table-row-group; }
tfoot { display: table-footer-group; }
tr { display: table-row; vertical-align: inherit; }
thead, tbody, tfoot, table > tr { vertical-align: middle; }
thead, tbody, tfoot, tr { border-color: inherit; }
td, th { display: table-cell; padding: 1px; vertical-align: inherit; }
th { font-weight: bold; text-align: -moz-center-or-inherit; }
button, input, select, textarea {
  display: inline-block;
  box-sizing: border-box;
  font-size: 13.3333px;
  font-family: sans-serif;
  margin: 0;
}
input, textarea {
  padding: 1px 2px;
  border: 2px inset #767676;
  background-color: Field;
  color: FieldText;
}
input[type="checkbox"], input[type="radio"] {
  padding: 0;
  border: 0;
  background-color: transparent;
}
input[type="hidden"], input[type="image"] {
  padding: 0;
  border: 0;
  background-color: transparent;
}
textarea {
  padding: 2px;
  border: 1px solid #767676;
  white-space: pre-wrap;
  overflow: auto;
}
select {
  border: 1px solid #767676;
  background-color: Field;
  color: FieldText;
  white-space: pre;
}
img, *|svg, canvas, video, iframe, embed, object { display: inline; }
iframe { border: 2px inset; }
*|svg:not(:root) { overflow: hidden; }
rp { display: none; }
ruby { display: ruby; }
ruby > rt { display: ruby-text; font-size: 50%; }
mathml|math { display: math; }
"#;

#[cfg(test)]
mod tests {
    use super::DEFAULT_HTML_UA_CSS;
    use crate::limits::StyleLimits;
    use crate::syntax::{parse_stylesheet, tokenize, TokenKind};

    #[test]
    fn default_ua_css_parses_without_truncation() {
        let limits = StyleLimits::default();
        let sheet = parse_stylesheet(DEFAULT_HTML_UA_CSS, &limits);
        assert!(!sheet.truncated);
        assert!(!sheet.rules.is_empty());
        assert!(!sheet.decls.is_empty());
        let (tokens, truncated) = tokenize(DEFAULT_HTML_UA_CSS, &limits);
        assert!(!truncated);
        let bad = tokens
            .iter()
            .any(|token| matches!(token.kind, TokenKind::BadString | TokenKind::BadUrl));
        assert!(!bad);
    }
}
