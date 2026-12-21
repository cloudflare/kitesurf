// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Minimal HTML User-Agent stylesheet loaded at `Origin::UserAgent`.

/// Compact standards-mode HTML UA stylesheet for Stylo cascade resolution.
pub const HTML_UA_CSS: &str = r#"
@namespace url(http://www.w3.org/1999/xhtml);
head, title, base, link, meta, style, script, template, param, source, track, datalist, area {
  display: none;
}
[hidden]:not([hidden="until-found" i]) {
  display: none;
}
[hidden="until-found" i] {
  content-visibility: hidden;
}
dialog:not([open]) {
  display: none;
}
[popover]:not(:popover-open) {
  display: none;
}
input[type="hidden"] {
  display: none;
}
slot {
  display: contents;
}
html, body, div, p, section, article, aside, header, footer, main, nav, figure, figcaption,
address, blockquote, details, dialog, fieldset, legend, form, hgroup, search,
h1, h2, h3, h4, h5, h6, ul, ol, dl, dt, dd, pre, hr, center, dir, menu, listing, plaintext, xmp {
  display: block;
}
summary { display: list-item; }
details:not([open]) > :not(summary) { display: none; }
body { display: block; margin: 8px; }
p, blockquote, figure, ul, ol, dl, pre, listing, plaintext, xmp { margin-block: 1em; }
blockquote, figure { margin-inline: 40px; }
center { text-align: -moz-center; }
dd { margin-inline-start: 40px; }
h1 { font-size: 2em; font-weight: bold; margin-block: 0.67em; }
h2 { font-size: 1.5em; font-weight: bold; margin-block: 0.83em; }
h3 { font-size: 1.17em; font-weight: bold; margin-block: 1em; }
h4 { font-weight: bold; margin-block: 1.33em; }
h5 { font-size: 0.83em; font-weight: bold; margin-block: 1.67em; }
h6 { font-size: 0.67em; font-weight: bold; margin-block: 2.33em; }
li { display: list-item; }
ul, ol { padding-inline-start: 40px; }
ul { list-style-type: disc; }
ol { list-style-type: decimal; }
ul ul, ol ul { list-style-type: circle; }
ul ul ul, ol ul ul, ul ol ul, ol ol ul { list-style-type: square; }
b, strong { font-weight: bold; }
i, em, cite, dfn, var, address { font-style: italic; }
u, ins { text-decoration: underline; }
s, strike, del { text-decoration: line-through; }
a:any-link { color: #0000EE; text-decoration: underline; }
mark { background-color: yellow; color: black; }
pre, code, kbd, samp, tt, listing, plaintext, xmp { font-family: monospace; }
pre, listing, plaintext, xmp { white-space: pre; }
small { font-size: smaller; }
sub { vertical-align: sub; font-size: smaller; }
sup { vertical-align: super; font-size: smaller; }
hr { border-style: inset; border-width: 1px; margin-block: 0.5em; }
table { display: table; border-collapse: separate; border-spacing: 2px; box-sizing: border-box; }
caption { display: table-caption; text-align: center; }
colgroup { display: table-column-group; }
col { display: table-column; }
thead { display: table-header-group; }
tbody { display: table-row-group; }
tfoot { display: table-footer-group; }
tr { display: table-row; }
td, th { display: table-cell; padding: 1px; vertical-align: inherit; }
th { font-weight: bold; text-align: center; }
button, input, select, textarea { display: inline-block; }
button, select { box-sizing: border-box; }
select:is([multiple], [size]:not([size="0"], [size="1"])) {
    overflow: auto;
    font: 13.3333px Arial, sans-serif;
    border: 1px solid gray;
}
select:is([multiple], [size]:not([size="0"], [size="1"])) option {
    display: block;
    white-space: pre;
    padding: 0 2px 1px;
}
select:is([multiple], [size]:not([size="0"], [size="1"])) option:checked { background-color: #cecece; }
select:is([multiple], [size]:not([size="0"], [size="1"])):focus option:checked { background-color: #1967d2; color: white; }
select:is([multiple], [size]:not([size="0"], [size="1"])) optgroup { display: block; }
select:is([multiple], [size]:not([size="0"], [size="1"])) hr { border: none; margin: 0.5em 0 0; }
input, textarea { box-sizing: content-box; }
input[type="button" i], input[type="submit" i], input[type="reset" i] {
    box-sizing: border-box;
    font: 13.3333px Arial, sans-serif;
    padding: 1px 6px;
    border: 2px outset ButtonBorder;
}
textarea { white-space: pre-wrap; }
img, *|svg, canvas, video, iframe, embed, object { display: inline; }
iframe { border: 2px inset; }
*|svg:not(:root) { overflow: hidden; }
::placeholder { color: #757575; }
rp { display: none; }
rt { font-size: 50%; }
[dir="ltr" i], [dir="rtl" i], [dir="auto" i] { unicode-bidi: isolate; }
bdo, bdo[dir] { unicode-bidi: isolate-override; }
address, blockquote, center, div, figure, figcaption, footer, form, header, hr, legend,
listing, main, p, plaintext, pre, summary, xmp, article, aside, h1, h2, h3, h4, h5, h6,
hgroup, nav, section, table, caption, colgroup, col, thead, tbody, tfoot, tr, td, th,
dir, dd, dl, dt, menu, ol, ul, li, bdi, output {
  unicode-bidi: isolate;
}
textarea[dir="auto" i], pre[dir="auto" i], input[type="search" i][dir="auto" i],
input[type="tel" i][dir="auto" i], input[type="url" i][dir="auto" i],
input[type="email" i][dir="auto" i] {
  unicode-bidi: plaintext;
}
"#;

/// Extra UA rule applied when scripting is enabled in the document.
pub const SCRIPTING_UA_CSS: &str = r#"
noscript { display: none !important; }
"#;

/// Extra UA rule applied in quirks mode: table text inherits from the body.
pub const QUIRKS_UA_CSS: &str = r#"
table { color: -moz-inherit-from-body; }
"#;
