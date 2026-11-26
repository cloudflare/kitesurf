// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Legacy Gecko/Blink layerX/layerY: the click offset inside the nearest ancestor that
// establishes a positioning, transform, or stacking layer, and pageX/pageY when none does.
// https://github.com/w3c/uievents/issues/398
import type { CDPSession, Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// The WPT layer-coords-transform.html fixture: a 4x scaled box inside a 2x scaled parent, so
// #inner's rect starts at #target's rect and is 400x400.
const TRANSFORM_PAGE = `<!doctype html><style>
    body { margin: 8px }
    div { width: 100px; height: 100px; transform-origin: 0 0 }
  </style>
  <div style="height: 200vh"></div>
  <div style="transform: scale(2); padding: 10px">
    <div id="target" style="transform: scale(2)">
      <div id="inner" style="background-color: lightblue"></div>
    </div>
  </div>
  <div style="height: 200vh"></div>`;

interface LayerProbe {
  layerX: number;
  layerY: number;
  pageX: number;
  pageY: number;
  clientX: number;
  clientY: number;
  targetId: string;
  scrollY: number;
}

// UIEvent has no layerX in the DOM lib; only MouseEvent does.
type LegacyLayerCoords = { readonly layerX: number; readonly layerY: number };

async function probeClick(
  page: Page,
  session: CDPSession,
  point: { x: number; y: number },
): Promise<LayerProbe> {
  await page.evaluate(() => {
    const w = globalThis as typeof globalThis & { __ks_layerProbe?: LayerProbe };
    w.__ks_layerProbe = undefined;
    document.addEventListener(
      "click",
      (event) => {
        w.__ks_layerProbe = {
          layerX: event.layerX,
          layerY: event.layerY,
          pageX: event.pageX,
          pageY: event.pageY,
          clientX: event.clientX,
          clientY: event.clientY,
          targetId: (event.target as Element).id,
          scrollY: window.scrollY,
        };
      },
      { once: true },
    );
  });

  for (const type of ["mousePressed", "mouseReleased"] as const) {
    await session.send("Input.dispatchMouseEvent", {
      type,
      x: point.x,
      y: point.y,
      button: "left",
      clickCount: 1,
    });
  }

  return page.evaluate(() => {
    const w = globalThis as typeof globalThis & { __ks_layerProbe?: LayerProbe };
    if (!w.__ks_layerProbe) throw new Error("the click did not reach a listener");
    return w.__ks_layerProbe;
  });
}

test("layerX/layerY measure inside the nearest transformed ancestor", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, TRANSFORM_PAGE);

  const point = await page.evaluate(() => {
    const target = document.getElementById("target");
    const inner = document.getElementById("inner");
    if (!target || !inner) throw new Error("missing transform fixture");
    target.scrollIntoView({ block: "start" });
    const rect = inner.getBoundingClientRect();
    return { x: Math.round(rect.x + 200), y: Math.round(rect.y + 200) };
  });

  const probe = await probeClick(page, cdpSession, point);

  expect(probe.targetId).toBe("inner");
  expect([probe.layerX, probe.layerY]).toEqual([200, 200]);
}, 120_000);

test("layerX/layerY fall back to pageX/pageY outside every layer ancestor", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, TRANSFORM_PAGE);

  const point = await page.evaluate(() => {
    const target = document.getElementById("target");
    const inner = document.getElementById("inner");
    if (!target || !inner) throw new Error("missing transform fixture");
    target.scrollIntoView({ block: "start" });
    const rect = inner.getBoundingClientRect();
    // Past the transformed boxes, so the click lands on the static body below them.
    return { x: Math.round(rect.right + 10), y: 200 };
  });

  const probe = await probeClick(page, cdpSession, point);

  // The click lands past the transformed boxes, on the static body.
  expect(probe.targetId).not.toBe("inner");
  expect(probe.scrollY).toBeGreaterThan(0);
  expect(probe.layerX).toBe(probe.pageX);
  expect(probe.layerY).toBe(probe.pageY);
  expect(probe.pageY).toBe(probe.clientY + probe.scrollY);
}, 120_000);

test("layerX/layerY answer 0 on a plain UIEvent and leave offsetX/offsetY alone", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><style>
       body { margin: 0 }
       #block { position: absolute; left: 41px; top: 28px; width: 120px; height: 60px;
                border-left: 4px solid #000; border-top: 2px solid #000 }
     </style>
     <div id="block"></div>`,
  );

  const report = await page.evaluate(() => {
    const block = document.getElementById("block");
    if (!block) throw new Error("missing #block");
    const plain = new UIEvent("foo") as UIEvent & LegacyLayerCoords;
    const undispatched = new MouseEvent("mousedown", { clientX: 51, clientY: 37 });
    const seen: Array<[number, number, number, number]> = [];
    block.addEventListener("mousedown", (event) => {
      seen.push([event.offsetX, event.offsetY, event.layerX, event.layerY]);
    });
    block.dispatchEvent(new MouseEvent("mousedown", { clientX: 51, clientY: 37 }));

    return {
      uiEvent: [plain.layerX, plain.layerY],
      undispatchedOffset: [undispatched.offsetX, undispatched.offsetY],
      undispatchedLayer: [undispatched.layerX, undispatched.layerY],
      seen,
    };
  });

  expect(report.uiEvent).toEqual([0, 0]);
  // Unchanged CSSOM View behaviour: outside dispatch both pairs equal pageX/pageY.
  expect(report.undispatchedOffset).toEqual([51, 37]);
  expect(report.undispatchedLayer).toEqual([51, 37]);
  // #block is absolutely positioned, so it is its own layer: 51 - 41 and 37 - 28.
  expect(report.seen).toEqual([[6, 7, 10, 9]]);
}, 120_000);
