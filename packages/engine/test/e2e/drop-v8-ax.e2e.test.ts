// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// KITESURF_DROP_V8=1 builds the accessibility tree in wave-wind and keeps runtime values exact.
import { env } from "cloudflare:test";

import { expect, test } from "./harness";
import { setContent } from "./set-content";

interface AXValue {
  type: string;
  value?: unknown;
}
interface AXNode {
  nodeId: string;
  ignored: boolean;
  ignoredReasons?: Array<{ name: string; value: AXValue }>;
  role?: AXValue;
  name?: AXValue;
  properties?: Array<{ name: string; value: AXValue }>;
  childIds?: string[];
  parentId?: string;
  backendDOMNodeId: number;
}

const PAGE = `<!doctype html>
<html><head><title>ax-drop-v8</title></head><body>
<main>
  <h2 id="heading">Drop V8 Title</h2>
  <a href="/docs">Docs</a>
  <label for="email">Email</label><input id="email" type="text">
  <label><input id="agree" type="checkbox" checked>Agree</label>
  <button id="go" aria-label="Go now">Press</button>
  <div aria-hidden="true"><button>Hidden button</button></div>
  <div id="gone" style="display:none"><button>Gone button</button></div>
</main>
</body></html>`;

function prop(node: AXNode | undefined, name: string): unknown {
  return node?.properties?.find((entry) => entry.name === name)?.value.value;
}

function ignoredFor(node: AXNode, reason: string): boolean {
  return node.ignored && (node.ignoredReasons ?? []).some((entry) => entry.name === reason);
}

test("KITESURF_DROP_V8 builds a native accessibility tree", async ({ browserFactory }) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await setContent(page, PAGE);

    const { nodes } = (await cdp.send("Accessibility.getFullAXTree")) as { nodes: AXNode[] };
    const roots = nodes.filter((node) => node.role?.value === "RootWebArea");
    expect(roots.length).toBe(1);
    expect(roots[0]?.name?.value).toBe("ax-drop-v8");

    const heading = nodes.find(
      (node) => node.role?.value === "heading" && node.name?.value === "Drop V8 Title",
    );
    expect(heading).toBeTruthy();
    expect(heading?.ignored).toBe(false);
    expect(prop(heading, "level")).toBe(2);

    const button = nodes.find(
      (node) => node.role?.value === "button" && node.name?.value === "Go now",
    );
    expect(button).toBeTruthy();
    expect(button?.ignored).toBe(false);

    const link = nodes.find((node) => node.role?.value === "link" && node.name?.value === "Docs");
    expect(link).toBeTruthy();
    expect(link?.ignored).toBe(false);

    const textbox = nodes.find(
      (node) => node.role?.value === "textbox" && node.name?.value === "Email",
    );
    expect(textbox).toBeTruthy();
    expect(textbox?.ignored).toBe(false);

    const checkbox = nodes.find(
      (node) => node.role?.value === "checkbox" && node.name?.value === "Agree",
    );
    expect(checkbox).toBeTruthy();
    expect(checkbox?.ignored).toBe(false);
    expect(prop(checkbox, "checked")).toBe("true");

    const ariaHidden = nodes.find((node) => ignoredFor(node, "ariaHiddenElement"));
    expect(ariaHidden).toBeTruthy();
    expect(ariaHidden?.role?.value).toBe("none");
    const displayNone = nodes.find((node) => ignoredFor(node, "notRendered"));
    expect(displayNone).toBeTruthy();
    const names = nodes
      .filter((node) => !node.ignored)
      .map((node) => String(node.name?.value ?? ""));
    expect(names).not.toContain("Hidden button");
    expect(names).not.toContain("Gone button");

    const byRole = (await cdp.send("Accessibility.queryAXTree", { role: "button" })) as {
      nodes: AXNode[];
    };
    expect(byRole.nodes.some((node) => node.name?.value === "Go now")).toBe(true);
    expect(byRole.nodes.some((node) => node.name?.value === "Hidden button")).toBe(false);

    const byName = (await cdp.send("Accessibility.queryAXTree", { accessibleName: "Go now" })) as {
      nodes: AXNode[];
    };
    expect(byName.nodes.some((node) => node.role?.value === "button")).toBe(true);

    const rootReply = (await cdp.send("Accessibility.getRootAXNode")) as { node: AXNode };
    expect(rootReply.node.role?.value).toBe("RootWebArea");

    const partial = (await cdp.send("Accessibility.getPartialAXTree", {
      backendNodeId: button?.backendDOMNodeId,
      fetchRelatives: true,
    })) as { nodes: AXNode[] };
    expect(partial.nodes.some((node) => node.role?.value === "button")).toBe(true);
    expect(partial.nodes.some((node) => node.role?.value === "RootWebArea")).toBe(true);
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 Runtime.evaluate keeps unserializable values and thrown primitives", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await setContent(page, PAGE);
    const cases: Array<[string, string]> = [
      [`JSON.parse("-0")`, "-0"],
      ["Number.NaN", "NaN"],
      ["Number.POSITIVE_INFINITY", "Infinity"],
      ["Number.NEGATIVE_INFINITY", "-Infinity"],
      ["BigInt(123)", "123n"],
    ];
    for (const [expression, expected] of cases) {
      const reply = await cdp.send("Runtime.evaluate", { expression });
      expect(reply.exceptionDetails).toBeFalsy();
      expect(reply.result.unserializableValue).toBe(expected);
      expect(reply.result.value).toBeUndefined();
    }
    const thrown = await cdp.send("Runtime.evaluate", { expression: `throw "err-str"` });
    expect(thrown.exceptionDetails).toBeTruthy();
    expect(JSON.stringify(thrown.exceptionDetails)).toContain("err-str");
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);
