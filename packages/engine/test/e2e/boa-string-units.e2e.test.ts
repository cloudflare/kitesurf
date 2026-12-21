// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Strings cross between V8 and boa as UTF-16 or Latin-1 code units, so lone surrogates and
// Latin-1 text arrive unchanged in both directions, short or long.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

function units(text: string): string {
  const out: number[] = [];
  for (let index = 0; index < text.length; index++) out.push(text.charCodeAt(index));
  return out.join(",");
}

const SAMPLES = [
  "a\uD800b",
  "\uDC00",
  "caf\u00e9",
  "\u00e9".repeat(40),
  "\u4e00".repeat(80),
  "z".repeat(40) + "\uD800A\uDC00",
  "\u4e00\u00ff",
];

test("strings keep their code units across the boa bridge", async ({ page }) => {
  const samples = JSON.stringify(SAMPLES);
  await setContent(
    page,
    `<!doctype html><script>
      window.fromV8 = ${samples};
      window.medLatin1 = "\\u00e9a".repeat(1500);
      window.medLateSurrogate = "\\u00e9".repeat(5000) + "\\uD800\\u00ff";
      window.medLongLatin1 = "\\u00e9".repeat(25000);
      window.longFromV8 = "x".repeat(70000) + "\\uD800\\u00e9";
      window.unitsInV8 = (s) => {
        const out = [];
        for (let i = 0; i < s.length; i++) out.push(s.charCodeAt(i));
        return out.join(",");
      };
    </script>`,
  );

  // CDP evaluation runs on boa: fromV8 crosses into boa, and boa's literals cross out to V8.
  const result = (await page.evaluate(`
    (() => {
      const units = (s) => {
        const out = [];
        for (let i = 0; i < s.length; i++) out.push(s.charCodeAt(i));
        return out.join(",");
      };
      const boaSamples = ${samples};
      const med1 = window.medLatin1;
      const med2 = window.medLateSurrogate;
      const med3 = window.medLongLatin1;
      const long = window.longFromV8;
      return {
        intoBoa: window.fromV8.map(units),
        medCheck: [
          med1.length,
          med1.charCodeAt(0),
          med1.charCodeAt(2999),
          med2.length,
          med2.charCodeAt(4999),
          med2.charCodeAt(5000),
          med2.charCodeAt(5001),
          med3.length,
          med3.charCodeAt(0),
          med3.charCodeAt(24999),
        ],
        longIntoBoa: [long.length, long.charCodeAt(70000), long.charCodeAt(70001)],
        outOfBoa: boaSamples.map((s) => window.unitsInV8(s)),
      };
    })()
  `)) as { intoBoa: string[]; medCheck: number[]; longIntoBoa: number[]; outOfBoa: string[] };

  const expected = SAMPLES.map(units);
  expect(result.intoBoa).toEqual(expected);
  expect(result.medCheck).toEqual([3000, 0xe9, 0x61, 5002, 0xe9, 0xd800, 0xff, 25000, 0xe9, 0xe9]);
  expect(result.longIntoBoa).toEqual([70002, 0xd800, 0xe9]);
  expect(result.outOfBoa).toEqual(expected);
});

test("ownKeys does not prefix-match UTF-16 keys against length or prototype", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.ownKeysInV8 = (fn) => Reflect.ownKeys(fn);
    </script>`,
  );

  const keys = (await page.evaluate(`
    (() => {
      const fn = () => {};
      fn["length\\u4E00"] = 1;
      fn["prototype\\u4E00"] = 2;
      return window.ownKeysInV8(fn);
    })()
  `)) as string[];

  expect(keys).toContain("length\u4E00");
  expect(keys).toContain("prototype\u4E00");
  expect(keys).toContain("length");
  expect(keys).toContain("prototype");
});

test("wasm and boa strings ignore page overrides of String.fromCharCode and TextDecoder.prototype.decode", async ({
  page,
}) => {
  const longAscii = "0123456789abcdefghijklmnopqrstuvwxyz";
  const nonAscii = "caf\u00e9-\u4e00-\u00ff";
  const longNonAscii = "\u00e9".repeat(40);
  const longUtf16 = "\u4e00".repeat(40);
  await setContent(
    page,
    `<!doctype html><div id="s40" data-short="hello-world!" data-full="0123456789abcdefghijklmn" data-long="${longAscii}" data-utf8="${nonAscii}"></div><script>
      window.hijackCalls = 0;
      const origFromCharCode = String.fromCharCode;
      const origDecode = TextDecoder.prototype.decode;
      const origSubarray = Uint8Array.prototype.subarray;
      String.fromCharCode = function (...args) {
        window.hijackCalls++;
        return "FORGED";
      };
      TextDecoder.prototype.decode = function (...args) {
        window.hijackCalls++;
        return "FORGED";
      };
      Uint8Array.prototype.subarray = function (...args) {
        window.hijackCalls++;
        return new Uint8Array(0);
      };
      const el = document.getElementById("s40");
      window.domResults = [
        el.id,
        el.getAttribute("data-short"),
        el.getAttribute("data-full"),
        el.getAttribute("data-long"),
        el.getAttribute("data-utf8"),
      ];
      // Restore subarray before page.evaluate passes the long eval script into wasm via encodeInto.
      Uint8Array.prototype.subarray = origSubarray;
      window.captureFromBoa = (s) => s;
      window.restoreOverrides = () => {
        String.fromCharCode = origFromCharCode;
        TextDecoder.prototype.decode = origDecode;
      };
    </script>`,
  );

  const result = (await page.evaluate(`
    (() => {
      const fromBoa = [
        window.captureFromBoa("s40"),
        window.captureFromBoa("hello-world!"),
        window.captureFromBoa("0123456789abcdefghijklmn"),
        window.captureFromBoa(${JSON.stringify(longAscii)}),
        window.captureFromBoa(${JSON.stringify(nonAscii)}),
        window.captureFromBoa(${JSON.stringify(longNonAscii)}),
        window.captureFromBoa(${JSON.stringify(longUtf16)}),
      ];
      const calls = window.hijackCalls;
      window.restoreOverrides();
      return { dom: window.domResults, fromBoa, calls };
    })()
  `)) as { dom: string[]; fromBoa: string[]; calls: number };

  expect(result.dom).toEqual([
    "s40",
    "hello-world!",
    "0123456789abcdefghijklmn",
    longAscii,
    nonAscii,
  ]);
  expect(result.fromBoa).toEqual([
    "s40",
    "hello-world!",
    "0123456789abcdefghijklmn",
    longAscii,
    nonAscii,
    longNonAscii,
    longUtf16,
  ]);
  expect(result.calls).toBe(0);
});
