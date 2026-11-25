// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

interface ClearTargetsReport {
  uncleared: string[];
  moved: { target: boolean; relatedTarget: boolean; reparented: boolean };
  retarget: { target: boolean; relatedTarget: boolean; lightRelatedTarget: boolean };
  sameShadowTree: { target: boolean; relatedTarget: boolean };
  light: { target: boolean; relatedTarget: boolean };
  documentTarget: boolean;
  dispatchReturns: { prevented: boolean; plain: boolean };
  composedPathLengths: number[];
  hostTargets: boolean[];
  hostHitsAfterStop: number;
}

test("dispatch on a shadow-tree target clears target and relatedTarget", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    const host = document.createElement("div");
    document.body.append(host);
    const shadow = host.attachShadow({ mode: "closed" });
    const slot = shadow.appendChild(document.createElement("slot"));
    const inner = shadow.appendChild(document.createElement("span"));

    // Shadow roots and their descendants keep neither target nor relatedTarget.
    const shadowTargets: Array<[string, EventTarget]> = [
      ["shadow", shadow],
      ["slot", slot],
    ];
    const relatedTargets: Array<[string, EventTarget]> = [
      ["xhr", new XMLHttpRequest()],
      ["window", window],
      ["host", host],
    ];
    const uncleared: string[] = [];
    for (const [targetName, target] of shadowTargets) {
      for (const [relatedName, relatedTarget] of relatedTargets) {
        const event = new FocusEvent("demo", { relatedTarget });
        target.dispatchEvent(event);
        if (event.target !== null || event.relatedTarget !== null) {
          uncleared.push(`${targetName}/${relatedName}`);
        }
      }
    }

    // The clear decision is made at dispatch start, so moving the target out of the
    // shadow tree during dispatch does not keep its target.
    const moved = shadow.appendChild(document.createElement("span"));
    const movedEvent = new FocusEvent("demo", { relatedTarget: host });
    moved.addEventListener("demo", () => document.body.append(moved), { once: true });
    moved.dispatchEvent(movedEvent);
    const movedReport = {
      target: movedEvent.target === null,
      relatedTarget: movedEvent.relatedTarget === null,
      reparented: moved.parentNode === document.body,
    };

    // A light-DOM target is not cleared; relatedTarget ends shadow-adjusted against the
    // window, which for a shadow-tree value is its host.
    const retargetEvent = new FocusEvent("demo", { relatedTarget: shadow });
    host.dispatchEvent(retargetEvent);

    const light = document.createElement("div");
    document.body.append(light);

    // A light-DOM relatedTarget is already shadow-adjusted, so dispatch leaves it unchanged.
    const lightRelatedEvent = new FocusEvent("demo", { relatedTarget: light });
    host.dispatchEvent(lightRelatedEvent);

    // A shadow-tree target clears a relatedTarget that shares its shadow tree.
    const sameTreeEvent = new FocusEvent("demo", { relatedTarget: inner });
    slot.dispatchEvent(sameTreeEvent);

    const lightEvent = new FocusEvent("demo", { relatedTarget: host });
    light.dispatchEvent(lightEvent);
    const documentEvent = new FocusEvent("demo");
    document.dispatchEvent(documentEvent);

    light.addEventListener("demo", (event) => event.preventDefault(), { once: true });
    const preventedReturn = light.dispatchEvent(new FocusEvent("demo", { cancelable: true }));
    const plainReturn = light.dispatchEvent(new FocusEvent("demo"));

    const lightPathEvent = new FocusEvent("demo");
    light.dispatchEvent(lightPathEvent);
    const shadowPathEvent = new FocusEvent("demo");
    shadow.dispatchEvent(shadowPathEvent);

    const hostTargets: boolean[] = [];
    host.addEventListener("demo", (event) => hostTargets.push(event.target === host));
    inner.dispatchEvent(new FocusEvent("demo", { bubbles: true, composed: true }));

    let hostHitsAfterStop = 0;
    host.addEventListener("demo", () => hostHitsAfterStop++);
    inner.addEventListener("demo", (event) => event.stopPropagation(), { once: true });
    inner.dispatchEvent(new FocusEvent("demo", { bubbles: true, composed: true }));

    return {
      uncleared,
      moved: movedReport,
      retarget: {
        target: retargetEvent.target === host,
        relatedTarget: retargetEvent.relatedTarget === host,
        lightRelatedTarget: lightRelatedEvent.relatedTarget === light,
      },
      sameShadowTree: {
        target: sameTreeEvent.target === null,
        relatedTarget: sameTreeEvent.relatedTarget === null,
      },
      light: {
        target: lightEvent.target === light,
        relatedTarget: lightEvent.relatedTarget === host,
      },
      documentTarget: documentEvent.target === document,
      dispatchReturns: { prevented: preventedReturn, plain: plainReturn },
      composedPathLengths: [
        lightPathEvent.composedPath().length,
        shadowPathEvent.composedPath().length,
      ],
      hostTargets,
      hostHitsAfterStop,
    };
  })) as ClearTargetsReport;

  expect(report.uncleared).toEqual([]);
  expect(report.moved).toEqual({ target: true, relatedTarget: true, reparented: true });
  expect(report.retarget).toEqual({ target: true, relatedTarget: true, lightRelatedTarget: true });
  expect(report.sameShadowTree).toEqual({ target: true, relatedTarget: true });
  expect(report.light).toEqual({ target: true, relatedTarget: true });
  expect(report.documentTarget).toBe(true);
  expect(report.dispatchReturns).toEqual({ prevented: false, plain: true });
  expect(report.composedPathLengths).toEqual([0, 0]);
  expect(report.hostTargets).toEqual([true]);
  expect(report.hostHitsAfterStop).toBe(0);
});
