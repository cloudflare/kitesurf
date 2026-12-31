// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Shared by deep-source.e2e.test.ts and //tests/test262:nesting so the Wasm gate
// and the page e2e suite always check the exact same shapes and required depths.

export const NESTED_CALLS = 50;

export interface DeepSourceShape {
  name: string;
  workingDepth: number;
  expected: string;
  source: (depth: number) => string;
  inline: (depth: number) => string;
}

export const SHAPES: readonly DeepSourceShape[] = [
  {
    name: "parens",
    workingDepth: 509,
    expected: "1",
    source: (d: number): string => `${"(".repeat(d)}1${")".repeat(d)}`,
    inline: (d: number): string => `window.__result = String((${"(".repeat(d)}1${")".repeat(d)}));`,
  },
  {
    name: "arrays",
    workingDepth: 252,
    expected: "1",
    source: (d: number): string => `${"[".repeat(d)}1${"]".repeat(d)}.length`,
    inline: (d: number): string =>
      `window.__result = String((${"[".repeat(d)}1${"]".repeat(d)}.length));`,
  },
  {
    name: "objects",
    workingDepth: 251,
    expected: "true",
    source: (d: number): string => `${"({a:".repeat(d)}1${"})".repeat(d)}.a.a !== undefined`,
    inline: (d: number): string =>
      `window.__result = String((${"({a:".repeat(d)}1${"})".repeat(d)}.a.a !== undefined));`,
  },
  {
    name: "blocks",
    workingDepth: 659,
    expected: "1",
    source: (d: number): string => `${"{".repeat(d)}1${"}".repeat(d)}`,
    inline: (d: number): string => `${"{".repeat(d)}window.__result = "1";${"}".repeat(d)}`,
  },
  {
    name: "functions",
    workingDepth: 158,
    expected: "1",
    source: (d: number): string => `${"(function(){return ".repeat(d)}1${"})()".repeat(d)}`,
    inline: (d: number): string =>
      `window.__result = String((${"(function(){return ".repeat(d)}1${"})()".repeat(d)}));`,
  },
  {
    name: "arrows",
    workingDepth: 221,
    expected: "1",
    source: (d: number): string => `${"(()=>".repeat(d)}1${")()".repeat(d)}`,
    inline: (d: number): string =>
      `window.__result = String((${"(()=>".repeat(d)}1${")()".repeat(d)}));`,
  },
  {
    name: "classes",
    workingDepth: 250,
    expected: "function",
    source: (d: number): string =>
      `typeof (${"(class extends ".repeat(d)}Object${" {})".repeat(d)})`,
    inline: (d: number): string =>
      `window.__result = String((typeof (` +
      `${"(class extends ".repeat(d)}Object${" {})".repeat(d)})));`,
  },
  {
    name: "unary",
    workingDepth: 1_024,
    expected: "true",
    source: (d: number): string => `${"!".repeat(d)}1`,
    inline: (d: number): string => `window.__result = String((${"!".repeat(d)}1));`,
  },
  {
    name: "new",
    workingDepth: 253,
    expected: "function",
    source: (d: number): string => `typeof (${"new ".repeat(d)}C())`,
    inline: (d: number): string => `window.__result = String((typeof (${"new ".repeat(d)}C())));`,
  },
  {
    name: "templates",
    workingDepth: 107,
    expected: "1",
    source: (d: number): string => `${"`${".repeat(d)}1${"}`".repeat(d)}`,
    inline: (d: number): string =>
      `window.__result = String((${"`${".repeat(d)}1${"}`".repeat(d)}));`,
  },
  {
    name: "ifs",
    workingDepth: 406,
    expected: "1",
    source: (d: number): string => `${"if (1) {".repeat(d)}1;${"}".repeat(d)}`,
    inline: (d: number): string => `${"if (1) {".repeat(d)}window.__result = "1";${"}".repeat(d)}`,
  },
  {
    name: "loops",
    workingDepth: 356,
    expected: "1",
    source: (d: number): string => `${"for (;;) {".repeat(d)}1;${"break;}".repeat(d)}`,
    inline: (d: number): string =>
      `${"for (;;) {".repeat(d)}window.__result = "1";${"break;}".repeat(d)}`,
  },
  {
    name: "destr",
    workingDepth: 9,
    expected: "7",
    source: (d: number): string =>
      `function g(${"[".repeat(d)}x${"]".repeat(d)}) { return x; } ` +
      `g(${"[".repeat(d)}7${"]".repeat(d)})`,
    inline: (d: number): string =>
      `function g(${"[".repeat(d)}x${"]".repeat(d)}) { return x; } ` +
      `window.__result = String(g(${"[".repeat(d)}7${"]".repeat(d)}));`,
  },
  {
    name: "calls",
    workingDepth: 126,
    expected: "1",
    source: (d: number): string => `${"f(".repeat(d)}1${")".repeat(d)}`,
    inline: (d: number): string =>
      `window.__result = String((${"f(".repeat(d)}1${")".repeat(d)}));`,
  },
];
