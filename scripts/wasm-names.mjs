// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Function names are 15% of the engine's wasm and only label stack traces. A deploy uploads the
// wasm without them and keeps the named module, which this script reads to restore a trace:
//   node scripts/wasm-names.mjs .wasm-symbols/<file>.wasm < stack.txt

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const HEADER_BYTES = 8;
const CUSTOM_SECTION = 0;
const FUNCTION_NAMES = 1;

function reader(bytes, at = 0) {
  return {
    at,
    byte() {
      if (this.at >= bytes.length) throw new Error("wasm ends inside a section");
      return bytes[this.at++];
    },
    uint() {
      let value = 0;
      for (let scale = 1; ; scale *= 128) {
        const byte = this.byte();
        value += (byte & 127) * scale;
        if (byte < 128) return value;
      }
    },
    take(length) {
      const end = this.at + length;
      if (end > bytes.length) throw new Error("wasm ends inside a section");
      const taken = bytes.subarray(this.at, end);
      this.at = end;
      return taken;
    },
    done() {
      return this.at >= bytes.length;
    },
  };
}

const text = (input) => Buffer.from(input.take(input.uint())).toString("utf8");

/** Splits a wasm module into its bytes without the name section, and that section's content. */
export function splitNames(wasm) {
  if (!wasm.subarray(0, 4).equals(Buffer.from("\0asm"))) throw new Error("not a wasm module");
  const kept = [wasm.subarray(0, HEADER_BYTES)];
  let names = null;
  const module = reader(wasm, HEADER_BYTES);
  while (!module.done()) {
    const start = module.at;
    const id = module.byte();
    const body = reader(module.take(module.uint()));
    if (id === CUSTOM_SECTION && text(body) === "name") names = body;
    else kept.push(wasm.subarray(start, module.at));
  }
  return { stripped: Buffer.concat(kept), names };
}

/** Maps each function index to its name. */
export function functionNames(wasm) {
  const { names } = splitNames(wasm);
  const found = new Map();
  while (names && !names.done()) {
    const id = names.byte();
    const body = reader(names.take(names.uint()));
    if (id !== FUNCTION_NAMES) continue;
    for (let left = body.uint(); left > 0; left--) found.set(body.uint(), text(body));
  }
  return found;
}

/** Replaces each `wasm-function[N]` in a stack trace with that function's name. */
export function symbolize(stack, names) {
  return stack.replace(/wasm-function\[(\d+)\]/g, (frame, index) => {
    const name = names.get(Number(index));
    if (name === undefined) return frame;
    return `${name} (${frame})`;
  });
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  if (!process.argv[2]) throw new Error("usage: wasm-names.mjs <named.wasm> < stack.txt");
  const names = functionNames(readFileSync(process.argv[2]));
  process.stdout.write(symbolize(readFileSync(0, "utf8"), names));
}
