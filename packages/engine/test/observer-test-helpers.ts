// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Shared harness for the ResizeObserver and IntersectionObserver engine tests.

import { vi } from "vitest";

// Vitest rejects `export const` on a hoisted value, so it is exported separately.
const mock = vi.hoisted(() => ({ ensure: 0, invalidate: 0, dom: null as unknown }));
export { mock };

vi.mock("../../page-script/src/paint.ts", () => ({
  ensurePaintDom: () => {
    mock.ensure++;
    return mock.dom;
  },
  invalidatePaintDom: () => {
    mock.invalidate++;
  },
}));

export function FakeRect(
  this: { x: number; y: number; width: number; height: number },
  x: number,
  y: number,
  width: number,
  height: number,
): void {
  Object.assign(this, { x, y, width, height });
}

export function defineEnumerableProto(prototype: object, methods: Record<string, Function>): void {
  for (const name of Object.keys(methods)) {
    Object.defineProperty(prototype, name, {
      value: methods[name],
      writable: true,
      configurable: true,
      enumerable: true,
    });
  }
}

export interface TestScheduler {
  readonly scheduled: Map<number, { callback: () => void; ms: number }>;
  readonly schedule: (callback: () => void, ms?: number) => number;
  readonly cancel: (id: unknown) => void;
  readonly runDue: (maxMs: number) => void;
  readonly flush: () => void;
}

export function createScheduler(): TestScheduler {
  const scheduled = new Map<number, { callback: () => void; ms: number }>();
  let nextTimerId = 1;
  const schedule = (callback: () => void, ms = 0): number => {
    const id = nextTimerId++;
    scheduled.set(id, { callback, ms });
    return id;
  };
  const cancel = (id: unknown): void => {
    scheduled.delete(id as number);
  };
  const runDue = (maxMs: number): void => {
    for (const [id, task] of [...scheduled]) {
      if (task.ms > maxMs) continue;
      scheduled.delete(id);
      task.callback();
    }
  };
  // Runs queued zero-delay tasks, including tasks queued by a task that just ran.
  const flush = (): void => {
    for (let round = 0; round < 20; round++) {
      const due = [...scheduled].filter(([, task]) => task.ms === 0);
      if (due.length === 0) return;
      for (const [id, task] of due) {
        scheduled.delete(id);
        task.callback();
      }
    }
  };
  return { scheduled, schedule, cancel, runDue, flush };
}
