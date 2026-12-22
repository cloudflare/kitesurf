// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { createContext, runInContext } from "node:vm";
import ts from "typescript";

const source = readFileSync(
  new URL("../packages/page-script/src/document-url.ts", import.meta.url),
  "utf8",
);
const code = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
}).outputText;
const documentUrl = {};
runInContext(code, createContext({ exports: documentUrl }));

const URL_WITH_FRAGMENT = "https://example.test/app#b";

function engineCalls(kind) {
  const calls = [];
  const dom = {
    setUrl: (url) => calls.push(["setUrl", url]) > 0,
    setHistoryUrl: (url) => calls.push(["setHistoryUrl", url]) > 0,
  };
  const restyles = documentUrl.applyDocumentUrl(dom, URL_WITH_FRAGMENT, kind);
  return { calls, restyles };
}

for (const kind of ["hash", "hashReplace", "traverse"]) {
  test(`${kind} navigates the engine's document to the fragment`, () => {
    assert.deepEqual(engineCalls(kind), {
      calls: [["setUrl", URL_WITH_FRAGMENT]],
      restyles: true,
    });
  });
}

for (const kind of ["pushState", "replaceState"]) {
  test(`${kind} moves only the URL that relative URLs resolve against`, () => {
    assert.deepEqual(engineCalls(kind), {
      calls: [["setHistoryUrl", URL_WITH_FRAGMENT]],
      restyles: false,
    });
  });
}
