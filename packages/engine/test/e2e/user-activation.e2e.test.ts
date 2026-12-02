// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// navigator.userActivation reports transient activation after a trusted input event.
import { expect, test } from "./harness";

test("navigator.userActivation updates on trusted mouse input", async ({ page, cdpSession }) => {
  await page.goto("https://ks.invalid/__fixtures/events.html", {
    waitUntil: "domcontentloaded",
  });
  const before = await page.evaluate(() => ({
    isUserActivation: navigator.userActivation instanceof UserActivation,
    hasBeenActive: navigator.userActivation.hasBeenActive,
    isActive: navigator.userActivation.isActive,
  }));
  expect(before).toEqual({
    isUserActivation: true,
    hasBeenActive: false,
    isActive: false,
  });

  const point = await page.evaluate(() => {
    document.body.innerHTML =
      '<button id="target" style="position:absolute;left:10px;top:10px;width:200px;height:80px">go</button>';
    const rect = (document.getElementById("target") as HTMLElement).getBoundingClientRect();
    return { x: Math.round(rect.left + rect.width / 2), y: Math.round(rect.top + rect.height / 2) };
  });
  for (const type of ["mousePressed", "mouseReleased"] as const) {
    await cdpSession.send("Input.dispatchMouseEvent", {
      type,
      x: point.x,
      y: point.y,
      button: "left",
      clickCount: 1,
    });
  }

  const after = await page.evaluate(() => ({
    isUserActivation: navigator.userActivation instanceof UserActivation,
    hasBeenActive: navigator.userActivation.hasBeenActive,
    isActive: navigator.userActivation.isActive,
  }));
  expect(after).toEqual({
    isUserActivation: true,
    hasBeenActive: true,
    isActive: true,
  });
}, 60_000);

test("Escape does not grant transient activation but a normal key does", async ({
  page,
  cdpSession,
}) => {
  await page.goto("https://ks.invalid/__fixtures/events.html", {
    waitUntil: "domcontentloaded",
  });
  const before = await page.evaluate(() => ({
    hasBeenActive: navigator.userActivation.hasBeenActive,
    isActive: navigator.userActivation.isActive,
  }));
  expect(before).toEqual({ hasBeenActive: false, isActive: false });

  for (const type of ["keyDown", "keyUp"] as const) {
    await cdpSession.send("Input.dispatchKeyEvent", {
      type,
      key: "Escape",
      code: "Escape",
    });
  }
  const afterEscape = await page.evaluate(() => ({
    hasBeenActive: navigator.userActivation.hasBeenActive,
    isActive: navigator.userActivation.isActive,
  }));
  expect(afterEscape).toEqual({ hasBeenActive: false, isActive: false });

  for (const type of ["keyDown", "keyUp"] as const) {
    await cdpSession.send("Input.dispatchKeyEvent", {
      type,
      key: "a",
      code: "KeyA",
      text: type === "keyDown" ? "a" : undefined,
      unmodifiedText: type === "keyDown" ? "a" : undefined,
    });
  }
  const afterKey = await page.evaluate(() => ({
    hasBeenActive: navigator.userActivation.hasBeenActive,
    isActive: navigator.userActivation.isActive,
  }));
  expect(afterKey).toEqual({ hasBeenActive: true, isActive: true });
}, 60_000);
