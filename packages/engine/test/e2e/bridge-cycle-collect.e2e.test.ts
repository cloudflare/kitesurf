// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { Page } from "@cloudflare/puppeteer";

import { targetIdForSession } from "./connect";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

// V8 GC cannot be forced here, so these tests never assert that pins or nodes are released.

type BridgeStats = {
  ccRuns: number;
  ccSkipped: number;
  ccCarried: number;
  ccWeakened: number;
  ccWeakV8: number;
  ccRevoked: number;
  ccDeadReads: number;
};

async function kitesurf(
  page: Page,
  method: "Kitesurf.getMemoryStats" | "Kitesurf.boaForceCollect",
): Promise<unknown> {
  const session = await page.createCDPSession();
  try {
    const targetId = await targetIdForSession(session);
    return await session.send(method, { targetId });
  } finally {
    await session.detach();
  }
}

function counter(source: unknown, key: keyof BridgeStats): number {
  const value: unknown =
    typeof source === "object" && source !== null ? Reflect.get(source, key) : undefined;
  if (typeof value !== "number") throw new Error(`bridge stats ${key} is not a number`);
  return value;
}

async function bridge(page: Page): Promise<BridgeStats> {
  const stats: unknown = await kitesurf(page, "Kitesurf.getMemoryStats");
  const pins: unknown =
    typeof stats === "object" && stats !== null ? Reflect.get(stats, "bridge") : undefined;
  return {
    ccRuns: counter(pins, "ccRuns"),
    ccSkipped: counter(pins, "ccSkipped"),
    ccCarried: counter(pins, "ccCarried"),
    ccWeakened: counter(pins, "ccWeakened"),
    ccWeakV8: counter(pins, "ccWeakV8"),
    ccRevoked: counter(pins, "ccRevoked"),
    ccDeadReads: counter(pins, "ccDeadReads"),
  };
}

// The second collection exercises keeper carry-over.
async function collectBoa(page: Page): Promise<void> {
  await kitesurf(page, "Kitesurf.boaForceCollect");
  await kitesurf(page, "Kitesurf.boaForceCollect");
}

const PAGE = `<div id=host></div><script>
window.v8kept = [];
</script>`;

const CYCLES = 2000;

// Runs in boa: each detached node's expando is a boa object pointing back at the node.
function makeCycles(n: number): void {
  const host = document.getElementById("host");
  if (!host) throw new Error("#host is missing");
  for (let i = 0; i < n; i++) {
    const el = document.createElement("div");
    Object.assign(el, { __fiber: { stateNode: el, i } });
    host.appendChild(el);
    host.removeChild(el);
  }
}

test("collected Wind holdings reach the page at a job boundary", async ({ page }) => {
  await setContent(page, "<p>cleanup</p>");
  await page.evaluate(`var cleaned = [];
    var registry = new FinalizationRegistry(held => cleaned.push(held));
    (function () { registry.register({}, "collected"); })()`);
  await collectBoa(page);
  await page.evaluate("0");
  expect(await page.evaluate("cleaned.join()")).toBe("collected");
});

test("the collector weakens an unheld boa<->V8 cycle", async ({ page }) => {
  await setContent(page, PAGE);
  await collectBoa(page);
  const before = await bridge(page);
  await page.evaluate(makeCycles, CYCLES);
  await kitesurf(page, "Kitesurf.boaForceCollect");
  const after = await bridge(page);
  expect(after.ccWeakened - before.ccWeakened).toBeGreaterThanOrEqual(CYCLES);
  expect(after.ccWeakV8).toBeGreaterThanOrEqual(CYCLES);
});

test("reading a kept cycle makes its component strong again", async ({ page }) => {
  await setContent(page, PAGE);
  await page.evaluate((n: number) => {
    const kept: unknown = Reflect.get(window, "v8kept");
    const host = document.getElementById("host");
    if (!Array.isArray(kept) || !host) throw new Error("page fixture is missing");
    for (let i = 0; i < n; i++) {
      const el = document.createElement("div");
      Object.assign(el, { __fiber: { stateNode: el, i } });
      host.appendChild(el);
      host.removeChild(el);
      kept.push(el);
    }
  }, 20);
  await collectBoa(page);
  const before = await bridge(page);
  expect(before.ccWeakV8).toBeGreaterThan(0);
  const ok = await page.evaluate(() => {
    const kept: unknown = Reflect.get(window, "v8kept");
    if (!Array.isArray(kept)) return false;
    const el: unknown = kept[0];
    if (typeof el !== "object" || el === null) return false;
    const fiber: unknown = Reflect.get(el, "__fiber");
    return (
      typeof fiber === "object" &&
      fiber !== null &&
      Reflect.get(fiber, "stateNode") === el &&
      Reflect.get(fiber, "i") === 0
    );
  });
  expect(ok).toBe(true);
  const after = await bridge(page);
  expect(after.ccRevoked).toBeGreaterThan(before.ccRevoked);
  expect(after.ccDeadReads).toBe(0);
});

test("the collector weakens and restores a Wind Date<->V8 cycle", async ({ page }) => {
  await setContent(page, PAGE);
  await collectBoa(page);
  const before = await bridge(page);
  await page.evaluate((n: number) => {
    const host = document.getElementById("host");
    if (!host) throw new Error("#host is missing");
    for (let i = 0; i < n; i++) {
      const el = document.createElement("div");
      const date = new Date(1000 + i);
      Object.assign(el, { __date: date });
      Object.assign(date, { owner: el });
      host.appendChild(el);
      host.removeChild(el);
    }
  }, CYCLES);
  await kitesurf(page, "Kitesurf.boaForceCollect");
  const after = await bridge(page);
  expect(after.ccWeakened - before.ccWeakened).toBeGreaterThanOrEqual(CYCLES);
  expect(after.ccWeakV8).toBeGreaterThanOrEqual(CYCLES);
  await page.evaluate((n: number) => {
    const kept: unknown = Reflect.get(window, "v8kept");
    const host = document.getElementById("host");
    if (!Array.isArray(kept) || !host) throw new Error("page fixture is missing");
    for (let i = 0; i < n; i++) {
      const el = document.createElement("div");
      const date = new Date(5000 + i);
      Object.assign(el, { __date: date });
      Object.assign(date, { owner: el });
      host.appendChild(el);
      host.removeChild(el);
      kept.push(el);
    }
  }, 20);
  await collectBoa(page);
  const beforeRead = await bridge(page);
  expect(beforeRead.ccWeakV8).toBeGreaterThan(0);
  const ok = await page.evaluate(() => {
    const kept: unknown = Reflect.get(window, "v8kept");
    if (!Array.isArray(kept)) return false;
    return kept.every((el: unknown) => {
      if (typeof el !== "object" || el === null) return false;
      const date: unknown = Reflect.get(el, "__date");
      if (typeof date !== "object" || date === null) return false;
      if (Reflect.get(date, "owner") !== el) return false;
      const setTime: unknown = Reflect.get(date, "setTime");
      const getTime: unknown = Reflect.get(date, "getTime");
      if (typeof setTime !== "function" || typeof getTime !== "function") return false;
      Reflect.apply(setTime, date, [7777]);
      return Reflect.apply(getTime, date, []) === 7777;
    });
  });
  expect(ok).toBe(true);
  const afterRead = await bridge(page);
  expect(afterRead.ccRevoked).toBeGreaterThan(before.ccRevoked);
  expect(afterRead.ccRevoked).toBeGreaterThan(beforeRead.ccRevoked);
  expect(afterRead.ccDeadReads).toBe(0);
});

test("a replaced WeakRef.prototype.deref does not break the collector", async ({ page }) => {
  await setContent(page, PAGE);
  const before = await bridge(page);
  await page.evaluate((n: number) => {
    const original = WeakRef.prototype.deref;
    let calls = 0;
    Reflect.set(WeakRef.prototype, "deref", function (this: WeakRef<object>) {
      calls++;
      return original.call(this);
    });
    Reflect.set(globalThis, "__savedWeakRefDeref", original);
    Reflect.set(globalThis, "__derefCalls", () => calls);
    const kept: unknown = Reflect.get(window, "v8kept");
    const host = document.getElementById("host");
    if (!Array.isArray(kept) || !host) throw new Error("page fixture is missing");
    for (let i = 0; i < n; i++) {
      const el = document.createElement("div");
      Object.assign(el, { __fiber: { stateNode: el, i } });
      kept.push(el);
    }
  }, 100);
  await collectBoa(page);
  const after = await bridge(page);
  expect(after.ccWeakened - before.ccWeakened).toBeGreaterThanOrEqual(100);
  const observed = await page.evaluate(() => {
    const get: unknown = Reflect.get(globalThis, "__derefCalls");
    return typeof get === "function" ? (get as () => number)() : -1;
  });
  expect(observed).toBe(0);
  const ok = await page.evaluate(() => {
    const kept: unknown = Reflect.get(window, "v8kept");
    if (!Array.isArray(kept)) return false;
    return kept.every((el: unknown, i: number) => {
      if (typeof el !== "object" || el === null) return false;
      const fiber: unknown = Reflect.get(el, "__fiber");
      return (
        typeof fiber === "object" &&
        fiber !== null &&
        Reflect.get(fiber, "stateNode") === el &&
        Reflect.get(fiber, "i") === i
      );
    });
  });
  expect(ok).toBe(true);
  expect((await bridge(page)).ccDeadReads).toBe(0);
  await page.evaluate(() => {
    const saved: unknown = Reflect.get(globalThis, "__savedWeakRefDeref");
    if (typeof saved === "function") Reflect.set(WeakRef.prototype, "deref", saved);
    Reflect.deleteProperty(globalThis, "__savedWeakRefDeref");
  });
});

test("a Wind WeakRef target in a cycle stays intact after collection", async ({ page }) => {
  await setContent(page, PAGE);
  await page.evaluate(() => {
    const host = document.getElementById("host");
    if (!host) throw new Error("#host is missing");
    const el = document.createElement("div");
    el.id = "weak-target";
    const fiber = { stateNode: el, i: 7 };
    Object.assign(el, { __fiber: fiber });
    host.appendChild(el);
    host.removeChild(el);
    Reflect.set(globalThis, "__windWeak", new WeakRef(fiber));
  });
  await collectBoa(page);
  const ok = await page.evaluate(() => {
    const ref: unknown = Reflect.get(globalThis, "__windWeak");
    if (!(ref instanceof WeakRef)) return false;
    const fiber = ref.deref();
    if (typeof fiber !== "object" || fiber === null) return false;
    const el: unknown = Reflect.get(fiber, "stateNode");
    return el instanceof HTMLDivElement && el.id === "weak-target" && Reflect.get(fiber, "i") === 7;
  });
  expect(ok).toBe(true);
  expect((await bridge(page)).ccDeadReads).toBe(0);
});

test("nodes reached through a global stay intact after collection", async ({ page }) => {
  await setContent(page, PAGE);
  await collectBoa(page);
  await page.evaluate(() => {
    const held: unknown[] = [];
    Reflect.set(globalThis, "__windKept", held);
    const host = document.getElementById("host");
    if (!host) throw new Error("#host is missing");
    for (let i = 0; i < 50; i++) {
      const el = document.createElement("div");
      el.id = "r" + i;
      Object.assign(el, { __fiber: { stateNode: el, i } });
      host.appendChild(el);
      host.removeChild(el);
      held.push(el);
    }
  });
  await collectBoa(page);
  for (let round = 0; round < 20; round++) {
    await page.evaluate(() => {
      Reflect.set(globalThis, "__s", "x".repeat(1 << 20) + Math.random());
    });
  }
  await collectBoa(page);
  const ok = await page.evaluate(() => {
    const held: unknown = Reflect.get(globalThis, "__windKept");
    if (!Array.isArray(held)) return false;
    return held.every((el: unknown, i: number) => {
      if (!(el instanceof HTMLDivElement)) return false;
      const fiber: unknown = Reflect.get(el, "__fiber");
      return (
        typeof fiber === "object" &&
        fiber !== null &&
        Reflect.get(fiber, "stateNode") === el &&
        Reflect.get(fiber, "i") === i
      );
    });
  });
  expect(ok).toBe(true);
  expect((await bridge(page)).ccDeadReads).toBe(0);
});

// A let of an evaluated script stays a Wind binding. One in an inline script is copied to window.
test("nodes held only by Wind stay strong after collection", async ({ page }) => {
  await setContent(page, PAGE);
  await page.evaluate("let __windOwn = []; 0");
  await collectBoa(page);
  const before = await bridge(page);
  await page.evaluate(`(() => {
    const held = __windOwn;
    const host = document.getElementById("host");
    if (!host) throw new Error("#host is missing");
    for (let i = 0; i < 50; i++) {
      const el = document.createElement("div");
      el.id = "w" + i;
      Object.assign(el, { __fiber: { stateNode: el, i } });
      host.appendChild(el);
      host.removeChild(el);
      held.push(el);
    }
  })()`);
  await collectBoa(page);
  const after = await bridge(page);
  expect(after.ccWeakened - before.ccWeakened).toBe(0);
  const ok = await page.evaluate(`(() => {
    const held = __windOwn;
    if (!Array.isArray(held)) return false;
    return held.every((el, i) => {
      if (!(el instanceof HTMLDivElement)) return false;
      const fiber = Reflect.get(el, "__fiber");
      return (
        typeof fiber === "object" &&
        fiber !== null &&
        Reflect.get(fiber, "stateNode") === el &&
        Reflect.get(fiber, "i") === i
      );
    });
  })()`);
  expect(ok).toBe(true);
  expect((await bridge(page)).ccDeadReads).toBe(0);
});

test("a cycle V8 still holds by its node survives collection", async ({ page }) => {
  await setContent(page, PAGE);
  const before = await bridge(page);
  await page.evaluate((n: number) => {
    const kept: unknown = Reflect.get(window, "v8kept");
    const host = document.getElementById("host");
    if (!Array.isArray(kept) || !host) throw new Error("page fixture is missing");
    for (let i = 0; i < n; i++) {
      const el = document.createElement("div");
      Object.assign(el, { __fiber: { stateNode: el, i } });
      host.appendChild(el);
      host.removeChild(el);
      kept.push(el);
    }
  }, 200);
  await collectBoa(page);
  const after = await bridge(page);
  expect(after.ccWeakened - before.ccWeakened).toBeGreaterThanOrEqual(200);
  const ok = await page.evaluate(() => {
    const intact = (el: unknown, i: number): boolean => {
      if (!(el instanceof HTMLDivElement)) return false;
      const fiber: unknown = Reflect.get(el, "__fiber");
      return (
        typeof fiber === "object" &&
        fiber !== null &&
        Reflect.get(fiber, "stateNode") === el &&
        Reflect.get(fiber, "i") === i
      );
    };
    const kept: unknown = Reflect.get(window, "v8kept");
    return Array.isArray(kept) && kept.every(intact);
  });
  expect(ok).toBe(true);
  expect((await bridge(page)).ccDeadReads).toBe(0);
});

test("a cycle V8 reaches only through the boa side survives collection", async ({ page }) => {
  await setContent(page, PAGE);
  const before = await bridge(page);
  // V8 holds the fibers' wrappers, not the nodes, so only the keeper ties each node to its fiber.
  await page.evaluate((n: number) => {
    const fibers: unknown[] = [];
    Reflect.set(window, "fibers", fibers);
    const host = document.getElementById("host");
    if (!host) throw new Error("#host is missing");
    for (let i = 0; i < n; i++) {
      const el = document.createElement("span");
      el.id = "n" + i;
      const fiber = { stateNode: el, i };
      Object.assign(el, { __fiber: fiber });
      host.appendChild(el);
      host.removeChild(el);
      fibers.push(fiber);
    }
  }, 200);
  await collectBoa(page);
  const after = await bridge(page);
  expect(after.ccWeakened - before.ccWeakened).toBeGreaterThanOrEqual(200);
  const ok = await page.evaluate(() => {
    const fibers: unknown = Reflect.get(window, "fibers");
    if (!Array.isArray(fibers)) return false;
    return fibers.every((fiber: unknown, i: number) => {
      if (typeof fiber !== "object" || fiber === null) return false;
      const el: unknown = Reflect.get(fiber, "stateNode");
      return el instanceof HTMLSpanElement && el.id === "n" + i;
    });
  });
  expect(ok).toBe(true);
  expect((await bridge(page)).ccDeadReads).toBe(0);
});

// getAttribute takes the DOM fast path; getAttributeNS crosses to V8.
for (const method of ["getAttribute", "getAttributeNS"] as const) {
  test(`a bound ${method} kept by V8 holds its receiver`, async ({ page }) => {
    await setContent(page, PAGE);
    const before = await bridge(page);
    await page.evaluate(
      ({ n, m }: { n: number; m: string }) => {
        const getters: unknown[] = [];
        const host = document.getElementById("host");
        if (!host) throw new Error("#host is missing");
        for (let i = 0; i < n; i++) {
          const el = document.createElement("i");
          el.id = "g" + i;
          Object.assign(el, { __fiber: { stateNode: el, i } });
          host.appendChild(el);
          host.removeChild(el);
          const get: unknown = Reflect.get(el, m);
          if (typeof get !== "function") throw new Error(`${m} is not a function`);
          getters.push(get.bind(el));
        }
        Reflect.set(globalThis, "getters", getters);
      },
      { n: 50, m: method },
    );
    await collectBoa(page);
    const after = await bridge(page);
    expect(after.ccWeakened - before.ccWeakened).toBeGreaterThanOrEqual(50);
    const ok = await page.evaluate((ns: boolean) => {
      const raw: unknown = Reflect.get(globalThis, "getters");
      if (!Array.isArray(raw)) return 0;
      const getters: unknown[] = raw;
      let n = 0;
      for (const [i, get] of getters.entries()) {
        if (typeof get !== "function") continue;
        try {
          const id: unknown = ns ? get(null, "id") : get("id");
          if (id === "g" + i) n++;
        } catch {
          // A released receiver throws, which counts as a miss.
        }
      }
      return n;
    }, method === "getAttributeNS");
    expect(ok).toBe(50);
    expect((await bridge(page)).ccDeadReads).toBe(0);
  });
}

test("a retained unbound fast method preserves caller receiver semantics after collection", async ({
  page,
}) => {
  await setContent(page, PAGE);
  const before = await bridge(page);
  await page.evaluate(() => {
    const host = document.getElementById("host");
    if (!host) throw new Error("#host is missing");
    const getters: unknown[] = [];
    for (let i = 0; i < 50; i++) {
      const el = document.createElement("i");
      Object.assign(el, { __fiber: { stateNode: el, i } });
      host.appendChild(el);
      host.removeChild(el);
      getters.push(el.getAttribute);
    }
    Reflect.set(globalThis, "getters", getters);
  });
  const probe = () =>
    page.evaluate(() => {
      const raw: unknown = Reflect.get(globalThis, "getters");
      const host = document.getElementById("host");
      if (!Array.isArray(raw) || !host) throw new Error("missing getters or #host");
      const getters: unknown[] = raw;
      let illegalInvocations = 0;
      let foreignReceivers = 0;
      for (const get of getters) {
        if (typeof get !== "function") throw new Error("retained getter is not a function");
        try {
          get("id");
        } catch (error) {
          if (String(error) === "TypeError: Illegal invocation") illegalInvocations++;
        }
        if (get.call(host, "id") === "host") foreignReceivers++;
      }
      return { illegalInvocations, foreignReceivers };
    });
  const expected = { illegalInvocations: 50, foreignReceivers: 50 };
  expect(await probe()).toEqual(expected);
  await collectBoa(page);
  expect((await bridge(page)).ccWeakened - before.ccWeakened).toBeGreaterThanOrEqual(50);
  expect(await probe()).toEqual(expected);
  expect((await bridge(page)).ccDeadReads).toBe(0);
});

test("the timer skips idle epochs and resumes after a change", async ({ page }) => {
  await setContent(page, PAGE);
  await page.evaluate(makeCycles, 50);
  await expect
    .poll(async () => (await bridge(page)).ccSkipped, { timeout: 15_000 })
    .toBeGreaterThan(0);
  const idle = await bridge(page);
  await page.evaluate(makeCycles, 50);
  await expect
    .poll(async () => (await bridge(page)).ccRuns, { timeout: 15_000 })
    .toBeGreaterThan(idle.ccRuns);
});

test("epochs keep and back off from an unchanged gray graph", async ({ page }) => {
  await setContent(page, PAGE);
  await page.evaluate((n: number) => {
    const host = document.getElementById("host");
    const kept: unknown = Reflect.get(window, "v8kept");
    if (!host || !Array.isArray(kept)) throw new Error("#host or v8kept is missing");
    for (let i = 0; i < n; i++) {
      const el = document.createElement("div");
      Object.assign(el, { __fiber: { stateNode: el, i } });
      kept.push(el);
    }
    // Local boa allocations change the heap size each tick without changing the gray graph,
    // so only carry-over and back-off, not the idle skip, can satisfy the checks below.
    setInterval(() => {
      Array.from({ length: 64 }, (_, i) => ({ i }));
    }, 50);
  }, 20);
  await expect
    .poll(async () => (await bridge(page)).ccCarried, { timeout: 30_000 })
    .toBeGreaterThan(0);
  await expect
    .poll(async () => (await bridge(page)).ccSkipped, { timeout: 30_000 })
    .toBeGreaterThan(0);
  expect((await bridge(page)).ccDeadReads).toBe(0);
});

// A boa WeakMap value is reachable through its key, so it must stay readable while V8 holds the
// key's wrapper, even after the value's own wrapper is dropped.
test("a WeakMap value stays reachable through its V8-held key", async ({ page }) => {
  await setContent(page, `${PAGE}<div id=holder></div>`);
  const n = 200;
  await page.evaluate((count: number) => {
    const holder = document.getElementById("holder");
    if (!holder) throw new Error("#holder is missing");
    const wm = new WeakMap<object, { el: Event }>();
    Reflect.set(globalThis, "wm", wm);
    for (let i = 0; i < count; i++) {
      const k = { i };
      Reflect.set(holder, "__k" + i, k);
      const o = { el: new Event("t" + i) };
      wm.set(k, o);
      Reflect.set(holder, "__t" + i, o);
    }
  }, n);
  await collectBoa(page);
  await page.evaluate((count: number) => {
    const holder = document.getElementById("holder");
    if (!holder) throw new Error("#holder is missing");
    for (let i = 0; i < count; i++) Reflect.set(holder, "__t" + i, null);
  }, n);
  for (let round = 0; round < 20; round++) {
    await page.evaluate(() => {
      const holder = document.getElementById("holder");
      if (holder) Reflect.set(holder, "__s", "x".repeat(1 << 20) + Math.random());
    });
  }
  await collectBoa(page);
  const intact = await page.evaluate((count: number) => {
    const holder = document.getElementById("holder");
    const wm: unknown = Reflect.get(globalThis, "wm");
    if (!holder || !(wm instanceof WeakMap)) return -1;
    let ok = 0;
    for (let i = 0; i < count; i++) {
      try {
        const o: unknown = wm.get(Reflect.get(holder, "__k" + i));
        const el: unknown = typeof o === "object" && o !== null ? Reflect.get(o, "el") : undefined;
        if (el instanceof Event && el.type === "t" + i) ok++;
      } catch {
        // A dead V8 handle throws, which counts as a miss.
      }
    }
    return ok;
  }, n);
  expect(intact).toBe(n);
  expect((await bridge(page)).ccDeadReads).toBe(0);
});

// A Wind value gets a new V8 proxy after its old one dies. Each proxy owns its root slot, so
// releasing the old proxy must leave the new proxy's root in place.
test("a Wind value stays alive when its proxy is dropped and made again", async ({ page }) => {
  await setContent(
    page,
    `${PAGE}<script>globalThis.__pressure = () => { let a = []; for (let i = 0; i < 20000; i++) a.push({ x: i }); return a.length; };<\/script>`,
  );
  await page.evaluate(() => {
    const host = document.getElementById("host");
    if (!host) throw new Error("#host is missing");
    Reflect.set(globalThis, "__held", { mark: "alive" });
  });
  for (let round = 0; round < 20; round++) {
    await page.evaluate(() => {
      const host = document.getElementById("host");
      const value: unknown = Reflect.get(globalThis, "__held");
      if (!host || typeof value !== "object" || value === null)
        throw new Error("missing #host or __held");
      const el = document.createElement("div");
      host.appendChild(el);
      host.removeChild(el);
      Reflect.set(el, "__fiber", value);
      Reflect.set(globalThis, "__el", el);
      return (globalThis as typeof globalThis & { __pressure(): number }).__pressure();
    });
    await collectBoa(page);
  }
  // Drop the Wind-side reference so only the V8-held proxy roots the value.
  await page.evaluate(() => Reflect.set(globalThis, "__held", null));
  await collectBoa(page);
  const ok = await page.evaluate(() => {
    const el: unknown = Reflect.get(globalThis, "__el");
    if (typeof el !== "object" || el === null) return false;
    const value: unknown = Reflect.get(el, "__fiber");
    return typeof value === "object" && value !== null && Reflect.get(value, "mark") === "alive";
  });
  expect(ok).toBe(true);
  expect((await bridge(page)).ccDeadReads).toBe(0);
});
