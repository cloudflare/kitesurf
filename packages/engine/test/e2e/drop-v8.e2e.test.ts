// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// KITESURF_DROP_V8=1 loads the wave-wind page isolate instead of page-script.
import { env } from "cloudflare:test";
import type { CDPSession } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { decodePng } from "./png";
import { setContent } from "./set-content";

const PAGE = `<!doctype html>
<html><head><title>drop-v8</title>
<style>html,body{margin:0;padding:0;background:#fff}#btn{position:absolute;left:0;top:0;width:120px;height:40px;background:#c00}</style>
</head><body>
<button id="btn" style="color: white" onclick="window.clicks++;document.getElementById('out').textContent='clicked'">click</button>
<p id="out">ready</p>
<script>window.clicks = 0;</script>
</body></html>`;

async function evaluate(cdp: CDPSession, expression: string): Promise<unknown> {
  const reply = await cdp.send("Runtime.evaluate", {
    expression,
    returnByValue: true,
  });
  expect(reply.exceptionDetails).toBeFalsy();
  return reply.result.value;
}

test("KITESURF_DROP_V8 runs navigate, evaluate, DOM, input and screenshot", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await setContent(page, PAGE);

    // Proof that DOM methods are native Rust bindings in Wind, not JS dom-shim on V8.
    expect(await evaluate(cdp, "Function.prototype.toString.call(document.getElementById)")).toContain(
      "[native code]",
    );
    expect(await evaluate(cdp, "document.title")).toBe("drop-v8");
    expect(await evaluate(cdp, "1 + 2 * 3")).toBe(7);
    expect(
      await evaluate(
        cdp,
        "document.getElementById('out').textContent = 'mutated';" +
          "document.getElementById('out').textContent",
      ),
    ).toBe("mutated");

    const body = await cdp.send("Runtime.evaluate", { expression: "document.body" });
    expect(body.result.objectId).toBeTruthy();
    const bodyTag = await cdp.send("Runtime.callFunctionOn", {
      functionDeclaration: "function () { return this.tagName; }",
      objectId: body.result.objectId,
      returnByValue: false,
    });
    expect(bodyTag.exceptionDetails).toBeFalsy();
    expect(bodyTag.result.value).toBe("BODY");
    const boxed = await cdp.send("Runtime.callFunctionOn", {
      functionDeclaration: "function () { return { tag: this.tagName }; }",
      objectId: body.result.objectId,
      returnByValue: false,
    });
    expect(boxed.result.objectId).toBeTruthy();
    await cdp.send("Runtime.releaseObject", { objectId: boxed.result.objectId! });

    await cdp.send("DOM.enable", {});
    const doc = await cdp.send("DOM.getDocument", { depth: 1 });
    const rootId = doc.root.nodeId;
    expect(rootId).toBeGreaterThan(0);
    const found = await cdp.send("DOM.querySelector", { nodeId: rootId, selector: "#btn" });
    expect(found.nodeId).toBeGreaterThan(0);
    const outer = await cdp.send("DOM.getOuterHTML", { nodeId: found.nodeId });
    expect(outer.outerHTML).toContain("click");

    await cdp.send("Input.dispatchMouseEvent", {
      type: "mousePressed",
      x: 20,
      y: 20,
      button: "left",
      clickCount: 1,
    });
    await cdp.send("Input.dispatchMouseEvent", {
      type: "mouseReleased",
      x: 20,
      y: 20,
      button: "left",
      clickCount: 1,
    });
    expect(await evaluate(cdp, "window.clicks")).toBe(1);
    expect(await evaluate(cdp, "document.getElementById('out').textContent")).toBe("clicked");

    const shot = await cdp.send("Page.captureScreenshot", { format: "png" });
    expect(typeof shot.data).toBe("string");
    expect(shot.data.startsWith("iVBORw0KGgo")).toBe(true);
    const bytes = Uint8Array.from(atob(shot.data), (c) => c.charCodeAt(0));
    const png = await decodePng(bytes);
    expect(png.width).toBeGreaterThan(0);
    expect(png.height).toBeGreaterThan(0);
    // Pixel (20, 20) sits inside the 120x40 #c00 button; (300, 300) is white background.
    const btnOff = (20 * png.width + 20) * 4;
    expect(png.data[btnOff]).toBeGreaterThan(180);
    expect(png.data[btnOff + 1]).toBeLessThan(40);
    expect(png.data[btnOff + 2]).toBeLessThan(40);
    const bgOff = (300 * png.width + 300) * 4;
    expect(png.data[bgOff]).toBeGreaterThan(240);
    expect(png.data[bgOff + 1]).toBeGreaterThan(240);
    expect(png.data[bgOff + 2]).toBeGreaterThan(240);

    const metrics = await cdp.send("Page.getLayoutMetrics", {});
    expect(metrics.cssLayoutViewport.clientWidth).toBeGreaterThan(0);
    const hit = await cdp.send("DOM.getNodeForLocation", { x: 20, y: 20 });
    expect(hit.backendNodeId).toBeGreaterThan(0);
    const reqNode = await cdp.send("DOM.requestNode", { objectId: body.result.objectId! });
    expect(reqNode.nodeId).toBeGreaterThan(0);
    await cdp.send("CSS.enable", {});
    const inline = await cdp.send("CSS.getInlineStylesForNode", { nodeId: found.nodeId });
    expect(inline.inlineStyle?.cssText).toContain("white");
    await cdp.send("Emulation.setEmulatedMedia", {
      media: "print",
      features: [{ name: "prefers-color-scheme", value: "dark" }],
    });

    await cdp.send("Page.setDocumentContent", {
      frameId: "main",
      html: "<!doctype html><html><body><h1 id='h'>set-doc</h1></body></html>",
    });
    expect(await evaluate(cdp, "document.getElementById('h').textContent")).toBe("set-doc");
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 supports console, bindings, initScripts, async fetch/timers, cookies and storage", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    const consoleEvents: Array<{ type: string; text: string }> = [];
    page.on("console", (msg) => {
      consoleEvents.push({ type: msg.type(), text: msg.text() });
    });
    const bindingEvents: Array<{ name: string; payload: string }> = [];
    cdp.on("Runtime.bindingCalled", (e) => {
      const ev = e as { name: string; payload: string };
      bindingEvents.push({ name: ev.name, payload: ev.payload });
    });
    await cdp.send("Runtime.addBinding", { name: "ksBind" });
    await page.evaluateOnNewDocument("window.__fromInit = 123;");

    const body = "<script>window.__seenInit = window.__fromInit; ksBind('from-parse');</script>";
    await page.goto(
      `https://ks.invalid/__fixtures/policy-doc.html?body=${encodeURIComponent(body)}`,
      { waitUntil: "load", timeout: 30_000 },
    );
    expect(await evaluate(cdp, "window.__seenInit")).toBe(123);
    await expect
      .poll(
        () => bindingEvents.find((e) => e.name === "ksBind" && e.payload === "from-parse"),
        { timeout: 5_000 },
      )
      .toBeTruthy();

    await page.evaluate(`console.log("hello-drop-v8"); console.warn("warn-drop-v8"); null`);
    await expect
      .poll(
        () => consoleEvents.find((e) => e.type === "log" && e.text === "hello-drop-v8"),
        { timeout: 5_000 },
      )
      .toBeTruthy();
    await expect
      .poll(
        () => consoleEvents.find((e) => e.type === "warn" && e.text === "warn-drop-v8"),
        { timeout: 5_000 },
      )
      .toBeTruthy();

    const fetchReply = await cdp.send("Runtime.evaluate", {
      expression:
        `(async () => { const res = await fetch("/__fixtures/echo-request.json");` +
        ` const body = await res.json(); return res.status + ":" + body.method; })()`,
      awaitPromise: true,
      returnByValue: true,
    });
    expect(fetchReply.exceptionDetails).toBeFalsy();
    expect(fetchReply.result.value).toBe("200:GET");

    const timerReply = await cdp.send("Runtime.evaluate", {
      expression: `new Promise((r) => setTimeout(() => r("tick"), 25))`,
      awaitPromise: true,
      returnByValue: true,
    });
    expect(timerReply.exceptionDetails).toBeFalsy();
    expect(timerReply.result.value).toBe("tick");

    await page.evaluate(`document.cookie = "k=v"; localStorage.setItem("ls", "42"); null`);
    expect(await evaluate(cdp, "document.cookie")).toContain("k=v");
    expect(await evaluate(cdp, 'localStorage.getItem("ls")')).toBe("42");
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);
