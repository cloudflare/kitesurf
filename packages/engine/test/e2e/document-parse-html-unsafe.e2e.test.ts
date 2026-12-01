// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Document.parseHTMLUnsafe parses HTML into a detached document and converts declarative shadow
// roots, like setHTMLUnsafe but with a new Document result.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("Document.parseHTMLUnsafe parses HTML and declarative shadow roots", async ({ page }) => {
  await setContent(page, "<p>host</p>");
  const result = await page.evaluate(() => {
    const parse = Reflect.get(Document, "parseHTMLUnsafe") as (html: unknown) => Document;
    const parsed = parse(
      "<p id=x>hi</p><div><template shadowrootmode=open><i>x</i></template></div>",
    );
    const host = parsed.querySelector("div");
    return {
      text: parsed.querySelector("#x")?.textContent,
      hasShadow: host?.shadowRoot !== null && host?.shadowRoot !== undefined,
      shadow: host?.shadowRoot?.innerHTML,
      nullText: parse(null).body.textContent,
      isDocument: parsed instanceof Document,
      length: parse.length,
    };
  });
  expect(result.text).toBe("hi");
  expect(result.hasShadow).toBe(true);
  expect(result.shadow).toContain("<i>x</i>");
  expect(result.nullText).toBe("null");
  expect(result.isDocument).toBe(true);
  expect(result.length).toBe(1);
}, 120_000);
