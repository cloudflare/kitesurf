// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";

// Mirrors dom/events/scrolling/scrollend-event-fired-for-programmatic-scroll.html
// and scrollend-event-fired-for-scroll-attr-change.html, but each scenario runs
// from a fresh page so the WPT page's shared scroll position and its
// never-removed `onInvalidScrollEnd` listener cannot leak between subtests.
const PAGE_HTML = `<!doctype html>
<style>
  html { height: 3000px; width: 3000px; }
  #targetDiv { width: 200px; height: 200px; overflow: scroll; }
  #innerDiv { width: 400px; height: 400px; }
</style>
<body style="margin:0">
  <div id="targetDiv"><div id="innerDiv"></div></div>
</body>`;

interface ScrollendObservation {
  scrollLeft: number;
  scrollTop: number;
  count: number;
  targetIsScroller: boolean;
  bubbles: boolean;
  cancelable: boolean;
  windowSaw: boolean;
  documentSaw: boolean;
}

interface MatrixResult {
  cases: Array<{ name: string; observation: ScrollendObservation }>;
}

interface NoOpResult {
  elementNoop: boolean;
  elementAttributeNoop: boolean;
  elementClampedNoop: boolean;
  rootNoop: boolean;
  rootClampedNoop: boolean;
  controlFires: boolean;
}

interface IsolationResult {
  elementStale: boolean;
  elementCount: number;
  elementTarget: boolean;
  rootStale: boolean;
  rootCount: number;
  rootTarget: boolean;
  coalescedCount: number;
}

const openPage = async (page: import("@cloudflare/puppeteer").Page) => {
  await page.goto("data:text/html," + encodeURIComponent(PAGE_HTML), { waitUntil: "load" });
};

test("scrollend-programmatic: root and element scrolls fire once on the scroller", async ({
  page,
}) => {
  await openPage(page);

  const result = await page.evaluate(async (): Promise<MatrixResult> => {
    const root = document.scrollingElement;
    const el = document.getElementById("targetDiv");
    if (!root || !el) throw new Error("missing scroll targets");

    const nextFrame = () =>
      new Promise<void>((resolve) => {
        window.requestAnimationFrame(() => window.requestAnimationFrame(() => resolve()));
      });

    const onceScrollend = (target: EventTarget, timeoutMs = 2000) =>
      new Promise<Event>((resolve, reject) => {
        const timer = setTimeout(() => {
          target.removeEventListener("scrollend", onScrollend);
          reject(new Error("no scrollend event"));
        }, timeoutMs);
        function onScrollend(event: Event) {
          clearTimeout(timer);
          resolve(event);
        }
        target.addEventListener("scrollend", onScrollend, { once: true });
      });

    const reset = async (isRoot: boolean) => {
      const scroller = isRoot ? root : el;
      if (scroller.scrollLeft === 0 && scroller.scrollTop === 0) return;
      const pending = onceScrollend(isRoot ? document : el);
      scroller.scrollTo(0, 0);
      await pending;
      await nextFrame();
    };

    const observe = async (isRoot: boolean, apply: () => void): Promise<ScrollendObservation> => {
      const scroller = isRoot ? root : el;
      const eventTarget = isRoot ? document : el;
      let windowSaw = false;
      let documentSaw = false;
      const onWindow = () => {
        windowSaw = true;
      };
      const onDocument = () => {
        documentSaw = true;
      };
      const events: Event[] = [];
      const onScrollend = (event: Event) => {
        events.push(event);
      };

      window.addEventListener("scrollend", onWindow);
      document.addEventListener("scrollend", onDocument);
      eventTarget.addEventListener("scrollend", onScrollend);
      const pending = onceScrollend(eventTarget);
      apply();
      await pending;
      eventTarget.removeEventListener("scrollend", onScrollend);
      document.removeEventListener("scrollend", onDocument);
      window.removeEventListener("scrollend", onWindow);

      const first = events[0];
      return {
        scrollLeft: scroller.scrollLeft,
        scrollTop: scroller.scrollTop,
        count: events.length,
        targetIsScroller: first?.target === eventTarget,
        bubbles: first?.bubbles ?? false,
        cancelable: first?.cancelable ?? true,
        windowSaw,
        documentSaw,
      };
    };

    const cases: MatrixResult["cases"] = [];

    const run = async (
      name: string,
      isRoot: boolean,
      behavior: ScrollBehavior,
      apply: () => void,
    ) => {
      await reset(isRoot);
      (isRoot ? document.documentElement : el).style.scrollBehavior = behavior;
      await nextFrame();
      cases.push({ name, observation: await observe(isRoot, apply) });
    };

    for (const behavior of ["auto", "smooth"] as const) {
      await run(`root-scrollTo-${behavior}`, true, behavior, () =>
        root.scrollTo({ top: 200, left: 200, behavior }),
      );
      await run(`root-scrollBy-${behavior}`, true, behavior, () =>
        root.scrollBy({ top: 200, left: 200, behavior }),
      );
      await run(`root-scrollTop-${behavior}`, true, behavior, () => {
        root.scrollTop = 200;
      });
      await run(`root-scrollLeft-${behavior}`, true, behavior, () => {
        root.scrollLeft = 200;
      });

      await run(`element-scrollTo-${behavior}`, false, behavior, () =>
        el.scrollTo({ top: 200, left: 200, behavior }),
      );
      await run(`element-scrollBy-${behavior}`, false, behavior, () =>
        el.scrollBy({ top: 200, left: 200, behavior }),
      );
      await run(`element-scrollTop-${behavior}`, false, behavior, () => {
        el.scrollTop = 200;
      });
      await run(`element-scrollLeft-${behavior}`, false, behavior, () => {
        el.scrollLeft = 200;
      });
    }

    return { cases };
  });

  const byName = new Map(result.cases.map((entry) => [entry.name, entry.observation]));
  for (const behavior of ["auto", "smooth"]) {
    for (const [prefix, isRoot] of [
      ["root", true],
      ["element", false],
    ] as const) {
      for (const [fn, expectedLeft, expectedTop] of [
        ["scrollTo", 200, 200],
        ["scrollBy", 200, 200],
        ["scrollTop", 0, 200],
        ["scrollLeft", 200, 0],
      ] as const) {
        const name = `${prefix}-${fn}-${behavior}`;
        const observation = byName.get(name);
        if (!observation) throw new Error(`${name} did not run`);
        expect(observation.scrollLeft, `${name} scrollLeft`).toBe(expectedLeft);
        expect(observation.scrollTop, `${name} scrollTop`).toBe(expectedTop);
        expect(observation.count, `${name} fires exactly one scrollend`).toBe(1);
        expect(observation.targetIsScroller, `${name} targets the scroller`).toBeTruthy();
        expect(observation.cancelable, `${name} scrollend is not cancelable`).toBe(false);
        expect(observation.bubbles, `${name} bubbles=${isRoot}`).toBe(isRoot);
        expect(observation.documentSaw, `${name} document sees it=${isRoot}`).toBe(isRoot);
        expect(observation.windowSaw, `${name} window sees it=${isRoot}`).toBe(isRoot);
      }
    }
  }
});

test("scrollend-programmatic: no-op and clamped scrolls do not fire scrollend", async ({
  page,
}) => {
  await openPage(page);

  const result = await page.evaluate(async (): Promise<NoOpResult> => {
    const root = document.scrollingElement;
    const el = document.getElementById("targetDiv");
    if (!root || !el) throw new Error("missing scroll targets");

    const nextFrame = () =>
      new Promise<void>((resolve) => {
        window.requestAnimationFrame(() => window.requestAnimationFrame(() => resolve()));
      });

    const onceScrollend = (target: EventTarget, timeoutMs = 2000) =>
      new Promise<Event>((resolve, reject) => {
        const timer = setTimeout(() => {
          target.removeEventListener("scrollend", onScrollend);
          reject(new Error("no scrollend event"));
        }, timeoutMs);
        function onScrollend(event: Event) {
          clearTimeout(timer);
          resolve(event);
        }
        target.addEventListener("scrollend", onScrollend, { once: true });
      });

    // True only if a scrollend arrives before the quiet window closes.
    const sawScrollend = (target: EventTarget, quietMs = 150) =>
      new Promise<boolean>((resolve) => {
        const finish = (saw: boolean) => {
          clearTimeout(timer);
          target.removeEventListener("scrollend", onScrollend);
          resolve(saw);
        };
        const timer = setTimeout(() => finish(false), quietMs);
        function onScrollend() {
          finish(true);
        }
        target.addEventListener("scrollend", onScrollend);
      });

    // Arms the detector, runs the scroll, then reports whether a scrollend arrived.
    const scrollFiresScrollend = async (target: EventTarget, apply: () => void, quietMs = 150) => {
      const pending = sawScrollend(target, quietMs);
      apply();
      const saw = await pending;
      await nextFrame();
      return saw;
    };

    el.scrollTo({ top: 200, left: 200 });
    await onceScrollend(el);
    root.scrollTo({ top: 200, left: 200 });
    await onceScrollend(document);
    await nextFrame();

    const elementNoop = await scrollFiresScrollend(el, () => {
      el.scrollTo({ top: 200, left: 200 });
    });
    const elementAttributeNoop = await scrollFiresScrollend(el, () => {
      el.scrollTop = 200;
      el.scrollLeft = 200;
    });
    const elementClampedNoop = await scrollFiresScrollend(el, () => {
      el.scrollBy({ top: 100, left: 100 });
    });
    const rootNoop = await scrollFiresScrollend(document, () => {
      root.scrollTo({ top: 200, left: 200 });
    });

    // Root content is 3000x3000, so drive it to the clamped maximum first.
    root.scrollTo({ top: 99999, left: 99999 });
    await onceScrollend(document);
    await nextFrame();
    const rootClampedNoop = await scrollFiresScrollend(document, () => {
      root.scrollBy({ top: 10, left: 10 });
    });

    const controlFires = await scrollFiresScrollend(
      el,
      () => {
        el.scrollTop = 50;
      },
      500,
    );

    return {
      elementNoop,
      elementAttributeNoop,
      elementClampedNoop,
      rootNoop,
      rootClampedNoop,
      controlFires,
    };
  });

  expect(result.elementNoop, "element scrollTo to the current offset fires nothing").toBe(false);
  expect(result.elementAttributeNoop, "element scrollTop to the current offset fires nothing").toBe(
    false,
  );
  expect(result.elementClampedNoop, "element scrollBy past the end fires nothing").toBe(false);
  expect(result.rootNoop, "root scrollTo to the current offset fires nothing").toBe(false);
  expect(result.rootClampedNoop, "root scrollBy past the end fires nothing").toBe(false);
  expect(result.controlFires, "the no-op detector still sees a real scrollend").toBe(true);
});

test("scrollend-programmatic: reset then scroll leaves no stale scrollend", async ({ page }) => {
  await openPage(page);

  const result = await page.evaluate(async (): Promise<IsolationResult> => {
    const root = document.scrollingElement;
    const el = document.getElementById("targetDiv");
    if (!root || !el) throw new Error("missing scroll targets");

    const nextFrame = () =>
      new Promise<void>((resolve) => {
        window.requestAnimationFrame(() => window.requestAnimationFrame(() => resolve()));
      });

    const onceScrollend = (target: EventTarget, timeoutMs = 2000) =>
      new Promise<Event>((resolve, reject) => {
        const timer = setTimeout(() => {
          target.removeEventListener("scrollend", onScrollend);
          reject(new Error("no scrollend event"));
        }, timeoutMs);
        function onScrollend(event: Event) {
          clearTimeout(timer);
          resolve(event);
        }
        target.addEventListener("scrollend", onScrollend, { once: true });
      });

    const sawScrollend = (target: EventTarget, quietMs = 150) =>
      new Promise<boolean>((resolve) => {
        const finish = (saw: boolean) => {
          clearTimeout(timer);
          target.removeEventListener("scrollend", onScrollend);
          resolve(saw);
        };
        const timer = setTimeout(() => finish(false), quietMs);
        function onScrollend() {
          finish(true);
        }
        target.addEventListener("scrollend", onScrollend);
      });

    const countScrollends = async (target: EventTarget, apply: () => void) => {
      const events: Event[] = [];
      const onScrollend = (event: Event) => {
        events.push(event);
      };
      target.addEventListener("scrollend", onScrollend);
      const pending = onceScrollend(target);
      apply();
      await pending;
      await nextFrame();
      target.removeEventListener("scrollend", onScrollend);
      return events;
    };

    // Element: scroll away, reset, then confirm the reset's scrollend is gone
    // before a new listener is armed.
    el.scrollTo({ top: 200, left: 200 });
    await onceScrollend(el);
    el.scrollTo({ top: 0, left: 0 });
    await onceScrollend(el);
    await nextFrame();
    const elementStale = await sawScrollend(el);
    const elementEvents = await countScrollends(el, () => {
      el.scrollTop = 100;
    });

    // Root: same reset-then-scroll isolation.
    root.scrollTo({ top: 200, left: 200 });
    await onceScrollend(document);
    root.scrollTo({ top: 0, left: 0 });
    await onceScrollend(document);
    await nextFrame();
    const rootStale = await sawScrollend(document);
    const rootEvents = await countScrollends(document, () => {
      root.scrollTop = 100;
    });

    // Two writes in one frame coalesce into a single scrollend.
    const coalescedEvents = await countScrollends(el, () => {
      el.scrollTop = 150;
      el.scrollLeft = 150;
    });

    return {
      elementStale,
      elementCount: elementEvents.length,
      elementTarget: elementEvents[0]?.target === el,
      rootStale,
      rootCount: rootEvents.length,
      rootTarget: rootEvents[0]?.target === document,
      coalescedCount: coalescedEvents.length,
    };
  });

  expect(result.elementStale, "reset leaves no pending element scrollend").toBe(false);
  expect(result.elementCount, "the next element scroll fires exactly one scrollend").toBe(1);
  expect(result.elementTarget, "the element scrollend targets the element").toBe(true);
  expect(result.rootStale, "reset leaves no pending root scrollend").toBe(false);
  expect(result.rootCount, "the next root scroll fires exactly one scrollend").toBe(1);
  expect(result.rootTarget, "the root scrollend targets the document").toBe(true);
  expect(result.coalescedCount, "same-frame writes coalesce into one scrollend").toBe(1);
});
