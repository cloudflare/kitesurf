// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("manual slot assignment assigns nodes and fires slotchange", async ({ page }) => {
  await setContent(page, `<div id="host"><span id="a">A</span><span id="b">B</span></div>`);
  const result = await page.evaluate(async () => {
    const host = document.getElementById("host")!;
    const root = host.attachShadow({ mode: "open", slotAssignment: "manual" });
    const slot = document.createElement("slot");
    root.append(slot);
    const changes: string[] = [];
    slot.addEventListener("slotchange", () => changes.push("slotchange"));
    slot.assign(document.getElementById("a")!);
    await new Promise((resolve) => setTimeout(resolve, 20));
    return {
      mode: root.slotAssignment,
      assigned: slot.assignedNodes().map((node) => (node as Element).id),
      changes,
    };
  });
  expect(result).toEqual({ mode: "manual", assigned: ["a"], changes: ["slotchange"] });
});

test("assign on a named-assignment slot throws NotAllowedError", async ({ page }) => {
  await setContent(page, `<div id="host"><span id="a">A</span></div>`);
  const error = await page.evaluate(() => {
    const root = document.getElementById("host")!.attachShadow({ mode: "open" });
    const slot = document.createElement("slot");
    root.append(slot);
    try {
      slot.assign(document.getElementById("a")!);
      return "ok";
    } catch (thrown) {
      return (thrown as Error).name;
    }
  });
  expect(error).toBe("NotAllowedError");
});

test("assign rejects non-slottable arguments", async ({ page }) => {
  await setContent(page, `<div id="host"></div>`);
  const result = await page.evaluate(() => {
    const root = document
      .getElementById("host")!
      .attachShadow({ mode: "open", slotAssignment: "manual" });
    const slot = document.createElement("slot");
    root.append(slot);
    const outcome = (value: unknown) => {
      try {
        (slot.assign as (...args: unknown[]) => void)(value);
        return "ok";
      } catch (thrown) {
        return (thrown as Error).name;
      }
    };
    return {
      nonNode: outcome({}),
      comment: outcome(document.createComment("x")),
      // The spec does not require the node to be a host child yet; it projects on append.
      detachedElement: outcome(document.createElement("span")),
    };
  });
  expect(result).toEqual({ nonNode: "TypeError", comment: "TypeError", detachedElement: "ok" });
});
