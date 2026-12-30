// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, describe, expect, it } from "vitest";
import {
  FetchLanes,
  MAX_FETCH_LANES,
  type LaneReply,
  type LaneStub,
} from "../src/eval/fetch-lanes.ts";
import { createSandboxOutboundOverride } from "../src/eval/outbound.ts";

const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
});

function stubFetch(): Array<{ resolve(response: Response): void }> {
  const pending: Array<{ resolve(response: Response): void }> = [];
  globalThis.fetch = () => new Promise<Response>((resolve) => pending.push({ resolve }));
  return pending;
}

interface FakeLane {
  handle: LaneStub;
  sends: Array<{
    id: number;
    reply(response: Response, status?: number): void;
    replyError(error: string): void;
    fail(error: unknown): void;
  }>;
  cancels: number[];
  disposed(): boolean;
}

function fakeLane(): FakeLane {
  const sends: FakeLane["sends"] = [];
  const cancels: number[] = [];
  let disposed = false;
  const handle: LaneStub = {
    send(id) {
      return new Promise<LaneReply>((resolve, reject) => {
        sends.push({
          id,
          reply: (response, status = response.status) => resolve({ status, response }),
          replyError: (error) => resolve({ error }),
          fail: reject,
        });
      });
    },
    cancel(id) {
      cancels.push(id);
    },
    [Symbol.dispose]: () => {
      disposed = true;
    },
  };
  return { handle, sends, cancels, disposed: () => disposed };
}

function pool(opened: FakeLane[], maxLanes = MAX_FETCH_LANES): FetchLanes {
  return new FetchLanes(async () => {
    const lane = fakeLane();
    opened.push(lane);
    return lane.handle;
  }, maxLanes);
}

function get(lanes: FetchLanes, path: string, signal?: AbortSignal): Promise<Response> {
  const url = `https://page.test/${path}`;
  if (signal) return lanes.run(signal, (via) => via(new Request(url, { signal })));
  return lanes.run(null, (via) => via(new Request(url)));
}

function occupyDirect(lanes: FetchLanes): void {
  for (let i = 0; i < 6; i++) void get(lanes, `direct-${i}`);
}

async function flush(): Promise<void> {
  for (let i = 0; i < 50; i++) await Promise.resolve();
}

describe("fetch lanes", () => {
  it("opens lanes on demand and falls back when opening fails", async () => {
    const pending = stubFetch();
    const two: FakeLane[] = [];
    const thirteen = pool(two);
    for (let i = 0; i < 13; i++) void get(thirteen, String(i));
    await flush();
    expect(two.length).toBe(2);
    expect(pending.length).toBe(6);
    const pending48 = stubFetch();
    const seven: FakeLane[] = [];
    const lanes = pool(seven);
    for (let i = 0; i < 48; i++) void get(lanes, String(i));
    await flush();
    expect(seven.length).toBe(7);
    expect(pending48.length).toBe(6);
    for (const lane of seven) expect(lane.sends.length).toBeLessThanOrEqual(6);
    let lastStarted = false;
    void lanes.run(null, (via) => {
      lastStarted = true;
      return via(new Request("https://page.test/48"));
    });
    await flush();
    expect(lastStarted).toBe(false);
    pending48[0]?.resolve(new Response("ok"));
    await flush();
    expect(lastStarted).toBe(true);
    expect(pending48.length).toBe(7);
    const pendingFail = stubFetch();
    const failing = new FetchLanes(async () => {
      throw new Error("no lane");
    }, 1);
    occupyDirect(failing);
    await flush();
    let started = false;
    void failing.run(null, (via) => {
      started = true;
      return via(new Request("https://page.test/6"));
    });
    await flush();
    expect(started).toBe(false);
    pendingFail[0]?.resolve(new Response("ok"));
    await flush();
    expect(started).toBe(true);
    expect(pendingFail.length).toBe(7);
  });
  it("queues waiters, honours maxLanes zero and drops aborted waiters", async () => {
    const pending = stubFetch();
    const opened: FakeLane[] = [];
    const lanes = pool(opened, 0);
    occupyDirect(lanes);
    await flush();
    let started = false;
    void lanes.run(null, (via) => {
      started = true;
      return via(new Request("https://page.test/6"));
    });
    const controller = new AbortController();
    const reason = new Error("gone");
    const waiter = get(lanes, "wait", controller.signal);
    controller.abort(reason);
    await expect(waiter).rejects.toBe(reason);
    expect(started).toBe(false);
    expect(opened.length).toBe(0);
    pending[0]?.resolve(new Response("ok"));
    await flush();
    expect(started).toBe(true);
  });
  it("maps lane errors to TypeError and retires only a rejected send", async () => {
    const pending = stubFetch();
    const opened: FakeLane[] = [];
    const lanes = pool(opened);
    occupyDirect(lanes);
    await flush();
    const dead = get(lanes, "dead");
    await flush();
    opened[0]?.sends[0]?.replyError("connect failed");
    await expect(dead).rejects.toBeInstanceOf(TypeError);
    expect(opened[0]?.disposed()).toBe(false);
    const reuse = get(lanes, "reuse");
    await flush();
    expect(opened[0]?.sends.length).toBe(2);
    opened[0]?.sends[1]?.reply(new Response("ok"));
    await reuse;
    const odd = get(lanes, "odd");
    await flush();
    opened[0]?.sends[2]?.reply(new Response("odd", { status: 500 }), 999);
    expect((await odd).status).toBe(999);
    const broken = get(lanes, "gone");
    await flush();
    opened[0]?.sends[3]?.fail(new Error("rpc closed"));
    await expect(broken).rejects.toThrow("rpc closed");
    expect(opened[0]?.disposed()).toBe(true);
    void get(lanes, "fresh");
    await flush();
    expect(opened.length).toBe(2);
    expect(opened[1]?.sends.length).toBe(1);
  });
  it("aborts lane requests in flight, after headers, and while a lane opens", async () => {
    stubFetch();
    const opened: FakeLane[] = [];
    const lanes = pool(opened);
    occupyDirect(lanes);
    const first = new AbortController();
    const reason = new Error("stop");
    const request = get(lanes, "6", first.signal);
    await flush();
    const lane = opened[0];
    first.abort(reason);
    await expect(request).rejects.toBe(reason);
    expect(lane?.cancels).toContain(lane?.sends[0]?.id);
    const second = new AbortController();
    const streaming = get(lanes, "7", second.signal);
    await flush();
    const sent = lane?.sends[1];
    sent?.reply(new Response("ok"));
    await streaming;
    second.abort(new Error("late"));
    await flush();
    expect(lane?.cancels).toContain(sent?.id);
    let releaseOpen: ((handle: LaneStub) => void) | undefined;
    const opening = new FetchLanes(
      () =>
        new Promise<LaneStub>((resolve) => {
          releaseOpen = resolve;
        }),
      MAX_FETCH_LANES,
    );
    occupyDirect(opening);
    await flush();
    const third = new AbortController();
    const whileOpening = new Error("opening");
    const waiting = get(opening, "7", third.signal);
    third.abort(whileOpening);
    await expect(waiting).rejects.toBe(whileOpening);
    const openedLane = fakeLane();
    releaseOpen?.(openedLane.handle);
    await flush();
    void get(opening, "8");
    await flush();
    expect(openedLane.sends.length).toBe(1);
  });
  it("keeps fetchLanes out of the loaded worker props", () => {
    let loadedProps: object | undefined;
    const loaded = createSandboxOutboundOverride(
      {
        SandboxOutbound: (opts) => {
          loadedProps = opts.props;
          return {
            fetch: async () => new Response("ok"),
            connect() {
              throw new Error("connect is not used here");
            },
          };
        },
      },
      { FONT_ASSETS: { fetch: async () => new Response(null, { status: 404 }) } },
    ).loaded({ pageOrigin: "https://page.example" });
    expect(loaded).toBeDefined();
    expect(loadedProps && "fetchLanes" in loadedProps).toBe(false);
  });
});
