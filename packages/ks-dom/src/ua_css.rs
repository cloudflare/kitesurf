// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Minimal HTML User-Agent stylesheet loaded at `Origin::UserAgent`.

/// Compact standards-mode HTML UA stylesheet for Stylo cascade resolution.
pub const HTML_UA_CSS: &str = r#"
head, title, base, link, meta, style, script, noscript, template, param, source, track, datalist {
  display: none;
}
[hidden]:not([hidden="until-found" i]) {
  display: none;
}
html, body, div, p, section, article, aside, header, footer, main, nav, figure, figcaption,
address, blockquote, details, summary, dialog, fieldset, legend, form, hgroup, search,
h1, h2, h3, h4, h5, h6, ul, ol, dl, dt, dd, pre, hr, center, dir, menu, listing, plaintext, xmp {
  display: block;
}
body { margin: 8px; }
p, blockquote, figure, ul, ol, dl, pre { margin-block: 1em; }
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
b, strong { font-weight: bold; }
i, em, cite, dfn, var, address { font-style: italic; }
u, ins { text-decoration: underline; }
s, strike, del { text-decoration: line-through; }
pre, code, kbd, samp, tt { font-family: monospace; }
pre { white-space: pre; }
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
button, input, select, textarea { display: inline-block; box-sizing: border-box; }
textarea { white-space: pre-wrap; }
img, svg, canvas, video, iframe, embed, object { display: inline-block; }
"#;
