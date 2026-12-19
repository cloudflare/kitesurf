// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Engine replies give due page tasks a bounded number of task turns, but skip the
// turn when no page task is due. Each turn is a native setTimeout(0) round trip.
// The page-script modules load through vi.importActual: engine's tsconfig must not type-check them.

import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

const hoisted = vi.hoisted(() => ({
  pageTurns: 0,
  bridgeJobs: 0,
}));

vi.mock("../../page-script/src/wasm-glue.js", () => ({
  ks_bridge_ever_minted: () => true,
  ks_run_page_jobs: () => {
    hoisted.bridgeJobs++;
  },
}));

vi.mock("../../page-script/src/dom-shim.js", () => ({
  setAnimationTaskScheduler: () => {},
  setModelContextTaskScheduler: () => {},
  setWrapperSweepScheduler: () => {},
}));

vi.mock("../../page-script/src/intersection-observer.ts", () => ({
  installIntersectionObserver: () => {},
  recheckIntersectionObservers: () => {},
}));

vi.mock("../../page-script/src/native-scheduling.ts", async (importOriginal) => {
  const actual = (await importOriginal()) as any;
  return {
    ...actual,
    yieldToPageTasks: (ms?: number) => {
      hoisted.pageTurns++;
      return actual.yieldToPageTasks(ms);
    },
  };
});

let pageTasks: any;
const realSetTimeout = globalThis.setTimeout;
const realClearTimeout = globalThis.clearTimeout;
const realSetInterval = globalThis.setInterval;
const realClearInterval = globalThis.clearInterval;

beforeAll(async () => {
  pageTasks = await vi.importActual("../../page-script/src/page-tasks.ts");
  // Route page timers through the wheel, as page-script does for a real page.
  pageTasks.installPageTaskGlobals(null, () => {});
});

beforeEach(() => {
  hoisted.pageTurns = 0;
  hoisted.bridgeJobs = 0;
});

afterEach(async () => {
  // Leave no wheel entry behind for the next case.
  for (let i = 0; i < 8 && pageTasks.pageTimerDueWithin(0); i++) {
    await pageTasks.yieldToDuePageTasks(1);
  }
});

describe("yieldToDuePageTasks", () => {
  it("skips the task turn when no page task is due", async () => {
    await pageTasks.yieldToDuePageTasks(3);
    expect(hoisted.pageTurns).toBe(0);
    // The skipped turn's remaining effect, the boa job drain, still runs.
    expect(hoisted.bridgeJobs).toBeGreaterThan(0);
  });

  it("does not wait for a timer that is not yet due", async () => {
    let fired = false;
    const id = globalThis.setTimeout(() => {
      fired = true;
    }, 60_000);
    try {
      await pageTasks.yieldToDuePageTasks(3);
      expect(hoisted.pageTurns).toBe(0);
      expect(fired).toBe(false);
    } finally {
      globalThis.clearTimeout(id);
    }
  });

  it("still yields to a due timer before returning", async () => {
    let fired = false;
    globalThis.setTimeout(() => {
      fired = true;
    }, 0);
    await pageTasks.yieldToDuePageTasks(3);
    expect(fired).toBe(true);
    expect(hoisted.pageTurns).toBeGreaterThan(0);
    expect(hoisted.pageTurns).toBeLessThanOrEqual(3);
  });

  it("yields to a timer scheduled by a pending microtask", async () => {
    let fired = false;
    void Promise.resolve().then(() =>
      globalThis.setTimeout(() => {
        fired = true;
      }, 0),
    );
    await pageTasks.yieldToDuePageTasks(3);
    expect(fired).toBe(true);
    expect(hoisted.pageTurns).toBeGreaterThan(0);
  });

  it("lets a microtask chain longer than the settle drain finish", async () => {
    let finished = false;
    void (async () => {
      for (let i = 0; i < 200; i++) await null;
      finished = true;
    })();
    await pageTasks.yieldToDuePageTasks(3);
    expect(finished).toBe(true);
    expect(hoisted.pageTurns).toBe(0);
  });

  it("treats a queued port task as due", async () => {
    let ran = false;
    pageTasks.queuePortTask(() => {
      ran = true;
    });
    await pageTasks.yieldToDuePageTasks(3);
    expect(ran).toBe(true);
    expect(hoisted.pageTurns).toBeGreaterThan(0);
  });

  it("leaves the boa job drain to a paused pump", async () => {
    const resume = await pageTasks.pausePageTaskPump();
    try {
      await pageTasks.yieldToDuePageTasks(3);
      expect(hoisted.pageTurns).toBe(0);
      expect(hoisted.bridgeJobs).toBe(0);
    } finally {
      resume();
    }
  });

  it("takes no task turn for a due task while the pump is paused", async () => {
    let ran = false;
    const resume = await pageTasks.pausePageTaskPump();
    try {
      pageTasks.queuePortTask(() => {
        ran = true;
      });
      expect(pageTasks.pageTimerDueWithin(0)).toBe(true);
      await pageTasks.yieldToDuePageTasks(3);
      expect(hoisted.pageTurns).toBe(0);
      expect(ran).toBe(false);
    } finally {
      resume();
    }
    await pageTasks.yieldToDuePageTasks(3);
    expect(ran).toBe(true);
  });

  it("caps an endless zero-delay chain at maxTurns", async () => {
    let running = true;
    let level = 0;
    const step = () => {
      level++;
      if (running) globalThis.setTimeout(step, 0);
    };
    globalThis.setTimeout(step, 0);
    try {
      await pageTasks.yieldToDuePageTasks(3);
      expect(hoisted.pageTurns).toBe(3);
      expect(level).toBeGreaterThan(0);
    } finally {
      running = false;
    }
  });
});

describe("pumpAnimationFrames cadence", () => {
  const rafGlobal = globalThis as typeof globalThis & {
    requestAnimationFrame: (callback: (time: number) => void) => number;
    cancelAnimationFrame: (id: number) => void;
  };
  let cadenceClock = 1_000_000;

  it("keeps self-driven chained rAF on the full 16ms cadence", () => {
    cadenceClock += 100_000;
    let now = cadenceClock;
    const nowSpy = vi.spyOn(Date, "now").mockImplementation(() => now);
    let secondFired = false;
    let firstId = 0;
    let secondId = 0;
    try {
      firstId = rafGlobal.requestAnimationFrame(() => {
        secondId = rafGlobal.requestAnimationFrame(() => {
          secondFired = true;
        });
      });
      now += 16;
      expect(pageTasks.pumpAnimationFrames()).toBe(1);
      expect(secondFired).toBe(false);

      // The 4ms jitter slack belongs to external drivers, not self-driven rAF.
      now += 12;
      expect(pageTasks.pumpAnimationFrames()).toBe(0);
      expect(secondFired).toBe(false);

      now += 3;
      expect(pageTasks.pumpAnimationFrames()).toBe(0);
      expect(secondFired).toBe(false);

      now += 1;
      expect(pageTasks.pumpAnimationFrames()).toBe(1);
      expect(secondFired).toBe(true);
    } finally {
      if (firstId) rafGlobal.cancelAnimationFrame(firstId);
      if (secondId) rafGlobal.cancelAnimationFrame(secondId);
      nowSpy.mockRestore();
    }
  });

  it("retains the 4ms jitter slack for external frame drivers", () => {
    cadenceClock += 100_000;
    let now = cadenceClock;
    const nowSpy = vi.spyOn(Date, "now").mockImplementation(() => now);
    let secondFired = false;
    let firstId = 0;
    let secondId = 0;
    try {
      pageTasks.beginRafDriverTurn(16);
      firstId = rafGlobal.requestAnimationFrame(() => {
        secondId = rafGlobal.requestAnimationFrame(() => {
          secondFired = true;
        });
      });
      now += 16;
      expect(pageTasks.pumpAnimationFrames()).toBe(1);
      expect(secondFired).toBe(false);

      now += 12;
      pageTasks.beginRafDriverTurn(16);
      expect(pageTasks.pumpAnimationFrames()).toBe(1);
      expect(secondFired).toBe(true);
    } finally {
      pageTasks.endRafDriverTurn();
      if (firstId) rafGlobal.cancelAnimationFrame(firstId);
      if (secondId) rafGlobal.cancelAnimationFrame(secondId);
      nowSpy.mockRestore();
    }
  });

  it("lets an external driver start the next frame immediately after an overrun frame", () => {
    cadenceClock += 100_000;
    let now = cadenceClock;
    const nowSpy = vi.spyOn(Date, "now").mockImplementation(() => now);
    let secondFired = false;
    let firstId = 0;
    let secondId = 0;
    try {
      pageTasks.beginRafDriverTurn(16);
      firstId = rafGlobal.requestAnimationFrame(() => {
        now += 40;
        secondId = rafGlobal.requestAnimationFrame(() => {
          secondFired = true;
        });
      });
      now += 16;
      expect(pageTasks.pumpAnimationFrames()).toBe(1);
      expect(secondFired).toBe(false);

      // Next driver turn runs immediately without sleeping another 16ms after an overrun frame.
      pageTasks.beginRafDriverTurn(16);
      expect(pageTasks.pumpAnimationFrames()).toBe(1);
      expect(secondFired).toBe(true);
    } finally {
      pageTasks.endRafDriverTurn();
      if (firstId) rafGlobal.cancelAnimationFrame(firstId);
      if (secondId) rafGlobal.cancelAnimationFrame(secondId);
      nowSpy.mockRestore();
    }
  });
});

describe("pumpDuePageTasks driver turns", () => {
  const rafGlobal = globalThis as typeof globalThis & {
    requestAnimationFrame: (callback: (time: number) => void) => number;
    cancelAnimationFrame: (id: number) => void;
  };
  let driverClock = 2_000_000;

  it("runs a due driver rAF batch after a slow timer overruns the pump budget", async () => {
    driverClock += 100_000;
    let now = driverClock;
    const nowSpy = vi.spyOn(Date, "now").mockImplementation(() => now);
    let rafFired = false;
    let rafId = 0;
    try {
      globalThis.setTimeout(() => {
        now += 60;
      }, 0);
      pageTasks.beginRafDriverTurn(16);
      rafId = rafGlobal.requestAnimationFrame(() => {
        rafFired = true;
      });
      const result = await pageTasks.pumpDuePageTasks();
      expect(rafFired).toBe(true);
      expect(result.pumped).toBe(2);
    } finally {
      pageTasks.endRafDriverTurn();
      if (rafId) rafGlobal.cancelAnimationFrame(rafId);
      nowSpy.mockRestore();
    }
  });

  it("still skips the rAF batch after a slow timer without a driver turn", async () => {
    driverClock += 100_000;
    let now = driverClock;
    const nowSpy = vi.spyOn(Date, "now").mockImplementation(() => now);
    let rafFired = false;
    let rafId = 0;
    try {
      globalThis.setTimeout(() => {
        now += 60;
      }, 0);
      rafId = rafGlobal.requestAnimationFrame(() => {
        rafFired = true;
      });
      const result = await pageTasks.pumpDuePageTasks();
      expect(rafFired).toBe(false);
      expect(result.pumped).toBe(1);
    } finally {
      if (rafId) rafGlobal.cancelAnimationFrame(rafId);
      nowSpy.mockRestore();
    }
  });

  it("refreshes the driver timestamp after a slow driver rAF callback finishes", () => {
    driverClock += 100_000;
    let now = driverClock;
    const nowSpy = vi.spyOn(Date, "now").mockImplementation(() => now);
    let firstId = 0;
    let secondId = 0;
    let secondFired = false;
    try {
      pageTasks.beginRafDriverTurn(16);
      firstId = rafGlobal.requestAnimationFrame(() => {
        now += 40;
        secondId = rafGlobal.requestAnimationFrame(() => {
          secondFired = true;
        });
      });
      now += 16;
      expect(pageTasks.pumpAnimationFrames()).toBe(1);
      expect(secondFired).toBe(false);

      // 16ms after completion stays inside the 32ms driver grace window.
      now += 16;
      expect(pageTasks.pumpAnimationFrames()).toBe(0);
      expect(secondFired).toBe(false);

      // 32ms after completion the grace window has expired, so fallback runs.
      now += 16;
      expect(pageTasks.pumpAnimationFrames()).toBe(1);
      expect(secondFired).toBe(true);
    } finally {
      pageTasks.endRafDriverTurn();
      if (firstId) rafGlobal.cancelAnimationFrame(firstId);
      if (secondId) rafGlobal.cancelAnimationFrame(secondId);
      nowSpy.mockRestore();
    }
  });
});

afterAll(() => {
  globalThis.setTimeout = realSetTimeout;
  globalThis.clearTimeout = realClearTimeout;
  globalThis.setInterval = realSetInterval;
  globalThis.clearInterval = realClearInterval;
});
