// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// KITESURF_DROP_V8=1: CSS matched styles, DOM path pushes and form control values.
import { env } from "cloudflare:test";
import type { CDPSession } from "@cloudflare/puppeteer";

import { targetIdForSession } from "./connect";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

type CdpNode = {
  nodeId: number;
  nodeName: string;
  localName?: string;
  attributes?: string[];
  children?: CdpNode[];
};

const PAGE = `<!doctype html>
<html><head><style>
#box { color: rgb(1, 2, 3); }
#box .inner { font-weight: 700; }
.gone { display: none; }
.ghost { visibility: hidden; }
</style></head><body>
<div id="box"><span class="inner">hi</span></div>
<input id="name" value="before">
<input id="agree" type="checkbox">
<select id="sel"><option value="a">A</option><option value="b">B</option></select>
<div id="gone" class="gone">hidden</div>
<div id="ghost" class="ghost">ghost</div>
<script>
window.events = [];
for (const id of ["name", "sel"]) {
  const el = document.getElementById(id);
  el.addEventListener("input", () => window.events.push(id + ":input"));
  el.addEventListener("change", () => window.events.push(id + ":change"));
}
</script>
</body></html>`;

function record(session: CDPSession, method: string): unknown[] {
  const seen: unknown[] = [];
  session.on(method, (params: unknown) => seen.push(params));
  return seen;
}

async function evaluate(cdp: CDPSession, expression: string): Promise<unknown> {
  const reply = await cdp.send("Runtime.evaluate", { expression, returnByValue: true });
  expect(reply.exceptionDetails).toBeFalsy();
  return reply.result.value;
}

test("KITESURF_DROP_V8 answers CSS matched styles and pushes DOM paths", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await setContent(page, PAGE);
    await cdp.send("DOM.enable", {});
    await cdp.send("CSS.enable", {});
    const setChildNodes = record(cdp, "DOM.setChildNodes") as Array<{
      parentId: number;
      nodes: CdpNode[];
    }>;

    const doc = await cdp.send("DOM.getDocument", { depth: 2 });
    const rootId = doc.root.nodeId;
    const box = await cdp.send("DOM.querySelector", { nodeId: rootId, selector: "#box" });
    expect(box.nodeId).toBeGreaterThan(0);
    const pushed = setChildNodes.flatMap((event) => event.nodes);
    expect(pushed.some((node) => node.nodeName === "DIV")).toBe(true);
    expect(
      setChildNodes.some((event) => event.nodes.some((node) => node.nodeId === box.nodeId)),
    ).toBe(true);

    const inner = await cdp.send("DOM.querySelector", {
      nodeId: rootId,
      selector: "#box .inner",
    });
    expect(inner.nodeId).toBeGreaterThan(0);

    const matched = await cdp.send("CSS.getMatchedStylesForNode", { nodeId: box.nodeId });
    const rules = matched.matchedCSSRules ?? [];
    const boxRule = rules.find((match) => match.rule.selectorList.text === "#box");
    expect(boxRule).toBeTruthy();
    expect(
      boxRule?.rule.style.cssProperties?.some(
        (property) => property.name === "color" && property.value === "rgb(1, 2, 3)",
      ),
    ).toBe(true);
    expect(Array.isArray(matched.inherited) && matched.inherited.length === 2).toBe(true);

    const innerMatched = await cdp.send("CSS.getMatchedStylesForNode", {
      nodeId: inner.nodeId,
    });
    expect(
      (innerMatched.matchedCSSRules ?? []).some(
        (match) => match.rule.selectorList.text === "#box .inner",
      ),
    ).toBe(true);

    const targetId = await targetIdForSession(cdp);
    const nameNode = await cdp.send("DOM.querySelector", {
      nodeId: rootId,
      selector: "#name",
    });
    const nameReply = await cdp.send("Kitesurf.setControlValue", {
      targetId,
      nodeId: nameNode.nodeId,
      value: "after",
    });
    expect(nameReply).toEqual({ changed: true, value: "after" });

    const selNode = await cdp.send("DOM.querySelector", { nodeId: rootId, selector: "#sel" });
    const selectReply = await cdp.send("Kitesurf.setControlValue", {
      targetId,
      nodeId: selNode.nodeId,
      value: "b",
    });
    expect(selectReply).toMatchObject({ changed: true, value: "b" });

    expect(
      await evaluate(
        cdp,
        "document.getElementById('name').value + '|' + document.getElementById('sel').value" +
          " + '|' + window.events.join(',')",
      ),
    ).toBe("after|b|name:input,name:change,sel:input,sel:change");
    expect(await evaluate(cdp, "document.getElementById('name').value")).toBe("after");
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);
