// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Uint8Array base64 and hex from the TC39 proposal: the engine installs one source on the V8 page
// realm and on boa, so the same assertions run twice: once from an inline <script> (V8) and once
// through page.evaluate (boa).
// https://tc39.es/proposal-arraybuffer-base64/
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

// TypeScript's lib does not know the TC39 setFromBase64 method.
type Base64Receiver = Uint8Array & {
  setFromBase64(input: string): { read: number; written: number };
};

// Plain ES2015 so boa parses it unchanged: no optional chaining, no class, no spread.
const PROBE = `(function () {
  function bytes(view) {
    var out = [];
    for (var index = 0; index < view.length; index++) out.push(view[index]);
    return out;
  }
  function thrown(fn) {
    try {
      fn();
      return null;
    } catch (error) {
      return error && error.name ? error.name : String(error);
    }
  }
  var sample = new Uint8Array([0, 1, 2, 255]);
  var decoded = Uint8Array.fromBase64("AAEC/w==");
  var view = new Uint8Array([9, 9, 0, 1, 2, 255, 9, 9]).subarray(2, 6);
  var receiver = new Uint8Array(4);
  var written = receiver.setFromBase64("AAEC/w==");
  var buffer = new ArrayBuffer(4);
  new Uint8Array(buffer).set([1, 2, 3, 4]);
  return {
    encoded: sample.toBase64(),
    decodedBytes: bytes(decoded),
    decodedIsUint8Array: decoded instanceof Uint8Array,
    encodedUrl: sample.toBase64({ alphabet: "base64url", omitPadding: true }),
    decodedUrlBytes: bytes(Uint8Array.fromBase64("AAEC_w", { alphabet: "base64url" })),
    hex: sample.toHex(),
    hexRoundTrip: bytes(Uint8Array.fromHex("000102ff")),
    invalidBase64: thrown(function () { Uint8Array.fromBase64("!!!!"); }),
    nonAsciiFour: thrown(function () { Uint8Array.fromBase64("AAA\u20ac"); }),
    nonAsciiPadded: thrown(function () { Uint8Array.fromBase64("\u20acA=="); }),
    nonAsciiSet: thrown(function () { new Uint8Array(4).setFromBase64("AAA\u20ac"); }),
    oddHex: thrown(function () { Uint8Array.fromHex("abc"); }),
    setResult: { read: written.read, written: written.written, bytes: bytes(receiver) },
    subarray: view.toBase64(),
    fromBytes: bytes(Uint8Array.from([1, 2, 3])),
    bufferView: bytes(new Uint8Array(buffer, 1, 2)),
  };
})()`;

const EXPECTED = {
  encoded: "AAEC/w==",
  decodedBytes: [0, 1, 2, 255],
  decodedIsUint8Array: true,
  encodedUrl: "AAEC_w",
  decodedUrlBytes: [0, 1, 2, 255],
  hex: "000102ff",
  hexRoundTrip: [0, 1, 2, 255],
  invalidBase64: "SyntaxError",
  nonAsciiFour: "SyntaxError",
  nonAsciiPadded: "SyntaxError",
  nonAsciiSet: "SyntaxError",
  oddHex: "SyntaxError",
  setResult: { read: 8, written: 4, bytes: [0, 1, 2, 255] },
  subarray: "AAEC/w==",
  fromBytes: [1, 2, 3],
  bufferView: [2, 3],
};

test("the codecs are available to inline scripts (V8)", async ({ page, cdpSession }) => {
  const html = `<!doctype html><script>globalThis.__uint8Report = JSON.stringify(${PROBE});</script>`;
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__uint8Report")).toEqual(EXPECTED);
}, 120_000);

test("the codecs are installed for page.evaluate (boa)", async ({ page }) => {
  await setContent(page, "<!doctype html><title>uint8</title>");
  expect(await page.evaluate(PROBE)).toEqual(EXPECTED);
}, 120_000);

test("setFromBase64 stops at an exact receiver fit (boa)", async ({ page }) => {
  await setContent(page, "<!doctype html><title>uint8 exact</title>");
  const result = await page.evaluate(() => {
    const exact = new Uint8Array(3) as Base64Receiver;
    const written = exact.setFromBase64("QUJD  ");
    let tail: string | null = null;
    const tailReceiver = new Uint8Array(3) as Base64Receiver;
    try {
      tailReceiver.setFromBase64("QUJD!");
    } catch (error) {
      tail = (error as Error).name;
    }
    return { read: written.read, written: written.written, bytes: [...exact], tail };
  });
  expect(result).toEqual({ read: 4, written: 3, bytes: [65, 66, 67], tail: null });
}, 120_000);
