// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { PageRendererEntrypoint } from "@kitesurf/jsrpc-types/page-renderer";
import {
  KILL_REPLY_WAIT_MS,
  PageIsolateHandle,
  RendererIsolateHandle,
  WorkerIsolateHandle,
} from "../src/eval/page-isolate-host.ts";
import type {
  DedicatedWorkerEntrypointStub,
  WorkerStartParams,
} from "@kitesurf/jsrpc-types/dedicated-worker";
import { isIsolateGoneError } from "../src/eval/limit-registry.ts";
import { navigateSourceOf } from "@kitesurf/page-script/source-scan";
import type {
  RpcSessionCallable,
  RpcSessionEntrypoint,
} from "../src/eval/page-script-rpc-session.ts";

function pageHandle(kill: (reason?: string) => Promise<unknown>): PageIsolateHandle {
  const entrypoint: RpcSessionEntrypoint = {
    openSession: vi.fn(async () => ({}) as RpcSessionCallable),
    killIsolate: vi.fn(kill),
  };
  return new PageIsolateHandle(entrypoint);
}

function rendererHandle(kill: (reason?: string) => Promise<unknown>): RendererIsolateHandle {
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- only killIsolate is exercised.
  const entrypoint = { killIsolate: vi.fn(kill) } as unknown as Fetcher<PageRendererEntrypoint>;
  return new RendererIsolateHandle(entrypoint);
}

async function settledWithin(promise: Promise<unknown>, ms: number): Promise<boolean> {
  let settled = false;
  void promise.then(
    () => (settled = true),
    () => (settled = true),
  );
  await vi.advanceTimersByTimeAsync(ms);
  return settled;
}

const NEVER = (): Promise<unknown> => new Promise(() => {});

describe("hosted isolate kills", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  for (const [name, make] of [
    ["page", pageHandle],
    ["renderer", rendererHandle],
  ] as const) {
    it(`${name}: settles when the aborted isolate never replies`, async () => {
      const kill = vi.fn(NEVER);
      const killing = make(kill).killIsolate("nav");
      expect(kill).toHaveBeenCalledWith("nav");
      expect(await settledWithin(killing, KILL_REPLY_WAIT_MS - 1)).toBe(false);
      expect(await settledWithin(killing, 1)).toBe(true);
    });

    it(`${name}: settles at once, without rejecting, when the abort fails the call`, async () => {
      const handle = make(() => Promise.reject(new Error("abortIsolate() was called.")));
      const killing = handle.killIsolate("nav");
      expect(await settledWithin(killing, 0)).toBe(true);
      await expect(killing).resolves.toBeUndefined();
    });
  }

  it("waits less than the engine's 1s teardown grace", () => {
    expect(KILL_REPLY_WAIT_MS).toBeLessThan(1_000);
  });
});

function childPort() {
  return {
    recordScene: vi.fn(NEVER),
    getPaintResources: vi.fn(NEVER),
    getFontUrlData: vi.fn(NEVER),
    refetchImage: vi.fn(NEVER),
    recordPdfScenes: vi.fn(NEVER),
    [Symbol.dispose]: vi.fn(),
  };
}

type ChildPort = ReturnType<typeof childPort>;

// A child whose session and port calls never settle, like ones the abort leaves unanswered.
function hungChild(kill: (reason?: string) => Promise<unknown>) {
  const port = childPort();
  const session = {
    call: vi.fn(NEVER),
    close: vi.fn(NEVER),
    makeRenderPort: vi.fn(async () => port),
    [Symbol.dispose]: vi.fn(),
  };
  const entrypoint = {
    openSession: vi.fn(async () => session),
    killIsolate: vi.fn(kill),
    [Symbol.dispose]: vi.fn(),
  };
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- fakes cover the calls made.
  const handle = new PageIsolateHandle(entrypoint as unknown as RpcSessionEntrypoint);
  return { handle, entrypoint, session, port };
}

const KILL_FAILS = () => Promise.reject(new Error("abortIsolate() was called."));

async function rejection(promise: Promise<unknown>): Promise<string> {
  try {
    await promise;
  } catch (err) {
    return (err as Error).message;
  }
  throw new Error("expected a rejection");
}

describe("hosted page isolate calls after a kill", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("does not hand the engine the child's session stub", async () => {
    const { handle, session } = hungChild(KILL_FAILS);
    const opened = await handle.openSession({ upstream: () => {} });
    expect(opened).not.toBe(session);
  });

  it("rejects a forwarded session call the abort leaves unanswered", async () => {
    const { handle, session } = hungChild(KILL_FAILS);
    const opened = await handle.openSession({ upstream: () => {} });
    const loading = opened.call("awaitLoad", {}, { t: 0 });
    const why = rejection(loading);
    expect(session.call).toHaveBeenCalledWith("awaitLoad", {}, { t: 0 });
    expect(await settledWithin(loading, 10_000)).toBe(false);
    await handle.killIsolate("Target.closeTarget");
    expect(await settledWithin(loading, 0)).toBe(true);
    expect(await why).toBe("page isolate killed (Target.closeTarget)");
  });

  it("rejects close and makeRenderPort calls in flight at the kill", async () => {
    const { handle, session } = hungChild(KILL_FAILS);
    const opened = await handle.openSession({ upstream: () => {} });
    session.makeRenderPort.mockImplementationOnce(() => new Promise<ChildPort>(() => {}));
    const closing = rejection(opened.close());
    const minting = rejection(opened.makeRenderPort());
    await handle.killIsolate("nav");
    expect(await closing).toBe("page isolate killed (nav)");
    expect(await minting).toBe("page isolate killed (nav)");
  });

  it("rejects render port calls in flight at the kill", async () => {
    const { handle, port } = hungChild(KILL_FAILS);
    const opened = await handle.openSession({ upstream: () => {} });
    const renderPort = await opened.makeRenderPort();
    expect(renderPort).not.toBe(port);
    const recording = rejection(renderPort.recordScene({}));
    expect(port.recordScene).toHaveBeenCalledTimes(1);
    await handle.killIsolate("nav");
    expect(await recording).toBe("page isolate killed (nav)");
  });

  it("rejects in-flight calls once the timer ends when the kill reply is lost", async () => {
    const { handle } = hungChild(NEVER);
    const opened = await handle.openSession({ upstream: () => {} });
    const loading = opened.call("awaitLoad", {}, { t: 0 });
    const why = rejection(loading);
    const killing = handle.killIsolate("nav");
    expect(await settledWithin(loading, KILL_REPLY_WAIT_MS - 1)).toBe(false);
    expect(await settledWithin(loading, 1)).toBe(true);
    await killing;
    expect(await why).toBe("page isolate killed (nav)");
  });

  it("rejects calls after the kill at once, without reaching the child", async () => {
    const { handle, entrypoint, session, port } = hungChild(KILL_FAILS);
    const opened = await handle.openSession({ upstream: () => {} });
    const renderPort = await opened.makeRenderPort();
    await handle.killIsolate("nav");
    session.call.mockClear();
    session.close.mockClear();
    session.makeRenderPort.mockClear();
    const late = [
      opened.call("drainConsole", {}, { t: 0 }),
      opened.close(),
      opened.makeRenderPort(),
      renderPort.getPaintResources({
        imageHashes: new Uint8Array(),
        fontDataHashes: new Uint8Array(),
      }),
      handle.openSession({ upstream: () => {} }),
    ];
    const outcomes = Promise.allSettled(late);
    expect(await settledWithin(outcomes, 0)).toBe(true);
    for (const outcome of await outcomes) {
      expect(outcome.status === "rejected" && (outcome.reason as Error).message).toBe(
        "page isolate killed (nav)",
      );
    }
    expect(session.call).not.toHaveBeenCalled();
    expect(session.close).not.toHaveBeenCalled();
    expect(session.makeRenderPort).not.toHaveBeenCalled();
    expect(port.getPaintResources).not.toHaveBeenCalled();
    expect(entrypoint.openSession).toHaveBeenCalledTimes(1);
  });

  it("kills the child once", async () => {
    const { handle, entrypoint } = hungChild(KILL_FAILS);
    await handle.killIsolate("nav");
    await handle.killIsolate("nav");
    expect(entrypoint.killIsolate).toHaveBeenCalledTimes(1);
  });

  it("joins a second kill to the one still waiting on the child", async () => {
    const { handle, entrypoint } = hungChild(NEVER);
    const opened = await handle.openSession({ upstream: () => {} });
    const loading = rejection(opened.call("awaitLoad", {}, { t: 0 }));
    const first = handle.killIsolate("a");
    const second = handle.killIsolate("b");
    await vi.advanceTimersByTimeAsync(KILL_REPLY_WAIT_MS);
    await Promise.all([first, second]);
    expect(entrypoint.killIsolate).toHaveBeenCalledTimes(1);
    expect(entrypoint.killIsolate).toHaveBeenCalledWith("a");
    expect(await loading).toBe("page isolate killed (a)");
  });

  it("frees the navigate document when the forward never reaches the child", async () => {
    const { handle, session } = hungChild(KILL_FAILS);
    const opened = await handle.openSession({ upstream: () => {} });
    await handle.killIsolate("nav");
    const html = navigateSourceOf("<p>after the kill</p>");
    const navigating = rejection(
      opened.call("navigate", { html, url: "https://a.test/" }, { t: 0 }),
    );
    expect(await navigating).toBe("page isolate killed (nav)");
    expect(session.call).not.toHaveBeenCalled();
    expect(html.utf8.byteLength).toBe(0);
  });

  it("frees the navigate document when the session is already released", async () => {
    const { handle } = hungChild(KILL_FAILS);
    const opened = await handle.openSession({ upstream: () => {} });
    opened[Symbol.dispose]();
    const html = navigateSourceOf("<p>after the release</p>");
    const navigating = rejection(
      opened.call("navigate", { html, url: "https://a.test/" }, { t: 0 }),
    );
    expect(await navigating).toBe("PageScript session already released");
    expect(html.utf8.byteLength).toBe(0);
  });

  it("frees the navigate document once the child call has copied it", async () => {
    const { handle, session } = hungChild(KILL_FAILS);
    const opened = await handle.openSession({ upstream: () => {} });
    const html = navigateSourceOf("<p>sent</p>");
    void opened.call("navigate", { html, url: "https://a.test/" }, { t: 0 }).catch(() => {});
    expect(session.call).toHaveBeenCalledTimes(1);
    expect(html.utf8.byteLength).toBe(0);
  });

  it("keeps the engine's isolate-gone detection off the kill rejection", async () => {
    const { handle } = hungChild(KILL_FAILS);
    const opened = await handle.openSession({ upstream: () => {} });
    const loading = rejection(opened.call("awaitLoad", {}, { t: 0 }));
    await handle.killIsolate("nav");
    expect(isIsolateGoneError(await loading)).toBe(false);
  });

  it("disposes a child stub whose reply arrives after the kill", async () => {
    const { handle, session } = hungChild(KILL_FAILS);
    const opened = await handle.openSession({ upstream: () => {} });
    const late = childPort();
    let reply: (port: ChildPort) => void = () => {};
    session.makeRenderPort.mockImplementationOnce(
      () => new Promise<ChildPort>((resolve) => (reply = resolve)),
    );
    const minting = rejection(opened.makeRenderPort());
    await handle.killIsolate("nav");
    expect(await minting).toBe("page isolate killed (nav)");
    reply(late);
    await vi.advanceTimersByTimeAsync(0);
    expect(late[Symbol.dispose]).toHaveBeenCalledTimes(1);
  });

  it("passes a reply on as plain data, without the child reply's disposer", async () => {
    const { handle, session } = hungChild(KILL_FAILS);
    const opened = await handle.openSession({ upstream: () => {} });
    const dispose = vi.fn();
    const reply = { console: [] };
    Object.defineProperty(reply, Symbol.dispose, { value: dispose, configurable: true });
    session.call.mockImplementationOnce(async () => reply);
    const forwarded = await opened.call("drainConsole", {}, { t: 0 });
    expect(forwarded).toEqual({ console: [] });
    expect(Object.hasOwn(forwarded, Symbol.dispose)).toBe(false);
    expect(dispose).toHaveBeenCalledTimes(1);
  });

  it("disposes the child stubs with their wrappers", async () => {
    const { handle, session, port } = hungChild(KILL_FAILS);
    const opened = await handle.openSession({ upstream: () => {} });
    const renderPort = await opened.makeRenderPort();
    renderPort[Symbol.dispose]();
    expect(port[Symbol.dispose]).toHaveBeenCalledTimes(1);
    opened[Symbol.dispose]();
    expect(session[Symbol.dispose]).toHaveBeenCalledTimes(1);
    expect(await rejection(opened.call("drainConsole", {}, { t: 0 }))).toBe(
      "PageScript session already released",
    );
  });

  it("disposes the wrappers' child stubs and the entrypoint with the handle", async () => {
    const { handle, entrypoint, session, port } = hungChild(KILL_FAILS);
    const opened = await handle.openSession({ upstream: () => {} });
    await opened.makeRenderPort();
    await handle.killIsolate("nav");
    handle[Symbol.dispose]();
    expect(session[Symbol.dispose]).toHaveBeenCalledTimes(1);
    expect(port[Symbol.dispose]).toHaveBeenCalledTimes(1);
    expect(entrypoint[Symbol.dispose]).toHaveBeenCalledTimes(1);
    opened[Symbol.dispose]();
    expect(session[Symbol.dispose]).toHaveBeenCalledTimes(1);
  });
});

function hungWorker(kill: (reason?: string) => Promise<unknown>) {
  const session = {
    start: vi.fn(NEVER),
    deliverMessage: vi.fn(NEVER),
    close: vi.fn(NEVER),
    [Symbol.dispose]: vi.fn(),
  };
  const entrypoint = {
    openSession: vi.fn(async () => session),
    killIsolate: vi.fn(kill),
    [Symbol.dispose]: vi.fn(),
  };
  const handle = new WorkerIsolateHandle(
    // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- fakes cover the calls made.
    entrypoint as unknown as Fetcher<DedicatedWorkerEntrypointStub>,
  );
  return { handle, entrypoint, session };
}

describe("hosted dedicated worker isolate", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("does not hand the engine the child's session stub", async () => {
    const { handle, session } = hungWorker(KILL_FAILS);
    const opened = await handle.openSession({ upstream: () => {} });
    expect(opened).not.toBe(session);
  });

  it("rejects session calls in flight at the kill", async () => {
    const { handle } = hungWorker(KILL_FAILS);
    const opened = await handle.openSession({ upstream: () => {} });
    const delivering = rejection(opened.deliverMessage("x"));
    const closing = rejection(opened.close());
    await handle.killIsolate("parent navigate");
    expect(await delivering).toBe("worker isolate killed (parent navigate)");
    expect(await closing).toBe("worker isolate killed (parent navigate)");
  });

  it("settles the kill and rejects in-flight calls when the kill reply is lost", async () => {
    const { handle } = hungWorker(NEVER);
    const opened = await handle.openSession({ upstream: () => {} });
    const delivering = rejection(opened.deliverMessage("x"));
    const killing = handle.killIsolate("terminate");
    expect(await settledWithin(killing, KILL_REPLY_WAIT_MS - 1)).toBe(false);
    expect(await settledWithin(killing, 1)).toBe(true);
    expect(await delivering).toBe("worker isolate killed (terminate)");
  });

  it("kills the child once", async () => {
    const { handle, entrypoint } = hungWorker(KILL_FAILS);
    await Promise.all([handle.killIsolate("a"), handle.killIsolate("b")]);
    expect(entrypoint.killIsolate).toHaveBeenCalledTimes(1);
    expect(entrypoint.killIsolate).toHaveBeenCalledWith("a");
  });

  it("passes the start reply on as plain data", async () => {
    const { handle, session } = hungWorker(KILL_FAILS);
    const opened = await handle.openSession({ upstream: () => {} });
    const dispose = vi.fn();
    const reply = { ok: true };
    Object.defineProperty(reply, Symbol.dispose, { value: dispose, configurable: true });
    session.start.mockImplementationOnce(async () => reply);
    // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- start params are not read.
    const started = await opened.start({} as unknown as WorkerStartParams);
    expect(started).toEqual({ ok: true });
    expect(Object.hasOwn(started, Symbol.dispose)).toBe(false);
    expect(dispose).toHaveBeenCalledTimes(1);
  });

  it("disposes the session stub and the entrypoint with the handle", async () => {
    const { handle, entrypoint, session } = hungWorker(KILL_FAILS);
    const opened = await handle.openSession({ upstream: () => {} });
    await handle.killIsolate("terminate");
    handle[Symbol.dispose]();
    expect(session[Symbol.dispose]).toHaveBeenCalledTimes(1);
    expect(entrypoint[Symbol.dispose]).toHaveBeenCalledTimes(1);
    expect(await rejection(opened.deliverMessage("x"))).toBe("worker isolate killed (terminate)");
    opened[Symbol.dispose]();
    expect(session[Symbol.dispose]).toHaveBeenCalledTimes(1);
  });
});
