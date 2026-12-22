// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const MARKUP =
  '<p class="a" id="b">one<!--note--></p><svg viewBox="0 0 1 1"><use xlink:href="#i"></use></svg>';

test("isEqualNode compares page nodes with the nodes of a parsed document", async ({ page }) => {
  await setContent(page, `<!doctype html><body>${MARKUP}</body>`);
  const result = await page.evaluate((markup) => {
    const parse = (html: string) => new DOMParser().parseFromString(html, "text/html").body;
    const both = (html: string) => {
      const parsed = parse(html);
      return [document.body.isEqualNode(parsed), parsed.isEqualNode(document.body)];
    };
    return {
      same: both(markup),
      otherOrder: both(markup.replace('class="a" id="b"', 'id="b" class="a"')),
      otherText: both(markup.replace("one", "two")),
      otherComment: both(markup.replace("note", "memo")),
      otherValue: both(markup.replace('"a"', '"c"')),
      otherNamespaced: both(markup.replace("#i", "#j")),
      parsedPair: [parse(markup).isEqualNode(parse(markup)), parse(markup).isEqualNode(parse("x"))],
    };
  }, MARKUP);

  const equal = [true, true];
  const different = [false, false];
  expect(result).toEqual({
    same: equal,
    otherOrder: equal,
    otherText: different,
    otherComment: different,
    otherValue: different,
    otherNamespaced: different,
    parsedPair: [true, false],
  });
});

// A page that replaces its content without a navigation parses the next document and keeps the
// head elements that both have.
test("a page finds the head elements that a parsed document also has", async ({ page }) => {
  await setContent(
    page,
    '<!doctype html><head><title>a</title><meta name="k" content="1"><meta name="old"></head>',
  );
  const result = await page.evaluate(() => {
    const next = new DOMParser().parseFromString(
      '<!doctype html><head><title>b</title><meta name="k" content="1"><meta name="new"></head>',
      "text/html",
    );
    const added = Array.from(next.head.children);
    for (const element of Array.from(document.head.children)) {
      const index = added.findIndex((candidate) => candidate.isEqualNode(element));
      if (index < 0) element.remove();
      else added.splice(index, 1);
    }
    const kept = document.head.children.length;
    for (const element of added) document.head.appendChild(document.adoptNode(element));
    return [kept, document.head.innerHTML];
  });
  expect(result).toEqual([1, '<meta name="k" content="1"><title>b</title><meta name="new">']);
});

test("parsed nodes report their namespaces, and importNode keeps them", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate((markup) => {
    const { body } = new DOMParser().parseFromString(markup, "text/html");
    const describe = (root: ParentNode) => {
      const use = root.querySelector("use")!;
      const { namespaceURI, localName, name, value } = use.attributes[0]!;
      return [use.parentElement!.namespaceURI, namespaceURI, localName, name, value];
    };
    return {
      html: body.namespaceURI,
      text: (body.firstChild!.firstChild as Text).data,
      parsed: describe(body),
      imported: describe(document.importNode(body, true)),
    };
  }, MARKUP);

  const svg = [
    "http://www.w3.org/2000/svg",
    "http://www.w3.org/1999/xlink",
    "href",
    "xlink:href",
    "#i",
  ];
  expect(result).toEqual({
    html: "http://www.w3.org/1999/xhtml",
    text: "one",
    parsed: svg,
    imported: svg,
  });
});
