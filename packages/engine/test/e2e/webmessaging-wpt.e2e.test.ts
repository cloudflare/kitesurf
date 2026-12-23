// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Hermetic coverage for webmessaging fixes: structured cross-frame cloning, trusted MessageEvents,
// about:blank and javascript: iframe facades, worker BroadcastChannel and FileReader, and
// MessageEvent.userActivation.
import { expect, test } from "./harness";

const ORIGIN = "https://ks.invalid";
const OTHER_ORIGIN = "https://ks-other.invalid";

function policyDoc(origin: string, body: string): string {
  const url = new URL(`${origin}/__fixtures/policy-doc.html`);
  url.searchParams.set("body", body);
  return url.toString();
}

test("cross-frame postMessage preserves structured clones and throws realm DataCloneError", async ({
  page,
}) => {
  const childBody = `<script>
    window.addEventListener("message", function (e) {
      if (e.data instanceof Date) {
        parent.postMessage({ kind: "date", time: e.data.getTime(), echoed: e.data }, "*");
      } else if (e.data instanceof ArrayBuffer) {
        parent.postMessage({ kind: "buffer", byteLength: e.data.byteLength, echoed: e.data }, "*");
      } else if (e.data === undefined) {
        parent.postMessage({ kind: "undef", isUndef: e.data === undefined }, "*");
      }
    });
    parent.postMessage({ kind: "ready" }, "*");
  </script>`;
  const childUrl = policyDoc(OTHER_ORIGIN, childBody);
  // Run Date/ArrayBuffer cloning in a page script so structuredClone receives native page builtins
  // rather than bridged eval proxies. The cross-origin child runs its inline script on the
  // embedded interpreter (which cannot construct a TypedArray view over a bridged ArrayBuffer), so
  // the child checks instanceof/byteLength and echoes the buffer back for byte-level verification.
  const parentBody = `<iframe id="child" src="${childUrl}"></iframe><script>
    globalThis.__runCrossFrame = async function () {
      var iframe = document.getElementById("child");
      var childWin = iframe && iframe.contentWindow;
      if (!childWin) throw new Error("missing child contentWindow");

      var received = {};
      var done = new Promise(function (resolve) {
        window.addEventListener("message", function (e) {
          var payload = e.data;
          if (!payload || !payload.kind) return;
          if (payload.kind === "date") {
            received.dateIsDate = payload.echoed instanceof Date;
            received.dateTime = payload.time;
            received.dateTrusted = e.isTrusted;
          } else if (payload.kind === "buffer") {
            received.bufferIsArrayBuffer = payload.echoed instanceof ArrayBuffer;
            received.bufferByteLength = payload.byteLength;
            received.bufferBytes =
              payload.echoed instanceof ArrayBuffer
                ? Array.from(new Uint8Array(payload.echoed))
                : null;
          } else if (payload.kind === "undef") {
            received.isUndef = payload.isUndef;
          }
          if (
            received.dateIsDate !== undefined &&
            received.bufferBytes !== undefined &&
            received.isUndef !== undefined
          ) {
            resolve();
          }
        });
      });

      var date = new Date(1700000000000);
      childWin.postMessage(date, "*");

      var buf = new ArrayBuffer(4);
      new Uint8Array(buf).set([10, 20, 30, 40]);
      childWin.postMessage(buf, "*", [buf]);
      var sourceDetached = buf.byteLength === 0;

      childWin.postMessage(undefined, "*");

      var fnError = null;
      try {
        childWin.postMessage(function () {}, "*");
      } catch (err) {
        fnError = {
          name: err.name,
          code: err.code,
          isDomException: err instanceof DOMException,
        };
      }

      await done;
      return JSON.stringify({
        received: received,
        sourceDetached: sourceDetached,
        fnError: fnError,
      });
    };
  </script>`;
  await page.goto(policyDoc(ORIGIN, parentBody), { waitUntil: "load", timeout: 20_000 });

  const result = await page.evaluate(async () => {
    const run = Reflect.get(globalThis, "__runCrossFrame") as () => Promise<string>;
    return JSON.parse(await run()) as {
      received: Record<string, unknown>;
      sourceDetached: boolean;
      fnError: { name: string; code: number; isDomException: boolean } | null;
    };
  });

  expect(result.sourceDetached).toBe(true);
  expect(result.fnError).toEqual({ name: "DataCloneError", code: 25, isDomException: true });
  expect(result.received).toEqual({
    dateIsDate: true,
    dateTime: 1700000000000,
    dateTrusted: true,
    bufferIsArrayBuffer: true,
    bufferByteLength: 4,
    bufferBytes: [10, 20, 30, 40],
    isUndef: true,
  });
}, 60_000);

test("engine-dispatched MessageEvents are trusted while synthetic dispatchEvent is not", async ({
  page,
}) => {
  await page.goto(policyDoc(ORIGIN, "<p>trusted</p>"), { waitUntil: "load" });
  const result = await page.evaluate(async () => {
    const windowTrusted = await new Promise<boolean>((resolve) => {
      window.addEventListener("message", (e: MessageEvent) => resolve(e.isTrusted), { once: true });
      window.postMessage("self", "*");
    });

    const portTrusted = await new Promise<boolean>((resolve) => {
      const ch = new MessageChannel();
      ch.port1.onmessage = (e: MessageEvent) => resolve(e.isTrusted);
      ch.port2.postMessage("port");
    });

    const bcTrusted = await new Promise<boolean>((resolve) => {
      const rx = new BroadcastChannel("trusted-check");
      const tx = new BroadcastChannel("trusted-check");
      rx.onmessage = (e: MessageEvent) => {
        rx.close();
        tx.close();
        resolve(e.isTrusted);
      };
      tx.postMessage("bc");
    });

    const workerResult = await new Promise<{ inWorker: boolean; onPage: boolean }>((resolve) => {
      const src = "self.onmessage = function(e) { postMessage({ inWorker: e.isTrusted }); };";
      const worker = new Worker(URL.createObjectURL(new Blob([src], { type: "text/javascript" })));
      worker.onmessage = (e: MessageEvent) => {
        worker.terminate();
        const data = e.data as { inWorker: boolean };
        resolve({ inWorker: data.inWorker, onPage: e.isTrusted });
      };
      worker.postMessage("ping");
    });

    let syntheticTrusted: boolean | null = null;
    window.addEventListener(
      "message",
      (e: MessageEvent) => {
        syntheticTrusted = e.isTrusted;
      },
      { once: true },
    );
    window.dispatchEvent(new MessageEvent("message", { data: "manual" }));

    return {
      windowTrusted,
      portTrusted,
      bcTrusted,
      workerInWorker: workerResult.inWorker,
      workerOnPage: workerResult.onPage,
      syntheticTrusted,
    };
  });

  expect(result).toEqual({
    windowTrusted: true,
    portTrusted: true,
    bcTrusted: true,
    workerInWorker: true,
    workerOnPage: true,
    syntheticTrusted: false,
  });
}, 60_000);

test("about:blank and javascript: iframes preserve facades for synchronous postMessage", async ({
  page,
}) => {
  const body = `
    <iframe id="blank" src="about:blank"></iframe>
    <iframe id="js" src="javascript:''"></iframe>
    <script>
      window.__msgs = [];
      window.__loads = [];
      document.getElementById("blank").onload = function () { window.__loads.push("blank"); };
      document.getElementById("js").onload = function () { window.__loads.push("js"); };
      window[0].onmessage = function (e) {
        window.__msgs.push({
          tag: "blank",
          data: e.data,
          origin: e.origin,
          trusted: e.isTrusted,
          portsLen: e.ports.length,
        });
      };
      window[1].addEventListener("message", function (e) {
        window.__msgs.push({
          tag: "js",
          data: e.data,
          origin: e.origin,
          trusted: e.isTrusted,
          portsLen: e.ports.length,
        });
      });
      window[0].postMessage("hello-blank", "*");
      window[1].postMessage("hello-js", "*");
    </script>
  `;
  await page.goto(policyDoc(ORIGIN, body), { waitUntil: "load", timeout: 20_000 });
  await page.waitForFunction(
    () => {
      const msgs = Reflect.get(window, "__msgs") as unknown[] | undefined;
      return Array.isArray(msgs) && msgs.length === 2;
    },
    { timeout: 10_000 },
  );

  const result = await page.evaluate(() => ({
    msgs: Reflect.get(window, "__msgs"),
    loads: Reflect.get(window, "__loads"),
  }));

  expect(result.msgs).toEqual([
    { tag: "blank", data: "hello-blank", origin: ORIGIN, trusted: true, portsLen: 0 },
    { tag: "js", data: "hello-js", origin: ORIGIN, trusted: true, portsLen: 0 },
  ]);
  expect(result.loads).toContain("blank");
  expect(result.loads).toContain("js");
}, 60_000);

test("BroadcastChannel works in workers and relays across page and worker isolates", async ({
  page,
}) => {
  await page.goto(policyDoc(ORIGIN, "<p>bc-worker</p>"), { waitUntil: "load" });
  const result = await page.evaluate(async () => {
    const workerSrc = `
      const report = {};
      try {
        new BroadcastChannel();
        report.noArgs = "ok";
      } catch (err) {
        report.noArgs = err.name;
      }
      const c1 = new BroadcastChannel("local-order");
      const c2 = new BroadcastChannel("local-order");
      const tx = new BroadcastChannel("local-order");
      const closed = new BroadcastChannel("local-order");
      closed.close();
      try {
        closed.postMessage("x");
        report.closedPost = "ok";
      } catch (err) {
        report.closedPost = err.name;
      }
      try {
        tx.postMessage(function () {});
        report.fnPost = "ok";
      } catch (err) {
        report.fnPost = err.name;
      }
      const order = [];
      c1.onmessage = function (e) {
        order.push(["c1", e.data, e.isTrusted, e.origin]);
      };
      c2.onmessage = function (e) {
        order.push(["c2", e.data, e.isTrusted, e.origin]);
        c1.close();
        c2.close();
        tx.close();
        report.order = order;
        postMessage({ phase: "local", report: report });
      };
      tx.postMessage("hi");

      const relay = new BroadcastChannel("cross-isolate");
      relay.onmessage = function (e) {
        if (e.data instanceof Blob) {
          const reader = new FileReader();
          reader.onload = function () {
            relay.postMessage({ echoed: reader.result, trusted: e.isTrusted, origin: e.origin });
            relay.close();
          };
          reader.readAsText(e.data);
        }
      };
      postMessage({ phase: "ready" });
    `;
    const worker = new Worker(
      URL.createObjectURL(new Blob([workerSrc], { type: "text/javascript" })),
    );
    const pageChannel = new BroadcastChannel("cross-isolate");
    let localReport: unknown = null;
    let workerReadyResolve: (() => void) | null = null;
    const workerReady = new Promise<void>((resolve) => {
      workerReadyResolve = resolve;
    });
    const localDone = new Promise<void>((resolve) => {
      worker.onmessage = (e: MessageEvent) => {
        const msg = e.data as { phase?: string; report?: unknown };
        if (msg.phase === "ready") workerReadyResolve?.();
        if (msg.phase === "local") {
          localReport = msg.report;
          resolve();
        }
      };
    });

    await workerReady;
    const relayReceived = new Promise<unknown>((resolve) => {
      pageChannel.onmessage = (e: MessageEvent) => {
        resolve({ data: e.data, trusted: e.isTrusted, origin: e.origin });
      };
    });
    pageChannel.postMessage(new Blob(["blob-over-bc"], { type: "text/plain" }));

    const [relayReply] = await Promise.all([relayReceived, localDone]);
    worker.terminate();

    // Opaque data: worker must not reach the page's BroadcastChannel.
    const leaked: unknown[] = [];
    pageChannel.onmessage = (e: MessageEvent) => leaked.push(e.data);
    const opaqueWorker = new Worker(
      "data:text/javascript," +
        encodeURIComponent(
          'var bc = new BroadcastChannel("cross-isolate");' +
            'bc.postMessage("leak"); bc.close(); postMessage("done");',
        ),
    );
    await new Promise<void>((resolve) => {
      opaqueWorker.onmessage = () => resolve();
    });
    await new Promise((resolve) => setTimeout(resolve, 100));
    opaqueWorker.terminate();
    pageChannel.close();

    return { localReport, relayReply, leaked };
  });

  expect(result.localReport).toEqual({
    noArgs: "TypeError",
    closedPost: "InvalidStateError",
    fnPost: "DataCloneError",
    order: [
      ["c1", "hi", true, ORIGIN],
      ["c2", "hi", true, ORIGIN],
    ],
  });
  expect(result.relayReply).toEqual({
    data: { echoed: "blob-over-bc", trusted: true, origin: ORIGIN },
    trusted: true,
    origin: ORIGIN,
  });
  expect(result.leaked).toEqual([]);
}, 60_000);

test("FileReader in a dedicated worker reads Blobs received over MessageChannel", async ({
  page,
}) => {
  await page.goto(policyDoc(ORIGIN, "<p>filereader</p>"), { waitUntil: "load" });
  const result = await page.evaluate(async () => {
    const src = `
      const ch = new MessageChannel();
      ch.port2.onmessage = function (e) {
        const blob = e.data;
        const events = [];
        const r1 = new FileReader();
        r1.onloadstart = function () { events.push("loadstart"); };
        r1.onload = function () { events.push("load"); };
        r1.onloadend = function () {
          events.push("loadend");
          const r2 = new FileReader();
          r2.onload = function () {
            const bytes = Array.from(new Uint8Array(r2.result));
            const r3 = new FileReader();
            r3.onload = function () {
              postMessage({
                isBlob: blob instanceof Blob,
                text: r1.result,
                readyState: r1.readyState,
                doneConst: FileReader.DONE,
                events: events,
                bytes: bytes,
                dataUrl: r3.result,
              });
            };
            r3.readAsDataURL(blob);
          };
          r2.readAsArrayBuffer(blob);
        };
        r1.readAsText(blob);
      };
      ch.port1.postMessage(new Blob(["abc"], { type: "text/plain" }));
    `;
    const worker = new Worker(URL.createObjectURL(new Blob([src], { type: "text/javascript" })));
    const data = await new Promise<unknown>((resolve) => {
      worker.onmessage = (e: MessageEvent) => resolve(e.data);
    });
    worker.terminate();
    return data;
  });

  expect(result).toEqual({
    isBlob: true,
    text: "abc",
    readyState: 2,
    doneConst: 2,
    events: ["loadstart", "load", "loadend"],
    bytes: [97, 98, 99],
    dataUrl: "data:text/plain;base64,YWJj",
  });
}, 60_000);

test("MessageEvent.userActivation honors includeUserActivation on MessagePort and Worker", async ({
  page,
}) => {
  await page.goto(policyDoc(ORIGIN, "<p>ua</p>"), { waitUntil: "load" });
  const result = await page.evaluate(async () => {
    const portResults = await new Promise<Array<{ data: unknown; ua: unknown }>>((resolve) => {
      const ch = new MessageChannel();
      const out: Array<{ data: unknown; ua: unknown }> = [];
      ch.port2.onmessage = (e: MessageEvent) => {
        const ua = Reflect.get(e, "userActivation") as {
          isActive: boolean;
          hasBeenActive: boolean;
        } | null;
        out.push({
          data: e.data,
          ua: ua ? { isActive: ua.isActive, hasBeenActive: ua.hasBeenActive } : ua,
        });
        if (out.length === 2) resolve(out);
      };
      ch.port1.postMessage(1, { includeUserActivation: true } as StructuredSerializeOptions);
      ch.port1.postMessage(2);
    });

    const workerResults = await new Promise<Array<unknown>>((resolve) => {
      const src = `
        self.onmessage = function (e) {
          var ua = e.userActivation;
          postMessage(ua ? { isActive: ua.isActive, hasBeenActive: ua.hasBeenActive } : null);
        };
      `;
      const worker = new Worker(URL.createObjectURL(new Blob([src], { type: "text/javascript" })));
      const out: unknown[] = [];
      worker.onmessage = (e: MessageEvent) => {
        out.push(e.data);
        if (out.length === 3) {
          worker.terminate();
          resolve(out);
        }
      };
      worker.postMessage(null, { includeUserActivation: true } as StructuredSerializeOptions);
      worker.postMessage(null, { includeUserActivation: false } as StructuredSerializeOptions);
      worker.postMessage(null);
    });

    return { portResults, workerResults };
  });

  expect(result.portResults).toEqual([
    { data: 1, ua: { isActive: false, hasBeenActive: false } },
    { data: 2, ua: null },
  ]);
  expect(result.workerResults).toEqual([{ isActive: false, hasBeenActive: false }, null, null]);
}, 60_000);
