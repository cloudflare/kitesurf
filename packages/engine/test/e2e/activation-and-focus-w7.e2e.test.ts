// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A click activates one activation target, focus moves before its listeners
// run, and scrollIntoView reports only the scroller it moved.
// https://dom.spec.whatwg.org/#concept-event-dispatch
// https://w3c.github.io/uievents/#events-focusevent-event-order

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("dispatchEvent activates only a MouseEvent click's nearest activation target", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><body>
      <input id="plain" type="checkbox">
      <input id="mouse" type="checkbox">
      <details id="details"><summary id="summary"><input id="nested" type="checkbox"></summary></details>
      <form id="form"><button id="button" type="submit"><input id="inButton" type="checkbox"></button></form>
    </body>`,
  );

  const result = await page.evaluate(() => {
    const plain = document.getElementById("plain") as HTMLInputElement;
    plain.dispatchEvent(new Event("click", { bubbles: true }));

    const mouse = document.getElementById("mouse") as HTMLInputElement;
    let checkedInListener: boolean | null = null;
    mouse.addEventListener("click", () => {
      checkedInListener = mouse.checked;
    });
    mouse.dispatchEvent(new MouseEvent("click", { bubbles: true }));

    const nested = document.getElementById("nested") as HTMLInputElement;
    nested.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    const details = document.getElementById("details") as HTMLDetailsElement;

    const form = document.getElementById("form") as HTMLFormElement;
    let submitted = false;
    form.addEventListener("submit", (event) => {
      submitted = true;
      event.preventDefault();
    });
    const inButton = document.getElementById("inButton") as HTMLInputElement;
    inButton.dispatchEvent(new MouseEvent("click", { bubbles: true }));

    return {
      plain: plain.checked,
      mouse: mouse.checked,
      checkedInListener,
      nested: nested.checked,
      detailsOpen: details.hasAttribute("open"),
      submitted,
      inButton: inButton.checked,
    };
  });

  expect(result).toEqual({
    plain: false,
    mouse: true,
    checkedInListener: true,
    nested: true,
    detailsOpen: false,
    submitted: false,
    inButton: true,
  });
});

test("dispatchEvent toggles a disabled checkbox while click() skips it", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body>
      <input id="dispatched" type="checkbox" disabled>
      <input id="clicked" type="checkbox" disabled>
    </body>`,
  );

  const result = await page.evaluate(() => {
    const dispatched = document.getElementById("dispatched") as HTMLInputElement;
    dispatched.dispatchEvent(new MouseEvent("click"));

    const clicked = document.getElementById("clicked") as HTMLInputElement;
    let clickFired = false;
    clicked.addEventListener("click", () => {
      clickFired = true;
    });
    clicked.click();

    return { dispatched: dispatched.checked, clicked: clicked.checked, clickFired };
  });

  expect(result).toEqual({ dispatched: true, clicked: false, clickFired: false });
});

test("a javascript: href runs for the clicked link or area only", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body>
      <a id="outer" href="javascript:window.__ran.push('outer')"><a id="inner" href="javascript:window.__ran.push('inner')"></a></a>
      <map name="m"><area id="area" href="javascript:window.__ran.push('area')"></map>
    </body>`,
  );

  const result = await page.evaluate(() => {
    const state = globalThis as typeof globalThis & { __ran?: string[] };
    state.__ran = [];
    (document.getElementById("inner") as HTMLElement).click();
    (document.getElementById("area") as HTMLElement).click();
    return state.__ran;
  });

  expect(result).toEqual(["inner", "area"]);
});

test("focus clears the active element before blur and focusout", async ({ page }) => {
  await setContent(page, `<!doctype html><body><input id="first"><input id="second"></body>`);

  const result = await page.evaluate(() => {
    const first = document.getElementById("first") as HTMLInputElement;
    const second = document.getElementById("second") as HTMLInputElement;
    const events: Array<{
      type: string;
      target: string;
      active: string;
      related: string | null;
    }> = [];
    const nameOf = (el: Element | null) => (el ? el.id || el.tagName.toLowerCase() : null);
    const record = (event: Event) => {
      events.push({
        type: event.type,
        target: nameOf(event.target as Element) ?? "",
        active: nameOf(document.activeElement) ?? "null",
        related: nameOf((event as FocusEvent).relatedTarget as Element | null),
      });
    };
    for (const type of ["blur", "focusout", "focus", "focusin"]) {
      first.addEventListener(type, record);
      second.addEventListener(type, record);
    }

    first.focus();
    second.focus();
    second.blur();

    return events;
  });

  expect(result).toEqual([
    { type: "focus", target: "first", active: "first", related: null },
    { type: "focusin", target: "first", active: "first", related: null },
    { type: "blur", target: "first", active: "body", related: "second" },
    { type: "focusout", target: "first", active: "body", related: "second" },
    { type: "focus", target: "second", active: "second", related: "first" },
    { type: "focusin", target: "second", active: "second", related: "first" },
    { type: "blur", target: "second", active: "body", related: null },
    { type: "focusout", target: "second", active: "body", related: null },
  ]);
});

test("scrollIntoView reports only the scroller it moved", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><html><head><style>
      html { height: 3000px; width: 3000px; }
      body { margin: 0; }
      #outer { width: 100px; height: 100px; overflow: auto; }
      #target { width: 200px; height: 200px; overflow: auto; }
      #inner { width: 400px; height: 400px; }
    </style></head><body>
      <div id="outer"><div id="target"><div id="inner"></div></div></div>
    </body></html>`,
  );

  const result = await page.evaluate(async () => {
    const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
    const outer = document.getElementById("outer") as HTMLElement;
    const target = document.getElementById("target") as HTMLElement;
    const inner = document.getElementById("inner") as HTMLElement;
    const seen: string[] = [];
    const record = (event: Event) => {
      const el = event.target as HTMLElement;
      seen.push(`${el.id || el.nodeName.toLowerCase()}:${event.type}`);
    };
    const watch = (el: EventTarget) => {
      el.addEventListener("scrollend", record);
      el.addEventListener("scroll", record);
    };
    for (const el of [document, document.documentElement, document.body, outer, target]) {
      watch(el);
    }

    inner.scrollIntoView({ inline: "end", block: "end", behavior: "auto" });
    await wait(250);

    return {
      seen,
      rootScroll: [window.scrollX, window.scrollY],
      outerScroll: [outer.scrollLeft, outer.scrollTop],
      targetScroll: [target.scrollLeft, target.scrollTop],
    };
  });

  expect(result.rootScroll).toEqual([0, 0]);
  expect(result.outerScroll).toEqual([100, 100]);
  expect(result.targetScroll).toEqual([200, 200]);
  expect(result.seen.filter((entry) => entry.endsWith(":scrollend")).sort()).toEqual([
    "outer:scrollend",
    "target:scrollend",
  ]);
});

test("scrollIntoView on the root element fires only a document scrollend", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><html><head><style>
      html { height: 3000px; width: 3000px; }
      body { margin: 0; }
    </style></head><body></body></html>`,
  );

  const result = await page.evaluate(async () => {
    const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
    const seen: string[] = [];
    const record = (event: Event) => {
      const el = event.target as HTMLElement;
      seen.push(`${el.id || el.nodeName.toLowerCase()}:${event.type}`);
    };
    for (const el of [document, document.documentElement, document.body]) {
      el.addEventListener("scrollend", record);
    }

    const root = document.scrollingElement as HTMLElement;
    root.scrollIntoView({ inline: "end", block: "end" });
    await wait(250);

    return {
      seen,
      rootScroll: [root.scrollLeft, root.scrollTop],
    };
  });

  expect(result.rootScroll[0]).toBeGreaterThan(0);
  expect(result.rootScroll[1]).toBeGreaterThan(0);
  expect(result.seen.filter((entry) => entry.endsWith(":scrollend"))).toEqual([
    "#document:scrollend",
  ]);
});
