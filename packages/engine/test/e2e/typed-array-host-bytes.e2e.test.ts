// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// eval runs in Wind, and the bytes of a Blob belong to V8.
const SOURCE = `(async () => {
  const bytes = async (n) =>
    new Uint8Array(await new Blob([Uint8Array.from({ length: n }, (_, i) => i)]).arrayBuffer());
  const out = {};
  const joined = new Uint8Array(6);
  joined.set(await bytes(4), 1);
  out.set = joined.join();
  out.copy = new Uint8Array(await bytes(4)).join();
  out.convert = new Float32Array(await bytes(4)).join();
  const large = new Uint8Array(100001);
  large.set(await bytes(100000), 1);
  out.large = large.every((value, i) => value === (i === 0 ? 0 : (i - 1) & 255));
  out.base64 = (await bytes(4)).toBase64();
  out.hex = (await bytes(4)).toHex();
  class Bytes extends Uint8Array {
    total() { return this.reduce((a, b) => a + b, 0); }
  }
  const own = new Bytes((await bytes(5)).buffer);
  out.subclass = [own.slice(1, 3).total(), own.subarray(3).total(), own.map((x) => x + 1).total()];
  const moved = new Uint8Array([1, 2, 3]);
  const clone = structuredClone(moved.buffer, { transfer: [moved.buffer] });
  out.transfer = [moved.length, clone.byteLength];
  const list = new Set([clone]);
  out.transferSet = structuredClone(clone, { transfer: list }).byteLength + clone.byteLength;
  const lazyPartial = new Uint8Array(1 << 20);
  lazyPartial[0] = 42;
  lazyPartial[10] = 7;
  const pClone = new Uint8Array(structuredClone(lazyPartial.buffer));
  out.lazyPartial = [pClone.byteLength, pClone[0], pClone[10], pClone[500000], pClone[1048575]];
  const lazyEnds = new Uint8Array(1 << 20);
  lazyEnds[0] = 65;
  lazyEnds[1048575] = 99;
  const eClone = new Uint8Array(structuredClone(lazyEnds.buffer));
  out.lazyEnds = [eClone.byteLength, eClone[0], eClone[500000], eClone[1048575], new TextDecoder().decode(new Uint8Array(lazyEnds.buffer, 0, 1))];
  const lazyZero = new Uint8Array(1 << 20);
  const zClone = new Uint8Array(structuredClone(lazyZero.buffer));
  out.lazyZero = [zClone.byteLength, zClone[0], zClone[1048575], new TextDecoder().decode(new Uint8Array(lazyZero.buffer, 0, 2))];
  return JSON.stringify(out);
})()`;

test("a script in Wind reads and transfers the bytes of V8", async ({ page }) => {
  await setContent(page, "<body></body>", { waitUntil: "load" });
  const report = await page.evaluate(async (source) => String(await (0, eval)(source)), SOURCE);
  expect(JSON.parse(report)).toEqual({
    set: "0,0,1,2,3,0",
    copy: "0,1,2,3",
    convert: "0,1,2,3",
    large: true,
    base64: "AAECAw==",
    hex: "00010203",
    subclass: [3, 7, 15],
    transfer: [0, 3],
    transferSet: 3,
    lazyPartial: [1048576, 42, 7, 0, 0],
    lazyEnds: [1048576, 65, 0, 99, "A"],
    lazyZero: [1048576, 0, 0, "\u0000\u0000"],
  });
});
