// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { test } from "node:test";
import type { SessionHost } from "./types.ts";
import { queryDom } from "./query-dom.ts";
import { queryDomWebMcp } from "./query-dom-webmcp.ts";

function stringPacked(value: string): Record<string, unknown> {
  return { ok: true, type: "string", valueJson: JSON.stringify(value) };
}

test("webmcp queries parse page replies and defer tool calls", async () => {
  const expressions: string[] = [];
  const evaluate = async (expression: string, opts?: Record<string, unknown>) => {
    expressions.push(expression);
    if (expression.includes("__ks_webmcpGetTools")) {
      return stringPacked(JSON.stringify({ tools: [{ name: "echo", description: "Echo" }] }));
    }
    if (expression.includes("__ks_webmcpCancelTool")) {
      return stringPacked(JSON.stringify({ aborted: true }));
    }
    if (expression.includes("__ks_webmcpCallTool")) {
      assert.equal(opts?.awaitPromise, true);
      return {
        __ksDeferred: async () =>
          stringPacked(JSON.stringify({ content: [{ type: "text", text: "hi" }], isError: false })),
      };
    }
    return stringPacked("{}");
  };
  assert.deepEqual(await queryDomWebMcp("webmcpGetTools", { watchRevision: 3 }, evaluate), {
    tools: [{ name: "echo", description: "Echo" }],
  });
  assert.deepEqual(
    await queryDomWebMcp("webmcpStopWatchingTools", { watchRevision: 4 }, evaluate),
    {},
  );
  assert.deepEqual(await queryDomWebMcp("webmcpCancelTool", { invocationId: "i1" }, evaluate), {
    aborted: true,
  });
  const started = await queryDomWebMcp(
    "webmcpCallTool",
    { name: "echo", args: { x: 1 }, invocationId: "i1" },
    evaluate,
  );
  const deferred = (started as { __ksDeferred?: () => Promise<unknown> }).__ksDeferred;
  assert.equal(typeof deferred, "function");
  assert.deepEqual(await deferred?.(), {
    content: [{ type: "text", text: "hi" }],
    isError: false,
  });
  assert.match(expressions[0] ?? "", /__ks_webmcpGetTools\(3\)/);
  assert.match(expressions[3] ?? "", /"echo"/);
});

test("getTools turns a page failure into an empty list with the error", async () => {
  const reply = await queryDomWebMcp("webmcpGetTools", { watchRevision: 1 }, async () => ({
    ok: false,
    exception: { message: "boom" },
  }));
  assert.deepEqual(reply, { tools: [], error: "boom" });
});

test("queryDom refuses a method nobody handles and names it", async () => {
  const session = {} as unknown as SessionHost;
  await assert.rejects(() => queryDom(session, "noSuchQuery", {}), /noSuchQuery/);
});
