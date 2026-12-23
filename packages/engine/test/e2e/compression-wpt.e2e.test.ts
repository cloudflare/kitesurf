// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// Shared probe script executed in both window and dedicated-worker realms so every WPT fix is
// exercised identically in page-script and worker-script.
const COMPRESSION_PROBE_BODY = `
  async function runProbe() {
    const formats = ["deflate", "deflate-raw", "gzip", "brotli"];
    const compressed = [
      ["deflate", [120, 156, 75, 173, 40, 72, 77, 46, 73, 77, 81, 200, 47, 45, 41, 40, 45, 1, 0, 48, 173, 6, 36]],
      ["gzip", [31, 139, 8, 0, 0, 0, 0, 0, 0, 3, 75, 173, 40, 72, 77, 46, 73, 77, 81, 200, 47, 45, 41, 40, 45, 1, 0, 176, 1, 57, 179, 15, 0, 0, 0]],
      ["deflate-raw", [0x4b, 0xad, 0x28, 0x48, 0x4d, 0x2e, 0x49, 0x4d, 0x51, 0xc8, 0x2f, 0x2d, 0x29, 0x28, 0x2d, 0x01, 0x00]],
      ["brotli", [0x21, 0x38, 0x00, 0x04, 0x65, 0x78, 0x70, 0x65, 0x63, 0x74, 0x65, 0x64, 0x20, 0x6f, 0x75, 0x74, 0x70, 0x75, 0x74, 0x03]],
    ];

    const idl = {};
    for (const [name, Ctor] of [
      ["CompressionStream", CompressionStream],
      ["DecompressionStream", DecompressionStream],
    ]) {
      const globalDesc = Object.getOwnPropertyDescriptor(globalThis, name);
      const protoDesc = Object.getOwnPropertyDescriptor(Ctor, "prototype");
      const tagDesc = Object.getOwnPropertyDescriptor(Ctor.prototype, Symbol.toStringTag);
      const rDesc = Object.getOwnPropertyDescriptor(Ctor.prototype, "readable");
      const wDesc = Object.getOwnPropertyDescriptor(Ctor.prototype, "writable");
      const inst = new Ctor("deflate");
      const errName = (fn) => {
        try {
          fn();
          return "no-error";
        } catch (e) {
          return e && e.name ? e.name : String(e);
        }
      };
      idl[name] = {
        length: Ctor.length,
        name: Ctor.name,
        globalEnum: globalDesc ? globalDesc.enumerable : null,
        globalWritable: globalDesc ? globalDesc.writable : null,
        protoWritable: protoDesc ? protoDesc.writable : null,
        protoConfigurable: protoDesc ? protoDesc.configurable : null,
        protoIsObject: Object.getPrototypeOf(Ctor.prototype) === Object.prototype,
        tagValue: tagDesc ? tagDesc.value : null,
        tagWritable: tagDesc ? tagDesc.writable : null,
        readableEnum: rDesc ? rDesc.enumerable : null,
        readableGetName: rDesc && rDesc.get ? rDesc.get.name : null,
        readableIllegal: errName(() => rDesc.get.call({})),
        writableEnum: wDesc ? wDesc.enumerable : null,
        writableGetName: wDesc && wDesc.get ? wDesc.get.name : null,
        writableIllegal: errName(() => wDesc.get.call({})),
        ownProps: Object.keys(inst).length,
        toString: Object.prototype.toString.call(inst),
        noNew: errName(() => Ctor("deflate")),
        noArgs: errName(() => new Ctor()),
        badFormat: errName(() => new Ctor("invalid")),
        symbolFormat: errName(() => new Ctor(Symbol("x"))),
        throwingToString: errName(() => new Ctor({ toString() { throw new RangeError("boom"); } })),
      };
    }

    const sab = new SharedArrayBuffer(16);
    const badInputs = [
      ["undefined", undefined],
      ["null", null],
      ["number", 3.14],
      ["object", {}],
      ["array", [65]],
      ["SharedArrayBuffer", sab],
      ["shared Uint8Array", new Uint8Array(sab)],
    ];

    const badCompression = [];
    const badDecompression = [];
    for (const fmt of formats) {
      for (const [label, val] of badInputs) {
        const cs = new CompressionStream(fmt);
        const cr = cs.readable.getReader();
        const cw = cs.writable.getWriter();
        const cwp = cw.write(val).then(() => "ok", (e) => e.name);
        const crp = cr.read().then(() => "ok", (e) => e.name);
        const [cwRes, crRes] = await Promise.all([cwp, crp]);
        if (cwRes !== "TypeError" || crRes !== "TypeError") {
          badCompression.push(fmt + ":" + label + ":" + cwRes + "/" + crRes);
        }

        const ds = new DecompressionStream(fmt);
        const dr = ds.readable.getReader();
        const dw = ds.writable.getWriter();
        const dwp = dw.write(val).then(() => "ok", (e) => e.name);
        const drp = dr.read().then(() => "ok", (e) => e.name);
        const [dwRes, drRes] = await Promise.all([dwp, drp]);
        if (dwRes !== "TypeError" || drRes !== "TypeError") {
          badDecompression.push(fmt + ":" + label + ":" + dwRes + "/" + drRes);
        }
      }
    }

    const extraSingle = {};
    const extraSplit = {};
    for (const [fmt, bytes] of compressed) {
      const ds1 = new DecompressionStream(fmt);
      const r1 = ds1.readable.getReader();
      const w1 = ds1.writable.getWriter();
      w1.write(new Uint8Array([...bytes, 0])).catch(() => {});
      const first = await r1.read();
      const secondErr = await r1.read().then(() => "ok", (e) => e.name);
      extraSingle[fmt] = {
        text: first.value ? new TextDecoder().decode(first.value) : null,
        secondErr,
      };

      const ds2 = new DecompressionStream(fmt);
      const r2 = ds2.readable.getReader();
      const w2 = ds2.writable.getWriter();
      const half = bytes.length >>> 1;
      w2.write(new Uint8Array(bytes.slice(0, half))).catch(() => {});
      w2.write(new Uint8Array([...bytes.slice(half), 0, 1, 2])).catch(() => {});
      const pieces = [];
      let splitErr = "none";
      let done = false;
      while (!done) {
        try {
          const step = await r2.read();
          if (step.done) {
            done = true;
          } else {
            pieces.push(step.value);
          }
        } catch (e) {
          splitErr = e.name;
          done = true;
        }
      }
      let total = 0;
      for (const p of pieces) total += p.byteLength;
      const merged = new Uint8Array(total);
      let off = 0;
      for (const p of pieces) {
        merged.set(p, off);
        off += p.byteLength;
      }
      extraSplit[fmt] = {
        text: new TextDecoder().decode(merged),
        splitErr,
      };
    }

    const roundtrips = {};
    for (const fmt of formats) {
      const cs = new CompressionStream(fmt);
      const cw = cs.writable.getWriter();
      const payload = new TextEncoder().encode("hello compression stream");
      cw.write(new Uint8Array(0));
      cw.write(payload.subarray(0, 6));
      cw.write(new DataView(payload.buffer, payload.byteOffset + 6, payload.byteLength - 6));
      cw.close();
      const ds = new DecompressionStream(fmt);
      const outReader = cs.readable.pipeThrough(ds).getReader();
      const chunks = [];
      let step = await outReader.read();
      while (!step.done) {
        chunks.push(step.value);
        step = await outReader.read();
      }
      let total = 0;
      for (const c of chunks) total += c.byteLength;
      const joined = new Uint8Array(total);
      let off = 0;
      for (const c of chunks) {
        joined.set(c, off);
        off += c.byteLength;
      }
      roundtrips[fmt] = new TextDecoder().decode(joined);
    }

    return { idl, badCompression, badDecompression, extraSingle, extraSplit, roundtrips };
  }
`;

function expectValidProbe(report: Record<string, unknown>): void {
  const expectedIdl = (name: string) => ({
    length: 1,
    name,
    globalEnum: false,
    globalWritable: true,
    protoWritable: false,
    protoConfigurable: false,
    protoIsObject: true,
    tagValue: name,
    tagWritable: false,
    readableEnum: true,
    readableGetName: "get readable",
    readableIllegal: "TypeError",
    writableEnum: true,
    writableGetName: "get writable",
    writableIllegal: "TypeError",
    ownProps: 0,
    toString: `[object ${name}]`,
    noNew: "TypeError",
    noArgs: "TypeError",
    badFormat: "TypeError",
    symbolFormat: "TypeError",
    throwingToString: "RangeError",
  });

  expect(report.idl).toEqual({
    CompressionStream: expectedIdl("CompressionStream"),
    DecompressionStream: expectedIdl("DecompressionStream"),
  });
  expect(report.badCompression).toEqual([]);
  expect(report.badDecompression).toEqual([]);
  expect(report.extraSingle).toEqual({
    deflate: { text: "expected output", secondErr: "TypeError" },
    gzip: { text: "expected output", secondErr: "TypeError" },
    "deflate-raw": { text: "expected output", secondErr: "TypeError" },
    brotli: { text: "expected output", secondErr: "TypeError" },
  });
  expect(report.extraSplit).toEqual({
    deflate: { text: "expected output", splitErr: "TypeError" },
    gzip: { text: "expected output", splitErr: "TypeError" },
    "deflate-raw": { text: "expected output", splitErr: "TypeError" },
    brotli: { text: "expected output", splitErr: "TypeError" },
  });
  expect(report.roundtrips).toEqual({
    deflate: "hello compression stream",
    "deflate-raw": "hello compression stream",
    gzip: "hello compression stream",
    brotli: "hello compression stream",
  });
}

test("CompressionStream and DecompressionStream conform in window realm", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      ${COMPRESSION_PROBE_BODY}
      runProbe().then(
        (res) => { globalThis.__probeResult = res; },
        (err) => { globalThis.__probeResult = { error: String(err) }; },
      );
    </script>`,
  );
  await page.waitForFunction("globalThis.__probeResult !== undefined", { timeout: 15_000 });
  const report = (await page.evaluate("globalThis.__probeResult")) as Record<string, unknown>;
  expectValidProbe(report);
}, 60_000);

test("CompressionStream and DecompressionStream conform in dedicated worker", async ({ page }) => {
  await setContent(page, "<!doctype html><p>worker</p>");
  const report = await page.evaluate(async (probeBody: string) => {
    const workerSource = `${probeBody}
      runProbe().then(
        (res) => postMessage(res),
        (err) => postMessage({ error: String(err) }),
      );`;
    const url = URL.createObjectURL(new Blob([workerSource], { type: "text/javascript" }));
    const worker = new Worker(url);
    try {
      return await new Promise<Record<string, unknown>>((resolve, reject) => {
        worker.onmessage = (event) => resolve(event.data as Record<string, unknown>);
        worker.onerror = (event) => reject(new Error(event.message || "worker error"));
      });
    } finally {
      worker.terminate();
      URL.revokeObjectURL(url);
    }
  }, COMPRESSION_PROBE_BODY);
  expectValidProbe(report);
}, 60_000);
