// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Copies the lexical declarations of an inserted classic script to window.

import { extractTopLevelDecls } from "@kitesurf/script-gate";

// An inserted script runs in Wind and a parser script in V8, so neither sees the `let`, `const` and
// class declarations of the other. Wind itself puts each `var` and function on window.
export function globalizeForBoa(source: string): string {
  const scan = extractTopLevelDecls(source);
  let copies = "";
  for (let nameIndex = 0; nameIndex < scan.names.length; nameIndex++) {
    const name = scan.names[nameIndex];
    if (name === undefined || isSkippedGlobalName(name, scan.varNames)) continue;
    copies += `try { if (typeof ${name} !== "undefined") window.${name} = ${name}; } catch (e) {}\n`;
  }
  return copies === "" ? source : `${source}\n${copies}`;
}

function isSkippedGlobalName(name: string, varNames: readonly string[]): boolean {
  if (name === "window" || name === "globalThis" || name === "self") return true;
  for (let index = 0; index < varNames.length; index++) {
    if (varNames[index] === name) return true;
  }
  return false;
}
