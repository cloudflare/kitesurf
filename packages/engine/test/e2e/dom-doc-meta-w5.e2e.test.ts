// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Same-document URL writes reach the Rust tree, and an iframe's unload handler
// runs with `window.event` set while its result is coerced.
// https://html.spec.whatwg.org/multipage/history.html#dom-location-hash
// https://html.spec.whatwg.org/multipage/webappapis.html#the-event-handler-processing-algorithm

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const PAGE = "<!doctype html><html><head></head><body></body></html>";

interface SeenState {
  __seen?: string | null;
}

test("setting location.hash updates the URL and :target pseudo-class", async ({ page }) => {
  await setContent(
    page,
    '<!doctype html><html><head></head><body><div id="foo"></div><div id="bar"></div></body></html>',
  );

  const result = await page.evaluate(() => {
    const before = location.href.split("#")[0] ?? "";
    const foo = document.getElementById("foo");
    const bar = document.getElementById("bar");
    const initialFoo = foo?.matches(":target") ?? false;
    let threw = false;
    try {
      location.hash = "#foo";
    } catch {
      threw = true;
    }
    const afterFoo = foo?.matches(":target") ?? false;
    const afterBar = bar?.matches(":target") ?? false;
    location.hash = "#bar";
    const movedFoo = foo?.matches(":target") ?? false;
    const movedBar = bar?.matches(":target") ?? false;
    return {
      before,
      after: location.href,
      hash: location.hash,
      threw,
      initialFoo,
      afterFoo,
      afterBar,
      movedFoo,
      movedBar,
    };
  });

  expect(result.threw).toBe(false);
  expect(result.after).toBe(`${result.before}#bar`);
  expect(result.hash).toBe("#bar");
  expect(result.initialFoo).toBe(false);
  expect(result.afterFoo).toBe(true);
  expect(result.afterBar).toBe(false);
  expect(result.movedFoo).toBe(false);
  expect(result.movedBar).toBe(true);
});

test("window.onbeforeunload's result is coerced while window.event is set", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><html><head></head><body><script>
      window.__seen = null;
      window.onbeforeunload = () => ({
        toString() {
          window.__seen = window.event ? window.event.type : null;
          return "x";
        },
      });
      window.dispatchEvent(new Event("beforeunload", { cancelable: true }));
    </script></body></html>`,
  );

  const seen = await page.evaluate(() => (window as typeof window & SeenState).__seen ?? null);
  expect(seen).toBe("beforeunload");
});

test("navigating an iframe to about:blank runs onbeforeunload with window.event set", async ({
  page,
}) => {
  await setContent(page, PAGE);

  const seen = await page.evaluate(
    () =>
      new Promise<string | null>((resolve) => {
        const state = globalThis as typeof globalThis & SeenState;
        state.__seen = null;
        const frame = document.createElement("iframe");
        let loads = 0;
        frame.addEventListener("load", () => {
          loads++;
          if (loads === 1) {
            const childWindow = frame.contentWindow;
            if (!childWindow) {
              resolve(null);
              return;
            }
            // The facade's `window` is not the parent realm's, so the handler
            // closes over the child window it must read `event` from.
            Reflect.set(childWindow, "onbeforeunload", () => ({
              toString() {
                state.__seen = childWindow.event?.type ?? null;
                return "x";
              },
            }));
            childWindow.location.href = "about:blank";
            return;
          }
          resolve(state.__seen ?? null);
        });
        document.body.appendChild(frame);
      }),
  );

  expect(seen).toBe("beforeunload");
});
