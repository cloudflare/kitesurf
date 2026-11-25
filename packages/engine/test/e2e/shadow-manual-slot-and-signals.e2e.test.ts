// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTML §4.2.3: ShadowRootInit.slotAssignment selects manual assignment, and
// HTMLSlotElement.assign() sets a slot's author-ordered assignee list.
// https://dom.spec.whatwg.org/#dom-shadowrootinit-slotassignment
// https://dom.spec.whatwg.org/#dom-htmlslotelement-assign

// HTML §4.13.3: disabledFeatures can disable a custom element's shadow roots.
// https://html.spec.whatwg.org/multipage/custom-elements.html

// CSSOM View §8: DocumentOrShadowRoot hit testing retargets across shadow boundaries.
// https://drafts.csswg.org/cssom-view/#dom-documentorshadowroot-elementfrompoint

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("manual slot assignment validates slotAssignment and assign() arguments", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    const host = document.createElement("div");
    document.body.append(host);
    const root = host.attachShadow({ mode: "open", slotAssignment: "manual" });
    root.innerHTML = "<slot></slot>";
    const slot = root.querySelector("slot") as HTMLSlotElement;
    const first = document.createElement("span");
    first.id = "first";
    const second = document.createElement("span");
    second.id = "second";
    host.append(first, second);

    const thrownName = (fn: () => unknown): string | null => {
      try {
        fn();
        return null;
      } catch (error) {
        return (error as Error).name;
      }
    };
    const assignRaw = (...args: unknown[]): void => {
      Reflect.apply(slot.assign, slot, args);
    };

    const invalidSlotAssignment = thrownName(() => {
      Reflect.apply(host.attachShadow, host, [{ mode: "open", slotAssignment: "foo" }]);
    });
    const arrayArgument = thrownName(() => assignRaw([first]));
    const commentArgument = thrownName(() => assignRaw(document.createComment("c")));
    const nullArgument = thrownName(() => assignRaw(null));
    const primitiveArgument = thrownName(() => assignRaw("x"));

    slot.assign(second, first, second);

    return {
      slotAssignment: root.slotAssignment,
      invalidSlotAssignment,
      arrayArgument,
      commentArgument,
      nullArgument,
      primitiveArgument,
      assigned: slot.assignedNodes().map((node) => (node as Element).id),
    };
  })) as {
    slotAssignment: string;
    invalidSlotAssignment: string | null;
    arrayArgument: string | null;
    commentArgument: string | null;
    nullArgument: string | null;
    primitiveArgument: string | null;
    assigned: string[];
  };

  expect(report).toEqual({
    slotAssignment: "manual",
    invalidSlotAssignment: "TypeError",
    arrayArgument: "TypeError",
    commentArgument: "TypeError",
    nullArgument: "TypeError",
    primitiveArgument: "TypeError",
    assigned: ["second", "first"],
  });
});

test("assign() moves a node between manual roots and signals both slots", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(async () => {
    const hostA = document.createElement("div");
    const hostB = document.createElement("div");
    document.body.append(hostA, hostB);
    const rootA = hostA.attachShadow({ mode: "open", slotAssignment: "manual" });
    const rootB = hostB.attachShadow({ mode: "open", slotAssignment: "manual" });
    rootA.innerHTML = "<slot></slot>";
    rootB.innerHTML = "<slot></slot>";
    const slotA = rootA.querySelector("slot") as HTMLSlotElement;
    const slotB = rootB.querySelector("slot") as HTMLSlotElement;
    const child = document.createElement("span");
    hostA.append(child);

    const seen: string[] = [];
    slotA.addEventListener("slotchange", () => seen.push("a"));
    slotB.addEventListener("slotchange", () => seen.push("b"));
    const tick = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 0));

    slotA.assign(child);
    await tick();
    const afterFirst = seen.slice().sort();
    seen.length = 0;
    slotB.assign(child);
    await tick();

    return {
      afterFirst,
      afterSecond: seen.slice().sort(),
      assignedA: slotA.assignedNodes().length,
      assignedB: slotB.assignedNodes().length,
      // The node is not a light child of host B, so it is not projected there.
      childProjectedToB: child.assignedSlot === slotB,
    };
  })) as {
    afterFirst: string[];
    afterSecond: string[];
    assignedA: number;
    assignedB: number;
    childProjectedToB: boolean;
  };

  expect(report).toEqual({
    afterFirst: ["a"],
    afterSecond: ["a", "b"],
    assignedA: 0,
    assignedB: 0,
    childProjectedToB: false,
  });
});

test("assigning an empty element clears the fallback text's layout", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(async () => {
    const host = document.createElement("div");
    document.body.append(host);
    const root = host.attachShadow({ mode: "open", slotAssignment: "manual" });
    root.innerHTML = "<slot>fallback text</slot>";
    const slot = root.querySelector("slot") as HTMLSlotElement;

    const before = host.getBoundingClientRect().height;
    const empty = document.createElement("span");
    host.append(empty);
    slot.assign(empty);
    await new Promise<void>((resolve) => setTimeout(resolve, 0));

    return {
      before,
      after: host.getBoundingClientRect().height,
      assigned: slot.assignedNodes().length,
    };
  })) as { before: number; after: number; assigned: number };

  expect(report.before).toBeGreaterThan(0);
  expect(report.after).toBe(0);
  expect(report.assigned).toBe(1);
});

test("a transient slot removed after assignment still fires slotchange", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(async () => {
    const host = document.createElement("div");
    document.body.append(host);
    const root = host.attachShadow({ mode: "open" });
    root.innerHTML = "<slot></slot>";
    const slot = root.querySelector("slot") as HTMLSlotElement;
    const seen: string[] = [];
    slot.addEventListener("slotchange", () => seen.push("slotchange"));

    host.appendChild(document.createElement("span"));
    root.removeChild(slot);
    await new Promise<void>((resolve) => setTimeout(resolve, 0));

    return { seen, assigned: slot.assignedNodes().length };
  })) as { seen: string[]; assigned: number };

  expect(report).toEqual({ seen: ["slotchange"], assigned: 0 });
});

test("slotchange fires after MutationObserver callbacks for the same mutation", async ({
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
    const observer = new MutationObserver(() => order.push("mutation-observer"));
    observer.observe(host, { childList: true });
    slot.addEventListener("slotchange", () => order.push("slotchange"));

    host.appendChild(document.createElement("span"));
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    observer.disconnect();
    return order;
  })) as string[];

  expect(order).toEqual(["mutation-observer", "slotchange"]);
});

test("fallback mutations signal only while the slot has no assigned nodes", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(async () => {
    const host = document.createElement("div");
    document.body.append(host);
    const root = host.attachShadow({ mode: "open" });
    root.innerHTML = "<slot></slot>";
    const slot = root.querySelector("slot") as HTMLSlotElement;
    const events: string[] = [];
    slot.addEventListener("slotchange", () => events.push("slotchange"));
    const tick = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 0));

    const fallback = document.createElement("span");
    slot.appendChild(fallback);
    await tick();
    const fallbackInserted = events.length;

    const child = document.createElement("span");
    host.appendChild(child);
    await tick();
    const assigned = events.length;
    events.length = 0;

    // Negative control: fallback content cannot render while a node is assigned.
    slot.appendChild(document.createElement("b"));
    await tick();
    const whileAssigned = events.length;

    host.removeChild(child);
    await tick();
    const unassigned = events.length;
    events.length = 0;

    slot.removeChild(fallback);
    await tick();
    const emptyFallbackRemoved = events.length;

    return { fallbackInserted, assigned, whileAssigned, unassigned, emptyFallbackRemoved };
  })) as {
    fallbackInserted: number;
    assigned: number;
    whileAssigned: number;
    unassigned: number;
    emptyFallbackRemoved: number;
  };

  expect(report).toEqual({
    fallbackInserted: 1,
    assigned: 2,
    whileAssigned: 0,
    unassigned: 1,
    emptyFallbackRemoved: 1,
  });
});

test("disabledFeatures disables shadow roots case-sensitively", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    class Autonomous extends HTMLElement {}
    Object.defineProperty(Autonomous, "disabledFeatures", { value: ["shadow"] });
    customElements.define("ce-shadow-disabled", Autonomous);

    class Heading extends HTMLElement {}
    Object.defineProperty(Heading, "disabledFeatures", { value: ["shadow"] });
    customElements.define("ce-shadow-heading", Heading, { extends: "h2" });

    class Uppercase extends HTMLElement {}
    Object.defineProperty(Uppercase, "disabledFeatures", { value: ["SHADOW"] });
    customElements.define("ce-shadow-uppercase", Uppercase);

    const thrownName = (fn: () => unknown): string | null => {
      try {
        fn();
        return null;
      } catch (error) {
        return (error as Error).name;
      }
    };

    const autonomous = document.createElement("ce-shadow-disabled");
    const builtin = document.createElement("h2", { is: "ce-shadow-heading" });
    const uppercase = document.createElement("ce-shadow-uppercase");
    const uppercaseRoot = uppercase.attachShadow({ mode: "open" });

    return {
      autonomous: thrownName(() => autonomous.attachShadow({ mode: "open" })),
      builtin: thrownName(() => builtin.attachShadow({ mode: "open" })),
      uppercase: uppercaseRoot.mode,
    };
  })) as { autonomous: string | null; builtin: string | null; uppercase: string };

  expect(report).toEqual({
    autonomous: "NotSupportedError",
    builtin: "NotSupportedError",
    uppercase: "open",
  });
});

test("elementFromPoint retargets document and shadow roots", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><style>
       body { margin: 0 }
       .host { position: absolute; width: 100px; height: 40px }
       #direct { left: 0; top: 0 }
       #nested { left: 0; top: 50px }
       #slotted { left: 0; top: 100px }
       .fill { display: block; width: 100px; height: 40px }
     </style>
     <div id="direct" class="host"></div>
     <div id="nested" class="host"></div>
     <div id="slotted" class="host"><span id="light" class="fill">slotted</span></div>`,
  );

  const report = (await page.evaluate(() => {
    const direct = document.getElementById("direct")!;
    const nested = document.getElementById("nested")!;
    const slotted = document.getElementById("slotted")!;

    direct.attachShadow({ mode: "open" }).innerHTML = "direct text";
    const nestedRoot = nested.attachShadow({ mode: "open" });
    nestedRoot.innerHTML = '<span id="shadowspan" class="fill">shadow</span>';
    const slottedRoot = slotted.attachShadow({ mode: "open" });
    slottedRoot.innerHTML = '<slot id="slot"></slot>';

    const label = (element: Element | null): string | null =>
      element ? element.id || element.tagName.toLowerCase() : null;
    const labels = (elements: Element[]): string[] =>
      elements.map((element) => element.id || element.tagName.toLowerCase());

    return {
      directDocumentPoint: label(document.elementFromPoint(50, 20)),
      directShadowPoint: label(direct.shadowRoot!.elementFromPoint(50, 20)),
      nestedDocumentPoint: label(document.elementFromPoint(50, 70)),
      nestedShadowPoint: label(nestedRoot.elementFromPoint(50, 70)),
      slottedDocumentPoint: label(document.elementFromPoint(50, 120)),
      slottedShadowPoint: label(slottedRoot.elementFromPoint(50, 120)),
      directDocumentList: labels(document.elementsFromPoint(50, 20)),
      nestedShadowList: labels(nestedRoot.elementsFromPoint(50, 70)),
      slottedDocumentList: labels(document.elementsFromPoint(50, 120)),
      slottedShadowList: labels(slottedRoot.elementsFromPoint(50, 120)),
    };
  })) as Record<string, string | string[] | null>;

  expect(report).toEqual({
    directDocumentPoint: "direct",
    directShadowPoint: "direct",
    nestedDocumentPoint: "nested",
    nestedShadowPoint: "shadowspan",
    slottedDocumentPoint: "light",
    slottedShadowPoint: "light",
    directDocumentList: ["direct", "body", "html"],
    nestedShadowList: ["shadowspan", "nested", "body", "html"],
    slottedDocumentList: ["light", "slotted", "body", "html"],
    slottedShadowList: ["light", "slot", "slotted", "body", "html"],
  });
});
