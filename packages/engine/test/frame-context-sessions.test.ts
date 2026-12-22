// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it } from "vitest";
import type { DispatchCtx } from "../src/cdp/dispatch.ts";
import { makeChildFrameState } from "../src/cdp/frames.ts";
import {
  emitOopifExecutionContext,
  emitOopifExecutionContextDestroyed,
} from "../src/cdp/runtime.ts";
import { createPageTarget } from "../src/cdp/target.ts";
import type { CdpEvent, TargetState } from "../src/cdp/types.ts";
import { testClient } from "./client-state.ts";

it("the contexts of a frame are told to the sessions of its own tab, and to the root", () => {
  const emitted: CdpEvent[] = [];
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- only the fields these read.
  const ctx = {
    browser: {
      targets: new Map<string, TargetState>(),
      layoutMode: "full",
      runtimeEnabledSessions: new Set(["", "one", "other"]),
    },
    emit: (event: CdpEvent) => emitted.push(event),
    connectionId: "contexts",
    client: testClient(),
  } as unknown as DispatchCtx;
  const other = createPageTarget(ctx, "about:blank");
  other.sessions.add("other");
  const target = createPageTarget(ctx, "about:blank");
  for (const session of ["one", "without-runtime"]) target.sessions.add(session);
  const frame = makeChildFrameState({
    frameId: "frame",
    parentFrameId: target.frameId,
    loaderId: "loader",
    url: "https://frame.test/",
    name: "",
    ownerElementId: "",
    ownerBackendNodeId: 1,
    isCrossOrigin: false,
    delaysLoadEvent: false,
  });
  frame.execContextId = 5;
  target.frames.set(frame.frameId, frame);

  emitOopifExecutionContext(ctx, target, frame);
  emitOopifExecutionContextDestroyed(ctx, target, frame.execContextId);
  expect(emitted.map(({ method, sessionId }) => [method, sessionId])).toEqual([
    ["Runtime.executionContextCreated", undefined],
    ["Runtime.executionContextCreated", "one"],
    ["Runtime.executionContextDestroyed", undefined],
    ["Runtime.executionContextDestroyed", "one"],
  ]);
});
