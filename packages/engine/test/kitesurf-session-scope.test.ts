// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The Kitesurf commands that change connection-wide engine state answer only the connection's own
// sessions: the root one, or one attached to the browser target. A page or frame session's reach
// stops at its own page, so a sibling page's layout, filters and renderer stay its own.

import { describe, expect, it, vi } from "vitest";

import { dispatch, type DispatchCtx } from "../src/cdp/dispatch.ts";
import { getOutboundFilters } from "../src/cdp/outbound-filter-registry.ts";
import { createPageTarget, ensureBrowserTarget } from "../src/cdp/target.ts";
import type { CdpEvent, CdpRequest, FrameState, TargetState } from "../src/cdp/types.ts";
import { createCookieJar, setCdpCookie } from "../src/cookies.ts";
import { LocalStorage } from "../src/state/local-storage.ts";
import { MemorySessionStore } from "../src/state/session-store.ts";
import { testClient } from "./client-state.ts";

const PAGE_SESSION = "session-page";
const SIBLING_SESSION = "session-sibling";
const BROWSER_SESSION = "session-browser";
const FRAME_SESSION = "session-frame";
const SEEDED = { name: "sid", value: "old", url: "https://a.test/" };

const notFound = (method: string) => ({ code: -32601, message: `'${method}' wasn't found` });

let connections = 0;

// A connection with a browser target, two pages and a session on each of them.
function setup(connectionMode: "page" | "browser" = "browser") {
  const connectionId = `conn-scope-${++connections}`;
  const dispose = vi.fn();
  const cookies = createCookieJar();
  const emitted: CdpEvent[] = [];
  const targets = new Map<string, TargetState>();
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- only the fields these read.
  const ctx = {
    browser: {
      targets,
      layoutMode: "full",
      skipPartialRaster: false,
      rendererManager: { dispose },
      cookies,
      localStorage: new LocalStorage(new MemorySessionStore()),
      contexts: new Map(),
      networkEvents: { drain: () => {} },
      rendererSessionId: null,
      engineSessionId: null,
    },
    client: testClient(connectionMode),
    connectionId,
    emit: (event: CdpEvent) => emitted.push(event),
  } as unknown as DispatchCtx;

  const browserTarget = ensureBrowserTarget(ctx);
  const page = createPageTarget(ctx, "https://a.test/");
  const sibling = createPageTarget(ctx, "https://b.test/");
  browserTarget.sessions.add(BROWSER_SESSION);
  page.sessions.add(PAGE_SESSION);
  sibling.sessions.add(SIBLING_SESSION);
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- only the sessions set.
  const frame = { frameId: "frame-1", sessions: new Set([FRAME_SESSION]) } as unknown as FrameState;
  page.frames.set(frame.frameId, frame);

  const send = (
    sessionId: string | undefined,
    method: CdpRequest["method"],
    params: Record<string, unknown> = {},
  ) => dispatch(ctx, { id: 1, sessionId, method, params } as CdpRequest);

  const state = () => ({
    layoutMode: ctx.browser.layoutMode,
    skipPartialRaster: ctx.browser.skipPartialRaster,
    disposals: dispose.mock.calls.length,
    filters: getOutboundFilters(connectionId),
    cookies: cookies.getAll().map((c) => `${c.name}=${c.value}`),
    pageLayout: page.layoutMode,
    siblingLayout: sibling.layoutMode,
  });

  return { ctx, page, sibling, cookies, send, state };
}

const EMPTY_STATE = { storageState: { cookies: [], origins: [] } };

// The commands that change the whole connection, with the parameters a page session would send.
const CONNECTION_WIDE: Array<[CdpRequest["method"], Record<string, unknown>]> = [
  ["Kitesurf.setOutboundFilters", { rejectResourceTypes: ["websocket"] }],
  ["Kitesurf.setLayoutMode", { mode: "off" }],
  ["Kitesurf.setPartialRaster", { enabled: false }],
  ["Kitesurf.disposeRenderer", {}],
  ["Kitesurf.setStorageState", EMPTY_STATE],
];

describe("a connection's own sessions", () => {
  it("change connection-wide state from the root session", async () => {
    const { cookies, send, state } = setup();
    setCdpCookie(cookies, SEEDED);

    const layout = await send(undefined, "Kitesurf.setLayoutMode", { mode: "off" });
    expect(layout).toMatchObject({ result: { mode: "off", scope: "browser" } });
    const raster = await send(undefined, "Kitesurf.setPartialRaster", { enabled: false });
    expect(raster).toMatchObject({ result: { enabled: false } });
    const disposed = await send(undefined, "Kitesurf.disposeRenderer");
    expect(disposed).toMatchObject({ result: { disposed: true } });
    const filters = { rejectResourceTypes: ["websocket"] };
    const filtered = await send(undefined, "Kitesurf.setOutboundFilters", filters);
    expect(filtered).toMatchObject({ result: { ok: true } });
    const loaded = await send(undefined, "Kitesurf.setStorageState", EMPTY_STATE);
    expect(loaded).toMatchObject({ result: {} });

    expect(state()).toEqual({
      layoutMode: "off",
      skipPartialRaster: true,
      disposals: 1,
      filters: { rejectResourceTypes: new Set(["websocket"]) },
      cookies: [],
      pageLayout: "off",
      siblingLayout: "off",
    });
  });

  it("change connection-wide state from the browser target's session", async () => {
    const { send, state } = setup();

    const layout = await send(BROWSER_SESSION, "Kitesurf.setLayoutMode", { mode: "off" });
    expect(layout).toMatchObject({ result: { scope: "browser" } });
    const raster = await send(BROWSER_SESSION, "Kitesurf.setPartialRaster", { enabled: false });
    expect(raster).toMatchObject({ result: { enabled: false } });
    const disposed = await send(BROWSER_SESSION, "Kitesurf.disposeRenderer");
    expect(disposed).toMatchObject({ result: { disposed: true } });
    const filtered = await send(BROWSER_SESSION, "Kitesurf.setOutboundFilters", {});
    expect(filtered).toMatchObject({ result: { ok: true } });
    const loaded = await send(BROWSER_SESSION, "Kitesurf.setStorageState", EMPTY_STATE);
    expect(loaded).toMatchObject({ result: {} });

    expect(state()).toMatchObject({
      layoutMode: "off",
      skipPartialRaster: true,
      disposals: 1,
      pageLayout: "off",
      siblingLayout: "off",
    });
  });
});

describe("a page-scoped session", () => {
  it.each([
    { what: "a page's own session", sessionId: PAGE_SESSION },
    { what: "a sibling page's session", sessionId: SIBLING_SESSION },
    { what: "a frame's session", sessionId: FRAME_SESSION },
    { what: "an unknown session", sessionId: "session-nope" },
  ])("is refused connection-wide state from $what", async ({ sessionId }) => {
    const { cookies, send, state } = setup();
    setCdpCookie(cookies, SEEDED);
    const before = state();

    for (const [method, params] of CONNECTION_WIDE) {
      const reply = await send(sessionId, method, params);
      expect(reply, method).toMatchObject({ error: notFound(method) });
    }

    expect(state()).toEqual(before);
  });

  it("switches the layout of the page it is attached to", async () => {
    const { page, send, state } = setup();

    const reply = await send(PAGE_SESSION, "Kitesurf.setLayoutMode", {
      mode: "off",
      targetId: page.targetId,
    });

    expect(reply).toMatchObject({ result: { mode: "off", scope: "target" } });
    expect(state()).toMatchObject({ pageLayout: "off", siblingLayout: "full" });
    expect(state().layoutMode).toBe("full");
  });

  it("cannot switch a sibling page's layout by naming its targetId", async () => {
    const { sibling, send, state } = setup();

    const reply = await send(PAGE_SESSION, "Kitesurf.setLayoutMode", {
      mode: "off",
      targetId: sibling.targetId,
    });

    expect(reply).toMatchObject({
      error: { code: -32000, message: "targetId: not this session's page target" },
    });
    expect(state()).toMatchObject({ pageLayout: "full", siblingLayout: "full" });
  });
});

describe("a page-mode connection", () => {
  it("is refused connection-wide state without a session", async () => {
    const { send, state } = setup("page");
    const before = state();

    for (const [method, params] of CONNECTION_WIDE) {
      const reply = await send(undefined, method, params);
      expect(reply, method).toMatchObject({ error: notFound(method) });
    }

    expect(state()).toEqual(before);
  });

  it("still switches the layout of its page by naming it", async () => {
    const { page, send, state } = setup("page");

    const reply = await send(undefined, "Kitesurf.setLayoutMode", {
      mode: "off",
      targetId: page.targetId,
    });

    expect(reply).toMatchObject({ result: { mode: "off", scope: "target" } });
    expect(state()).toMatchObject({ layoutMode: "full", pageLayout: "off" });
  });
});
