// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { spawnDedicatedWorker } from "../src/eval/dedicated-worker.ts";
import type { WorkerIsolateSpec } from "../src/eval/page-isolate-host.ts";

function rpcStub<T extends object>(methods: T): T {
  return Object.assign(() => {}, methods);
}

function harness(
  opts: { openError?: Error; deliverError?: Error; hosted?: boolean; closeNever?: boolean } = {},
) {
  const kills: string[] = [];
  const specs: WorkerIsolateSpec[] = [];
  const counts = { loads: 0, sessionDisposed: 0, hostDisposed: 0 };
  const session = rpcStub({
    start: async () => ({ ok: true }),
    deliverMessage: async () => {
      if (opts.deliverError) throw opts.deliverError;
    },
    close: () => (opts.closeNever ? new Promise<void>(() => {}) : Promise.resolve()),
    [Symbol.dispose]: () => {
      counts.sessionDisposed++;
    },
  });
  const entrypoint = {
    openSession: async () => {
      if (opts.openError) throw opts.openError;
      return session;
    },
    killIsolate: async (reason: string) => {
      kills.push(reason);
    },
  };
  const env = {
    LOADER: {
      load: () => {
        counts.loads++;
        return { getEntrypoint: () => entrypoint };
      },
    },
  };
  // The host export returns a pipelined promise: callable at once, and awaitable for the handle.
  const PageIsolateHost = {
    openWorker: (spec: WorkerIsolateSpec) => {
      specs.push(spec);
      const handle = rpcStub({
        ...entrypoint,
        [Symbol.dispose]: () => {
          counts.hostDisposed++;
        },
      });
      return Object.assign(Promise.resolve(handle), handle);
    },
  };
  const ctx = {
    exports: { PageScriptTail: () => ({}), ...(opts.hosted ? { PageIsolateHost } : {}) },
  };
  const handle = spawnDedicatedWorker(
    // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial WorkerLoader fixture.
    env as unknown as { LOADER: WorkerLoader },
    // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial loader context fixture.
    ctx as unknown as ExecutionContext,
    {
      connectionId: "c1",
      cookieKey: "k1",
      label: "worker-1",
      origin: "https://example.test",
      creatorUrl: "https://example.test/",
      frameId: "f1",
      loaderId: "l1",
      extraHeaders: {},
      cpuMs: 1_000,
      source: "postMessage(1)",
      imports: [],
      sandboxOutbound: {
        loaded: () => ({}),
        session: () => ({ outbound: async () => new Response(null), cancelBodies() {} }),
      } as never,
      onUpstream: () => {},
    },
  );
  return { handle, kills, specs, counts };
}

describe("dedicated worker teardown", () => {
  it("kills a live worker", async () => {
    const { handle, kills } = harness();
    await handle.deliverMessage("x");
    await handle.terminate("parent navigate");
    expect(kills).toEqual(["parent navigate"]);
  });

  it("disposes the session stub, or it holds the worker's isolate until the connection ends", async () => {
    const { handle, counts } = harness();
    await handle.deliverMessage("x");
    await handle.terminate("parent navigate");
    expect(counts.sessionDisposed).toBe(1);
  });

  it("does not kill a worker whose session never opened", async () => {
    const { handle, kills } = harness({
      openError: new Error("Too many dynamic workers are starting concurrently."),
    });
    await expect(handle.deliverMessage("x")).rejects.toThrow(/starting concurrently/);
    await handle.terminate("start failed");
    expect(kills, "a kill would start the isolate only to abort it").toEqual([]);
  });

  it("does not kill a worker evicted while it was busy", async () => {
    const { handle, kills } = harness({ deliverError: new Error("Too many dynamic workers.") });
    await expect(handle.deliverMessage("x")).rejects.toThrow(/Too many dynamic workers/);
    await handle.terminate("delivery failed");
    expect(kills).toEqual([]);
  });

  it("does not kill a worker the platform already ended", async () => {
    const { handle, kills } = harness();
    await handle.deliverMessage("x");
    await handle.terminate("cpu limit", { gone: true });
    expect(kills).toEqual([]);
  });

  it("loads through PageIsolateHost and ends its request once the worker is killed", async () => {
    const { handle, kills, specs, counts } = harness({ hosted: true });
    await handle.deliverMessage("x");
    expect(counts.loads, "the connection's request must not own the worker").toBe(0);
    expect(specs).toHaveLength(1);
    const [spec] = specs;
    expect(Object.keys(spec?.code.modules ?? {})).toEqual(["worker.js", "__ks_worker_script.js"]);
    expect(spec?.props.KS_TAIL_TOKEN).toEqual(expect.any(String));
    await handle.terminate("parent navigate");
    expect(kills).toEqual(["parent navigate"]);
    expect(counts.sessionDisposed).toBe(1);
    expect(counts.hostDisposed).toBe(1);
  });

  it("releases the session and the host request when close never replies", async () => {
    vi.useFakeTimers();
    try {
      const { handle, kills, counts } = harness({ hosted: true, closeNever: true });
      await handle.deliverMessage("x");
      const terminating = handle.terminate("parent navigate");
      await vi.advanceTimersByTimeAsync(999);
      expect(counts.sessionDisposed).toBe(0);
      expect(kills).toEqual([]);
      await vi.advanceTimersByTimeAsync(1);
      await terminating;
      expect(counts.sessionDisposed).toBe(1);
      expect(kills).toEqual(["parent navigate"]);
      expect(counts.hostDisposed).toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("collects garbage once a terminated worker is torn down", async () => {
    // Only Date is fake: the gc throttle is module state, so start well clear of it.
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(Date.UTC(2026, 0, 1, 1));
    const gc = vi.fn();
    vi.stubGlobal("gc", gc);
    try {
      const { handle, kills } = harness();
      await handle.deliverMessage("x");
      await handle.terminate("worker.terminate()");
      expect(kills).toEqual(["worker.terminate()"]);
      expect(gc).toHaveBeenCalledTimes(1);
    } finally {
      vi.unstubAllGlobals();
      vi.useRealTimers();
    }
  });
});
