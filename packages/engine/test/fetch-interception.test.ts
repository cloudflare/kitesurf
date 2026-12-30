// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";

import type { DispatchCtx } from "../src/cdp/dispatch.ts";
import type { CdpRequest } from "../src/cdp/types.ts";
import { fetchDomain } from "../src/cdp/fetch.ts";
import {
  drainInterception,
  ensureInterception,
  getInterception,
  interceptionMatches,
  MAX_GLOB_PATTERNS,
  MAX_PARKED,
  registerParked,
  releaseParkedForFrames,
  selectInterception,
  unregisterInterception,
} from "../src/cdp/fetch-interception.ts";
import { testClient } from "./client-state.ts";

// The exact expression Fetch.enable used to compile each urlPattern with.
const oldGlobToRegExp = (pattern: string): RegExp => {
  const escaped = pattern.replace(/[.+^${}()|[\]\\]/g, "\\$&");
  return new RegExp("^" + escaped.replace(/\*/g, ".*").replace(/\?/g, ".") + "$");
};

// oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial dispatch context fixture.
const ctx = {
  connectionId: "glob-test",
  emit: () => {},
  client: testClient(),
} as unknown as DispatchCtx;

const enable = (urlPattern: string) =>
  fetchDomain.run(ctx, { id: 1, method: "Fetch.enable", params: { patterns: [{ urlPattern }] } });

const enabled = () => {
  const st = getInterception(ctx.connectionId);
  if (!st) throw new Error("Fetch.enable did not register interception");
  return st;
};

// Old regex vs production matcher: star, question mark, backslash, CR and LF.
const cases: Array<[pattern: string, url: string]> = [
  ["*", "https://ks.invalid/a.js"],
  ["https://ks.invalid/*.js", "https://ks.invalid/a.js"],
  ["https://ks.invalid/a?c", "https://ks.invalid/a/c"],
  ["a\\b", "a\\b"],
  ["a*b", "a\rb"],
  ["a*\nb", "a\nb"],
];

describe("fetch urlPattern matching", () => {
  it("agrees with the previous regex on representative patterns", async () => {
    const matched: boolean[] = [];
    for (const [pattern, url] of cases) {
      await enable(pattern);
      matched.push(interceptionMatches(enabled(), url, "XHR"));
    }
    expect(matched).toEqual(cases.map(([pattern, url]) => oldGlobToRegExp(pattern).test(url)));
    unregisterInterception(ctx.connectionId);
  });

  it("rejects a urlPattern over the 1024-character cap", async () => {
    await expect(enable("a".repeat(1025))).rejects.toThrow(/urlPattern/);
    expect(getInterception(ctx.connectionId)).toBeUndefined();
  });

  it("rejects more patterns than the per-call cap", async () => {
    const patterns = Array.from({ length: MAX_GLOB_PATTERNS + 1 }, () => ({ urlPattern: "*" }));
    await expect(
      fetchDomain.run(ctx, { id: 1, method: "Fetch.enable", params: { patterns } }),
    ).rejects.toThrow(/pattern limit/);
    expect(getInterception(ctx.connectionId)).toBeUndefined();
    unregisterInterception(ctx.connectionId);
  });

  it("checks resourceType before running the url glob", () => {
    const connectionId = "resource-type-first";
    const st = ensureInterception(connectionId);
    // A sentinel pattern that throws if the glob matcher reads it: a mismatched resourceType
    // must skip the glob entirely, and this sentinel is reachable only through that path.
    const sentinel = new String("a");
    sentinel.charCodeAt = () => {
      throw new Error("glob ran");
    };
    const url = "https://ks.invalid/a";
    try {
      st.patterns = [{ pattern: sentinel as string, resourceType: "Image" }];
      expect(interceptionMatches(st, url, "XHR")).toBe(false);
      st.patterns = [{ pattern: "https://ks.invalid/*", resourceType: "Image" }];
      expect(interceptionMatches(st, url, "Image")).toBe(true);
    } finally {
      unregisterInterception(connectionId);
    }
  });

  it("does not backtrack exponentially on repeated stars", async () => {
    await enable("*a".repeat(10) + "*b");
    const url = "https://ks.invalid/" + "a".repeat(34) + "!";
    const started = performance.now();
    expect(interceptionMatches(enabled(), url, "XHR")).toBe(false);
    expect(performance.now() - started).toBeLessThan(1000);
    unregisterInterception(ctx.connectionId);
  }, 30_000);
});

// Two page targets on one connection: page A has a cross-process frame with its own session.
function sessionScopeCtx(connectionId: string): DispatchCtx {
  const frame = (frameId: string, sessions: string[] = []) => ({
    frameId,
    sessions: new Set(sessions),
  });
  const page = (id: string, sessions: string[], children: ReturnType<typeof frame>[]) => ({
    targetId: id,
    type: "page",
    frameId: id,
    sessions: new Set(sessions),
    frames: new Map([frame(id), ...children].map((f) => [f.frameId, f])),
  });
  const targets = new Map([
    ["a", page("a", ["sa", "sa2"], [frame("a-child", ["sa-frame"])])],
    ["b", page("b", ["sb"], [])],
  ]);
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial dispatch context fixture.
  return {
    connectionId,
    emit: () => {},
    client: testClient(),
    browser: { targets },
  } as unknown as DispatchCtx;
}

describe("requestPaused delivery", () => {
  const info = {
    url: "https://ks.invalid/immediate.json",
    method: "GET",
    headers: {},
    resourceType: "XHR",
    frameId: "frame-1",
    networkId: "",
  };

  it("emits requestPaused once and queues only a failed emit", () => {
    const connection = "immediate-once";
    const st = ensureInterception(connection);
    st.patterns = [{ pattern: "*" }];
    const sent: string[] = [];
    let attempts = 0;
    st.emit = (ev) => {
      attempts += 1;
      if (attempts === 1) throw new Error("send failed");
      sent.push(ev.requestId);
    };
    try {
      const failed = registerParked(st, info);
      expect(attempts).toBe(1);
      expect(st.pendingEmits.map((e) => e.requestId)).toEqual([failed.interceptionId]);
      const direct = registerParked(st, info);
      expect(attempts).toBe(2);
      expect(sent).toEqual([direct.interceptionId]);
      expect(st.pendingEmits.map((e) => e.requestId)).toEqual([failed.interceptionId]);
      drainInterception(connection);
      expect(sent).toEqual([direct.interceptionId, failed.interceptionId]);
      expect(st.pendingEmits).toEqual([]);
      drainInterception(connection);
      expect(sent).toEqual([direct.interceptionId, failed.interceptionId]);
      expect(attempts).toBe(3);
    } finally {
      unregisterInterception(connection);
    }
  });

  it("does not send a queued emit after the connection unregisters", () => {
    const connection = "immediate-closed";
    const st = ensureInterception(connection);
    st.patterns = [{ pattern: "*" }];
    const sent: string[] = [];
    let attempts = 0;
    st.emit = (ev) => {
      attempts += 1;
      if (attempts === 1) throw new Error("socket closed");
      sent.push(ev.requestId);
    };
    try {
      registerParked(st, info);
      expect(attempts).toBe(1);
      expect(st.pendingEmits.length).toBe(1);
      unregisterInterception(connection);
      drainInterception(connection);
      expect(sent).toEqual([]);
    } finally {
      unregisterInterception(connection);
    }
  });

  it("queues a request parked before Fetch.enable sets the emit", () => {
    const connection = "before-enable";
    const st = ensureInterception(connection);
    st.patterns = [{ pattern: "*" }];
    const seen: string[] = [];
    const early = registerParked(st, info);
    expect(st.pendingEmits.map((e) => e.requestId)).toEqual([early.interceptionId]);
    st.emit = (ev) => seen.push(ev.requestId);
    const later = registerParked(st, info);
    expect(seen).toEqual([later.interceptionId]);
    drainInterception(connection);
    expect(seen).toEqual([later.interceptionId, early.interceptionId]);
    unregisterInterception(connection);
  });
});

describe("fetch interception session scope", () => {
  const url = "https://ks.invalid/data.json";
  const run = (c: DispatchCtx, sessionId: string | undefined, req: Omit<CdpRequest, "id">) =>
    fetchDomain.run(c, { ...req, id: 1, sessionId } as CdpRequest);
  const enableAll: Omit<CdpRequest, "id"> = { method: "Fetch.enable" };
  const park = (connectionId: string, sessionId: string | undefined, frameId: string) => {
    const st = getInterception(connectionId, sessionId);
    if (!st) throw new Error(`no interception for ${sessionId}`);
    return registerParked(st, {
      url,
      method: "GET",
      headers: {},
      resourceType: "XHR",
      frameId,
      networkId: "",
    });
  };

  it("pauses a request only in the closest session of its target", async () => {
    const c = sessionScopeCtx("scope-select");
    try {
      await run(c, "sa", enableAll);
      await run(c, "sb", enableAll);
      const select = (frameId: string) => selectInterception(c.connectionId, frameId, url, "XHR");
      expect(select("a")).toBe(getInterception(c.connectionId, "sa"));
      expect(select("a-child")).toBe(getInterception(c.connectionId, "sa"));
      expect(select("b")).toBe(getInterception(c.connectionId, "sb"));
      expect(select("elsewhere")).toBeUndefined();

      await run(c, "sa-frame", enableAll);
      await run(c, undefined, enableAll);
      expect(select("a-child")).toBe(getInterception(c.connectionId, "sa-frame"));
      expect(select("a")).toBe(getInterception(c.connectionId, "sa"));
      expect(select("elsewhere")).toBe(getInterception(c.connectionId));

      // A target session whose patterns miss leaves the request to the root session.
      await run(c, "sb", {
        method: "Fetch.enable",
        params: { patterns: [{ urlPattern: "*only-b*" }] },
      });
      expect(select("b")).toBe(getInterception(c.connectionId));
    } finally {
      unregisterInterception(c.connectionId);
    }
  });

  it("gives a request to the last attached of two sessions with the same scope", async () => {
    const c = sessionScopeCtx("scope-tie");
    try {
      await run(c, "sa2", enableAll);
      await run(c, "sa", enableAll);
      expect(selectInterception(c.connectionId, "a", url, "XHR")).toBe(
        getInterception(c.connectionId, "sa2"),
      );
    } finally {
      unregisterInterception(c.connectionId);
    }
  });

  it("rejects Fetch.enable on a session the connection does not have", async () => {
    const c = sessionScopeCtx("scope-unknown");
    await expect(run(c, "ghost", enableAll)).rejects.toThrow("Session with given id not found.");
    expect(getInterception(c.connectionId, "ghost")).toBeUndefined();
    unregisterInterception(c.connectionId);
  });

  it("keeps one paused-request budget for all sessions of a connection", async () => {
    const c = sessionScopeCtx("scope-budget");
    try {
      await run(c, "sa", enableAll);
      await run(c, "sb", enableAll);
      const first = park(c.connectionId, "sa", "a");
      for (let i = 1; i < MAX_PARKED; i++) park(c.connectionId, "sa", "a");
      expect(first.verdict).toBeUndefined();
      park(c.connectionId, "sb", "b");
      expect(first.verdict).toEqual({ kind: "continue" });
      expect(getInterception(c.connectionId, "sa")?.parked.size).toBe(MAX_PARKED - 1);
    } finally {
      unregisterInterception(c.connectionId);
    }
  });

  it("lets only the pausing session answer or end its interception", async () => {
    const c = sessionScopeCtx("scope-answer");
    try {
      await run(c, "sa", enableAll);
      await run(c, "sb", enableAll);
      const parked = park(c.connectionId, "sa", "a");
      const requestId = parked.interceptionId;

      const answers: Omit<CdpRequest, "id">[] = [
        { method: "Fetch.continueRequest", params: { requestId } },
        { method: "Fetch.fulfillRequest", params: { requestId, responseCode: 200 } },
        { method: "Fetch.failRequest", params: { requestId, errorReason: "Failed" } },
      ];
      for (const answer of answers) {
        await expect(run(c, "sb", answer)).rejects.toThrow("Invalid InterceptionId.");
        await expect(run(c, undefined, answer)).rejects.toThrow("Invalid InterceptionId.");
      }
      await run(c, "sb", { method: "Fetch.disable" });
      expect(parked.verdict).toBeUndefined();
      expect(selectInterception(c.connectionId, "a", url, "XHR")).toBeDefined();

      await run(c, "sa", {
        method: "Fetch.failRequest",
        params: { requestId, errorReason: "Failed" },
      });
      expect(parked.verdict).toEqual({ kind: "fail", errorReason: "Failed" });
    } finally {
      unregisterInterception(c.connectionId);
    }
  });

  it("continues a closed target's paused requests and keeps its sibling's", async () => {
    const c = sessionScopeCtx("scope-close");
    try {
      await run(c, undefined, enableAll);
      const fromA = park(c.connectionId, undefined, "a-child");
      const fromB = park(c.connectionId, undefined, "b");
      releaseParkedForFrames(c.connectionId, new Set(["a", "a-child"]));
      expect(fromA.verdict).toEqual({ kind: "continue" });
      expect(fromB.verdict).toBeUndefined();
    } finally {
      unregisterInterception(c.connectionId);
    }
  });
});
