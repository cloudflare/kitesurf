// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("the sheet splitter keeps rules after an unquoted url holding [ and a newline-ended string", async ({
  page,
}) => {
  await setContent(
    page,
    `<style id=a>@import url(a[.css);\n#t{color:red}</style>` +
      `<style id=b>x{content:"oops\n} /* } */ #t{margin-left:3px}</style>` +
      `<style id=c></style><p id=t>y</p>`,
  );
  const r = await page.evaluate(`(() => {
    // The HTML parser folds CRLF, so write the escaped CRLF line break from script.
    const escapedCrlf = String.fromCharCode(92, 13, 10);
    document.getElementById("c").textContent =
      'y{content:"a' + escapedCrlf + 'b"} #t{padding-left:2px}';
    const sel = (id) => Array.from(document.getElementById(id).sheet.cssRules,
      (r) => r.selectorText || r.constructor.name);
    const a = sel("a");
    const b = sel("b");
    const c = sel("c");
    // The rebuilt text must keep the newline that ends the bad string, or the string takes
    // the closing brace and every rule after it.
    const sheetB = document.getElementById("b").sheet;
    sheetB.insertRule("#t{padding-right:4px}", sheetB.cssRules.length);
    const t = getComputedStyle(document.getElementById("t"));
    return {
      a,
      b,
      c,
      color: t.color,
      margin: t.marginLeft,
      padding: t.paddingLeft,
      paddingRight: t.paddingRight,
    };
  })()`);
  expect(r).toEqual({
    a: ["CSSImportRule", "#t"],
    b: ["x", "#t"],
    c: ["y", "#t"],
    color: "rgb(255, 0, 0)",
    margin: "3px",
    padding: "2px",
    paddingRight: "4px",
  });
}, 60_000);

// The mirror rewrites the <style> text from the split rules. A misread tail became a rule whose
// text opened a comment or block in Blitz and swallowed every rule inserted after it.
test("a rule inserted after an open comment or [ block applies", async ({ browser }) => {
  for (const css of ["#t{color:red} /*/ x{}", "#t{color:red} a[href{}"]) {
    const page = await browser.newPage();
    try {
      await setContent(page, `<style id=s>${css}</style><p id=t>x</p>`);
      const result = await page.evaluate(`(() => {
        const sheet = document.getElementById("s").sheet;
        sheet.insertRule("#t{color:rgb(1,2,3)}", sheet.cssRules.length);
        sheet.insertRule("#t{margin-left:4px}", sheet.cssRules.length);
        const t = getComputedStyle(document.getElementById("t"));
        return { color: t.color, margin: t.marginLeft };
      })()`);
      expect(result, css).toEqual({ color: "rgb(1, 2, 3)", margin: "4px" });
    } finally {
      await page.close();
    }
  }
}, 60_000);

// Every place that trims or collapses rule text must keep the newline that ends a bad string.
test("a rule inserted after a newline-ended string in a prelude or at-rule applies", async ({
  browser,
}) => {
  for (const css of [
    'x"a\n{color:red}',
    '@media "a\n{x{color:red}}',
    '@supports "a\n{x{color:red}}',
    '@layer "a\n{x{color:red}}',
    '@layer "a\n;',
    '@keyframes "a\n{}',
    '@font-feature-values "a\n{}',
    '@page{content:"oops\n}',
    '@container{#q{content:"oops\n} }',
    '@font-palette-values --p{font-family:"oops\n}',
    'x{content:"oops\r\n}',
    'x"a\\ \n{color:red}',
    'x"a\\20 \n{color:red}',
    '@font-palette-values --p{font-family:"oops\\ \n}',
  ]) {
    const page = await browser.newPage();
    try {
      await setContent(page, `<style id=s></style><p id=t>x</p>`);
      const result = await page.evaluate(`(() => {
        const s = document.getElementById("s");
        s.textContent = ${JSON.stringify(css + " #t{margin-left:3px}")};
        s.sheet.insertRule("#t{padding-right:4px}", s.sheet.cssRules.length);
        const t = getComputedStyle(document.getElementById("t"));
        return { margin: t.marginLeft, padding: t.paddingRight };
      })()`);
      expect(result, css).toEqual({ margin: "3px", padding: "4px" });
    } finally {
      await page.close();
    }
  }
}, 60_000);

test("a medium appended with a newline-ended string keeps the rules after it", async ({ page }) => {
  await setContent(
    page,
    `<style id=s>@media all{x{color:red}} #t{margin-left:3px}</style><p id=t>x</p>`,
  );
  const result = await page.evaluate(`(() => {
    const sheet = document.getElementById("s").sheet;
    const media = sheet.cssRules[0].media;
    media.appendMedium('"a\\n');
    sheet.insertRule("#t{padding-right:4px}", sheet.cssRules.length);
    const t = getComputedStyle(document.getElementById("t"));
    const styles = { margin: t.marginLeft, padding: t.paddingRight };
    media.deleteMedium('"a\\n');
    return { ...styles, media: media.length };
  })()`);
  expect(result).toEqual({ margin: "3px", padding: "4px", media: 1 });
}, 60_000);

// @view-transition has no rule class of its own, so its body takes the unknown-rule path.
test("hex escapes keep their text when rule pieces are trimmed or collapsed", async ({ page }) => {
  await setContent(page, `<style id=s></style>`);
  const result = await page.evaluate(`(() => {
    const s = document.getElementById("s");
    s.textContent = "@media x\\\\31{} @view-transition{a:\\\\31   b\\\\31\\n  c}";
    return Array.from(s.sheet.cssRules, (r) => r.media ? r.media.mediaText : r.cssText);
  })()`);
  expect(result).toEqual(["x\\31", "@view-transition { a:\\31  b\\31  c }"]);
}, 60_000);

test("a /* inside an unquoted url is not a comment", async ({ page }) => {
  await setContent(
    page,
    `<style id=s>#t{background:url(a/*b)} #t{margin-left:3px}</style><p id=t>x</p>`,
  );
  const result = await page.evaluate(`(() => {
    const sheet = document.getElementById("s").sheet;
    const rules = sheet.cssRules.length;
    sheet.insertRule("#t{background:url(c/*d)}", sheet.cssRules.length);
    sheet.insertRule("#t{padding-right:4px}", sheet.cssRules.length);
    const t = getComputedStyle(document.getElementById("t"));
    return { rules, margin: t.marginLeft, padding: t.paddingRight };
  })()`);
  expect(result).toEqual({ rules: 2, margin: "3px", padding: "4px" });
}, 60_000);

// Outside a string a backslash before a newline is not an escape, so url( after it is a url.
test("a url after a backslash and newline keeps its /*", async ({ browser }) => {
  for (const brk of ["\\n", "\\r\\n", "\\r", "\\f"]) {
    const page = await browser.newPage();
    try {
      await setContent(page, `<style id=s></style><p id=t>x</p>`);
      const result = await page.evaluate(`(() => {
        const s = document.getElementById("s");
        s.textContent = "#t{--x:\\\\${brk}url(/*)} #t{margin-left:3px}";
        s.sheet.insertRule("#t{padding-right:4px}", s.sheet.cssRules.length);
        const t = getComputedStyle(document.getElementById("t"));
        return { margin: t.marginLeft, padding: t.paddingRight };
      })()`);
      expect(result, brk).toEqual({ margin: "3px", padding: "4px" });
    } finally {
      await page.close();
    }
  }
}, 60_000);

// The end of the sheet closes an open string, url, function and block, as in Chrome: the
// rule keeps its earlier declarations, and a later quote after a bad string still swallows
// the rest of the text.
test("an unclosed last rule is closed at the end of the sheet", async ({ browser }) => {
  for (const css of [
    '#t{margin-left:3px; content:"line one\nline two"; color:red}\n#t{color:blue}',
    '#t{margin-left:3px; content:"oops',
    "#t{margin-left:3px; background:url(a",
    "#t{margin-left:3px; --x:f(1",
    "@media all{#t{margin-left:3px",
    '#t{margin-left:3px; content:"a\\',
    "#t{margin-left:3px; background:x\\",
    "#t{margin-left:3px; --x:[",
    "#t{margin-left:3px; --x:f({",
    "#t{margin-left:3px; --x:a\\\nb",
    "#t{margin-left:3px; --x:f([{",
  ]) {
    const page = await browser.newPage();
    try {
      await setContent(page, `<style id=s></style><p id=t>x</p>`);
      const result = await page.evaluate(`(() => {
        const s = document.getElementById("s");
        s.textContent = ${JSON.stringify(css)};
        const rules = s.sheet.cssRules.length;
        s.sheet.insertRule("#t{padding-right:4px}", s.sheet.cssRules.length);
        // insertRule takes the same unclosed text as a rule of its own.
        const sheet = new CSSStyleSheet();
        sheet.insertRule(${JSON.stringify(css)});
        const inserted = sheet.cssRules[0].cssText.includes("margin-left: 3px");
        const t = getComputedStyle(document.getElementById("t"));
        return { rules, inserted, color: t.color, margin: t.marginLeft, padding: t.paddingRight };
      })()`);
      expect(result, css).toEqual({
        rules: 1,
        inserted: true,
        color: "rgb(0, 0, 0)",
        margin: "3px",
        padding: "4px",
      });
    } finally {
      await page.close();
    }
  }
}, 60_000);

// Inside an open ( or [ a } is plain text, so the rule stays open and swallows the rest; a {
// inside a prelude's ( is not a rule block. Results match Chrome.
test("a brace inside an open block does not end the rule", async ({ browser }) => {
  for (const [css, margin] of [
    ["#t{margin-left:3px; --x:f(} #t{color:red}", "3px"],
    ["#t{margin-left:3px; --x:[} #t{color:red}", "3px"],
    ["#t(a{color:red}) #t{margin-left:3px}", "0px"],
    ["#t{--x:f([) ; margin-left:3px} #t{color:red}", "0px"],
  ]) {
    const page = await browser.newPage();
    try {
      await setContent(page, `<style id=s></style><p id=t>x</p>`);
      const result = await page.evaluate(`(() => {
        const s = document.getElementById("s");
        s.textContent = ${JSON.stringify(css)};
        s.sheet.insertRule("#t{padding-right:4px}", s.sheet.cssRules.length);
        const t = getComputedStyle(document.getElementById("t"));
        return { color: t.color, margin: t.marginLeft, padding: t.paddingRight };
      })()`);
      expect(result, css).toEqual({ color: "rgb(0, 0, 0)", margin, padding: "4px" });
    } finally {
      await page.close();
    }
  }
}, 60_000);

// A stray } at the top level starts an invalid rule, as in Chrome; the rules around it stay.
test("a stray closing brace drops only the rule after it", async ({ page }) => {
  await setContent(page, `<style id=s></style><p id=t>x</p>`);
  const result = await page.evaluate(`(() => {
    const s = document.getElementById("s");
    s.textContent = "#a{color:red}}#t{margin-left:3px} #t{color:rgb(1, 2, 3)}";
    s.sheet.insertRule("#t{padding-right:4px}", s.sheet.cssRules.length);
    const t = getComputedStyle(document.getElementById("t"));
    return { color: t.color, margin: t.marginLeft, padding: t.paddingRight };
  })()`);
  expect(result).toEqual({ color: "rgb(1, 2, 3)", margin: "0px", padding: "4px" });
}, 60_000);

// A top-level ; ends only an at-rule statement. Before any other rule it is prelude text, so
// that rule is invalid, as in Chrome. An @page body is a declaration list and still splits.
test("a top-level ; ends only an at-rule statement", async ({ browser }) => {
  for (const [css, margin] of [
    ["#a{color:red}}; #t{margin-left:7px}", "0px"],
    [";@media all{#t{margin-left:7px}}", "0px"],
    ["#t{margin-left:7px} x; @import url(a.css);", "7px"],
    ["@page{margin:1px; color:red} #t{margin-left:7px}", "7px"],
  ]) {
    const page = await browser.newPage();
    try {
      await setContent(page, `<style id=s></style><p id=t>x</p>`);
      const result = await page.evaluate(`(() => {
        const s = document.getElementById("s");
        s.textContent = ${JSON.stringify(css)};
        s.sheet.insertRule("#t{padding-right:4px}", s.sheet.cssRules.length);
        const t = getComputedStyle(document.getElementById("t"));
        return { margin: t.marginLeft, padding: t.paddingRight };
      })()`);
      expect(result, css).toEqual({ margin, padding: "4px" });
    } finally {
      await page.close();
    }
  }
}, 60_000);

// Punctuation inside a comment does not open a block in a media list, and the comment is not
// part of the entry. Matches Chrome.
test("a comment in media text does not stop the list from splitting", async ({ page }) => {
  await setContent(page, `<style id=s>@media all{#t{margin-left:3px}}</style><p id=t>x</p>`);
  const result = await page.evaluate(`(() => {
    const media = document.getElementById("s").sheet.cssRules[0].media;
    media.mediaText = "not all /* ( */, all";
    const items = Array.from(media);
    media.deleteMedium("all /* x */");
    const after = media.mediaText;
    media.mediaText = "not all /* , */ screen";
    const comma = media.length;
    media.mediaText = "screen /*x*/and (color)";
    const spaced = media.mediaText;
    media.deleteMedium("screen and (color)");
    const deleted = media.length;
    media.mediaText = "screen/**/and/**/(min-width:1px)";
    media.appendMedium("print /*");
    const margin = getComputedStyle(document.getElementById("t")).marginLeft;
    return { items, after, comma, spaced, deleted, text: media.mediaText, margin };
  })()`);
  expect(result).toEqual({
    items: ["not all", "all"],
    after: "not all",
    comma: 1,
    spaced: "screen and (color)",
    deleted: 0,
    text: "screen and (min-width:1px), print",
    margin: "3px",
  });
}, 60_000);

// A media query that would leave a block or string open becomes `not all`, as in Chrome, so
// the mirror stays balanced and a rule inserted after it still applies.
test("unsafe media text becomes not all; an open paren is closed at EOF", async ({ page }) => {
  await setContent(page, `<style id=s>@media all{#t{margin-left:3px}}</style><p id=t>x</p>`);
  const result = await page.evaluate(`(() => {
    const s = document.getElementById("s").sheet;
    const media = s.cssRules[0].media;
    const texts = {};
    const unsafe = ['x{"a', "x{", '"a', "x}", "all;", '"a\\nb"', "[a", "a({)", "a(})"];
    for (const v of [...unsafe, "all, (min-width:1px", "(min-width:1px) or future({})"]) {
      media.mediaText = v;
      texts[v] = media.mediaText;
    }
    // EOF closes an open paren, so the query still matches and can be deleted by either form.
    media.mediaText = "(min-width:1px";
    const open = media.mediaText;
    const margin = getComputedStyle(document.getElementById("t")).marginLeft;
    media.deleteMedium("(min-width:1px");
    const deleted = media.length;
    media.mediaText = "(min-width:1px";
    media.deleteMedium("(min-width:1px)");
    const deletedClosed = media.length;
    media.mediaText = 'x{"a';
    s.insertRule("#t{padding-right:4px}", 1);
    const padding = getComputedStyle(document.getElementById("t")).paddingRight;
    return { texts, open, margin, deleted, deletedClosed, padding };
  })()`);
  expect(result).toEqual({
    texts: {
      'x{"a': "not all",
      "x{": "not all",
      '"a': "not all",
      "x}": "not all",
      "all;": "not all",
      '"a\nb"': "not all",
      "[a": "not all",
      "all, (min-width:1px": "all, (min-width:1px)",
      // Braces balanced inside a function cannot reach the mirror, so the query is kept.
      "(min-width:1px) or future({})": "(min-width:1px) or future({})",
      "a({)": "not all",
      "a(})": "not all",
    },
    open: "(min-width:1px)",
    margin: "3px",
    deleted: 0,
    deletedClosed: 0,
    padding: "4px",
  });
}, 60_000);

// A balanced brace inside a function keeps a media query in a <style> sheet; it matches
// through its first query, as in Chrome.
test("a balanced brace inside a media function keeps the query", async ({ page }) => {
  await setContent(
    page,
    `<style id=s>@media (min-width: 1px) or future({}) {#t{margin-left:3px}}</style><p id=t>x</p>`,
  );
  const result = await page.evaluate(`(() => {
    const s = document.getElementById("s").sheet;
    s.insertRule("#t{padding-right:4px}", 1);
    const t = getComputedStyle(document.getElementById("t"));
    return { text: s.cssRules[0].media.mediaText, margin: t.marginLeft, padding: t.paddingRight };
  })()`);
  expect(result).toEqual({
    text: "(min-width: 1px) or future({})",
    margin: "3px",
    padding: "4px",
  });
}, 60_000);

// A bad string in one @import media query turns only that query into `not all`, as in Chrome:
// the @import and its other queries stay. A bad string in the url still drops the rule.
test("a bad string in an @import media query keeps the @import", async ({ page }) => {
  await setContent(page, `<style id=s></style><p id=t>x</p>`);
  const result = await page.evaluate(`(() => {
    const s = document.getElementById("s");
    s.textContent = '@import "data:text/css,x{}" all, "bad\\n; #t{margin-left:3px}';
    s.sheet.insertRule("#t{padding-right:4px}", s.sheet.cssRules.length);
    const t = getComputedStyle(document.getElementById("t"));
    const r = s.sheet.cssRules[0];
    return { type: r.type, media: r.media.mediaText, margin: t.marginLeft, padding: t.paddingRight };
  })()`);
  expect(result).toEqual({ type: 3, media: "all, not all", margin: "3px", padding: "4px" });
}, 60_000);

// A brace balanced inside supports() keeps the @import, as in Chrome.
test("a balanced brace inside @import supports() keeps the rule", async ({ page }) => {
  await setContent(page, `<style id=s></style><p id=t>x</p>`);
  const types = await page.evaluate(`(() => {
    const s = document.getElementById("s");
    s.textContent = '@import "x.css" supports(--foo: {a}) all; #t{margin-left:3px}';
    s.sheet.insertRule("#t{padding-right:4px}", s.sheet.cssRules.length);
    const t = getComputedStyle(document.getElementById("t"));
    return [Array.from(s.sheet.cssRules, (r) => r.type), t.marginLeft, t.paddingRight];
  })()`);
  expect(types).toEqual([[3, 1, 1], "3px", "4px"]);
}, 60_000);

// appendMedium and deleteMedium take one query. An argument that holds more than one leaves the
// list as it is, as in Chrome; one invalid query is `not all`.
test("media mutators ignore an argument with more than one query", async ({ page }) => {
  await setContent(page, `<style id=s>@media not all{} @media print{}</style>`);
  const result = await page.evaluate(`(() => {
    const r = document.getElementById("s").sheet.cssRules;
    r[0].media.deleteMedium("all, all;");
    r[1].media.appendMedium("all, all;");
    r[1].media.appendMedium("all, print");
    const kept = [r[0].media.mediaText, r[1].media.mediaText];
    r[1].media.appendMedium("x{");
    // One query that is not in the list throws, and the list stays as it is.
    let missing = "";
    try {
      r[1].media.deleteMedium("nope");
    } catch (e) {
      missing = e.name;
    }
    return { kept, appended: r[1].media.mediaText, missing, length: r[1].media.length };
  })()`);
  expect(result).toEqual({
    kept: ["not all", "print"],
    appended: "print, not all",
    missing: "NotFoundError",
    length: 2,
  });
}, 60_000);

// A comment right after a hex escape still separates two tokens: the escape's terminator is
// not the separator. `onl\79/**/all` is `only all`, and the rule applies, as in Chrome.
test("a comment after a hex escape in media text keeps the tokens apart", async ({
  browser,
  page,
}) => {
  for (const mt of ["onl\\79/**/all", "onl\\79 /**/all", "not all, onl\\79/**/all"]) {
    const p = await browser.newPage();
    try {
      await setContent(p, `<style id=s>@media print{#t{margin-left:3px}}</style><p id=t>x</p>`);
      const margin = await p.evaluate(`(() => {
        document.getElementById("s").sheet.cssRules[0].media.mediaText = ${JSON.stringify(mt)};
        return getComputedStyle(document.getElementById("t")).marginLeft;
      })()`);
      expect(margin, mt).toBe("3px");
    } finally {
      await p.close();
    }
  }
  // The same holds in a <style> sheet, and the comment adds no descendant combinator:
  // `#u\31/**/.b` is `#u1.b`, and `#u\31/**/span` stays invalid, as in Chrome.
  await setContent(
    page,
    `<style id=s>@media onl\\79/**/all{#t{margin-left:3px}} #u\\31/**/.b{margin-left:5px}` +
      ` #u\\31/**/span{margin-left:6px}</style>` +
      `<p id=t>x</p><p id=u1 class=b><span id=v>y</span></p>`,
  );
  const sheet = await page.evaluate(`(() => {
    const s = document.getElementById("s").sheet;
    s.insertRule("#t{padding-right:4px}", s.cssRules.length);
    const style = (id) => getComputedStyle(document.getElementById(id));
    return {
      t: style("t").marginLeft,
      u: style("u1").marginLeft,
      v: style("v").marginLeft,
      tokens: s.cssRules[0].media.mediaText.split(/\\s+/).length,
    };
  })()`);
  expect(sheet).toEqual({ t: "3px", u: "5px", v: "0px", tokens: 2 });
}, 60_000);

// Only CSS whitespace (space, tab, LF, CR, FF) collapses or trims in media text, as in Chrome.
// NBSP is a name character, so a query holding one stays invalid and its rule never applies.
// Kitesurf keeps an NBSP query as written where Chrome serializes it as "not all".
test("CSS whitespace collapses in media text; NBSP is kept", async ({ browser }) => {
  const page = await browser.newPage();
  try {
    await setContent(page, `<style id=s>@media all{#t{margin-left:3px}}</style><p id=t>x</p>`);
    const result = await page.evaluate(`(() => {
      const media = document.getElementById("s").sheet.cssRules[0].media;
      media.mediaText = "print\\n\\n  and\\t(color)";
      const runs = media.mediaText;
      media.mediaText = "print\\u00a0and (color)";
      const inner = media.mediaText;
      media.mediaText = "\\u00a0all";
      const lead = media.length;
      return { runs, inner, lead, margin: getComputedStyle(document.getElementById("t")).marginLeft };
    })()`);
    expect(result).toEqual({
      runs: "print and (color)",
      inner: "print\u00a0and (color)",
      lead: 1,
      margin: "0px",
    });
  } finally {
    await page.close();
  }
  for (const css of [
    "@media \u00a0all{#t{margin-left:3px}}",
    "@media all\u00a0{#t{margin-left:3px}}",
    "\u00a0@media all{#t{margin-left:3px}}",
  ]) {
    const p = await browser.newPage();
    try {
      await setContent(p, `<style id=s></style><p id=t>x</p>`);
      const margin = await p.evaluate(`(() => {
        const s = document.getElementById("s");
        s.textContent = ${JSON.stringify(css)};
        s.sheet.insertRule("#t{padding-right:4px}", s.sheet.cssRules.length);
        return getComputedStyle(document.getElementById("t")).marginLeft;
      })()`);
      expect(margin, css).toBe("0px");
    } finally {
      await p.close();
    }
  }
}, 60_000);

// NBSP is a name character, so it stays in an @layer name before the `;`. Matches Chrome.
test("an NBSP before the ; stays in an @layer name", async ({ page }) => {
  await setContent(page, `<style id=s></style><p id=t>x</p>`);
  const names = await page.evaluate(`(() => {
    const s = document.getElementById("s");
    s.textContent = "@layer a\\u00a0;";
    return Array.from(s.sheet.cssRules[0].nameList);
  })()`);
  expect(names).toEqual(["a\u00a0"]);
}, 60_000);

// An @font-palette-values declaration needs an identifier name (escapes allowed): an open
// string or a lone hyphen is dropped, as in Chrome, so it cannot swallow the rules after it.
// NBSP is a name character, so `font-family\u00a0` is an unknown descriptor, never font-family.
// Kitesurf keeps unknown descriptors where Chrome drops them (that predates this test).
test("a non-identifier @font-palette-values descriptor name is dropped", async ({ browser }) => {
  for (const [css, body] of [
    ['@font-palette-values --p{"bad\n:x}', ""],
    ["@font-palette-values --p{-1foo:x}", ""],
    ["@font-palette-values --p{-:x}", ""],
    // A long run of hex escapes must not make the name check backtrack.
    ["@font-palette-values --p{a" + "\\111111".repeat(40) + "!:x}", ""],
    ["@font-palette-values --p{font-fam\\69 ly:x}", "font-fam\\69 ly: x; "],
    ["@font-palette-values --p{font-fam\\69\vly:x}", ""],
    ["@font-palette-values --p{font-family\u00a0:x}", "font-family\u00a0: x; "],
  ]) {
    const page = await browser.newPage();
    try {
      await setContent(page, `<style id=s></style><p id=t>x</p>`);
      const result = await page.evaluate(`(() => {
        const s = document.getElementById("s");
        s.textContent = ${JSON.stringify(css + " #t{margin-left:3px}")};
        s.sheet.insertRule("#t{padding-right:4px}", s.sheet.cssRules.length);
        const t = getComputedStyle(document.getElementById("t"));
        return { text: s.sheet.cssRules[0].cssText, margin: t.marginLeft, padding: t.paddingRight };
      })()`);
      const text = "@font-palette-values --p { " + body + "}";
      expect(result, css).toEqual({ text, margin: "3px", padding: "4px" });
    } finally {
      await page.close();
    }
  }
}, 60_000);

// A brace in an @import or in @font-feature-values names would be pasted into the mirror and
// swallow the rules after it. Chrome drops the @import or the rule, or skips the feature name.
test("a brace in at-rule names does not unbalance the mirror", async ({ browser }) => {
  for (const [css, rules, margin] of [
    ["@font-feature-values f{@swash{a{:1 2}}", ["@font-feature-values f { }"], "0px"],
    ["@import url(f)} #t{margin-left:3px}", [], "0px"],
    [
      "@font-feature-values f}{@swash{a:1}} #t{margin-left:3px}",
      ["#t { margin-left: 3px; }"],
      "3px",
    ],
    ["@font-palette-values --p} #t{margin-left:3px}", [], "0px"],
    // A bad string inside supports() drops the @import (checked in Chrome): one that runs to
    // the end of the text, and two that line breaks end before the clause's `)`. So do an
    // empty clause and an escaped `)` that leaves the clause open to the end of the sheet.
    [
      '@import "x.css" supports(display:"a\n) all; #t{margin-left:3px}',
      ["#t { margin-left: 3px; }"],
      "3px",
    ],
    [
      '@import "x.css" supports("a\nb"\n) all; #t{margin-left:3px}',
      ["#t { margin-left: 3px; }"],
      "3px",
    ],
    ['@import "x.css" supports(); #t{margin-left:3px}', ["#t { margin-left: 3px; }"], "3px"],
    ['@import "x.css" supports(display:a\\); #t{margin-left:3px}', [], "0px"],
    // A bad string ends the prelude's string at the line break, so Chrome drops the rule.
    ['@import "a\n; #t{margin-left:3px}', ["#t { margin-left: 3px; }"], "3px"],
    [
      '@font-feature-values "a\n{@swash{x:1}} #t{margin-left:3px}',
      ["#t { margin-left: 3px; }"],
      "3px",
    ],
    ["@font-palette-values p{} #t{margin-left:3px}", ["#t { margin-left: 3px; }"], "3px"],
    // Escaped dashes still make a dashed name, so Chrome keeps both rules.
    [
      "@font-palette-values \\--x{} @font-palette-values -\\-y{}",
      ["@font-palette-values \\--x { }", "@font-palette-values -\\-y { }"],
      "0px",
    ],
  ] as [string, string[], string][]) {
    const page = await browser.newPage();
    try {
      await setContent(page, `<style id=s></style><p id=t>x</p>`);
      const result = await page.evaluate(`(() => {
        const s = document.getElementById("s");
        s.textContent = ${JSON.stringify(css)};
        const rules = Array.from(s.sheet.cssRules, (r) => r.cssText);
        s.sheet.insertRule("#t{padding-right:4px}", s.sheet.cssRules.length);
        const t = getComputedStyle(document.getElementById("t"));
        return { rules, margin: t.marginLeft, padding: t.paddingRight };
      })()`);
      expect(result, css).toEqual({ rules, margin, padding: "4px" });
    } finally {
      await page.close();
    }
  }
}, 60_000);

// A feature name parsed from CSS is stored decoded: `fam\69 ly` is the key `family`, as in
// Chrome, and it serializes as a plain name.
test("a parsed font-feature-values name is stored decoded", async ({ page }) => {
  await setContent(page, `<style id=s>@font-feature-values f{@swash{fam\\69 ly:1}}</style>`);
  const result = await page.evaluate(`(() => {
    const r = document.getElementById("s").sheet.cssRules[0];
    return { keys: Array.from(r.swash.keys()), text: r.cssText };
  })()`);
  expect(result).toEqual({
    keys: ["family"],
    text: "@font-feature-values f { @swash { family: 1; } }",
  });
}, 60_000);

// Script can set any text as a font-feature-values family or feature name. Text that would
// unbalance the mirror is serialized as a string or an escaped name, as in Chrome.
test("font-feature-values setters escape text that would unbalance the mirror", async ({
  page,
}) => {
  await setContent(page, `<style id=s>@font-feature-values f{@swash{a:1}}</style><p id=t>x</p>`);
  const result = await page.evaluate(`(() => {
    const s = document.getElementById("s").sheet;
    const r = s.cssRules[0];
    const families = {};
    const list = ["a;b", "1x", "a b, c", "-", "", "a,,b", "inherit", "Serif", '"a,b"', " a , b "];
    for (const v of [...list, "\\t", "emoji", "ui-serif"]) {
      r.fontFamily = v;
      families[v] = r.fontFamily;
    }
    r.fontFamily = "g{";
    r.swash.set("b{", [2]);
    r.swash.set("1a", [3]);
    r.swash.set("-", [4]);
    r.swash.set("a\\u0001", [5]);
    r.swash.set("a\\\\62 c", [6]);
    r.swash.set("", [7]);
    s.insertRule("#t{padding-right:4px}", 1);
    const padding = getComputedStyle(document.getElementById("t")).paddingRight;
    return { families, text: r.cssText, padding };
  })()`);
  expect(result).toEqual({
    families: {
      "a;b": '"a;b"',
      "1x": '"1x"',
      "a b, c": '"a b", c',
      "-": '"-"',
      "": "",
      "a,,b": "a, b",
      inherit: '"inherit"',
      Serif: '"Serif"',
      '"a,b"': '"\\"a", "b\\""',
      " a , b ": "a, b",
      "\t": "",
      emoji: "emoji",
      "ui-serif": "ui-serif",
    },
    text: '@font-feature-values "g{" { @swash { a: 1; b\\{: 2; \\31 a: 3; \\-: 4; a\\1 : 5; a\\\\62\\ c: 6; } }',
    padding: "4px",
  });
}, 60_000);

// The same rule holds for replaceSync: the rule after a stray `};` never applies, as in Chrome.
test("a ; before a rule drops it in replaceSync", async ({ page }) => {
  await setContent(page, `<p id=t>x</p>`);
  const margin = await page.evaluate(`(() => {
    const sheet = new CSSStyleSheet();
    sheet.replaceSync("#a{color:red}}; #t{margin-left:7px}");
    document.adoptedStyleSheets = [sheet];
    return getComputedStyle(document.getElementById("t")).marginLeft;
  })()`);
  expect(margin).toBe("0px");
}, 60_000);

// A ; inside a block or url is part of an @font-palette-values value, so the serialized
// value never leaves a block open. Results match Chrome.
test("an @font-palette-values value keeps a ; inside a block", async ({ browser }) => {
  for (const [css, margin] of [
    ["@font-palette-values --p{font-family:(a;b", "0px"],
    ["@font-palette-values --p{font-family:(a;b)} #t{margin-left:3px}", "3px"],
    ["@font-palette-values --p{font-family:[a;b]} #t{margin-left:3px}", "3px"],
    ["@font-palette-values --p{font-family:url(a;b)} #t{margin-left:3px}", "3px"],
    ['@font-palette-values --p{font-family:"a;b"} #t{margin-left:3px}', "3px"],
  ]) {
    const page = await browser.newPage();
    try {
      await setContent(page, `<style id=s></style><p id=t>x</p>`);
      const result = await page.evaluate(`(() => {
        const s = document.getElementById("s");
        s.textContent = ${JSON.stringify(css)};
        s.sheet.insertRule("#t{padding-right:4px}", s.sheet.cssRules.length);
        const t = getComputedStyle(document.getElementById("t"));
        return { margin: t.marginLeft, padding: t.paddingRight };
      })()`);
      expect(result, css).toEqual({ margin, padding: "4px" });
    } finally {
      await page.close();
    }
  }
}, 60_000);

// A brace inside an unquoted url does not end the rule; after # or @, url( is not a url.
test("url token boundaries in the rule splitter", async ({ browser }) => {
  for (const css of [
    "#t{background-image:url(data:,a/*}*/b)}",
    "#t{background-image:url(data:,a}b)}",
    "#t{--x:#url(/* ) } */ )}",
    "#t{--x:@url(/* ) } */ )}",
  ]) {
    const page = await browser.newPage();
    try {
      await setContent(page, `<style id=s></style><p id=t>x</p>`);
      const result = await page.evaluate(`(() => {
        const s = document.getElementById("s");
        s.textContent = ${JSON.stringify(css + " #t{margin-left:3px}")};
        const rules = s.sheet.cssRules.length;
        s.sheet.insertRule("#t{padding-right:4px}", s.sheet.cssRules.length);
        const t = getComputedStyle(document.getElementById("t"));
        return { rules, margin: t.marginLeft, padding: t.paddingRight };
      })()`);
      expect(result, css).toEqual({ rules: 2, margin: "3px", padding: "4px" });
    } finally {
      await page.close();
    }
  }
}, 60_000);

// A name that only ends in "url" is a plain function, so a /* inside it opens a comment.
test("a /* inside a function ending in url still opens a comment", async ({ browser }) => {
  for (const prefix of ["é", "😀", "\\u0000", "\\\\]", "\\\\0 "]) {
    const page = await browser.newPage();
    try {
      await setContent(page, `<style id=s></style><p id=t>x</p>`);
      const result = await page.evaluate(`(() => {
        const s = document.getElementById("s");
        s.textContent = "#t{--x:${prefix}url(/*} #t{margin-left:3px}";
        s.sheet.insertRule("#t{padding-right:4px}", s.sheet.cssRules.length);
        const t = getComputedStyle(document.getElementById("t"));
        return { margin: t.marginLeft, padding: t.paddingRight };
      })()`);
      expect(result, prefix).toEqual({ margin: "0px", padding: "4px" });
    } finally {
      await page.close();
    }
  }
}, 60_000);

test("a quoted comma does not split a media query", async ({ page }) => {
  await setContent(
    page,
    `<style id=s>@media all, (x: "a,b"){#t{margin-left:3px}}</style><p id=t>x</p>`,
  );
  const result = await page.evaluate(`(() => {
    const sheet = document.getElementById("s").sheet;
    const list = sheet.cssRules[0].media;
    const media = list.length;
    sheet.insertRule("#t{padding-right:4px}", sheet.cssRules.length);
    const t = getComputedStyle(document.getElementById("t"));
    list.mediaText = 'screen, (y: "c,d")';
    return { media, set: list.mediaText, margin: t.marginLeft, padding: t.paddingRight };
  })()`);
  expect(result).toEqual({ media: 2, set: 'screen, (y: "c,d")', margin: "3px", padding: "4px" });
}, 60_000);

// An at-rule prelude is pasted into the mirror as written. A bad string or a stray `}` in it
// would take the rules after it, so the rule is dropped and insertRule throws, as in Chrome.
test("a bad string or stray brace in an at-rule prelude drops the rule", async ({ browser }) => {
  for (const css of [
    '@container "a\n{}',
    "@container (min-width:1px)} {}",
    "@supports (display:grid)} {}",
    "@font-face} {color:red}",
    '@font-face "a\n{font-family:x}',
    "@keyframes x} {}",
    "@layer a} {}",
    "@layer a};",
    "@page} {}",
    "@property --x} {syntax:'*'}",
    "@counter-style x} {}",
    "@namespace x} url(y);",
  ]) {
    const page = await browser.newPage();
    try {
      await setContent(page, `<style id=s></style><p id=t>x</p>`);
      const result = await page.evaluate(`(() => {
        const s = document.getElementById("s");
        s.textContent = ${JSON.stringify(css + " #t{margin-left:3px}")};
        const rules = Array.from(s.sheet.cssRules, (r) => r.cssText);
        s.sheet.insertRule("#t{padding-right:4px}", s.sheet.cssRules.length);
        const t = getComputedStyle(document.getElementById("t"));
        let inserted = "";
        try {
          new CSSStyleSheet().insertRule(${JSON.stringify(css)});
        } catch (e) {
          inserted = e.name;
        }
        return { rules, margin: t.marginLeft, padding: t.paddingRight, inserted };
      })()`);
      expect(result, css).toEqual({
        rules: ["#t { margin-left: 3px; }"],
        margin: "3px",
        padding: "4px",
        inserted: "SyntaxError",
      });
    } finally {
      await page.close();
    }
  }
}, 60_000);

// An escaped `)` or quote is text inside an @import url, layer() or supports(), so the
// @import is kept and its url is held decoded. Checked in Chrome.
test("escapes in @import clauses keep the rule", async ({ browser }) => {
  for (const [css, text] of [
    ["@import url(a\\)b.css) all;", '@import url("a)b.css") all;'],
    ['@import "x.css" supports(--x: a\\)b) all;', '@import url("x.css") supports(--x: a\\)b) all;'],
    ["@import url(a.b.css) layer(foo\\)) all;", '@import url("a.b.css") layer(foo\\)) all;'],
    ['@import "a\\"b.css";', '@import url("a\\"b.css");'],
    ["@import url(a\\62.css);", '@import url("ab.css");'],
    // An escaped trailing space is kept, or its `\` would escape the `)` after it.
    ["@import url(a\\ );", '@import url("a ");'],
    ["@import url(a\\\t);", '@import url("a\\9 ");'],
    // A `\` before a line break escapes nothing: a url with one is bad, and Chrome drops it.
    ["@import url(a\\\n);", null],
    ["@import url(a\\\r\n);", null],
    ["@import url(a\\\\\n);", '@import url("a\\\\");'],
    ['@import "x.css" layer(foo\\)\\ );', '@import url("x.css") layer(foo\\)\\ );'],
    ['@import "x.css" supports(--x: a\\ );', '@import url("x.css") supports(--x: a\\ );'],
    // Chrome keeps the line break after a lone `\`; Kitesurf writes an escaped space. Either
    // way the `)` after it still closes the clause.
    ['@import "x.css" supports(--x: a\\\r\n);', '@import url("x.css") supports(--x: a\\ );'],
  ] as [string, string | null][]) {
    const page = await browser.newPage();
    try {
      await setContent(page, `<style id=s></style><p id=t>x</p>`);
      const result = await page.evaluate(`(() => {
        const s = document.getElementById("s");
        s.textContent = ${JSON.stringify(css + " #t{margin-left:3px}")};
        const rules = Array.from(s.sheet.cssRules, (r) => r.cssText);
        s.sheet.insertRule("#t{padding-right:4px}", s.sheet.cssRules.length);
        const t = getComputedStyle(document.getElementById("t"));
        return { rules, margin: t.marginLeft, padding: t.paddingRight };
      })()`);
      expect(result, css).toEqual({
        rules: text === null ? ["#t { margin-left: 3px; }"] : [text, "#t { margin-left: 3px; }"],
        margin: "3px",
        padding: "4px",
      });
    } finally {
      await page.close();
    }
  }
}, 60_000);

// A comment after a hex escape ends the escape, then the name: `--p\79/**/` is `--py`. Chrome
// keeps all three rules and the descriptor. Kitesurf keeps palette names escaped where Chrome
// writes them decoded (that predates this test).
test("a comment after a hex escape at the end of a name keeps it", async ({ browser }) => {
  for (const [css, text] of [
    [
      "@font-palette-values --p\\79/**/{font-family:x}",
      "@font-palette-values --p\\79 { font-family: x; }",
    ],
    [
      "@font-palette-values --p{font-famil\\79/**/: x}",
      "@font-palette-values --p { font-famil\\79: x; }",
    ],
    ["@font-feature-values f{@swash{a\\31/**/:1}}", "@font-feature-values f { @swash { a1: 1; } }"],
    // A comment after the at-keyword is a boundary too.
    ["@font-palette-values/**/--p{font-family:x}", "@font-palette-values --p { font-family: x; }"],
    [
      "@font-palette-values/**//**/--p{font-family:x}",
      "@font-palette-values --p { font-family: x; }",
    ],
  ]) {
    const page = await browser.newPage();
    try {
      await setContent(page, `<style id=s></style><p id=t>x</p>`);
      const result = await page.evaluate(`(() => {
        const s = document.getElementById("s");
        s.textContent = ${JSON.stringify(css + " #t{margin-left:3px}")};
        const rules = Array.from(s.sheet.cssRules, (r) => r.cssText);
        s.sheet.insertRule("#t{padding-right:4px}", s.sheet.cssRules.length);
        const t = getComputedStyle(document.getElementById("t"));
        return { rules, margin: t.marginLeft, padding: t.paddingRight };
      })()`);
      expect(result, css).toEqual({
        rules: [text, "#t { margin-left: 3px; }"],
        margin: "3px",
        padding: "4px",
      });
    } finally {
      await page.close();
    }
  }
}, 60_000);

// A comment is a token boundary: `all/**/and` is not `alland`, `#u1/**/span` is not `#u1span`
// (and is invalid), `onl\79 /**/all` is `only all`, `@media/**/all` is `@media all`, and
// `rgb/**/(` is no function. Around a number it splits values: `1/**/.5em`, `1./**/5em` and
// `50/**/%` are invalid, and `padding:0/**/.5em` is two lengths. `//**/*` opens no comment
// that would take the rules after it. Checked in Chrome.
test("a comment keeps the tokens on each side apart", async ({ page }) => {
  await setContent(
    page,
    `<style id=s>@media all/**/and (min-width:1px){#t{margin-left:3px}}` +
      ` @supports (a://**/*b){} #u1/**/span{margin-left:5px} @media onl\\79 /**/all{#t{padding-left:2px}}` +
      ` #t{color:re/**/d} @media/**//**/all{#t{padding-top:1px}} #u\\@foo/**/span{margin-left:6px}` +
      ` #t{background-color:rgb/**/(0,0,255)} #t{margin-right:1/**/.5em}` +
      ` #t{padding-bottom:50/**/%} #x{margin-right:1./**/5em} #v{padding:0/**/.5em}</style>` +
      `<p id=t>x</p><p id=u1><span id=v>y</span></p><p id=u1span>z</p>` +
      `<p id="u@foo"><span id=x>y</span></p>`,
  );
  const result = await page.evaluate(`(() => {
    const s = document.getElementById("s").sheet;
    s.insertRule("#t{padding-right:4px}", s.cssRules.length);
    const style = (id) => getComputedStyle(document.getElementById(id));
    return {
      t: style("t").marginLeft,
      left: style("t").paddingLeft,
      right: style("t").paddingRight,
      color: style("t").color,
      top: style("t").paddingTop,
      background: style("t").backgroundColor,
      mr: style("t").marginRight,
      pb: style("t").paddingBottom,
      v: style("v").marginLeft,
      w: style("u1span").marginLeft,
      x: style("x").marginLeft,
      xRight: style("x").marginRight,
      vTop: style("v").paddingTop,
      vLeft: style("v").paddingLeft,
    };
  })()`);
  expect(result).toEqual({
    t: "3px",
    left: "2px",
    right: "4px",
    color: "rgb(0, 0, 0)",
    top: "1px",
    background: "rgba(0, 0, 0, 0)",
    mr: "0px",
    pb: "0px",
    v: "0px",
    w: "0px",
    x: "0px",
    xRight: "0px",
    vTop: "0px",
    vLeft: "8px",
  });
}, 60_000);
