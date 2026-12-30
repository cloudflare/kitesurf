// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, expect, it } from "vitest";
import { KsEvent } from "../src/events/event.js";
import { buildDocument } from "../src/index.js";
import { DOMParser, type ParsedElement } from "../src/parser.js";
import { parsedHandle } from "../src/registries.js";
import { collectGarbage, collectUntil } from "./collect-garbage.js";
import { FakeDom } from "./fake-dom.js";

const ROUNDS = 5;
const DOCUMENTS_PER_ROUND = 40;
const SLACK = 2;

beforeEach(() => {
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = new FakeDom() as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
});

function parsedParagraph(): ParsedElement {
  const paragraph = new DOMParser().parseFromString("<p>text</p>", "text/html").body?.firstChild;
  if (!paragraph) throw new Error("the parsed document has no paragraph");
  return paragraph;
}

// Each use makes the shim keep something for a node outside of the wrapper. That must not hold the
// node, or its document would stay.
const uses: Array<[string, (paragraph: ParsedElement) => void]> = [
  ["were read", (paragraph) => void paragraph.parentNode],
  ["got listeners", (node) => node.addEventListener("click", () => void node.textContent)],
  ["heard an event", (paragraph) => paragraph.dispatchEvent(new KsEvent("click"))],
  ["got classes", (paragraph) => paragraph.classList.add("a")],
  ["got a style", (paragraph) => paragraph.style.setProperty("color", "red")],
  ["listed their children", (paragraph) => void paragraph.childNodes.length],
  ["listed their attributes", (paragraph) => void paragraph.attributes.length],
];

it.each(uses)("frees documents after their nodes %s", { timeout: 60_000 }, async (_, use) => {
  const before = FakeDom.live;
  for (let round = 0; round < ROUNDS; round++) {
    for (let i = 0; i < DOCUMENTS_PER_ROUND; i++) use(parsedParagraph());
    await collectUntil(() => FakeDom.live <= before + SLACK);
    expect(FakeDom.live).toBeLessThanOrEqual(before + SLACK);
  }
});

it("keeps the handle of a node a script holds without its document", async () => {
  const held = parsedParagraph();
  // The property is the page's to change, so it cannot be what keeps the document's handle.
  // Without it, only the wrapper itself leads there.
  held.ownerDocument = null;
  await collectGarbage();
  expect(Reflect.get(parsedHandle(held) ?? {}, "freed")).toBe(false);
  expect(held.textContent).toBe("text");
}, 60_000);
