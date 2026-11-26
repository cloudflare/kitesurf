// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// customElements.define() upgrades elements already in the document before it returns
// (HTML §4.13.3), and XMLHttpRequest's on* IDL attributes are real event handlers.

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const ECHO_PAGE = "https://ks.invalid/__fixtures/echo-headers.html";
const ECHO = "https://ks.invalid/__fixtures/echo-headers.json";

test("customElements.define upgrades existing elements before it returns", async ({ page }) => {
  await setContent(
    page,
    `<!DOCTYPE html>
     <my-slot-host id="host"><span>slotted</span></my-slot-host>
     <script>
       globalThis.__events = [];
       globalThis.__upgradedBeforeReturn = false;
       class SlotHost extends HTMLElement {
         constructor() {
           super();
           this.attachShadow({ mode: "open" });
           this.shadowRoot.innerHTML = "<slot></slot>";
           this.shadowRoot.querySelector("slot").addEventListener("slotchange", () => {
             globalThis.__events.push("slotchange:" + this.id);
           });
         }
         connectedCallback() {
           globalThis.__events.push("connected:" + this.id);
         }
       }
       customElements.define("my-slot-host", SlotHost);
       const host = document.getElementById("host");
       globalThis.__upgradedBeforeReturn =
         SlotHost.prototype.isPrototypeOf(host) &&
         globalThis.__events.indexOf("connected:host") !== -1;
     </script>`,
    { waitUntil: "domcontentloaded" },
  );

  const probe = (await page.evaluate(`(async () => {
    await Promise.resolve();
    const host = document.getElementById("host");
    return {
      upgradedBeforeReturn: globalThis.__upgradedBeforeReturn,
      events: globalThis.__events,
      shadowHtml: host.shadowRoot ? String(host.shadowRoot.innerHTML) : null,
    };
  })()`)) as {
    upgradedBeforeReturn: boolean;
    events: string[];
    shadowHtml: string | null;
  };

  expect(probe.upgradedBeforeReturn, "upgrade and connectedCallback ran inside define()").toBe(
    true,
  );
  expect(probe.shadowHtml).toContain("<slot>");
  expect(probe.events[0]).toBe("connected:host");
  expect(probe.events).toContain("slotchange:host");
}, 120_000);

test("XMLHttpRequest on* handlers run for dispatched events and clear on null", async ({
  page,
}) => {
  await setContent(page, "<!DOCTYPE html><body></body>", { waitUntil: "domcontentloaded" });

  const probe = (await page.evaluate(`(() => {
    const xhr = new XMLHttpRequest();
    const seen = [];
    let handlerThis = null;
    let eventIsWindowEvent = null;
    const handler = function (event) {
      handlerThis = this;
      eventIsWindowEvent = window.event === event;
      seen.push("onload");
    };
    xhr.onload = handler;
    const getterReturnsHandler = xhr.onload === handler;

    xhr.dispatchEvent(new Event("load"));
    xhr.onload = null;
    const clearedToNull = xhr.onload === null;
    xhr.dispatchEvent(new Event("load"));

    xhr.onload = "not a function";
    const nonFunctionStoredAsNull = xhr.onload === null;
    xhr.dispatchEvent(new Event("load"));

    return {
      seen,
      handlerThis: handlerThis === xhr,
      eventIsWindowEvent,
      getterReturnsHandler,
      clearedToNull,
      nonFunctionStoredAsNull,
    };
  })()`)) as {
    seen: string[];
    handlerThis: boolean;
    eventIsWindowEvent: boolean;
    getterReturnsHandler: boolean;
    clearedToNull: boolean;
    nonFunctionStoredAsNull: boolean;
  };

  expect(probe.seen).toEqual(["onload"]);
  expect(probe.handlerThis, "handler this is the XMLHttpRequest").toBe(true);
  expect(probe.eventIsWindowEvent, "window.event is the dispatched event").toBe(true);
  expect(probe.getterReturnsHandler).toBe(true);
  expect(probe.clearedToNull).toBe(true);
  expect(probe.nonFunctionStoredAsNull).toBe(true);
}, 120_000);

test("XMLHttpRequest on* handlers run once per request", async ({ page }) => {
  await page.goto(ECHO_PAGE, { waitUntil: "domcontentloaded" });

  const counts = (await page.evaluate(`
    new Promise((resolve, reject) => {
      const xhr = new XMLHttpRequest();
      const counts = { load: 0, loadend: 0, readystatechange: 0, listenerReadystatechange: 0 };
      xhr.onload = () => counts.load++;
      xhr.onloadend = () => counts.loadend++;
      xhr.onreadystatechange = () => counts.readystatechange++;
      xhr.addEventListener("readystatechange", () => counts.listenerReadystatechange++);
      xhr.onerror = () => reject(new Error("xhr failed"));
      xhr.addEventListener("loadend", () => resolve(counts));
      xhr.open("GET", ${JSON.stringify(ECHO)});
      xhr.send();
    })
  `)) as {
    load: number;
    loadend: number;
    readystatechange: number;
    listenerReadystatechange: number;
  };

  expect(counts.load).toBe(1);
  expect(counts.loadend).toBe(1);
  expect(counts.readystatechange).toBeGreaterThan(0);
  expect(counts.readystatechange, "onreadystatechange is not fired twice").toBe(
    counts.listenerReadystatechange,
  );
}, 120_000);
