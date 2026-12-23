// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Copies the lexical declarations of an inserted classic script to window.

import { extractTopLevelDecls } from "@kitesurf/script-gate";

const BLOCKED_GLOBAL_NAMES = new Set(["window", "globalThis", "self"]);

// An inserted script runs in Wind and a parser script in V8, so neither sees the `let`, `const` and
// class declarations of the other. Wind itself puts each `var` and function on window.
export function globalizeForBoa(source: string): string {
  const scan = extractTopLevelDecls(source);
  const skipped = new Set([...scan.varNames, ...BLOCKED_GLOBAL_NAMES]);
  const copies = scan.names
    .filter((name) => !skipped.has(name))
    .map(
      (name) =>
        `try { if (typeof ${name} !== "undefined") window.${name} = ${name}; } catch (e) {}`,
    );
  return copies.length === 0 ? source : `${source}\n${copies.join("\n")}\n`;
}
