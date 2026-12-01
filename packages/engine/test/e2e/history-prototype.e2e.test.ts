// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// History is a real interface with its members on the prototype, not an object literal. Router
// libraries feature-detect History and assign scrollRestoration on load.

import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const FIXTURE_URL = "http://127.0.0.1:8787/__fixtures/accessibility.html";

async function openFixture(page: Page): Promise<void> {
  await page.goto(FIXTURE_URL, { waitUntil: "load" });
}

declare global {
  interface Window {
    __ksHistory?: {
      isInstance: boolean;
      tag: string;
      length: number;
      ownMembers: string[];
      prototypeMembers: string[];
      scrollRestoration: string;
    };
  }
}

test("history is a History with the IDL members on the prototype", async ({ page }) => {
  await openFixture(page);
  const result = await page.evaluate(() => {
    const members = [
      "go",
      "back",
      "forward",
      "pushState",
      "replaceState",
      "state",
      "length",
      "scrollRestoration",
    ];
    let constructError = "";
    try {
      new History();
    } catch (error) {
      constructError = (error as Error).name;
    }
    let enumError = "";
    try {
      history.scrollRestoration = "sometimes" as ScrollRestoration;
    } catch (error) {
      enumError = (error as Error).name;
    }
    history.scrollRestoration = "manual";
    return {
      isInstance: history instanceof History,
      tag: Object.prototype.toString.call(history),
      constructorName: History.name,
      constructorLength: History.length,
      ownMembers: members.filter((name) => Object.prototype.hasOwnProperty.call(history, name)),
      prototypeMembers: members.filter(
        (name) => Object.getOwnPropertyDescriptor(History.prototype, name) !== undefined,
      ),
      scrollRestoration: history.scrollRestoration,
      constructError,
      enumError,
    };
  });
  expect(result).toEqual({
    isInstance: true,
    tag: "[object History]",
    constructorName: "History",
    constructorLength: 0,
    ownMembers: [],
    prototypeMembers: [
      "go",
      "back",
      "forward",
      "pushState",
      "replaceState",
      "state",
      "length",
      "scrollRestoration",
    ],
    scrollRestoration: "manual",
    constructError: "TypeError",
    enumError: "TypeError",
  });
});

test("pushState, replaceState and back() update state and length", async ({ page }) => {
  await openFixture(page);
  const result = await page.evaluate(async () => {
    const initialLength = history.length;
    const initialState = history.state;
    history.pushState({ step: 1 }, "");
    history.pushState({ step: 2 }, "");
    const afterPush = { length: history.length, state: history.state };
    history.replaceState({ step: 3 }, "");
    const afterReplace = { length: history.length, state: history.state };
    history.back();
    await new Promise((resolve) => setTimeout(resolve, 50));
    const afterBack = { length: history.length, state: history.state };
    return { initialLength, initialState, afterPush, afterReplace, afterBack };
  });
  expect(result.initialLength).toBeGreaterThanOrEqual(1);
  expect(result.initialState).toBeNull();
  expect(result.afterPush).toEqual({ length: result.initialLength + 2, state: { step: 2 } });
  expect(result.afterReplace).toEqual({
    length: result.initialLength + 2,
    state: { step: 3 },
  });
  expect(result.afterBack.length).toBe(result.initialLength + 2);
  expect(result.afterBack.state).toEqual({ step: 1 });
});

// Negative control: a page <script> (V8) sees the same interface and prototype members.
test("a page script sees the same history interface", async ({ page }) => {
  await setContent(
    page,
    `<script>
      const members = ["go", "back", "forward", "pushState", "replaceState", "state", "length"];
      window.__ksHistory = {
        isInstance: history instanceof History,
        tag: Object.prototype.toString.call(history),
        length: history.length,
        ownMembers: members.filter((name) => Object.prototype.hasOwnProperty.call(history, name)),
        prototypeMembers: members.filter(
          (name) => Object.getOwnPropertyDescriptor(History.prototype, name) !== undefined,
        ),
        scrollRestoration: history.scrollRestoration,
      };
    </script>`,
    { waitUntil: "domcontentloaded" },
  );
  const result = await page.evaluate(() => window.__ksHistory);
  expect(result).toEqual({
    isInstance: true,
    tag: "[object History]",
    length: 1,
    ownMembers: [],
    prototypeMembers: ["go", "back", "forward", "pushState", "replaceState", "state", "length"],
    scrollRestoration: "auto",
  });
});
