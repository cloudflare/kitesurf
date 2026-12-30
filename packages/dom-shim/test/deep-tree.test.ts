// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it } from "vitest";
import { buildDocument } from "../src/index.js";
import { KsEvent } from "../src/events/event.js";
import { liveDocument } from "../src/state.js";
import { FakeDom } from "./fake-dom.js";

const DEPTH = 4200;

it("parent walks reach the root through 4200 nested elements", () => {
  const page = new FakeDom("<div>".repeat(DEPTH));
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = page as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
  const doc = liveDocument();
  const body = doc.body;
  if (!body) throw new Error("missing body");
  const deepest = doc.querySelectorAll("div").item(DEPTH - 1);
  if (!deepest) throw new Error("missing deepest element");
  expect(body.contains(deepest)).toBe(true);
  expect(deepest.isConnected).toBe(true);
  let reached = false;
  body.addEventListener("click", () => {
    reached = true;
  });
  deepest.dispatchEvent(new KsEvent("click", { bubbles: true }));
  expect(reached).toBe(true);
});
