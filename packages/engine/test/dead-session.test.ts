// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import { dispatch, type DispatchCtx } from "../src/cdp/dispatch.ts";
import { makeChildFrameState } from "../src/cdp/frames.ts";
import { NetworkEventTracker } from "../src/cdp/network-events.ts";
import { createPageTarget } from "../src/cdp/target.ts";
import type { CdpRequest, TargetState } from "../src/cdp/types.ts";
import { testClient } from "./client-state.ts";

// Two tabs with a client session each, and a frame of the second whose isolate does not run yet.
// The first tab is where a wrong fallback would land.
function setup() {
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- only the fields dispatch reads.
  const ctx = {
    browser: {
      targets: new Map<string, TargetState>(),
      contexts: new Map(),
      screencasts: new Map(),
      preNavScripts: new Map(),
      networkEvents: new NetworkEventTracker(() => {}, "dead-session"),
      rendererSessionId: null,
      engineSessionId: null,
      layoutMode: "full",
    },
    emit: () => {},
    env: {},
    ctx: { waitUntil: () => {} },
    connectionId: "dead-session",
    client: testClient(),
  } as unknown as DispatchCtx;
  const first = createPageTarget(ctx, "about:blank");
  const second = createPageTarget(ctx, "about:blank");
  first.sessions.add("session-1");
  second.sessions.add("session-2");
  const frame = makeChildFrameState({
    frameId: "frame",
    parentFrameId: second.frameId,
    loaderId: "loader",
    url: "https://frame.test/",
    name: "",
    ownerElementId: "",
    ownerBackendNodeId: 1,
    isCrossOrigin: true,
    delaysLoadEvent: false,
  });
  frame.sessions.add("session-frame");
  second.frames.set(frame.frameId, frame);
  const send = (sessionId: string | undefined, method: string, params: object = {}) =>
    dispatch(ctx, { id: 1, sessionId, method, params } as CdpRequest);
  return { ctx, first, second, send };
}

const COMMANDS: Array<[method: string, params: object]> = [
  ["Page.navigate", { url: "https://a.test/" }],
  ["Page.getNavigationHistory", {}],
  ["Page.createIsolatedWorld", { frameId: "x" }],
  ["Page.addScriptToEvaluateOnNewDocument", { source: "1" }],
  ["Runtime.enable", {}],
  ["Runtime.evaluate", { expression: "document.title" }],
  ["DOM.getDocument", {}],
  ["CSS.enable", {}],
  ["Accessibility.getFullAXTree", {}],
  ["Emulation.setUserAgentOverride", { userAgent: "other" }],
  ["Network.setExtraHTTPHeaders", { headers: { a: "b" } }],
  ["Network.getAllCookies", {}],
  ["Input.insertText", { text: "x" }],
  ["Log.enable", {}],
];

describe("a command for a session that is gone", () => {
  it.each(COMMANDS)("%s fails and leaves the other tab as it was", async (method, params) => {
    const { first, send } = setup();
    await send(undefined, "Target.detachFromTarget", { sessionId: "session-2" });
    const before = { ...first };
    expect(await send("session-2", method, params)).toEqual({
      id: 1,
      sessionId: "session-2",
      error: { code: -32000, message: "Session with given id not found." },
    });
    expect({ ...first }).toEqual(before);
  });
});

describe("a command for a live session", () => {
  it.each(["session-2", "session-frame"])("acts on its own tab: %s", async (sessionId) => {
    const { first, second, send } = setup();
    await send(sessionId, "Emulation.setUserAgentOverride", { userAgent: "second" });
    expect([first.userAgentOverride, second.userAgentOverride]).toEqual(["", "second"]);
  });

  it("without a session acts on the first tab", async () => {
    const { first, second, send } = setup();
    await send(undefined, "Emulation.setUserAgentOverride", { userAgent: "first" });
    expect([first.userAgentOverride, second.userAgentOverride]).toEqual(["first", ""]);
  });
});
