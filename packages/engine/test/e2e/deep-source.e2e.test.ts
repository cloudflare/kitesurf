// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Deep source must either compile or throw a SyntaxError/RangeError without killing the page.
import type { Browser } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const DEEP_DEPTHS = [5_000, 20_000] as const;
const NESTED_CALLS = 50;
const FOR_EACH_RECURSION = 450;
const DIRECT_EVAL_RECURSION = 250;
const UNSET = "<unset>";
const INLINE_ERRORS = [UNSET, "undefined", "SyntaxError", "RangeError"];

interface Shape {
  name: string;
  workingDepth: number;
  expected: string;
  source: (depth: number) => string;
  inline: (depth: number) => string;
}

const SHAPES: Shape[] = [
  {
    name: "parens",
    workingDepth: 509,
    expected: "1",
    source: (d) => `${"(".repeat(d)}1${")".repeat(d)}`,
    inline: (d) =>
      `window.__result = String((${"(".repeat(d)}1${")".repeat(d)}));`,
  },
  {
    name: "arrays",
    workingDepth: 252,
    expected: "1",
    source: (d) => `${"[".repeat(d)}1${"]".repeat(d)}.length`,
    inline: (d) =>
      `window.__result = String((${"[".repeat(d)}1${"]".repeat(d)}.length));`,
  },
  {
    name: "objects",
    workingDepth: 251,
    expected: "true",
    source: (d) => `${"({a:".repeat(d)}1${"})".repeat(d)}.a.a !== undefined`,
    inline: (d) =>
      `window.__result = String((${"({a:".repeat(d)}1${"})".repeat(d)}.a.a !== undefined));`,
  },
  {
    name: "blocks",
    workingDepth: 659,
    expected: "1",
    source: (d) => `${"{".repeat(d)}1${"}".repeat(d)}`,
    inline: (d) => `${"{".repeat(d)}window.__result = "1";${"}".repeat(d)}`,
  },
  {
    name: "functions",
    workingDepth: 158,
    expected: "1",
    source: (d) => `${"(function(){return ".repeat(d)}1${"})()".repeat(d)}`,
    inline: (d) =>
      `window.__result = String((${"(function(){return ".repeat(d)}1${"})()".repeat(d)}));`,
  },
  {
    name: "arrows",
    workingDepth: 221,
    expected: "1",
    source: (d) => `${"(()=>".repeat(d)}1${")()".repeat(d)}`,
    inline: (d) =>
      `window.__result = String((${"(()=>".repeat(d)}1${")()".repeat(d)}));`,
  },
  {
    name: "classes",
    workingDepth: 250,
    expected: "function",
    source: (d) =>
      `typeof (${"(class extends ".repeat(d)}Object${" {})".repeat(d)})`,
    inline: (d) =>
      `window.__result = String((typeof (` +
      `${"(class extends ".repeat(d)}Object${" {})".repeat(d)})));`,
  },
  {
    name: "unary",
    workingDepth: 1_024,
    expected: "true",
    source: (d) => `${"!".repeat(d)}1`,
    inline: (d) => `window.__result = String((${"!".repeat(d)}1));`,
  },
  {
    name: "new",
    workingDepth: 253,
    expected: "function",
    source: (d) => `typeof (${"new ".repeat(d)}C())`,
    inline: (d) => `window.__result = String((typeof (${"new ".repeat(d)}C())));`,
  },
  {
    name: "templates",
    workingDepth: 107,
    expected: "1",
    source: (d) => `${"`${".repeat(d)}1${"}`".repeat(d)}`,
    inline: (d) =>
      `window.__result = String((${"`${".repeat(d)}1${"}`".repeat(d)}));`,
  },
  {
    name: "ifs",
    workingDepth: 406,
    expected: "1",
    source: (d) => `${"if (1) {".repeat(d)}1;${"}".repeat(d)}`,
    inline: (d) =>
      `${"if (1) {".repeat(d)}window.__result = "1";${"}".repeat(d)}`,
  },
  {
    name: "loops",
    workingDepth: 356,
    expected: "1",
    source: (d) => `${"for (;;) {".repeat(d)}1;${"break;}".repeat(d)}`,
    inline: (d) =>
      `${"for (;;) {".repeat(d)}window.__result = "1";${"break;}".repeat(d)}`,
  },
  {
    name: "destr",
    workingDepth: 9,
    expected: "7",
    source: (d) =>
      `function g(${"[".repeat(d)}x${"]".repeat(d)}) { return x; } ` +
      `g(${"[".repeat(d)}7${"]".repeat(d)})`,
    inline: (d) =>
      `function g(${"[".repeat(d)}x${"]".repeat(d)}) { return x; } ` +
      `window.__result = String(g(${"[".repeat(d)}7${"]".repeat(d)}));`,
  },
  {
    name: "calls",
    workingDepth: 126,
    expected: "1",
    source: (d) => `${"f(".repeat(d)}1${")".repeat(d)}`,
    inline: (d) =>
      `window.__result = String((${"f(".repeat(d)}1${")".repeat(d)}));`,
  },
];

const SETUP_SCRIPT = `
  function C() { return C; }
  function f(x) { return x; }
  window.__result = ${JSON.stringify(UNSET)};
`;

const EVAL_HARNESS = `<!doctype html><script>
  ${SETUP_SCRIPT}
  window.run = (source) => {
    try {
      return String(window.eval(source));
    } catch (error) {
      return error.name;
    }
  };
  window.runNested = (source, depth) => {
    const step = (left) => {
      if (left !== 0) return step(left - 1);
      return window.run(source);
    };
    return step(depth);
  };
  window.runForEach = function (source, depth) {
    window.__recSource = source;
    window.__recReached = false;
    var program =
      "(function(){ var depth = " + depth +
      "; var outcome = " + JSON.stringify(${JSON.stringify(UNSET)}) +
      "; function step() {" +
      " if (depth === 0) {" +
      " window.__recReached = true;" +
      " try { outcome = String(eval(window.__recSource)); }" +
      " catch (error) { outcome = error.name; } return; }" +
      " depth = depth - 1;" +
      " [1].forEach(function () { step(); });" +
      " } step(); return outcome; })()";
    try {
      return String(window.eval(program));
    } catch (error) {
      return error.name;
    }
  };
  window.runDirectEval = function (source, depth) {
    window.__recSource = source;
    window.__recReached = false;
    var program =
      "(function(){ var depth = " + depth +
      "; var outcome = " + JSON.stringify(${JSON.stringify(UNSET)}) +
      "; function step() {" +
      " if (depth === 0) {" +
      " window.__recReached = true;" +
      " try { outcome = String(eval(window.__recSource)); }" +
      " catch (error) { outcome = error.name; } return outcome; }" +
      " depth = depth - 1; return eval(\\"step()\\");" +
      " } try { step(); } catch (error) { return error.name; }" +
      " return outcome; })()";
    try {
      return String(window.eval(program));
    } catch (error) {
      return error.name;
    }
  };
</script>`;

const INLINE_SETUP = `<!doctype html><script>${SETUP_SCRIPT}</script>`;

async function checkPageAlive(page: Awaited<ReturnType<Browser["newPage"]>>) {
  expect(await page.evaluate("[1, 2].map((x) => x * 2).join()")).toBe("2,4");
}

async function runEval(
  browser: Browser,
  source: string,
  nested: boolean,
): Promise<string> {
  const page = await browser.newPage();
  try {
    await setContent(page, EVAL_HARNESS);
    const call = nested
      ? `window.runNested(${JSON.stringify(source)}, ${NESTED_CALLS})`
      : `window.run(${JSON.stringify(source)})`;
    const result = String(await page.evaluate(call));
    await checkPageAlive(page);
    return result;
  } finally {
    await page.close();
  }
}

async function runEvalIn(
  browser: Browser,
  kind: "forEach" | "directEval",
  depth: number,
  source: string,
): Promise<string> {
  const page = await browser.newPage();
  try {
    await setContent(page, EVAL_HARNESS);
    const fn = kind === "forEach" ? "runForEach" : "runDirectEval";
    const result = String(
      await page.evaluate(
        `window.${fn}(${JSON.stringify(source)}, ${depth})`,
      ),
    );
    expect(await page.evaluate("window.__recReached"), `${kind} reached base`).toBe(
      true,
    );
    await checkPageAlive(page);
    return result;
  } finally {
    await page.close();
  }
}

async function runInline(
  browser: Browser,
  source: string,
  nested: boolean,
): Promise<string> {
  const page = await browser.newPage();
  try {
    const target = nested
      ? `<script>function __deep() { ${source} }` +
        `function __rec(n) { return n === 0 ? __deep() : __rec(n - 1); }` +
        `__rec(${NESTED_CALLS});</script>`
      : `<script>${source}</script>`;
    await setContent(page, `${INLINE_SETUP}${target}`);
    const result = String(await page.evaluate("window.__result"));
    await checkPageAlive(page);
    return result;
  } finally {
    await page.close();
  }
}

for (const shape of SHAPES) {
  test(
    `deep source ${shape.name} compiles or throws and the page survives`,
    async ({ browser }) => {
      const cases: Array<[label: string, depth: number]> = [
        ["working", shape.workingDepth],
        ...DEEP_DEPTHS.map((depth) => [`${depth}`, depth] as [string, number]),
      ];
      for (const [label, depth] of cases) {
        const inlineSource = shape.inline(depth);
        const evalSource = shape.source(depth);
        for (const nested of [false, true]) {
          for (const mode of ["eval", "inline"] as const) {
            const result =
              mode === "eval"
                ? await runEval(browser, evalSource, nested)
                : await runInline(browser, inlineSource, nested);
            const context = `${shape.name} ${label} ${mode} nested=${nested}`;
            if (label === "working") {
              expect(result, context).toBe(shape.expected);
            } else if (mode === "eval") {
              expect(result, context).toMatch(
                new RegExp(
                  `^(SyntaxError|RangeError|${escapeRegExp(shape.expected)})$`,
                ),
              );
            } else {
              expect([shape.expected, ...INLINE_ERRORS], context).toContain(
                result,
              );
            }
          }
        }
      }
    },
    300_000,
  );
}

const RECURSION_SHAPES = ["blocks", "ifs", "calls", "functions"] as const;

for (const name of RECURSION_SHAPES) {
  const shape = SHAPES.find((candidate) => candidate.name === name);
  if (!shape) throw new Error(`missing shape ${name}`);

  test(
    `deep source ${name} at its limit inside JS recursion stays safe`,
    async ({ browser }) => {
      const limitSource = shape.source(shape.workingDepth);
      const deepSource = shape.source(20_000);
      const allowed = new RegExp(
        `^(SyntaxError|RangeError|${escapeRegExp(shape.expected)})$`,
      );

      const topLevel = await runEval(browser, limitSource, false);
      expect(topLevel, `${name} top-level limit`).toBe(shape.expected);

      for (const [label, source] of [
        ["limit", limitSource],
        ["deep", deepSource],
      ] as const) {
        for (const [kind, depth] of [
          ["forEach", FOR_EACH_RECURSION],
          ["directEval", DIRECT_EVAL_RECURSION],
        ] as const) {
          const result = await runEvalIn(browser, kind, depth, source);
          expect(result, `${name} ${label} ${kind}=${depth}`).toMatch(allowed);
        }
      }
    },
    300_000,
  );
}

function escapeRegExp(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}
