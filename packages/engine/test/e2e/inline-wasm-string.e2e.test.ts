// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// The wasm spec-test layout: the harness that calls WebAssembly is one script, and the modules are
// hex-escaped string literals in another script that never names WebAssembly.
const HARNESS = String.raw`<script>
function binary(s) {
  const u8 = new Uint8Array(s.length);
  for (let i = 0; i < s.length; i++) u8[i] = s.charCodeAt(i);
  return u8.buffer;
}
window.compiled = [];
function module(s) {
  const p = WebAssembly.compile(binary(s));
  window.compiled.push(p);
  return p;
}
</script>`;

// `answer() -> 42`, with its export name written as plain characters in the literal.
const ANSWER = String.raw`"\x00\x61\x73\x6d\x01\x00\x00\x00\x01\x05\x01\x60\x00\x01\x7f\x03\x02\x01\x00\x07\x0a\x01\x06answer\x00\x00\x0a\x06\x01\x04\x00\x41\x2a\x0b"`;
// `answer() -> 7`, spelled with `\0` and plain characters for the magic.
const SEVEN = String.raw`"\0asm\x01\0\0\0\x01\x05\x01\x60\0\x01\x7f\x03\x02\x01\0\x07\x0a\x01\x06answer\0\0\x0a\x06\x01\x04\0\x41\x07\x0b"`;
// A type section that declares 127 types and holds none.
const INVALID = String.raw`'\x00\x61\x73\x6d\x01\x00\x00\x00\x01\x01\x7f'`;

const LITERALS = `<script>
module(${ANSWER});
module(${INVALID});
module(${ANSWER});
module(${SEVEN});
</script>`;

test("wasm string literals in a script without WebAssembly are baked", async ({ page }) => {
  await setContent(page, `<!doctype html>${HARNESS}${LITERALS}`);
  const out = await page.evaluate(async () => {
    const compiled = (window as any).compiled as Promise<WebAssembly.Module>[];
    const settled = await Promise.allSettled(compiled);
    return Promise.all(
      settled.map(async (r) => {
        if (r.status === "rejected") {
          return { error: r.reason?.constructor?.name ?? String(r.reason) };
        }
        const { exports } = await WebAssembly.instantiate(r.value, {});
        return { answer: (exports.answer as () => number)() };
      }),
    );
  });
  expect(out).toEqual([{ answer: 42 }, { error: "CompileError" }, { answer: 42 }, { answer: 7 }]);
});
