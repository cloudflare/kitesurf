// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { test } from "node:test";
import type { DiagnosticSession } from "./query-dom-diagnostics.ts";
import { hasFrameContext, queryDomDiagnostics } from "./query-dom-diagnostics.ts";

type Reply = Record<string, unknown>;

function sessionWith(replies: Record<string, Reply>, failure?: Error): DiagnosticSession {
  return {
    cdpResult(method: string): Reply {
      if (failure) throw failure;
      const reply = replies[method];
      if (!reply) throw new Error(`unexpected ${method}`);
      return reply;
    },
  };
}

test("diagnostics reuse the engine calls and mark a child frame context", () => {
  const session = sessionWith({
    "__ks.boaForceCollect": { beforeBytes: 120, afterBytes: 40, threshold: 64 },
    "__ks.fontFamilies": { json: '[{"family":"Noto Sans"}]' },
  });
  assert.equal(hasFrameContext(session), false);
  assert.deepEqual(queryDomDiagnostics(session, "setFrameContext", { parentOrigin: "https://a" }), {
    ok: true,
  });
  assert.equal(hasFrameContext(session), true);
  assert.deepEqual(queryDomDiagnostics(session, "boaForceCollect", {}), {
    beforeBytes: 120,
    afterBytes: 40,
    threshold: 64,
  });
  assert.deepEqual(queryDomDiagnostics(session, "getFontFaces", {}), {
    json: '[{"family":"Noto Sans"}]',
  });
});

test("engine failures and absent methods stay visible", () => {
  const failing = sessionWith({}, new Error("boom"));
  assert.deepEqual(queryDomDiagnostics(failing, "boaForceCollect", {}), { error: "boom" });
  assert.deepEqual(queryDomDiagnostics(failing, "getFontFaces", {}), { error: "boom" });
  const session = sessionWith({});
  const dump = queryDomDiagnostics(session, "getMemprofDump", {}) as { error?: string };
  assert.match(String(dump.error), /memprof recorder not installed/);
  assert.equal(queryDomDiagnostics(session, "webmcpGetTools", {}), undefined);
  assert.equal(queryDomDiagnostics(session, "webmcpCallTool", {}), undefined);
});
