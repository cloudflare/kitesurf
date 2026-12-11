// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("zlib-compressed response body and debugger script source roundtrip verbatim", async ({
  page,
  cdpSession: cdp,
}) => {
  await cdp.send("Network.enable");
  await cdp.send("Debugger.enable");

  let docRequestId = "";
  cdp.on("Network.responseReceived", (e) => {
    if (e.type === "Document") docRequestId = e.requestId;
  });
  const parsedIds: string[] = [];
  cdp.on("Debugger.scriptParsed", (e) => {
    if (e.scriptId.startsWith("bundle:")) parsedIds.push(e.scriptId);
  });

  const payload =
    "/* café 日本語 🚀 \uFEFF */ globalThis.__ksSum = (globalThis.__ksSum || 0) + 1;\n".repeat(
      1200,
    );
  const html = `<!doctype html><p>ok\uFEFF</p><script>${payload}</script>`;
  await setContent(page, html);

  expect(docRequestId).not.toBe("");
  // Prove the live wasm zlib codec actually shrank the retained body instead of storing raw UTF-16.
  const stats = await cdp.send("Kitesurf.getMemoryStats", {});
  expect(stats.engine?.retainedBodyBytes).toBeGreaterThan(0);
  expect(stats.engine?.retainedBodyBytes).toBeLessThan(html.length);

  const body = await cdp.send("Network.getResponseBody", { requestId: docRequestId });
  expect(body.base64Encoded).toBe(false);
  expect(body.body).toBe(html);

  expect(parsedIds.length).toBeGreaterThan(0);
  const sources = await Promise.all(
    parsedIds.map((scriptId) => cdp.send("Debugger.getScriptSource", { scriptId })),
  );
  expect(sources.some((s) => s.scriptSource.includes(payload))).toBe(true);
});

test("large bundle script source is omitted when Debugger is enabled after navigation", async ({
  page,
  cdpSession: cdp,
}) => {
  const payload = "globalThis.__ksAfter = 1; /* padding text */\n".repeat(2000);
  await setContent(page, `<!doctype html><script>${payload}</script>`);

  const parsed: Array<{ scriptId: string; endLine: number }> = [];
  cdp.on("Debugger.scriptParsed", (e) => {
    if (e.scriptId.startsWith("bundle:")) {
      parsed.push({ scriptId: e.scriptId, endLine: e.endLine });
    }
  });
  await cdp.send("Debugger.enable");

  const large = parsed.find((s) => s.endLine >= 1500);
  expect(large).toBeDefined();
  const reply = await cdp.send("Debugger.getScriptSource", { scriptId: large!.scriptId });
  expect(reply.scriptSource).toBe("");
});

test("Rust element traversal, children, classList, and Text wrappers match DOM semantics", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><html><body>
      <!-- lead -->text<div id="a" class="one two"></div><!-- mid --><span id="b"></span>tail
    </body></html>`,
  );

  const report = await page.evaluate(() => {
    const body = document.body;
    const a = body.firstElementChild;
    const b = body.lastElementChild;
    const children = body.children;
    const text = new Text("hello");
    body.appendChild(text);
    const createdAscii = document.createElement("DIV");
    const xmlDoc = document.implementation.createDocument("urn:test", "root");
    const createdXml = xmlDoc.createElement("MyTag");
    a?.classList.add("three");
    a?.classList.remove("one");
    return {
      firstId: a?.id,
      lastId: b?.id,
      count: body.childElementCount,
      childrenLen: children.length,
      sameChildren: body.children === children,
      nextId: a?.nextElementSibling?.id ?? null,
      prevId: b?.previousElementSibling?.id ?? null,
      docElemTag: document.documentElement?.tagName ?? null,
      docChildrenLen: document.children.length,
      classes: a?.getAttribute("class"),
      textData: text.data,
      textType: text.nodeType,
      asciiLocal: createdAscii.localName,
      asciiNs: createdAscii.namespaceURI,
      xmlLocal: createdXml.localName,
      xmlNs: createdXml.namespaceURI,
    };
  });

  expect(report).toEqual({
    firstId: "a",
    lastId: "b",
    count: 2,
    childrenLen: 2,
    sameChildren: true,
    nextId: "b",
    prevId: "a",
    docElemTag: "HTML",
    docChildrenLen: 1,
    classes: "two three",
    textData: "hello",
    textType: 3,
    asciiLocal: "div",
    asciiNs: "http://www.w3.org/1999/xhtml",
    xmlLocal: "MyTag",
    xmlNs: null,
  });
});
