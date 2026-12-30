// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { decodePng } from "./png";
import { setContent } from "./set-content";

const SIZE = 20;
const ICON = `<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"
  viewBox="0 0 10 10" width="${SIZE}" height="${SIZE}">
  <defs><linearGradient id="g"><stop offset="0" stop-color="#f00"/><stop offset="1"
    stop-color="#f00"/></linearGradient></defs>
  <rect width="10" height="10" fill="url(#g)"/><use xlink:href="#none"/>
  <foreignObject width="0" height="0"><x-icon xmlns="http://www.w3.org/1999/xhtml"></x-icon>
  </foreignObject></svg>`;

// Icon loaders parse an SVG file and put its root into the page. The same icon as markup of the
// page says what such a node has to be.
const PAGE = `<!doctype html><style>body { margin: 0; background: #fff }</style><body><script>
  const icon = ${JSON.stringify(ICON)};
  const parse = (text) => new DOMParser().parseFromString(text, "image/svg+xml").documentElement;
  const ways = {
    markup: (box) => { box.innerHTML = icon; },
    appended: (box) => box.append(parse(icon)),
    declared: (box) => box.append(parse('<?xml version="1.0" encoding="UTF-8"?>' + icon)),
    adopted: (box) => box.append(document.adoptNode(parse(icon))),
    imported: (box) => box.append(document.importNode(parse(icon), true)),
    cloned: (box) => box.append(parse(icon).cloneNode(true)),
  };
  customElements.define("x-icon", class extends HTMLElement {
    connectedCallback() { this.isUpgraded = true; }
  });
  const nameOf = (element) =>
    [element.constructor.name, element.tagName, element.localName, element.namespaceURI].join(" ");
  const describe = (svg) => {
    let clicks = 0;
    svg.addEventListener("click", () => clicks++);
    svg.dispatchEvent(new Event("click"));
    svg.classList.add("icon");
    svg.style.display = "block";
    const { width, height } = svg.getBoundingClientRect();
    return {
      clicks, width, height,
      isSvg: svg instanceof SVGSVGElement,
      isInPage: svg.isConnected && svg.ownerDocument === document,
      names: [svg, ...svg.querySelectorAll("*")].map(nameOf),
      attributes: Array.from(svg.attributes, ({ name, value }) => name + "=" + value),
      gradient: svg.querySelector("linearGradient").id,
      link: svg.querySelector("use").getAttributeNS("http://www.w3.org/1999/xlink", "href"),
      isUpgraded: svg.querySelector("x-icon").isUpgraded,
    };
  };
  globalThis.__result = Object.fromEntries(Object.entries(ways).map(([way, insert]) => {
    const box = document.createElement("div");
    document.body.append(box);
    insert(box);
    return [way, describe(box.firstElementChild)];
  }));
</script></body>`;

test("an icon that the page parsed as XML is like one in its markup", async ({ page }) => {
  await setContent(page, PAGE);
  const result = (await page.evaluate("globalThis.__result")) as Record<string, object>;
  const { markup } = result;
  expect(markup).toMatchObject({
    clicks: 1,
    width: SIZE,
    height: SIZE,
    isSvg: true,
    isInPage: true,
    gradient: "g",
    link: "#none",
    isUpgraded: true,
  });
  const ways = Object.keys(result);
  expect(result).toEqual(Object.fromEntries(ways.map((way) => [way, markup])));

  const png = await decodePng(new Uint8Array((await page.screenshot()) as Uint8Array));
  const centers = ways.map((_, i) => {
    const at = ((i + 0.5) * SIZE * png.width + SIZE / 2) * 4;
    return Array.from(png.data.subarray(at, at + 4));
  });
  expect(centers).toEqual(ways.map(() => [255, 0, 0, 255]));
}, 60_000);

test("a parsed XML document has the names of its markup and moves whole", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(() => {
    const parse = (text: string) => new DOMParser().parseFromString(text, "image/svg+xml");
    const doc = parse(
      `<svg xmlns="http://www.w3.org/2000/svg" xmlns:i="urn:i"><script>globalThis.ran = true;` +
        `</script><i:meta Key="a"/></svg>`,
    );
    const root = doc.documentElement;
    const meta = root.querySelector("meta")!;
    const parsed = {
      root: [root.nodeName, root.namespaceURI],
      meta: [meta.tagName, meta.prefix, meta.localName, meta.namespaceURI],
      outer: root.outerHTML,
      inner: root.innerHTML,
    };
    document.body.append(root);
    return {
      ...parsed,
      isSame: document.body.lastElementChild === root && root.lastElementChild === meta,
      left: doc.documentElement,
      ran: Reflect.get(globalThis, "ran") === true,
    };
  });
  expect(result).toEqual({
    root: ["svg", "http://www.w3.org/2000/svg"],
    meta: ["i:meta", "i", "meta", "urn:i"],
    outer:
      `<svg xmlns="http://www.w3.org/2000/svg" xmlns:i="urn:i"><script>globalThis.ran = true;` +
      `</script><i:meta Key="a"/></svg>`,
    inner:
      `<script xmlns="http://www.w3.org/2000/svg">globalThis.ran = true;</script>` +
      `<i:meta xmlns:i="urn:i" Key="a"/>`,
    isSame: true,
    left: null,
    ran: false,
  });
}, 60_000);

const XHTML = "http://www.w3.org/1999/xhtml";

// Pages look for the parsererror element to tell that markup is not well-formed.
// An SVG root goes into an HTML document with it, any other root holds it.
const ERROR = ["parsererror", "h3", "div", "h3"];
const MALFORMED: Array<[string, string, string[]]> = [
  [
    `<svg xmlns="http://www.w3.org/2000/svg"><rect/><use xlink:href="#a"/></svg>`,
    `html ${XHTML}`,
    ["html", "head", "style", "body", ...ERROR, "svg", "rect"],
  ],
  ["<svg><broken", "svg null", ["svg", ...ERROR, "broken"]],
  ["<feed><entry>a</item></feed>", "feed null", ["feed", ...ERROR, "entry"]],
  ["", `html ${XHTML}`, ["html", "body", ...ERROR]],
];

test("XML that is not well-formed has a parsererror in what was read", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(
    (markups) =>
      markups.map((markup) => {
        const doc = new DOMParser().parseFromString(markup, "text/xml");
        const root = doc.documentElement;
        const names = Array.from(doc.querySelectorAll("*"), (element) => element.localName);
        const errors = Array.from(doc.getElementsByTagName("parsererror"));
        const hasMessage = errors.every((error) => error.textContent !== "");
        return [`${root.nodeName} ${root.namespaceURI}`, names, errors.length, hasMessage];
      }),
    MALFORMED.map(([markup]) => markup),
  );
  expect(result).toEqual(MALFORMED.map(([, root, names]) => [root, names, 1, true]));
}, 60_000);
