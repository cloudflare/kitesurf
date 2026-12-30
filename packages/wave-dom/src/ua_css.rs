// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Minimal HTML User-Agent stylesheet loaded at `Origin::UserAgent`.

/// Compact standards-mode HTML UA stylesheet for Stylo cascade resolution.
pub static HTML_UA_CSS: &str = r#"
@namespace url(http://www.w3.org/1999/xhtml);
@namespace math url(http://www.w3.org/1998/Math/MathML);
math|math { display: math; }
math|math[display="block" i] { display: block math; }
head, title, base, link, meta, style, script, template, param, datalist, area, basefont, noembed,
noframes, audio:not([controls]) {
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
[popover]:not(:popover-open):not(dialog[open]) {
  display: none;
}
[popover] {
  position: fixed;
  inset: 0;
  width: fit-content;
  height: fit-content;
  margin: auto;
  border: solid;
  padding: 0.25em;
  overflow: auto;
  color: CanvasText;
  background-color: Canvas;
}
/* The author cannot show these: `!important` as in the HTML standard and Chrome. */
input[type="hidden" i], audio:not([controls]) {
  display: none !important;
}
slot {
  display: contents;
}
html, body, div, p, section, article, aside, header, footer, main, nav, figure, figcaption,
address, blockquote, details, dialog, fieldset, legend, form, hgroup, search,
h1, h2, h3, h4, h5, h6, ul, ol, dl, dt, dd, pre, hr, center, dir, menu, listing, plaintext, xmp,
optgroup, option, frame, frameset {
  display: block;
}
summary { display: block; }
details > summary:first-of-type {
  display: list-item;
  counter-increment: list-item 0;
  list-style: disclosure-closed inside;
}
details[open] > summary:first-of-type { list-style-type: disclosure-open; }
body { display: block; margin: 8px; }
p, blockquote, figure, ul, ol, dir, menu, dl, pre, listing, plaintext, xmp { margin-block: 1em; }
:is(ul, ol, dir, menu, dl) :is(ul, ol, dir, menu, dl) { margin-block: 0; }
blockquote, figure { margin-inline: 40px; }
center { text-align: -webkit-center; }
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
u, ins { text-decoration: underline; }
s, strike, del { text-decoration: line-through; }
abbr[title], acronym[title] { text-decoration: dotted underline; }
a:any-link { color: #0000EE; text-decoration: underline; cursor: pointer; }
label { cursor: default; }
q::before { content: open-quote; }
q::after { content: close-quote; }
nobr { white-space: nowrap; }
marquee { display: inline-block; width: 100%; overflow: hidden; white-space: nowrap; text-align: initial; }
mark { background-color: yellow; color: black; }
pre, code, kbd, samp, tt, listing, plaintext, xmp { font-family: monospace; }
pre, listing, plaintext, xmp { white-space: pre; }
small { font-size: smaller; }
big { font-size: larger; }
sub { vertical-align: sub; font-size: smaller; }
sup { vertical-align: super; font-size: smaller; }
hr { color: gray; border: 1px inset; margin: 0.5em auto; overflow: hidden; }
fieldset {
  margin-inline: 2px;
  border: 2px groove #efefef;
  padding-block: 0.35em 0.625em;
  padding-inline: 0.75em;
  min-inline-size: min-content;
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
dialog:modal {
  position: fixed;
  inset-block: 0;
  max-width: calc(100% - 6px - 2em);
  max-height: calc(100% - 6px - 2em);
  overflow: auto;
}
meter, progress { display: inline-block; box-sizing: border-box; vertical-align: -0.2em; height: 1em; }
meter { width: 5em; }
progress { width: 10em; }
table { display: table; border-collapse: separate; border-spacing: 2px; box-sizing: border-box; text-indent: 0; }
caption { display: table-caption; text-align: -webkit-center; }
colgroup { display: table-column-group; }
col { display: table-column; }
thead { display: table-header-group; }
tbody { display: table-row-group; }
tfoot { display: table-footer-group; }
tr { display: table-row; vertical-align: inherit; }
thead, tbody, tfoot, table > tr { vertical-align: middle; }
thead, tbody, tfoot, tr { border-color: inherit; }
@media print { thead, tfoot { break-inside: avoid; } }
td, th { display: table-cell; padding: 1px; vertical-align: inherit; }
th { font-weight: bold; text-align: -moz-center-or-inherit; }
:is(:where(table[border]:not([border="0"], [border="0px"])) > tr, :where(table[border]:not([border="0"], [border="0px"])) > * > tr) > :is(td, th) { border: 1px inset; border-color: inherit; }
:is(table[bordercolor] > tr, table[bordercolor] > * > tr) > :is(td, th) { border-style: solid; }
table:is([rules="none" i], [rules="groups" i], [rules="rows" i], [rules="cols" i], [rules="all" i]) { border-collapse: collapse; }
:is(table[rules="none" i] > tr, table[rules="none" i] > * > tr) > :is(td, th) { border-style: none; }
:is(table[rules="all" i] > tr, table[rules="all" i] > * > tr) > :is(td, th) { border: 1px solid; border-color: inherit; }
:is(table[rules="cols" i] > tr, table[rules="cols" i] > * > tr) > :is(td, th) { border: solid; border-width: 0 1px; border-style: none solid; border-color: inherit; }
:is(table[rules="rows" i] > tr, table[rules="rows" i] > * > tr) > :is(td, th) { border: solid; border-width: 1px 0; border-style: solid none; border-color: inherit; }
:is(table[rules="groups" i] > tr, table[rules="groups" i] > * > tr) > :is(td, th) { border-style: none; }
table[rules="groups" i] > colgroup { border: solid; border-width: 0 1px; }
table[rules="groups" i] > :is(thead, tbody, tfoot) { border: solid; border-width: 1px 0; }
button, input, select, textarea { display: inline-block; }
button, input, select {
    font: 13.3333px Arial, sans-serif;
    color: FieldText;
    margin: 0;
}
textarea {
    font: 13.3333px monospace;
    color: FieldText;
    margin: 0;
}
button, select { box-sizing: border-box; }
input, textarea { box-sizing: content-box; }
input, select, textarea { background-color: Field; }
input, select, button, textarea {
    letter-spacing: initial;
    word-spacing: initial;
    line-height: initial;
    text-transform: initial;
    text-indent: initial;
    text-shadow: initial;
}
input, select, textarea { text-align: initial; }
input {
    padding-block: 1px;
    padding-inline: 2px;
    border: 2px inset #767676;
    overflow: clip;
}
input[type="hidden" i], input[type="image" i] { padding: 0; border: 0; background-color: transparent; }
input[type="search" i] { box-sizing: border-box; }
input[type="date" i], input[type="time" i], input[type="datetime-local" i],
input[type="month" i], input[type="week" i] {
    font-family: monospace;
    padding: 0 0 0 1px;
}
input[type="color" i] {
    box-sizing: border-box;
    width: 50px;
    height: 27px;
    padding: 1px 2px;
    border: 1px solid #000000;
    background-color: ButtonFace;
}
input[type="file" i] {
    padding: 0;
    border: 0;
    background-color: transparent;
    white-space: pre;
}
input[type="file" i]::file-selector-button {
    appearance: auto;
    display: inline-block;
    box-sizing: border-box;
    margin-inline-end: 4px;
    padding-block: 1px;
    padding-inline: 6px;
    border: 2px outset #000000;
    background-color: ButtonFace;
    color: ButtonText;
    font: 1em Arial, sans-serif;
    text-align: center;
}
input[type="checkbox" i], input[type="radio" i] {
    appearance: auto;
    box-sizing: border-box;
    padding: 0;
    border: 0;
    background-color: transparent;
    overflow: visible;
}
input[type="checkbox" i] { margin: 3px 3px 3px 4px; }
input[type="radio" i] { margin: 3px 3px 0 5px; border-radius: 50%; }
input[type="range" i] {
    appearance: auto;
    padding: 0;
    border: 0;
    margin: 2px;
    background-color: Field;
    overflow: visible;
}
input[type="button" i], input[type="submit" i], input[type="reset" i], button {
    box-sizing: border-box;
    padding-block: 1px;
    padding-inline: 6px;
    border: 2px outset #000000;
    background-color: ButtonFace;
    color: ButtonText;
    text-align: center;
}
input[type="button" i], input[type="submit" i], input[type="reset" i] { appearance: auto; white-space: pre; }
textarea {
    padding: 2px;
    border: 1px solid #767676;
    overflow: auto;
    white-space: pre-wrap;
    overflow-wrap: break-word;
}
select {
    appearance: auto;
    -moz-default-appearance: listbox;
    border: 1px solid #767676;
    background-color: Field;
    color: FieldText;
    white-space: pre;
    overflow: clip;
}
select:is([multiple], [size]:not([size="0"], [size="1"])) {
    -moz-default-appearance: none;
    overflow-x: hidden;
    overflow-y: scroll;
    font: 13.3333px Arial, sans-serif;
    border: 1px solid #767676;
    border-radius: 2px;
    vertical-align: text-bottom;
    white-space: nowrap;
}
select:is([multiple], [size]:not([size="0"], [size="1"])) option {
    display: block;
    white-space: pre;
    line-height: normal;
    min-height: 1.2em;
}
select:is([multiple], [size]:not([size="0"], [size="1"])) option:checked { background-color: #cecece; }
select:is([multiple], [size]:not([size="0"], [size="1"])):focus option:checked { background-color: #1967d2; color: white; }
select:is([multiple], [size]:not([size="0"], [size="1"])) optgroup { display: block; }
select:is([multiple], [size]:not([size="0"], [size="1"])) hr { border: none; margin: 0.5em 0 0; }
select::picker-icon { display: block; margin-inline-start: auto; }
@appearance-base {
    select {
        display: inline-flex;
        gap: 0.5em;
        padding-block: 0.25em;
        padding-inline: 0.5em;
        border: 1px solid;
        border-radius: 0.5em;
        background-color: transparent;
        color: inherit;
        font: inherit;
        letter-spacing: inherit;
        word-spacing: inherit;
        line-height: inherit;
        white-space: initial;
        text-align: start;
        overflow: visible;
    }
    select > button {
        display: contents;
        color: inherit;
        font: inherit;
        letter-spacing: inherit;
        word-spacing: inherit;
        line-height: inherit;
        text-align: inherit;
    }
}
img, *|svg, canvas, video, iframe, embed, object { display: inline; }
iframe { border: 2px inset; }
*|svg:not(:root) { overflow: hidden; }
::placeholder { color: #757575; }
rp { display: none; }
video { object-fit: contain; }
ruby { display: ruby; }
ruby, rt { text-indent: 0; }
rt { line-height: normal; text-emphasis: none; }
ruby > rt { display: ruby-text; font-size: 50%; }
[dir="ltr" i], [dir="rtl" i], [dir="auto" i] { unicode-bidi: isolate; }
bdo, bdo[dir] { unicode-bidi: isolate-override; }
address, blockquote, center, div, figure, figcaption, footer, form, header, hr, legend, search,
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

/// Extra UA rule applied when scripting is enabled in the document. A `<noscript>` computes its
/// style like any element; the box builder gives it no box while scripts run.
pub static SCRIPTING_UA_CSS: &str = r#"
"#;

/// Extra UA rules applied in quirks mode.
pub static QUIRKS_UA_CSS: &str = r#"
@namespace url(http://www.w3.org/1999/xhtml);
input:not([type="image" i]), textarea { box-sizing: border-box; }
table {
  color: -moz-inherit-from-body;
  font-weight: initial;
  font-style: initial;
  font-variant: initial;
  font-size: initial;
  line-height: initial;
  white-space: initial;
  text-align: initial;
}
form { margin-block-end: 1em; }
img[align="left" i] { margin-right: 3px; }
img[align="right" i] { margin-left: 3px; }
"#;
