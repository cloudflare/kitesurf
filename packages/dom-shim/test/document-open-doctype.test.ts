// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it } from "vitest";
import { DOCTYPE_NODE } from "../src/constants.js";
import { buildDocument } from "../src/index.js";
import type { NodeBase } from "../src/node-base.js";
import { liveDocument, nodeFor } from "../src/state.js";
import { FakeDom } from "./fake-dom.js";

class DoctypeFakeDom extends FakeDom {
  readonly doctypeId: number;
  constructor() {
    super("");
    this.doctypeId =
      this.nodes.push({
        nodeType: DOCTYPE_NODE,
        nodeName: "html",
        localName: "",
        nodeValue: "",
        attributes: [],
        parent: -1,
        children: [],
      }) - 1;
    this.insertBeforeNode(0, this.doctypeId, 1);
  }
}

it("document.open detaches an existing doctype and invalidates its cached parent", () => {
  const fake = new DoctypeFakeDom();
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = fake as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
  const doctype = nodeFor(fake.doctypeId) as NodeBase | null;
  if (!doctype) throw new Error("no doctype wrapper");
  expect(doctype.parentNode === liveDocument()).toBe(true);
  liveDocument().open();
  expect(doctype.parentNode).toBe(null);
});
