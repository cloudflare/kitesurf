// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Verifies CSS.escape() against CSSOM "serialize an identifier" and selector lookup.
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<!doctype html>
<div id="123-item">numeric-id</div>
<div id="-1-item">dash-digit-id</div>
<div id="-">single-dash-id</div>
<div id="550e8400-e29b-41d4-a716-446655440000">uuid-id</div>
<div id="item:1.2">punct-id</div>
<div id="café-1">unicode-id</div>
<script>
  (function () {
    let zeroArgTypeError = false;
    try {
      CSS.escape();
    } catch (e) {
      zeroArgTypeError = e instanceof TypeError;
    }

    let symbolTypeError = false;
    try {
      CSS.escape(Symbol("x"));
    } catch (e) {
      symbolTypeError = e instanceof TypeError;
    }

    const findText = (id) => {
      const el = document.querySelector("#" + CSS.escape(id));
      return el ? el.textContent : null;
    };

    globalThis.__cssEscapeReport = JSON.stringify({
      length: CSS.escape.length,
      zeroArgTypeError,
      symbolTypeError,
      leadingDigit: CSS.escape("1a"),
      dashDigit: CSS.escape("-1a"),
      singleDash: CSS.escape("-"),
      doubleDash: CSS.escape("--a"),
      nulOnly: CSS.escape("\\0"),
      nulMid: CSS.escape("a\\0b"),
      controls: CSS.escape("\\x01\\x1f\\x7f"),
      nonAscii: CSS.escape("café\\u1234\\uD834\\uDF06\\x80\\xA9"),
      punctuation: CSS.escape("a:b.c\\\\d e"),
      coercion: [
        CSS.escape(true),
        CSS.escape(false),
        CSS.escape(null),
        CSS.escape(undefined),
        CSS.escape(123),
        CSS.escape(""),
      ],
      queried: {
        numeric: findText("123-item"),
        dashDigit: findText("-1-item"),
        singleDash: findText("-"),
        uuid: findText("550e8400-e29b-41d4-a716-446655440000"),
        punct: findText("item:1.2"),
        unicode: findText("café-1"),
      },
    });
  })();
</script>`;

test("CSS.escape follows CSSOM serialize-an-identifier and works with querySelector", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__cssEscapeReport")).toEqual({
    length: 1,
    zeroArgTypeError: true,
    symbolTypeError: true,
    leadingDigit: "\\31 a",
    dashDigit: "-\\31 a",
    singleDash: "\\-",
    doubleDash: "--a",
    nulOnly: "\uFFFD",
    nulMid: "a\uFFFDb",
    controls: "\\1 \\1f \\7f ",
    nonAscii: "café\u1234\uD834\uDF06\x80\xa9",
    punctuation: "a\\:b\\.c\\\\d\\ e",
    coercion: ["true", "false", "null", "undefined", "\\31 23", ""],
    queried: {
      numeric: "numeric-id",
      dashDigit: "dash-digit-id",
      singleDash: "single-dash-id",
      uuid: "uuid-id",
      punct: "punct-id",
      unicode: "unicode-id",
    },
  });
}, 60_000);
