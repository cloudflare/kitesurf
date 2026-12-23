// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("dedicated worker exposes Streams constructors as own global properties", async ({ page }) => {
  await setContent(page, "<p>x</p>");
  const reply = await page.evaluate(async () => {
    const source = `
      "use strict";
      const names = [
        "ReadableStream",
        "ReadableStreamDefaultReader",
        "ReadableStreamBYOBReader",
        "ReadableStreamDefaultController",
        "ReadableByteStreamController",
        "ReadableStreamBYOBRequest",
        "WritableStream",
        "WritableStreamDefaultWriter",
        "WritableStreamDefaultController",
        "TransformStream",
        "TransformStreamDefaultController",
        "ByteLengthQueuingStrategy",
        "CountQueuingStrategy",
      ];
      const badDescriptors = [];
      for (const name of names) {
        const desc = Object.getOwnPropertyDescriptor(globalThis, name);
        if (!desc || !desc.writable || !desc.configurable || desc.enumerable) {
          badDescriptors.push(name);
        }
      }
      const oldReadable = ReadableStream;
      const oldWritable = WritableStream;
      const getReader = ReadableStream.prototype.getReader;
      const getWriter = WritableStream.prototype.getWriter;
      let patchedOk = false;
      try {
        ReadableStream = function () {
          throw new Error("called global ReadableStream");
        };
        WritableStream = function () {
          throw new Error("called global WritableStream");
        };
        const ts = new TransformStream();
        patchedOk =
          getReader.call(ts.readable) !== undefined &&
          getWriter.call(ts.writable) !== undefined;
      } finally {
        ReadableStream = oldReadable;
        WritableStream = oldWritable;
      }
      postMessage({ badDescriptors, patchedOk });
    `;
    const url = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
    const worker = new Worker(url);
    const data = await new Promise<{ badDescriptors: string[]; patchedOk: boolean }>(
      (resolve, reject) => {
        worker.onmessage = (e) => resolve(e.data);
        worker.onerror = (e) => reject(new Error(e.message || "worker error"));
      },
    );
    worker.terminate();
    return data;
  });
  expect(reply).toEqual({ badDescriptors: [], patchedOk: true });
}, 60_000);

test("pipeTo propagates destination errors and closure backward", async ({ page }) => {
  await setContent(page, "<p>x</p>");
  const result = await page.evaluate(async () => {
    // 1. Destination errors while pipeTo waits on a read with preventCancel: true.
    const ctrls1: WritableStreamDefaultController[] = [];
    let canceled1 = false;
    const rs1 = new ReadableStream({
      cancel() {
        canceled1 = true;
      },
    });
    const ws1 = new WritableStream({
      start(c) {
        ctrls1.push(c);
      },
    });
    const pipe1 = rs1.pipeTo(ws1, { preventCancel: true });
    const err1 = new Error("dest-boom");
    const ctrl1 = ctrls1[0];
    if (!ctrl1) throw new Error("missing ws1 controller");
    ctrl1.error(err1);
    let err1Matched = false;
    try {
      await pipe1;
    } catch (e) {
      err1Matched = e === err1;
    }

    // 2. Destination already closed with preventCancel: true rejects with TypeError.
    let canceled2 = false;
    const rs2 = new ReadableStream({
      cancel() {
        canceled2 = true;
      },
    });
    const ws2 = new WritableStream();
    await ws2.close();
    let closeRejectName = "";
    try {
      await rs2.pipeTo(ws2, { preventCancel: true });
    } catch (e) {
      closeRejectName = e instanceof Error ? e.name : String(e);
    }

    // 3. Source cancel rejection surfaces when destination errors.
    const ctrls3: WritableStreamDefaultController[] = [];
    const cancelErr = new Error("cancel-boom");
    const rs3 = new ReadableStream({
      cancel() {
        return Promise.reject(cancelErr);
      },
    });
    const ws3 = new WritableStream({
      start(c) {
        ctrls3.push(c);
      },
    });
    const pipe3 = rs3.pipeTo(ws3);
    const ctrl3 = ctrls3[0];
    if (!ctrl3) throw new Error("missing ws3 controller");
    ctrl3.error(new Error("dest-err-3"));
    let cancelErrMatched = false;
    try {
      await pipe3;
    } catch (e) {
      cancelErrMatched = e === cancelErr;
    }

    return { err1Matched, canceled1, closeRejectName, canceled2, cancelErrMatched };
  });
  expect(result).toEqual({
    err1Matched: true,
    canceled1: false,
    closeRejectName: "TypeError",
    canceled2: false,
    cancelErrMatched: true,
  });
}, 60_000);

test("pedantic_wpt Streams semantics hold in page and worker isolates", async ({ page }) => {
  await setContent(page, "<p>x</p>");
  const result = await page.evaluate(async () => {
    // 1. WritableStream ready rejects before closed on releaseLock during a write.
    const events: string[] = [];
    const ws = new WritableStream();
    const writer = ws.getWriter();
    await writer.ready;
    const writePromise = writer.write("chunk");
    const readyDone = writer.ready.catch(() => {
      events.push("ready");
    });
    const closedDone = writer.closed.catch(() => {
      events.push("closed");
    });
    writer.releaseLock();
    await Promise.all([readyDone, closedDone, writePromise]);

    // 2. Defined underlyingSink.type throws RangeError.
    let sinkTypeErrName = "";
    try {
      Reflect.construct(WritableStream, [{ type: "bytes" }]);
    } catch (e) {
      sinkTypeErrName = e instanceof Error ? e.name : String(e);
    }

    // 3. Closed-state BYOB request validates detached view in respondWithNewView.
    const byteCtrls: ReadableByteStreamController[] = [];
    const byteStream = new ReadableStream({
      type: "bytes",
      start(c) {
        byteCtrls.push(c);
      },
    });
    const byobReader = byteStream.getReader({ mode: "byob" });
    const pendingRead = byobReader.read(new Uint8Array(new ArrayBuffer(8)));
    const byteCtrl = byteCtrls[0];
    if (!byteCtrl) throw new Error("missing byte controller");
    byteCtrl.close();
    const req = byteCtrl.byobRequest;
    let respondErrName = "";
    if (req) {
      const detachedBuf = new ArrayBuffer(8);
      const detached = new Uint8Array(detachedBuf, 0, 0);
      structuredClone(detachedBuf, { transfer: [detachedBuf] });
      try {
        req.respondWithNewView(detached);
      } catch (e) {
        respondErrName = e instanceof Error ? e.name : String(e);
      }
      req.respond(0);
    }
    const readDone = (await pendingRead).done;

    // 4. Verify the same WritableStream microtask ordering inside a dedicated worker.
    const workerSource = `
      "use strict";
      (async () => {
        const events = [];
        const ws = new WritableStream();
        const writer = ws.getWriter();
        await writer.ready;
        const wp = writer.write("a");
        const rp = writer.ready.catch(() => events.push("ready"));
        const cp = writer.closed.catch(() => events.push("closed"));
        writer.releaseLock();
        await Promise.all([rp, cp, wp]);
        let sinkErr = "";
        try {
          new WritableStream({ type: "bytes" });
        } catch (e) {
          sinkErr = e.name;
        }
        postMessage({ events, sinkErr });
      })();
    `;
    const workerUrl = URL.createObjectURL(new Blob([workerSource], { type: "text/javascript" }));
    const worker = new Worker(workerUrl);
    const workerResult = await new Promise<{ events: string[]; sinkErr: string }>(
      (resolve, reject) => {
        worker.onmessage = (e) => resolve(e.data);
        worker.onerror = (e) => reject(new Error(e.message || "worker error"));
      },
    );
    worker.terminate();

    return { events, sinkTypeErrName, respondErrName, readDone, workerResult };
  });
  expect(result).toEqual({
    events: ["ready", "closed"],
    sinkTypeErrName: "RangeError",
    respondErrName: "TypeError",
    readDone: true,
    workerResult: {
      events: ["ready", "closed"],
      sinkErr: "RangeError",
    },
  });
}, 60_000);
