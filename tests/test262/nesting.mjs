// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Native tests have a larger stack and different frames, so only the built Wasm catches
// recursive parser or compiler frames that grew past what deep-source.e2e requires.

import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { NESTED_CALLS, SHAPES } from "../../packages/engine/test/e2e/deep-source-shapes.ts";

const [gluePath, wasmPath] = process.argv.slice(2);
if (!gluePath || !wasmPath) {
  console.error("usage: node nesting.mjs <wind_bench.js> <wind_bench_bg.wasm>");
  process.exit(2);
}

let lastOutput = null;
globalThis.benchHost = {
  print: (text) => {
    lastOutput = text;
  },
  read_text: () => "",
  read_bytes: () => new Uint8Array(),
};

const glue = await import(pathToFileURL(resolve(gluePath)).href);
glue.initSync({ module: readFileSync(resolve(wasmPath)) });

const session = new glue.Session();
const setupError = session.eval(
  "var window = {};" +
    "var C = function C() { return C; };" +
    "var f = function f(x) { return x; };" +
    "var ev = eval;" +
    "function deep(n, t) { return n ? deep(n - 1, t) : ev(t); }",
  "setup.js",
);
if (setupError !== undefined) {
  console.error(`setup failed: ${setupError}`);
  process.exit(1);
}

// Indirect eval enters parser/preparse at MIN_PREPARSE_INDIRECT_EVAL_SOURCE (8 KiB).
// Wrapping shape.inline in a function declaration puts every shape inside a deferred body.
const PREPARSE_EVAL_FILLER = " ".repeat(8_192);

function preparseSource(shape) {
  const body = shape.inline(shape.workingDepth);
  return (
    `${PREPARSE_EVAL_FILLER}window.__result = ""; ` +
    `function __pre() { ${body} } __pre(); window.__result`
  );
}

function checkCase(shape, calls, mode) {
  const isPreparse = mode === "preparse";
  const source = isPreparse ? preparseSource(shape) : shape.source(shape.workingDepth);
  const beforeLazy = isPreparse ? session.lazy_compiled() : 0;
  lastOutput = null;
  try {
    const error = session.eval(
      `__print(String(deep(${calls}, ${JSON.stringify(source)})));`,
      `${shape.name}${isPreparse ? "-preparse" : ""}.js`,
    );
    if (error !== undefined) {
      return { ok: false, trapped: false, detail: error.split("\n")[0] };
    }
    if (lastOutput !== shape.expected) {
      return {
        ok: false,
        trapped: false,
        detail: `expected ${JSON.stringify(shape.expected)}, got ${JSON.stringify(lastOutput)}`,
      };
    }
    if (isPreparse && session.lazy_compiled() <= beforeLazy) {
      return {
        ok: false,
        trapped: false,
        detail: `preparser did not defer function (lazy_compiled=${beforeLazy})`,
      };
    }
    return { ok: true, trapped: false, detail: "" };
  } catch (error) {
    return { ok: false, trapped: true, detail: String(error) };
  }
}

const failedShapes = [];
const callDepths = [0, NESTED_CALLS];
const modes = ["eval", "preparse"];
let trapped = false;

function runShape(shape) {
  let shapeFailed = false;
  for (const mode of modes) {
    for (const calls of callDepths) {
      const result = checkCase(shape, calls, mode);
      if (result.ok) continue;
      const label = `${shape.name} (${mode}, depth=${shape.workingDepth}, calls=${calls})`;
      console.error(`FAIL ${label}: ${result.detail}`);
      shapeFailed = true;
      if (result.trapped) {
        trapped = true;
        return true;
      }
    }
  }
  return shapeFailed;
}

for (const shape of SHAPES) {
  if (trapped) break;
  if (runShape(shape)) failedShapes.push(shape.name);
}

if (failedShapes.length > 0) {
  console.error(`Failed shapes (${failedShapes.length}): ${failedShapes.join(", ")}`);
  process.exit(1);
}

console.log(
  `PASS: all ${SHAPES.length} nesting shapes succeeded in eval and preparse modes ` +
    `at 0 and ${NESTED_CALLS} nested calls`,
);
