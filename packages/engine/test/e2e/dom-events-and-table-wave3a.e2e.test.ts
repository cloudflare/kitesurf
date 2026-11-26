// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Wave 3a: slot signals are snapshotted before MutationObserver callbacks, UIEvent owns
// pseudoTarget, a pruned relatedTarget clears the dispatch state, and HTMLTableElement
// exposes its section parts.
// https://dom.spec.whatwg.org/#concept-event-dispatch

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("a slot assignment inside a MutationObserver callback signals in a later delivery", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const order = (await page.evaluate(async () => {
    const host = document.createElement("div");
    document.body.append(host);
    const root = host.attachShadow({ mode: "open" });
    root.innerHTML = "<slot></slot>";
    const slot = root.querySelector("slot") as HTMLSlotElement;

    const order: string[] = [];
    slot.addEventListener("slotchange", () => order.push("slotchange"));

    // The callback mutates the host once: that assignment belongs to the next delivery.
    let mutated = false;
    const observer = new MutationObserver(() => {
      order.push("callback");
      if (mutated) return;
      mutated = true;
      host.append(document.createElement("b"));
    });
    observer.observe(host, { childList: true });

    host.append(document.createElement("span"));
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    observer.disconnect();
    return order;
  })) as string[];

  expect(order).toEqual(["callback", "slotchange", "callback", "slotchange"]);
});

test("UIEvent owns pseudoTarget and MouseEvent inherits it", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    const owns = (proto: object, key: string): boolean =>
      Object.prototype.hasOwnProperty.call(proto, key);
    const pseudo = document.createElement("div");

    const mouse = new MouseEvent("click");
    const mouseInitial = Reflect.get(mouse, "pseudoTarget") as unknown;
    Reflect.set(mouse, "pseudoTarget", pseudo);

    const ui = new UIEvent("demo");
    Reflect.set(ui, "pseudoTarget", pseudo);

    return {
      uiOwns: owns(UIEvent.prototype, "pseudoTarget"),
      mouseOwns: owns(MouseEvent.prototype, "pseudoTarget"),
      mouseIsUIEvent: mouse instanceof UIEvent,
      mouseInitial,
      mouseRoundTrip: Reflect.get(mouse, "pseudoTarget") === pseudo,
      uiRoundTrip: Reflect.get(ui, "pseudoTarget") === pseudo,
    };
  })) as {
    uiOwns: boolean;
    mouseOwns: boolean;
    mouseIsUIEvent: boolean;
    mouseInitial: unknown;
    mouseRoundTrip: boolean;
    uiRoundTrip: boolean;
  };

  expect(report).toEqual({
    uiOwns: true,
    mouseOwns: false,
    mouseIsUIEvent: true,
    mouseInitial: null,
    mouseRoundTrip: true,
    uiRoundTrip: true,
  });
});

test("dispatch clears the dispatch flag so initEvent works afterward", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    const host = document.createElement("div");
    const shadow = host.attachShadow({ mode: "closed" });

    let listenerRan = false;
    host.addEventListener("heya", () => {
      listenerRan = true;
    });
    const event = new FocusEvent("heya", { relatedTarget: shadow, cancelable: true });
    event.preventDefault();
    const returned = host.dispatchEvent(event);
    const afterDispatch = {
      phase: event.eventPhase,
      currentTargetCleared: event.currentTarget === null,
      pathLength: event.composedPath().length,
    };

    // DOM §2.9 step 11 unsets the dispatch flag, so initEvent works again.
    event.initEvent("x");
    return { listenerRan, returned, afterDispatch, typeAfterInit: event.type };
  })) as {
    listenerRan: boolean;
    returned: boolean;
    afterDispatch: {
      phase: number;
      currentTargetCleared: boolean;
      pathLength: number;
    };
    typeAfterInit: string;
  };

  expect(report.listenerRan).toBe(false);
  expect(report.returned).toBe(false);
  expect(report.afterDispatch).toEqual({
    phase: 0,
    currentTargetCleared: true,
    pathLength: 0,
  });
  expect(report.typeAfterInit).toBe("x");
});

test("unpruned dispatches keep their target and relatedTarget", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    const host = document.createElement("div");
    const related = document.createElement("div");
    document.body.append(host, related);
    const lightEvent = new FocusEvent("demo", { relatedTarget: related });
    host.dispatchEvent(lightEvent);

    // A shadow relatedTarget with no listener to prune retargets both values to the host.
    const shadowHost = document.createElement("div");
    const shadow = shadowHost.attachShadow({ mode: "closed" });
    const shadowEvent = new FocusEvent("demo", { relatedTarget: shadow });
    shadowHost.dispatchEvent(shadowEvent);

    return {
      lightTarget: lightEvent.target === host,
      lightRelated: lightEvent.relatedTarget === related,
      unprunedTarget: shadowEvent.target === shadowHost,
      unprunedRelated: shadowEvent.relatedTarget === shadowHost,
    };
  })) as {
    lightTarget: boolean;
    lightRelated: boolean;
    unprunedTarget: boolean;
    unprunedRelated: boolean;
  };

  expect(report).toEqual({
    lightTarget: true,
    lightRelated: true,
    unprunedTarget: true,
    unprunedRelated: true,
  });
});

test("HTMLTableElement exposes live tBodies and its section parts", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    const table = document.createElement("table");
    table.innerHTML = "<tbody><tr><td>cell</td></tr></tbody>";
    document.body.append(table);

    const cellText = table.tBodies[0]!.rows[0]!.cells[0]!.textContent;

    const beforeAppend = table.tBodies.length;
    const second = document.createElement("tbody");
    table.append(second);
    const afterAppend = table.tBodies.length;
    second.remove();
    const afterRemove = table.tBodies.length;

    const head = document.createElement("thead");
    table.tHead = head;
    const headIsFirst = table.firstElementChild === head;
    const foot = document.createElement("tfoot");
    table.tFoot = foot;
    const footIsLast = table.lastElementChild === foot;
    const caption = document.createElement("caption");
    table.caption = caption;
    const captionIsFirst = table.firstElementChild === caption;

    // Only direct children count: a thead nested in a cell is not the table's head.
    const nested = document.createElement("table");
    const nestedSection = nested.appendChild(document.createElement("tbody"));
    const nestedRow = nestedSection.appendChild(document.createElement("tr"));
    const nestedCell = nestedRow.appendChild(document.createElement("td"));
    nestedCell.appendChild(document.createElement("thead"));

    table.tHead = null;
    table.tFoot = null;
    table.caption = null;

    return {
      cellText,
      beforeAppend,
      afterAppend,
      afterRemove,
      headIsFirst,
      footIsLast,
      captionIsFirst,
      nestedHead: nested.tHead === null,
      cleared: table.tHead === null && table.tFoot === null && table.caption === null,
      tbodyStillThere: table.tBodies.length,
    };
  })) as {
    cellText: string | null;
    beforeAppend: number;
    afterAppend: number;
    afterRemove: number;
    headIsFirst: boolean;
    footIsLast: boolean;
    captionIsFirst: boolean;
    nestedHead: boolean;
    cleared: boolean;
    tbodyStillThere: number;
  };

  expect(report).toEqual({
    cellText: "cell",
    beforeAppend: 1,
    afterAppend: 2,
    afterRemove: 1,
    headIsFirst: true,
    footIsLast: true,
    captionIsFirst: true,
    nestedHead: true,
    cleared: true,
    tbodyStillThere: 1,
  });
});
