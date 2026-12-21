// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import type { DomHandle } from "../../core/pkg/kitesurf_core";
import {
  enqueueAppendChild,
  enqueueCreateElement,
  flushPendingAttrWrite,
  flushWriteBuffer,
  installWriteBatch,
  lookupPendingParent,
} from "../src/write-batch.js";

function makeFakeHandle() {
  let nextExternal = 100;
  let applyCalls = 0;
  let attrCalls = 0;
  const proto = {
    applyBinaryOps(_data: Uint8Array): number {
      applyCalls++;
      return 0;
    },
    reserveNodeIds(count: number): number {
      const start = nextExternal;
      nextExternal += count;
      return start;
    },
    getAttribute(_nodeId: number, _name: string): string | null {
      attrCalls++;
      return null;
    },
    free(): void {},
  };
  const handle = Object.create(proto) as DomHandle;
  return {
    handle,
    mintExternal(): number {
      return nextExternal++;
    },
    get applyCalls(): number {
      return applyCalls;
    },
    get attrCalls(): number {
      return attrCalls;
    },
  };
}

describe("write-batch pending created ID tracking", () => {
  it("tracks exact created ranges across non-contiguous Rust-minted IDs", () => {
    const fake = makeFakeHandle();
    installWriteBatch(fake.handle);

    // Reserve chunk [100, 356), consume 100, then flush.
    const first = enqueueCreateElement("div");
    expect(first).toBe(100);
    flushWriteBuffer();
    expect(fake.applyCalls).toBe(1);

    // Rust mints an attached node above the reserved chunk (simulating innerHTML/cloneNode).
    const parsedId = fake.mintExternal();
    expect(parsedId).toBe(356);

    // Next batched create consumes 101 from the reserved chunk.
    const pendingId = enqueueCreateElement("span");
    expect(pendingId).toBe(101);
    expect(lookupPendingParent(pendingId)).toBe(-1);
    // Higher Rust-minted ID must NOT be misclassified as pending-created.
    expect(lookupPendingParent(parsedId)).toBeUndefined();

    // Reading an attribute on parsedId must not flush pendingId.
    flushPendingAttrWrite(parsedId);
    expect(fake.applyCalls).toBe(1);

    // Roll over the rest of chunk [102..355] into a second chunk starting at 357.
    let lastInFirstChunk = 0;
    for (let i = 102; i < 356; i++) {
      lastInFirstChunk = enqueueCreateElement("i");
    }
    expect(lastInFirstChunk).toBe(355);
    const firstInSecondChunk = enqueueCreateElement("b");
    expect(firstInSecondChunk).toBe(357);

    // Both chunks are pending-created, while parsedId (356) in the gap is NOT.
    expect(lookupPendingParent(lastInFirstChunk)).toBe(-1);
    expect(lookupPendingParent(firstInSecondChunk)).toBe(-1);
    expect(lookupPendingParent(parsedId)).toBeUndefined();

    // Appending a pending child records its parent without flushing.
    enqueueAppendChild(parsedId, firstInSecondChunk);
    expect(lookupPendingParent(firstInSecondChunk)).toBe(parsedId);
    expect(fake.applyCalls).toBe(1);

    // Flushing clears pending trackers cleanly.
    flushWriteBuffer();
    expect(fake.applyCalls).toBe(2);
    expect(lookupPendingParent(firstInSecondChunk)).toBeUndefined();
    fake.handle.free();
  });
});
