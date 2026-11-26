// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// An iframe `javascript:` URL runs in the child's document, and only a string result replaces
// that document. The keypress negative controls pin the paths a modifier shortcut must skip.
// https://html.spec.whatwg.org/multipage/browsing-the-web.html#javascript-URLs
// https://w3c.github.io/uievents/#keypress

import type { CDPSession, Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const EMPTY = "<!doctype html><html><body></body></html>";

interface FrameResult {
  loads: number;
  contentType: string | null;
  text: string | null;
  body: string | null;
  url: string | null;
}

interface FrameWindowState {
  __ran?: boolean;
}

interface KeyLog {
  __seen: string[];
  __take: () => string[];
}

// Mirrors scripts/wpt-testdriver.mjs: the keydown carries no text and a separate char event
// carries the character, which is the sequence the WPT bridge sends.
async function dispatchKey(
  session: CDPSession,
  type: "keyDown" | "keyUp" | "char",
  key: string,
  modifiers: number,
  text = "",
  code = "",
  windowsVirtualKeyCode = 0,
): Promise<void> {
  await session.send("Input.dispatchKeyEvent", {
    type,
    key,
    code,
    windowsVirtualKeyCode,
    modifiers,
    text,
  });
}

async function takeKeys(page: Page): Promise<string[]> {
  return page.evaluate(() => (globalThis as typeof globalThis & KeyLog).__take());
}

test("a javascript: URL runs in the iframe and its string result replaces the document", async ({
  page,
}) => {
  await setContent(page, EMPTY);

  const result = await page.evaluate(
    () =>
      new Promise<FrameResult>((resolve) => {
        const frame = document.createElement("iframe");
        let loads = 0;
        frame.addEventListener("load", () => {
          loads++;
          const doc = frame.contentDocument;
          resolve({
            loads,
            contentType: doc?.contentType ?? null,
            text: doc?.documentElement?.textContent ?? null,
            body: doc?.body?.textContent ?? null,
            url: doc?.URL ?? null,
          });
        });
        frame.src = "javascript:document.contentType";
        document.body.appendChild(frame);
      }),
  );

  // The child's initial about:blank document is HTML, so the script sees "text/html" and the
  // string result is parsed back into a new HTML document.
  expect(result.loads).toBe(1);
  expect(result.contentType).toBe("text/html");
  expect(result.text).toBe("text/html");
  expect(result.body).toBe("text/html");
});

test("a percent-encoded javascript: source runs decoded and parses its result", async ({
  page,
}) => {
  await setContent(page, EMPTY);

  const result = await page.evaluate(
    () =>
      new Promise<FrameResult>((resolve) => {
        const frame = document.createElement("iframe");
        frame.addEventListener("load", () => {
          const doc = frame.contentDocument;
          resolve({
            loads: 1,
            contentType: doc?.contentType ?? null,
            text: doc?.documentElement?.textContent ?? null,
            body: doc?.body?.textContent ?? null,
            url: doc?.URL ?? null,
          });
        });
        frame.src = "javascript:'%3Cp%3Ehi%3C%2Fp%3E'";
        document.body.appendChild(frame);
      }),
  );

  expect(result.contentType).toBe("text/html");
  expect(result.body).toBe("hi");
});

test("a non-string javascript: result leaves the initial about:blank document", async ({
  page,
}) => {
  await setContent(page, EMPTY);

  const result = await page.evaluate(
    () =>
      new Promise<FrameResult>((resolve) => {
        const frame = document.createElement("iframe");
        frame.addEventListener("load", () => {
          const doc = frame.contentDocument;
          resolve({
            loads: 1,
            contentType: doc?.contentType ?? null,
            text: doc?.documentElement?.textContent ?? null,
            body: doc?.body?.textContent ?? null,
            url: doc?.URL ?? null,
          });
        });
        frame.src = "javascript:42";
        document.body.appendChild(frame);
      }),
  );

  expect(result.contentType).toBe("text/html");
  expect(result.text).toBe("");
  expect(result.url).toBe("about:blank");
});

test("a javascript: URL set on a connected iframe navigates it", async ({ page }) => {
  await setContent(page, EMPTY);

  const result = await page.evaluate(
    () =>
      new Promise<FrameResult>((resolve) => {
        const frame = document.createElement("iframe");
        let loads = 0;
        frame.addEventListener("load", () => {
          loads++;
          if (loads < 2) return;
          const doc = frame.contentDocument;
          resolve({
            loads,
            contentType: doc?.contentType ?? null,
            text: doc?.documentElement?.textContent ?? null,
            body: doc?.body?.textContent ?? null,
            url: doc?.URL ?? null,
          });
        });
        document.body.appendChild(frame);
        frame.src = "javascript:'<p>changed</p>'";
      }),
  );

  expect(result.loads).toBe(2);
  expect(result.contentType).toBe("text/html");
  expect(result.body).toBe("changed");
});

test("a sandbox without allow-scripts never runs a javascript: URL", async ({ page }) => {
  await setContent(page, EMPTY);

  const result = await page.evaluate(
    () =>
      new Promise<FrameResult & { ran: boolean }>((resolve) => {
        const state = globalThis as typeof globalThis & FrameWindowState;
        state.__ran = false;
        const frame = document.createElement("iframe");
        frame.setAttribute("sandbox", "allow-same-origin");
        frame.addEventListener("load", () => {
          const doc = frame.contentDocument;
          resolve({
            loads: 1,
            contentType: doc?.contentType ?? null,
            text: doc?.documentElement?.textContent ?? null,
            body: doc?.body?.textContent ?? null,
            url: doc?.URL ?? null,
            ran: state.__ran === true,
          });
        });
        frame.src = "javascript:parent.__ran = true";
        document.body.appendChild(frame);
      }),
  );

  expect(result.ran).toBe(false);
  expect(result.contentType).toBe("text/html");
  expect(result.text).toBe("");
});

test("an opaque sandbox never gives a javascript: URL the parent window", async ({ page }) => {
  await setContent(page, EMPTY);

  const ran = await page.evaluate(
    () =>
      new Promise<boolean>((resolve) => {
        const state = globalThis as typeof globalThis & FrameWindowState;
        state.__ran = false;
        const frame = document.createElement("iframe");
        frame.setAttribute("sandbox", "allow-scripts");
        frame.addEventListener("load", () => resolve(state.__ran === true), { once: true });
        frame.src = "javascript:parent.__ran = true";
        document.body.appendChild(frame);
      }),
  );

  expect(ran).toBe(false);
});

test("an initial about:blank iframe document stays quirks with no doctype", async ({ page }) => {
  await setContent(page, EMPTY);

  const result = await page.evaluate(() => {
    const frame = document.createElement("iframe");
    document.body.appendChild(frame);
    const doc = frame.contentDocument;
    return {
      contentType: doc?.contentType ?? null,
      compatMode: doc?.compatMode ?? null,
      doctype: doc?.doctype ?? null,
      text: doc?.documentElement?.textContent ?? null,
    };
  });

  expect(result).toEqual({
    contentType: "text/html",
    compatMode: "BackCompat",
    doctype: null,
    text: "",
  });
});

test("modifier shortcuts fire no keypress while a plain char still does", async ({
  page,
  cdpSession,
}) => {
  await setContent(
    page,
    `<div id=target tabindex=0>Target</div>
    <script>
      globalThis.__seen = [];
      const target = document.getElementById("target");
      for (const type of ["keydown", "keypress", "keyup"]) {
        target.addEventListener(type, (e) => __seen.push(type + " " + e.key));
      }
      target.focus();
      globalThis.__take = () => __seen.splice(0);
    </script>`,
  );
  await page.evaluate(() => (document.getElementById("target") as HTMLElement).focus());

  await dispatchKey(cdpSession, "keyDown", "Control", 2);
  await dispatchKey(cdpSession, "keyDown", "v", 2, "", "KeyV", 86);
  await dispatchKey(cdpSession, "keyUp", "v", 2, "", "KeyV", 86);
  await dispatchKey(cdpSession, "keyUp", "Control", 2);
  expect(await takeKeys(page), "Control+v").toEqual([
    "keydown Control",
    "keydown v",
    "keyup v",
    "keyup Control",
  ]);

  await dispatchKey(cdpSession, "keyDown", "Meta", 4);
  await dispatchKey(cdpSession, "keyDown", "v", 4, "", "KeyV", 86);
  await dispatchKey(cdpSession, "keyUp", "v", 4, "", "KeyV", 86);
  await dispatchKey(cdpSession, "keyUp", "Meta", 4);
  expect(await takeKeys(page), "Meta+v").toEqual([
    "keydown Meta",
    "keydown v",
    "keyup v",
    "keyup Meta",
  ]);

  await dispatchKey(cdpSession, "keyDown", "a", 0, "", "KeyA", 65);
  await dispatchKey(cdpSession, "char", "a", 0, "a", "KeyA", 65);
  await dispatchKey(cdpSession, "keyUp", "a", 0, "", "KeyA", 65);
  expect(await takeKeys(page), "plain a").toEqual(["keydown a", "keypress a", "keyup a"]);
});
