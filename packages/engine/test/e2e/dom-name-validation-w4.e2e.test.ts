// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// https://github.com/whatwg/dom/pull/1079: element names starting with an ASCII
// letter accept control characters, attribute names accept control characters
// but not "=", and the negative controls still validate and keep their parts.
test("DOM name validation follows WHATWG DOM PR #1079", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><title>t</title><script>
      const attempt = (fn) => { try { fn(); return "ok"; } catch (error) { return error.name; } };
      const el = document.createElement("div");
      const nsEl = document.createElementNS("http://example.com/", "a:b");
      document.title = JSON.stringify({
        createElementA: attempt(() => document.createElement("a\\u0001")),
        createElementColonSoh: attempt(() => document.createElement(":soh\\u0001")),
        createElementDigit: attempt(() => document.createElement("5")),
        createElementEmoji: attempt(() => document.createElement("smallEmoji\\u{1F196}")),
        setAttributeSoh: attempt(() => el.setAttribute("a\\u0001", "1")),
        setAttributeEquals: attempt(() => el.setAttribute("a=b", "1")),
        setAttributeSlash: attempt(() => el.setAttribute("a/b", "1")),
        attributeValue: el.getAttribute("a\\u0001"),
        divLocalName: document.createElement("div").localName,
        nsLocalName: nsEl.localName,
        nsPrefix: nsEl.prefix,
        nsNamespace: nsEl.namespaceURI,
      });
    </script>`,
  );

  const result = JSON.parse(String(await page.evaluate("document.title")));
  expect(result).toEqual({
    createElementA: "ok",
    createElementColonSoh: "InvalidCharacterError",
    createElementDigit: "InvalidCharacterError",
    createElementEmoji: "ok",
    setAttributeSoh: "ok",
    setAttributeEquals: "InvalidCharacterError",
    setAttributeSlash: "InvalidCharacterError",
    attributeValue: "1",
    divLocalName: "div",
    nsLocalName: "b",
    nsPrefix: "a",
    nsNamespace: "http://example.com/",
  });
}, 60_000);
