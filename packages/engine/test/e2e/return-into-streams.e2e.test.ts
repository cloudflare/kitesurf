// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("DOM.getOuterHTML and Accessibility streams ignore tampered stream prototypes", async ({
  page,
}) => {
  await setContent(
    page,
    `<div id="target"><h1>Title</h1><p>stream payload</p></div>
    <script>
      const hits = [];
      let controllerProto = null;
      let tampered = false;
      new ReadableStream({
        type: "bytes",
        start(c) {
          controllerProto = Object.getPrototypeOf(c);
          c.close();
        },
      });
      if (controllerProto) {
        for (const prop of ["byobRequest", "enqueue", "close"]) {
          Object.defineProperty(controllerProto, prop, {
            configurable: true,
            get() {
              hits.push(prop);
              throw new Error("tampered " + prop);
            },
          });
        }
        tampered = true;
      }
      Object.defineProperty(Object.prototype, "start", {
        configurable: true,
        get() {
          hits.push("Object.prototype.start");
          return (c) => c.close();
        },
      });
      globalThis.ReadableStream = function () {
        hits.push("ReadableStream");
        throw new Error("tampered ReadableStream");
      };
      globalThis.streamTamperState = () => {
        delete Object.prototype.start;
        return { tampered, hits: hits.slice() };
      };
    </script>`,
  );

  const session = await page.createCDPSession();
  try {
    const { root } = (await session.send("DOM.getDocument", { depth: -1 })) as {
      root: { nodeId: number };
    };
    const { outerHTML } = (await session.send("DOM.getOuterHTML", {
      nodeId: root.nodeId,
    })) as { outerHTML: string };
    expect(outerHTML).toContain("<h1>Title</h1>");
    expect(outerHTML).toContain("<p>stream payload</p>");

    const { nodes } = (await session.send("Accessibility.getFullAXTree")) as {
      nodes: Array<{ name?: { value?: string } }>;
    };
    expect(nodes.some((n) => n.name?.value === "Title")).toBe(true);
  } finally {
    await session.detach();
  }

  const state = await page.evaluate(`streamTamperState()`);
  expect(state).toEqual({ tampered: true, hits: [] });
});

test("copyToOut rejects forged output buffers and tampered Uint8Array prototypes", async ({
  page,
}) => {
  await setContent(
    page,
    `<div id="target"><h1>Title</h1><p>safe</p></div>
    <script>
      const internals = Reflect.get(globalThis, Symbol.for("kitesurf.internals"));
      const domDebug = internals && internals.domDebug;
      let leaked = false;
      let protoHits = 0;
      const forgedOut = {
        length: 1024 * 1024,
        subarray() {
          leaked = true;
          return {
            set() {
              leaked = true;
            },
          };
        },
        set() {
          leaked = true;
        },
      };
      const fakeProtoOut = Object.create(Uint8Array.prototype);
      const origSet = Uint8Array.prototype.set;
      const origSlice = Uint8Array.prototype.slice;
      const origSubarray = Uint8Array.prototype.subarray;
      Uint8Array.prototype.set = function (...args) {
        protoHits++;
        return origSet.apply(this, args);
      };
      Uint8Array.prototype.slice = function (...args) {
        protoHits++;
        return origSlice.apply(this, args);
      };
      Uint8Array.prototype.subarray = function (...args) {
        protoHits++;
        return origSubarray.apply(this, args);
      };
      let firstLen = 0;
      let secondLen = 0;
      let callbackLeaked = false;
      try {
        if (domDebug && typeof domDebug.outerHTMLBytes === "function") {
          const s1 = domDebug.outerHTMLBytes(0, "", "");
          const c1 = s1.nextChunk(1024, forgedOut);
          firstLen = c1.byteLength;
          s1.free();

          const s2 = domDebug.outerHTMLBytes(0, "", "");
          const c2 = s2.nextChunk(1024, fakeProtoOut);
          secondLen = c2.byteLength;
          s2.free();

          const s3 = domDebug.outerHTMLBytes(0, "", "");
          s3.nextChunk(1024, (n) => {
            if (typeof n !== "number") callbackLeaked = true;
            return forgedOut;
          });
          s3.free();
        }
      } finally {
        Uint8Array.prototype.set = origSet;
        Uint8Array.prototype.slice = origSlice;
        Uint8Array.prototype.subarray = origSubarray;
      }
      globalThis.copyToOutCheck = {
        hasDomDebug: Boolean(domDebug),
        leaked,
        callbackLeaked,
        protoHits,
        firstLen,
        secondLen,
      };
    </script>`,
  );

  const check = (await page.evaluate(`globalThis.copyToOutCheck`)) as {
    hasDomDebug: boolean;
    leaked: boolean;
    callbackLeaked: boolean;
    protoHits: number;
    firstLen: number;
    secondLen: number;
  };
  expect(check.hasDomDebug).toBe(true);
  expect(check.leaked).toBe(false);
  expect(check.callbackLeaked).toBe(false);
  expect(check.protoHits).toBe(0);
  expect(check.firstLen).toBeGreaterThan(0);
  expect(check.secondLen).toBe(check.firstLen);
});

test("pooled renderSceneRaw produces valid consecutive screenshots", async ({ page }) => {
  const blocks = Array.from(
    { length: 400 },
    (_, i) => `<div class="b" style="background:rgb(${i % 255},80,160)">row ${i}</div>`,
  ).join("");
  await setContent(
    page,
    `<style>.b { display: inline-block; width: 40px; height: 20px; margin: 2px; }</style>${blocks}`,
  );
  const first = await page.screenshot({ type: "png" });
  const second = await page.screenshot({ type: "png" });
  expect(first.byteLength).toBeGreaterThan(100);
  expect(second.byteLength).toBeGreaterThan(100);
  expect(Buffer.from(first)).toEqual(Buffer.from(second));
});
