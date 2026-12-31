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

const PREPARSE_CRASH_DEPTHS = [1_024, 2_048, 5_000, 20_000];
const PREPARSE_EVAL_PAD = `/* ${"x".repeat(8_200)} */\n`;

function checkPreparseCrashCase(shape, depth, calls) {
  const source = `${PREPARSE_EVAL_PAD}function __pp() { ${shape.source(depth)}; } __pp();`;
  try {
    const error = session.eval(
      `deep(${calls}, ${JSON.stringify(source)});`,
      `${shape.name}-preparse-${depth}.js`,
    );
    if (error !== undefined && !/^(?:SyntaxError|RangeError):/.test(error)) {
      return { ok: false, trapped: false, detail: error.split("\n")[0] };
    }
    return { ok: true, trapped: false, detail: "" };
  } catch (error) {
    return { ok: false, trapped: true, detail: String(error) };
  }
}

// Checks every deep shape wrapped in a preparsed function at 0 and 50 calls so
// neither preparsing nor first-call lazy compilation can trap Wasm.
function runPreparseCrashRound() {
  for (const shape of SHAPES) {
    if (trapped) break;
    let shapeFailed = false;
    for (const depth of PREPARSE_CRASH_DEPTHS) {
      for (const calls of callDepths) {
        const result = checkPreparseCrashCase(shape, depth, calls);
        if (result.ok) continue;
        console.error(
          `FAIL preparse ${shape.name} (depth=${depth}, calls=${calls}): ${result.detail}`,
        );
        shapeFailed = true;
        if (result.trapped) {
          trapped = true;
          break;
        }
      }
      if (trapped) break;
    }
    if (shapeFailed) failedShapes.push(`preparse:${shape.name}`);
  }
}

runPreparseCrashRound();

function siblingParens(depth) {
  return `${"(".repeat(depth)}1${")".repeat(depth)}`;
}

function siblingArrows(depth) {
  return `${"(()=>".repeat(depth)}1${")()".repeat(depth)}`;
}

function siblingFunctions(depth) {
  return `${"(function(){return ".repeat(depth)}1${"})()".repeat(depth)}`;
}

function siblingBlocks(depth) {
  return `${"{".repeat(depth)}1;${"}".repeat(depth)}`;
}

function parseSiblingHeavyForms() {
  const depth = 8_000;
  const arrows = siblingArrows(depth);
  const functions = siblingFunctions(depth);
  const blocks = siblingBlocks(depth);
  return [
    ["arrows", arrows, `${arrows};`],
    ["functions", functions, `${functions};`],
    ["blocks", `function() { ${blocks} }`, blocks],
  ];
}

function compileSiblingHeavyForms() {
  const forms = [];
  for (const depth of [300, 8_000]) {
    const arrows = siblingArrows(depth);
    forms.push([`arrows-${depth}`, arrows, `${arrows};`]);
    const functions = siblingFunctions(depth);
    forms.push([`functions-${depth}`, functions, `${functions};`]);
  }
  for (const depth of [1_200, 8_000]) {
    const blocks = siblingBlocks(depth);
    forms.push([`blocks-${depth}`, `(function() { ${blocks} })()`, blocks]);
  }
  return forms;
}

function parseBareContainers(light, heavyExpr, heavyStmt) {
  return [
    ["array", `[${light}, ${heavyExpr}];`],
    ["call", `f(${light}, ${heavyExpr});`],
    ["fn-stmts", `function __pp() { ${light}; ${heavyStmt} } __pp();`],
    ["iife", `(function() { function a() { return ${light}; } function b() { ${heavyStmt} } })();`],
  ];
}

function parsePreparsedContainers(light, heavyExpr, heavyStmt) {
  return [
    ["array", `function __pp() { return [${light}, ${heavyExpr}]; } __pp();`],
    ["call", `function __pp() { return f(${light}, ${heavyExpr}); } __pp();`],
    ["fn-stmts", `function __pp() { ${light}; ${heavyStmt} } __pp();`],
    ["iife", `(function() { function a() { return ${light}; } function b() { ${heavyStmt} } })();`],
  ];
}

function compileSiblingContainers(light, heavyExpr, heavyStmt) {
  return [
    ["array", `[${light}, ${heavyExpr}];`],
    ["call", `f(${light}, ${heavyExpr});`],
    ["wrap", `function __pp() { ${light}; ${heavyStmt} } __pp();`],
    [
      "iife-calls",
      `(function() { (function a() { return ${light}; })(); ` +
        `(function b() { ${heavyStmt} })(); })();`,
    ],
    [
      "iife-decls",
      `(function() { function a() { return ${light}; } ` +
        `function b() { ${heavyStmt} } return [a(), b()]; })();`,
    ],
  ];
}

function checkSiblingCase(source, calls, label) {
  try {
    const error = session.eval(`deep(${calls}, ${JSON.stringify(source)});`, `${label}.js`);
    if (error !== undefined && !/^(?:SyntaxError|RangeError):/.test(error)) {
      return { ok: false, trapped: false, detail: error.split("\n")[0] };
    }
    return { ok: true, trapped: false, detail: "" };
  } catch (error) {
    return { ok: false, trapped: true, detail: String(error) };
  }
}

function runSiblingGroup(cases) {
  let failed = false;
  for (const [label, source, padded] of cases) {
    for (const calls of callDepths) {
      const text = padded ? `${PREPARSE_EVAL_PAD}${source}` : source;
      const result = checkSiblingCase(text, calls, `sibling-${label}-${calls}`);
      if (result.ok) continue;
      console.error(`FAIL sibling ${label} (calls=${calls}): ${result.detail}`);
      failed = true;
      if (result.trapped) {
        trapped = true;
        failedShapes.push(`sibling:${label}`);
        return true;
      }
    }
  }
  if (failed) failedShapes.push(`sibling:${cases[0][0].split("/")[0]}`);
  return false;
}

// Checks light-then-heavy sibling pairs inside one parse or compile stage so stale
// cached depth cannot skip probes for the heavy sibling.
function runSiblingCrashRound() {
  const parseLightBare = siblingParens(500);
  const parseLightPreparsed = siblingParens(1_000);
  for (const [heavyName, heavyExpr, heavyStmt] of parseSiblingHeavyForms()) {
    const bare = parseBareContainers(parseLightBare, heavyExpr, heavyStmt);
    const prep = parsePreparsedContainers(parseLightPreparsed, heavyExpr, heavyStmt);
    const cases = [
      ...bare.map(([label, source]) => [`parse-bare/${heavyName}/${label}`, source, false]),
      ...prep.map(([label, source]) => [`parse-prep/${heavyName}/${label}`, source, true]),
    ];
    if (runSiblingGroup(cases)) return;
  }
  const compileLights = [
    ["unary", `${"!".repeat(1_024)}1`],
    ["arrays", `${"[".repeat(250)}1${"]".repeat(250)}`],
  ];
  for (const [lightName, light] of compileLights) {
    for (const [heavyName, heavyExpr, heavyStmt] of compileSiblingHeavyForms()) {
      const sources = compileSiblingContainers(light, heavyExpr, heavyStmt);
      const cases = sources.flatMap(([label, source]) => [
        [`compile-bare/${lightName}/${heavyName}/${label}`, source, false],
        [`compile-prep/${lightName}/${heavyName}/${label}`, source, true],
      ]);
      if (runSiblingGroup(cases)) return;
    }
  }
}

runSiblingCrashRound();

if (failedShapes.length > 0) {
  console.error(`Failed shapes (${failedShapes.length}): ${failedShapes.join(", ")}`);
  process.exit(1);
}

console.log(
  `PASS: all ${SHAPES.length} nesting shapes succeeded in eval and preparse modes ` +
    `at 0 and ${NESTED_CALLS} nested calls`,
);
