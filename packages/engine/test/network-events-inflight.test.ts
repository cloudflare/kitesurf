// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, describe, expect, it } from "vitest";

import { NetworkEventTracker, isolateRetainedBodyBytesTotal } from "../src/cdp/network-events.ts";

const MAX_RETAINED_REQUESTS = 500;

const live: NetworkEventTracker[] = [];

afterEach(() => {
  while (live.length > 0) {
    const tracker = live.pop();
    if (tracker !== undefined) tracker.dispose();
  }
  expect(isolateRetainedBodyBytesTotal(), "each test must hand its bytes back").toBe(0);
});

function newTracker(): NetworkEventTracker {
  const tracker = new NetworkEventTracker(() => {}, "conn-inflight");
  live.push(tracker);
  return tracker;
}

function startRequest(tracker: NetworkEventTracker, name: string, requestId?: string): string {
  return tracker.beginRequest({
    requestId,
    url: `https://example.test/${name}`,
    method: "GET",
    headers: {},
    type: "XHR",
    initiator: { type: "other" },
    loaderId: "loader-1",
    frameId: "frame-1",
  });
}

function finishRequest(tracker: NetworkEventTracker, id: string, body?: string): void {
  tracker.completeRequest(id, {
    url: `https://example.test/${id}`,
    status: 200,
    statusText: "OK",
    headers: {},
    mimeType: "application/json",
    bodyLength: body?.length ?? 2,
    body,
  });
}

function at(ids: readonly string[], index: number): string {
  const id = ids[index];
  if (id === undefined) throw new Error(`no request id at index ${index}`);
  return id;
}

describe("NetworkEventTracker in-flight tracking", () => {
  it("returns getInFlight() to 0 when >500 concurrent requests evict early entries", () => {
    const tracker = newTracker();
    const total = MAX_RETAINED_REQUESTS + 50;
    const ids: string[] = [];

    for (let i = 0; i < total; i++) {
      ids.push(startRequest(tracker, `concurrent-${i}`));
    }

    expect(tracker.retainedRequestCount()).toBe(MAX_RETAINED_REQUESTS);
    expect(tracker.getInFlight()).toBe(total);
    expect(tracker.knowsRequest(at(ids, 0))).toBe(false);
    expect(tracker.knowsRequest(at(ids, total - 1))).toBe(true);

    // Finish evicted entries via both completeRequest and failRequest.
    for (let i = 0; i < 25; i++) {
      finishRequest(tracker, at(ids, i));
    }
    for (let i = 25; i < 50; i++) {
      tracker.failRequest(at(ids, i), "net::ERR_FAILED");
    }
    expect(tracker.getInFlight()).toBe(MAX_RETAINED_REQUESTS);

    for (let i = 50; i < total; i++) {
      finishRequest(tracker, at(ids, i));
    }
    expect(tracker.getInFlight()).toBe(0);
  });

  it("prefers evicting completed records before still-in-flight requests", () => {
    const tracker = newTracker();
    tracker.setEnabled(undefined, true);

    const longLived = startRequest(tracker, "long-lived");
    const completedIds: string[] = [];
    for (let i = 0; i < MAX_RETAINED_REQUESTS + 50; i++) {
      const id = startRequest(tracker, `short-${i}`);
      finishRequest(tracker, id, "{}");
      completedIds.push(id);
    }

    expect(tracker.retainedRequestCount()).toBe(MAX_RETAINED_REQUESTS);
    expect(tracker.getInFlight()).toBe(1);
    expect(tracker.knowsRequest(longLived)).toBe(true);
    expect(tracker.knowsRequest(at(completedIds, 0))).toBe(false);

    finishRequest(tracker, longLived, '{"ok":true}');
    expect(tracker.getInFlight()).toBe(0);
    expect(tracker.getResponseBody(longLived)).toEqual({
      body: '{"ok":true}',
      base64Encoded: false,
    });
  });

  it("never underflows getInFlight() on duplicate completeRequest or failRequest calls", () => {
    const tracker = newTracker();
    const a = startRequest(tracker, "dup-a");
    const b = startRequest(tracker, "dup-b");
    expect(tracker.getInFlight()).toBe(2);

    finishRequest(tracker, a);
    finishRequest(tracker, a);
    tracker.failRequest(a, "net::ERR_ABORTED");
    expect(tracker.getInFlight()).toBe(1);

    tracker.failRequest(b, "net::ERR_FAILED");
    tracker.failRequest(b, "net::ERR_FAILED");
    finishRequest(tracker, b);
    expect(tracker.getInFlight()).toBe(0);

    finishRequest(tracker, "unknown-request");
    tracker.failRequest("unknown-request", "net::ERR_FAILED");
    expect(tracker.getInFlight()).toBe(0);
  });

  it("ignores duplicate completions for evicted in-flight requests", () => {
    const tracker = newTracker();
    const total = MAX_RETAINED_REQUESTS + 2;
    const ids: string[] = [];

    for (let i = 0; i < total; i++) {
      ids.push(startRequest(tracker, `evicted-dup-${i}`));
    }
    const evicted = at(ids, 0);
    expect(tracker.knowsRequest(evicted)).toBe(false);
    expect(tracker.getInFlight()).toBe(total);

    finishRequest(tracker, evicted);
    finishRequest(tracker, evicted);
    tracker.failRequest(evicted, "net::ERR_FAILED");
    expect(tracker.getInFlight()).toBe(total - 1);

    for (let i = 1; i < total; i++) {
      finishRequest(tracker, at(ids, i));
    }
    expect(tracker.getInFlight()).toBe(0);
  });

  it("replaces a retained record when beginRequest reuses its request id", () => {
    const tracker = newTracker();
    tracker.setEnabled(undefined, true);

    const id = startRequest(tracker, "reused-first", "reused-id");
    finishRequest(tracker, id, '{"first":true}');
    expect(tracker.getInFlight()).toBe(0);
    expect(tracker.getResponseBody(id)).not.toBeNull();

    startRequest(tracker, "reused-second", id);
    expect(tracker.retainedRequestCount()).toBe(1);
    expect(tracker.getInFlight()).toBe(1);
    expect(tracker.getResponseBody(id)).toBeNull();

    // A stale completed entry would make eviction drop the live replacement first.
    const others: string[] = [];
    for (let i = 0; i < MAX_RETAINED_REQUESTS; i++) {
      const other = startRequest(tracker, `reused-filler-${i}`);
      finishRequest(tracker, other, "{}");
      others.push(other);
    }
    expect(tracker.retainedRequestCount()).toBe(MAX_RETAINED_REQUESTS);
    expect(tracker.knowsRequest(id)).toBe(true);
    expect(tracker.knowsRequest(at(others, 0))).toBe(false);

    finishRequest(tracker, id, '{"second":true}');
    expect(tracker.getInFlight()).toBe(0);
    expect(tracker.getResponseBody(id)).toEqual({ body: '{"second":true}', base64Encoded: false });
  });

  it("clears in-flight tracking on dispose", () => {
    const tracker = newTracker();
    const a = startRequest(tracker, "dispose-a");
    startRequest(tracker, "dispose-b");
    expect(tracker.getInFlight()).toBe(2);

    tracker.dispose();
    expect(tracker.getInFlight()).toBe(0);
    expect(tracker.retainedRequestCount()).toBe(0);

    finishRequest(tracker, a);
    startRequest(tracker, "after-dispose");
    expect(tracker.getInFlight()).toBe(0);
    expect(tracker.retainedRequestCount()).toBe(0);
  });
});
