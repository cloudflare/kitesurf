// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A target's extra headers and User-Agent override must reach documents that are already loaded,
// so the entry each target publishes wins over the snapshot its isolate was sealed with.

import { afterEach, describe, expect, it } from "vitest";
import {
  __targetHeadersRegistrySize,
  getTargetHeaders,
  registerTargetHeaders,
  unregisterConnectionTargetHeaders,
  unregisterTargetHeaders,
  type TargetEgressState,
} from "../src/cdp/target-headers-registry.ts";
import { networkDomain } from "../src/cdp/network.ts";
import type { DispatchCtx } from "../src/cdp/dispatch.ts";
import type { CdpRequest, TargetState } from "../src/cdp/types.ts";
import {
  SandboxOutbound,
  type CallerOutboundProps,
  type SandboxOutboundEnv,
} from "../src/eval/outbound.ts";
import { engineIsolateId } from "../src/eval/isolate-id.ts";
import { testClient } from "./client-state.ts";

const CONNECTION = "conn-live-headers";
const PAGE = "https://page.test";

function egress(over: Partial<TargetEgressState> = {}): TargetEgressState {
  return { targetId: "t-1", extraHttpHeaders: {}, userAgentOverride: "", ...over };
}

function liveProps(over: Partial<CallerOutboundProps> = {}): CallerOutboundProps {
  return {
    pageOrigin: PAGE,
    connectionId: CONNECTION,
    targetId: "t-1",
    extraHeaders: {},
    ...over,
  };
}

// The real gateway with only the host transport faked, so the request is what would go out;
// the transport's view of one request is what the assertions read.
async function sentHeaders(props: CallerOutboundProps): Promise<Headers | null> {
  const seen: Headers[] = [];
  await SandboxOutbound.handle(
    {} as SandboxOutboundEnv,
    {
      externalOutbound: {
        fetch: async (request) => {
          seen.push(request.headers);
          return new Response("ok");
        },
      },
      ...props,
    },
    new Request(`${PAGE}/api`, { headers: { "x-kitesurf-resource-type": "Fetch" } }),
  );
  return seen[0] ?? null;
}

afterEach(() => unregisterConnectionTargetHeaders(CONNECTION));

describe("target headers registry", () => {
  it("keeps each target of a connection apart", () => {
    registerTargetHeaders(CONNECTION, egress({ extraHttpHeaders: { "x-page": "a" } }));
    registerTargetHeaders(
      CONNECTION,
      egress({ targetId: "t-2", extraHttpHeaders: { "x-page": "b" } }),
    );
    expect(getTargetHeaders(CONNECTION, "t-1")).toEqual({ "x-page": "a" });
    expect(getTargetHeaders(CONNECTION, "t-2")).toEqual({ "x-page": "b" });
  });

  it("folds the User-Agent override in as user-agent and drops case variants", () => {
    registerTargetHeaders(
      CONNECTION,
      egress({
        extraHttpHeaders: { "User-Agent": "FromExtras/1.0", "x-a": "1" },
        userAgentOverride: "Override/1.0",
      }),
    );
    expect(getTargetHeaders(CONNECTION, "t-1")).toEqual({
      "x-a": "1",
      "user-agent": "Override/1.0",
    });
  });

  it("replaces an entry, so a cleared override leaves the extras alone", () => {
    registerTargetHeaders(
      CONNECTION,
      egress({ extraHttpHeaders: { "x-a": "1" }, userAgentOverride: "Override/1.0" }),
    );
    registerTargetHeaders(CONNECTION, egress({ extraHttpHeaders: { "x-a": "1" } }));
    expect(getTargetHeaders(CONNECTION, "t-1")).toEqual({ "x-a": "1" });
  });

  it("sweeps a closed target and then the whole connection", () => {
    registerTargetHeaders(CONNECTION, egress());
    registerTargetHeaders(CONNECTION, egress({ targetId: "t-2" }));
    unregisterTargetHeaders(CONNECTION, "t-1");
    expect(getTargetHeaders(CONNECTION, "t-1")).toBeUndefined();
    expect(getTargetHeaders(CONNECTION, "t-2")).toEqual({});
    unregisterConnectionTargetHeaders(CONNECTION);
    expect(getTargetHeaders(CONNECTION, "t-2")).toBeUndefined();
    expect(__targetHeadersRegistrySize()).toBe(0);
  });

  it("ignores a target no connection owns", () => {
    registerTargetHeaders("", egress());
    expect(__targetHeadersRegistrySize()).toBe(0);
  });
});

describe("Network commands publish live headers", () => {
  function makeTarget(over: Partial<TargetState> = {}): TargetState {
    return {
      type: "page",
      targetId: "t-1",
      sessions: new Set<string>(),
      frames: new Map(),
      extraHttpHeaders: {},
      userAgentOverride: "",
      ...over,
    } as TargetState;
  }

  function makeCtx(target: TargetState): DispatchCtx {
    return {
      browser: { targets: new Map([[target.targetId, target]]) },
      client: testClient(),
      connectionId: CONNECTION,
    } as DispatchCtx;
  }

  it("Network.setExtraHTTPHeaders republishes at once, sanitised", async () => {
    const target = makeTarget();
    const ctx = makeCtx(target);
    await networkDomain.run(ctx, {
      id: 1,
      method: "Network.setExtraHTTPHeaders",
      params: { headers: { "x-a": "1", "x-kitesurf-resource-type": "Hostile" } },
    } as CdpRequest);
    expect(getTargetHeaders(CONNECTION, "t-1")).toEqual({ "x-a": "1" });
    await networkDomain.run(ctx, {
      id: 2,
      method: "Network.setExtraHTTPHeaders",
      params: { headers: {} },
    } as CdpRequest);
    expect(getTargetHeaders(CONNECTION, "t-1")).toEqual({});
  });

  it("Network.setUserAgentOverride republishes while keeping the extras", async () => {
    const target = makeTarget({ extraHttpHeaders: { "x-a": "1" } });
    const ctx = makeCtx(target);
    await networkDomain.run(ctx, {
      id: 1,
      method: "Network.setUserAgentOverride",
      params: { userAgent: "Override/1.0" },
    } as CdpRequest);
    expect(getTargetHeaders(CONNECTION, "t-1")).toEqual({
      "x-a": "1",
      "user-agent": "Override/1.0",
    });
    await networkDomain.run(ctx, {
      id: 2,
      method: "Network.setUserAgentOverride",
      params: { userAgent: "" },
    } as CdpRequest);
    expect(getTargetHeaders(CONNECTION, "t-1")).toEqual({ "x-a": "1" });
  });
});

describe("live egress headers on a loaded document", () => {
  it("a published entry wins over the snapshot the isolate was sealed with", async () => {
    registerTargetHeaders(CONNECTION, egress({ extraHttpHeaders: { "x-live": "2" } }));
    const sent = await sentHeaders(liveProps({ extraHeaders: { "x-live": "1" } }));
    expect(sent?.get("x-live")).toBe("2");
  });

  it("clearing the headers removes them from the very next request", async () => {
    registerTargetHeaders(CONNECTION, egress({ extraHttpHeaders: { "x-live": "2" } }));
    const props = liveProps({ extraHeaders: { "x-live": "2" } });
    expect((await sentHeaders(props))?.get("x-live")).toBe("2");
    registerTargetHeaders(CONNECTION, egress());
    expect((await sentHeaders(props))?.get("x-live")).toBeNull();
  });

  it("clearing the User-Agent override restores the default immediately", async () => {
    const extras = { "x-live": "2" };
    registerTargetHeaders(
      CONNECTION,
      egress({ extraHttpHeaders: extras, userAgentOverride: "Override/1.0" }),
    );
    const props = liveProps({ extraHeaders: extras });
    expect((await sentHeaders(props))?.get("user-agent")).toBe("Override/1.0");
    registerTargetHeaders(CONNECTION, egress({ extraHttpHeaders: extras }));
    const cleared = await sentHeaders(props);
    expect(cleared?.get("user-agent")).toContain("Mozilla/5.0");
    expect(cleared?.get("x-live")).toBe("2");
  });

  it("one target's headers do not reach another target of the same connection", async () => {
    registerTargetHeaders(CONNECTION, egress({ extraHttpHeaders: { "x-live": "2" } }));
    registerTargetHeaders(CONNECTION, egress({ targetId: "t-2" }));
    expect((await sentHeaders(liveProps({ targetId: "t-2" })))?.get("x-live")).toBeNull();
  });

  it("another isolate's connection id falls back to the sealed snapshot", async () => {
    registerTargetHeaders(CONNECTION, egress({ extraHttpHeaders: { "x-live": "2" } }));
    const sent = await sentHeaders(
      liveProps({
        engineIsolateId: `${engineIsolateId()}-elsewhere`,
        extraHeaders: { "x-live": "1" },
      }),
    );
    expect(sent?.get("x-live")).toBe("1");
  });

  it("a target with no published entry keeps its sealed snapshot", async () => {
    const props = liveProps({ targetId: "t-unknown", extraHeaders: { "x-live": "1" } });
    expect((await sentHeaders(props))?.get("x-live")).toBe("1");
  });
});

describe("live egress headers on a WebSocket handshake", () => {
  it("carries the override without disturbing the protocol headers", async () => {
    registerTargetHeaders(
      CONNECTION,
      egress({
        extraHttpHeaders: { "x-live": "2", "Sec-WebSocket-Version": "13", "x-kitesurf-test": "no" },
        userAgentOverride: "Override/1.0",
      }),
    );
    const seen: Headers[] = [];
    const attempt = SandboxOutbound.handle(
      {} as SandboxOutboundEnv,
      {
        externalOutbound: {
          fetch: async (request) => {
            seen.push(request.headers);
            return new Response(null, { status: 200 });
          },
        },
        ...liveProps(),
      },
      new Request(`${PAGE}/ws`, {
        headers: { Upgrade: "websocket", "Sec-WebSocket-Protocol": "chat" },
      }),
    );
    await expect(attempt).rejects.toThrow("WebSocket handshake failed");
    const handshake = seen[0];
    if (!handshake) throw new Error("the transport saw no handshake");
    expect(handshake.get("user-agent")).toBe("Override/1.0");
    expect(handshake.get("x-live")).toBe("2");
    expect(handshake.get("sec-websocket-protocol")).toBe("chat");
    expect(handshake.get("sec-websocket-version")).toBeNull();
    expect(handshake.get("x-kitesurf-test")).toBeNull();
  });
});
