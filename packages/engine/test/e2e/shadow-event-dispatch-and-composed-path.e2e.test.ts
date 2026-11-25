// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// DOM §2.9: the event path is built once, retargeted from that snapshot, and only reaches
// window for a tree that is connected to the page document.
// https://dom.spec.whatwg.org/#concept-event-dispatch

test("composed events reach window only from a connected tree", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    const labels = new Map<EventTarget, string>();
    const named = <T extends EventTarget>(target: T, label: string): T => {
      labels.set(target, label);
      return target;
    };
    named(window, "window");
    named(document, "document");
    named(document.documentElement, "html");
    named(document.body, "body");
    const pathOf = (event: Event): string[] =>
      event.composedPath().map((target) => labels.get(target) ?? "unlabelled");

    // A detached tree ends its walk at the detached host, so window is not in the path.
    const detachedHost = named(document.createElement("div"), "detachedHost");
    const detachedRoot = named(detachedHost.attachShadow({ mode: "open" }), "detachedRoot");
    const detachedTarget = named(
      detachedRoot.appendChild(document.createElement("span")),
      "detachedTarget",
    );
    let detachedWindowHits = 0;
    const onDetached = () => detachedWindowHits++;
    window.addEventListener("rc1-detached", onDetached);
    let detachedPath: string[] = [];
    detachedTarget.addEventListener("rc1-detached", (event) => {
      detachedPath = pathOf(event);
    });
    detachedTarget.dispatchEvent(new Event("rc1-detached", { bubbles: true, composed: true }));
    window.removeEventListener("rc1-detached", onDetached);

    // A connected tree puts window last in the path and invokes its listeners.
    const host = named(document.createElement("div"), "host");
    document.body.append(host);
    const root = named(host.attachShadow({ mode: "open" }), "root");
    const target = named(root.appendChild(document.createElement("span")), "target");
    let connectedWindowHits = 0;
    const onConnected = () => connectedWindowHits++;
    window.addEventListener("rc1-connected", onConnected);
    let connectedPath: string[] = [];
    target.addEventListener("rc1-connected", (event) => {
      connectedPath = pathOf(event);
    });
    target.dispatchEvent(new Event("rc1-connected", { bubbles: true, composed: true }));
    window.removeEventListener("rc1-connected", onConnected);

    // load events on a connected node stop at the document.
    const image = named(document.createElement("img"), "image");
    document.body.append(image);
    let loadPath: string[] = [];
    image.addEventListener("load", (event) => {
      loadPath = pathOf(event);
    });
    image.dispatchEvent(new Event("load"));

    return { detachedPath, detachedWindowHits, connectedPath, connectedWindowHits, loadPath };
  })) as {
    detachedPath: string[];
    detachedWindowHits: number;
    connectedPath: string[];
    connectedWindowHits: number;
    loadPath: string[];
  };

  expect(report.detachedPath).toEqual(["detachedTarget", "detachedRoot", "detachedHost"]);
  expect(report.detachedWindowHits).toBe(0);
  expect(report.connectedPath).toEqual([
    "target",
    "root",
    "host",
    "body",
    "html",
    "document",
    "window",
  ]);
  expect(report.connectedWindowHits).toBe(1);
  expect(report.loadPath).toEqual(["image", "body", "html", "document"]);
});

test("dispatch leaves the target and relatedTarget the built path implies", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    const shadowTree = (hostMode: "open" | "closed") => {
      const host = document.createElement("div");
      document.body.append(host);
      const root = host.attachShadow({ mode: hostMode });
      const inner = root.appendChild(document.createElement("span"));
      return { host, root, inner };
    };
    const probe = (target: EventTarget, type: string, init: EventInit = {}) => {
      const event = new Event(type, { bubbles: true, ...init });
      target.dispatchEvent(event);
      return event;
    };

    // Composed events from a shadow tree end with the outermost host as their target.
    const open = shadowTree("open");
    const openEvent = probe(open.inner, "rc2-open", { composed: true });

    // The same holds when listeners ran, including inside the shadow tree.
    const listened = shadowTree("open");
    listened.host.addEventListener("rc2-listened", () => {});
    listened.inner.addEventListener("rc2-listened", () => {});
    const listenedEvent = probe(listened.inner, "rc2-listened", { composed: true });

    const closed = shadowTree("closed");
    const closedEvent = probe(closed.inner, "rc2-closed", { composed: true });

    // Nested roots retarget all the way to the outer host.
    const outerHost = document.createElement("div");
    document.body.append(outerHost);
    const outerRoot = outerHost.attachShadow({ mode: "open" });
    const midHost = outerRoot.appendChild(document.createElement("div"));
    const midRoot = midHost.attachShadow({ mode: "open" });
    const nestedTarget = midRoot.appendChild(document.createElement("span"));
    const nestedEvent = probe(nestedTarget, "rc2-nested", { composed: true });

    // A non-composed event never leaves the shadow tree, so its target is cleared.
    const scoped = shadowTree("open");
    const scopedFromInner = probe(scoped.inner, "rc2-scoped", {});
    const scopedFromRoot = probe(scoped.root, "rc2-scoped-root", {});
    const scopedRelated = new FocusEvent("rc2-scoped-related", {
      bubbles: true,
      relatedTarget: scoped.root.appendChild(document.createElement("span")),
    });
    scoped.inner.dispatchEvent(scopedRelated);

    // A relatedTarget in the same shadow tree prunes the path at that root, so both clear.
    const sameTree = shadowTree("open");
    const sameTreeRelated = sameTree.root.appendChild(document.createElement("span"));
    const sameTreeEvent = new FocusEvent("rc2-same-tree", {
      bubbles: true,
      composed: true,
      relatedTarget: sameTreeRelated,
    });
    sameTree.inner.dispatchEvent(sameTreeEvent);

    // A relatedTarget in another shadow tree retargets each side to its own host.
    const container = document.createElement("div");
    document.body.append(container);
    const host1 = container.appendChild(document.createElement("div"));
    const root1 = host1.attachShadow({ mode: "open" });
    const target1 = root1.appendChild(document.createElement("span"));
    const host2 = container.appendChild(document.createElement("div"));
    const root2 = host2.attachShadow({ mode: "open" });
    const related2 = root2.appendChild(document.createElement("span"));
    const crossEvent = new FocusEvent("rc2-cross", {
      bubbles: true,
      composed: true,
      relatedTarget: related2,
    });
    target1.dispatchEvent(crossEvent);

    // Moving a light-DOM target into a shadow tree mid-dispatch changes neither value.
    const moveHost = document.createElement("div");
    document.body.append(moveHost);
    const moveRoot = moveHost.attachShadow({ mode: "open" });
    const moveTarget = document.createElement("div");
    document.body.append(moveTarget);
    const moveEvent = new FocusEvent("rc2-move", {
      bubbles: true,
      composed: true,
      relatedTarget: moveHost,
    });
    moveTarget.addEventListener("rc2-move", () => moveRoot.append(moveTarget), { once: true });
    moveTarget.dispatchEvent(moveEvent);

    const settled = (event: Event) => ({
      phase: event.eventPhase,
      currentTarget: event.currentTarget,
      pathLength: event.composedPath().length,
    });

    return {
      open: { targetIsHost: openEvent.target === open.host, ...settled(openEvent) },
      listened: { targetIsHost: listenedEvent.target === listened.host, ...settled(listenedEvent) },
      closed: { targetIsHost: closedEvent.target === closed.host, ...settled(closedEvent) },
      nested: { targetIsHost: nestedEvent.target === outerHost, ...settled(nestedEvent) },
      scoped: {
        fromInner: scopedFromInner.target === null,
        fromRoot: scopedFromRoot.target === null,
        related: scopedRelated.target === null && scopedRelated.relatedTarget === null,
      },
      sameTree: {
        target: sameTreeEvent.target === null,
        relatedTarget: sameTreeEvent.relatedTarget === null,
      },
      cross: {
        target: crossEvent.target === host1,
        relatedTarget: crossEvent.relatedTarget === host2,
      },
      moved: {
        target: moveEvent.target === moveTarget,
        relatedTarget: moveEvent.relatedTarget === moveHost,
        reparented: moveTarget.parentNode === moveRoot,
      },
    };
  })) as {
    open: {
      targetIsHost: boolean;
      phase: number;
      currentTarget: EventTarget | null;
      pathLength: number;
    };
    listened: {
      targetIsHost: boolean;
      phase: number;
      currentTarget: EventTarget | null;
      pathLength: number;
    };
    closed: {
      targetIsHost: boolean;
      phase: number;
      currentTarget: EventTarget | null;
      pathLength: number;
    };
    nested: {
      targetIsHost: boolean;
      phase: number;
      currentTarget: EventTarget | null;
      pathLength: number;
    };
    scoped: { fromInner: boolean; fromRoot: boolean; related: boolean };
    sameTree: { target: boolean; relatedTarget: boolean };
    cross: { target: boolean; relatedTarget: boolean };
    moved: { target: boolean; relatedTarget: boolean; reparented: boolean };
  };

  const settledHost = { targetIsHost: true, phase: 0, currentTarget: null, pathLength: 0 };
  expect(report.open).toEqual(settledHost);
  expect(report.listened).toEqual(settledHost);
  expect(report.closed).toEqual(settledHost);
  expect(report.nested).toEqual(settledHost);
  expect(report.scoped).toEqual({ fromInner: true, fromRoot: true, related: true });
  expect(report.sameTree).toEqual({ target: true, relatedTarget: true });
  expect(report.cross).toEqual({ target: true, relatedTarget: true });
  expect(report.moved).toEqual({ target: true, relatedTarget: true, reparented: true });
});

test("a relatedTarget outside the target's root prunes the event path", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    const labels = new Map<EventTarget, string>();
    const named = <T extends EventTarget>(target: T, label: string): T => {
      labels.set(target, label);
      return target;
    };
    named(window, "window");
    named(document, "document");
    named(document.documentElement, "html");
    named(document.body, "body");
    const pathOf = (event: Event): string[] =>
      event.composedPath().map((target) => labels.get(target) ?? "unlabelled");

    // Both ends in one shadow tree: the path stops at the root and never reaches the host.
    const host = named(document.createElement("div"), "host");
    document.body.append(host);
    const root = named(host.attachShadow({ mode: "open" }), "root");
    const target = named(root.appendChild(document.createElement("span")), "target");
    const related = named(root.appendChild(document.createElement("span")), "related");

    let atTarget: string[] = [];
    let atRoot: string[] = [];
    target.addEventListener("rc4-same", (event) => {
      atTarget = pathOf(event);
    });
    root.addEventListener("rc4-same", (event) => {
      atRoot = pathOf(event);
    });
    target.dispatchEvent(
      new FocusEvent("rc4-same", { bubbles: true, composed: true, relatedTarget: related }),
    );

    let atTargetSelf: string[] = [];
    target.addEventListener("rc4-self", (event) => {
      atTargetSelf = pathOf(event);
    });
    target.dispatchEvent(
      new FocusEvent("rc4-self", { bubbles: true, composed: true, relatedTarget: target }),
    );

    // Different shadow trees: the path continues to the container, relatedTarget retargets.
    const container = named(document.createElement("div"), "container");
    document.body.append(container);
    const host1 = named(container.appendChild(document.createElement("div")), "host1");
    const root1 = named(host1.attachShadow({ mode: "open" }), "sr1");
    const target1 = named(root1.appendChild(document.createElement("span")), "target1");
    const host2 = named(container.appendChild(document.createElement("div")), "host2");
    const root2 = named(host2.attachShadow({ mode: "open" }), "sr2");
    const related2 = named(root2.appendChild(document.createElement("span")), "related2");
    let crossPath: string[] = [];
    let crossRelated: EventTarget | null = null;
    container.addEventListener("rc4-cross", (event) => {
      crossPath = pathOf(event);
      crossRelated = event instanceof FocusEvent ? event.relatedTarget : null;
    });
    target1.dispatchEvent(
      new FocusEvent("rc4-cross", { bubbles: true, composed: true, relatedTarget: related2 }),
    );

    // A light-DOM ancestor relatedTarget shares the target's (null) root, so nothing prunes.
    const ancestor = named(document.createElement("div"), "ancestor");
    document.body.append(ancestor);
    const child = named(ancestor.appendChild(document.createElement("div")), "child");
    let lightPath: string[] = [];
    child.addEventListener("rc4-light", (event) => {
      lightPath = pathOf(event);
    });
    child.dispatchEvent(
      new FocusEvent("rc4-light", { bubbles: true, composed: true, relatedTarget: ancestor }),
    );

    return {
      atTarget,
      atRoot,
      atTargetSelf,
      crossPath,
      crossRelatedIsHost2: crossRelated === host2,
      lightPath,
      lightIncludesAncestor: lightPath.includes("ancestor"),
    };
  })) as {
    atTarget: string[];
    atRoot: string[];
    atTargetSelf: string[];
    crossPath: string[];
    crossRelatedIsHost2: boolean;
    lightPath: string[];
    lightIncludesAncestor: boolean;
  };

  expect(report.atTarget).toEqual(["target", "root"]);
  expect(report.atRoot).toEqual(["target", "root"]);
  expect(report.atTargetSelf).toEqual(["target", "root"]);
  expect(report.crossPath.slice(0, 4)).toEqual(["target1", "sr1", "host1", "container"]);
  expect(report.crossPath.slice(-2)).toEqual(["document", "window"]);
  expect(report.crossRelatedIsHost2).toBe(true);
  expect(report.lightIncludesAncestor).toBe(true);
});

test("a slotted target's relatedTarget prunes at the shadow host, not before it", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  // WPT /shadow-dom/Extensions-to-Event-Interface.html: B is a light child of A slotted into
  // A's shadow root, the target B1a is slotted inside B's shadow root, and the relatedTarget
  // sits in a root nested in A's. Retargeting the target against A yields B, not A, so A stays
  // in the path. A is a detached root, so the path ends there.
  const report = (await page.evaluate(() => {
    const labels = new Map<EventTarget, string>();
    const named = <T extends EventTarget>(target: T, label: string): T => {
      labels.set(target, label);
      return target;
    };
    const pathOf = (event: Event): string[] =>
      event.composedPath().map((target) => labels.get(target) ?? "unlabelled");

    const a = named(document.createElement("div"), "A");
    const aRoot = named(a.attachShadow({ mode: "open" }), "A-SR");
    const a1 = named(aRoot.appendChild(document.createElement("div")), "A1");
    const a1Root = named(a1.attachShadow({ mode: "open" }), "A1-SR");
    const a1a = named(a1Root.appendChild(document.createElement("div")), "A1a");
    const a2Slot = named(aRoot.appendChild(document.createElement("slot")), "A2-S");

    const b = named(a.appendChild(document.createElement("div")), "B");
    const bRoot = named(b.attachShadow({ mode: "open" }), "B-SR");
    const b1 = named(bRoot.appendChild(document.createElement("div")), "B1");
    const b1Root = named(b1.attachShadow({ mode: "open" }), "B1-SR");
    named(b1Root.appendChild(document.createElement("div")), "B1b");
    named(b1Root.appendChild(document.createElement("slot")), "B1c-S");
    const b1a = named(b1.appendChild(document.createElement("div")), "B1a");

    let atTarget: string[] = [];
    let atA: string[] = [];
    let targetAtA: EventTarget | null = null;
    let relatedAtA: EventTarget | null = null;
    b1a.addEventListener("rc7-cross", (event) => {
      atTarget = pathOf(event);
    });
    a.addEventListener("rc7-cross", (event) => {
      atA = pathOf(event);
      targetAtA = event.target;
      relatedAtA = event instanceof FocusEvent ? event.relatedTarget : null;
    });
    b1a.dispatchEvent(
      new FocusEvent("rc7-cross", { bubbles: true, composed: true, relatedTarget: a1a }),
    );

    return {
      atTarget,
      atA,
      targetIsB: targetAtA === b,
      relatedIsA: relatedAtA === a,
      slotAssigned: a2Slot.assignedNodes().length > 0 && b.assignedSlot === a2Slot,
    };
  })) as {
    atTarget: string[];
    atA: string[];
    targetIsB: boolean;
    relatedIsA: boolean;
    slotAssigned: boolean;
  };

  const expectedPath = ["B1a", "B1c-S", "B1-SR", "B1", "B-SR", "B", "A2-S", "A-SR", "A"];
  expect(report.slotAssigned).toBe(true);
  expect(report.atTarget).toEqual(expectedPath);
  expect(report.atA).toEqual(expectedPath);
  expect(report.targetIsB).toBe(true);
  expect(report.relatedIsA).toBe(true);
});

test("composedPath is stable when a listener mutates the DOM", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    const host = document.createElement("div");
    document.body.append(host);
    const root = host.attachShadow({ mode: "closed" });
    const target = root.appendChild(document.createElement("span"));

    let before: EventTarget[] = [];
    let after: EventTarget[] = [];
    target.addEventListener("rc5", (event) => {
      before = event.composedPath();
      // Move the target out of the closed tree the path was built from.
      host.append(target);
      after = event.composedPath();
    });
    target.dispatchEvent(new Event("rc5", { bubbles: true, composed: true }));

    const identical =
      before.length === after.length && before.every((item, index) => item === after[index]);
    return {
      identical,
      length: before.length,
      reparented: target.parentNode === host,
      startsAtTarget: before[0] === target,
      includesRoot: before.includes(root),
    };
  })) as {
    identical: boolean;
    length: number;
    reparented: boolean;
    startsAtTarget: boolean;
    includesRoot: boolean;
  };

  expect(report.identical).toBe(true);
  expect(report.length).toBe(7);
  expect(report.reparented).toBe(true);
  expect(report.startsAtTarget).toBe(true);
  expect(report.includesRoot).toBe(true);
});

test("window.event is scoped to listeners outside the shadow trees", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    const before = window.event;

    const host = document.createElement("div");
    document.body.append(host);
    const root = host.attachShadow({ mode: "closed" });
    const target = root.appendChild(document.createElement("span"));

    let insideShadowIsUndefined = false;
    let atHostIsEvent = false;
    let atDocumentIsEvent = false;
    target.addEventListener("rc6", () => {
      insideShadowIsUndefined = window.event === undefined;
    });
    host.addEventListener("rc6", (event) => {
      atHostIsEvent = window.event === event;
    });
    document.addEventListener("rc6", (event) => {
      atDocumentIsEvent = window.event === event;
    });
    target.dispatchEvent(new Event("rc6", { bubbles: true, composed: true }));

    // A light-DOM listener that moves the target into a shadow tree does not change what
    // the other listeners on the same at-target entry see.
    const moveHost = document.createElement("div");
    document.body.append(moveHost);
    const moveRoot = moveHost.attachShadow({ mode: "open" });
    const moveTarget = document.createElement("div");
    document.body.append(moveTarget);
    let afterMoveIsEvent = false;
    moveTarget.addEventListener("rc6-move", () => {
      moveRoot.append(moveTarget);
    });
    moveTarget.addEventListener("rc6-move", (event) => {
      afterMoveIsEvent = window.event === event;
    });
    moveTarget.dispatchEvent(new Event("rc6-move"));

    return {
      insideShadowIsUndefined,
      atHostIsEvent,
      atDocumentIsEvent,
      afterMoveIsEvent,
      restored: window.event === before,
      moved: moveTarget.parentNode === moveRoot,
    };
  })) as {
    insideShadowIsUndefined: boolean;
    atHostIsEvent: boolean;
    atDocumentIsEvent: boolean;
    afterMoveIsEvent: boolean;
    restored: boolean;
    moved: boolean;
  };

  expect(report.insideShadowIsUndefined).toBe(true);
  expect(report.atHostIsEvent).toBe(true);
  expect(report.atDocumentIsEvent).toBe(true);
  expect(report.afterMoveIsEvent).toBe(true);
  expect(report.restored).toBe(true);
  expect(report.moved).toBe(true);
});

test("light-DOM propagation and closed-tree visibility are unchanged", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    // Negative control: ordinary capture and bubble order across the light tree.
    const parent = document.createElement("div");
    document.body.append(parent);
    const child = parent.appendChild(document.createElement("span"));
    const order: string[] = [];
    const push = (label: string) => () => order.push(label);
    window.addEventListener("control-order", push("window-capture"), true);
    document.addEventListener("control-order", push("document-capture"), true);
    document.body.addEventListener("control-order", push("body-capture"), true);
    parent.addEventListener("control-order", push("parent-capture"), true);
    child.addEventListener("control-order", push("target-capture"), true);
    child.addEventListener("control-order", push("target-bubble"), false);
    parent.addEventListener("control-order", push("parent-bubble"), false);
    document.body.addEventListener("control-order", push("body-bubble"), false);
    document.addEventListener("control-order", push("document-bubble"), false);
    window.addEventListener("control-order", push("window-bubble"), false);
    child.dispatchEvent(new Event("control-order", { bubbles: true, composed: true }));

    const pathLabels = (event: Event, names: Map<EventTarget, string>): string[] =>
      event.composedPath().map((target) => names.get(target) ?? "unlabelled");
    const labels = new Map<EventTarget, string>();
    const named = <T extends EventTarget>(target: T, label: string): T => {
      labels.set(target, label);
      return target;
    };
    named(window, "window");
    named(document, "document");
    named(document.documentElement, "html");
    named(document.body, "body");

    // Negative control: an open root exposes its internals to light-DOM listeners.
    const openHost = named(document.createElement("div"), "openHost");
    document.body.append(openHost);
    const openRoot = named(openHost.attachShadow({ mode: "open" }), "openRoot");
    const openTarget = named(openRoot.appendChild(document.createElement("span")), "openTarget");
    let openPath: string[] = [];
    let openRelated: EventTarget | null = null;
    openHost.addEventListener("control-open", (event) => {
      openPath = pathLabels(event, labels);
      openRelated = event.target;
    });
    openTarget.dispatchEvent(new Event("control-open", { bubbles: true, composed: true }));

    // A closed root hides its internals but keeps them visible to its own listeners.
    const closedHost = named(document.createElement("div"), "closedHost");
    document.body.append(closedHost);
    const closedRoot = named(closedHost.attachShadow({ mode: "closed" }), "closedRoot");
    const closedTarget = named(
      closedRoot.appendChild(document.createElement("span")),
      "closedTarget",
    );
    let closedPath: string[] = [];
    let closedInsidePath: string[] = [];
    closedHost.addEventListener("control-closed", (event) => {
      closedPath = pathLabels(event, labels);
    });
    closedTarget.addEventListener("control-closed", (event) => {
      closedInsidePath = pathLabels(event, labels);
    });
    closedTarget.dispatchEvent(new Event("control-closed", { bubbles: true, composed: true }));

    return {
      order,
      openPath,
      openTargetIsHost: openRelated === openHost,
      closedPath,
      closedInsidePath,
    };
  })) as {
    order: string[];
    openPath: string[];
    openTargetIsHost: boolean;
    closedPath: string[];
    closedInsidePath: string[];
  };

  expect(report.order).toEqual([
    "window-capture",
    "document-capture",
    "body-capture",
    "parent-capture",
    "target-capture",
    "target-bubble",
    "parent-bubble",
    "body-bubble",
    "document-bubble",
    "window-bubble",
  ]);
  expect(report.openPath).toEqual([
    "openTarget",
    "openRoot",
    "openHost",
    "body",
    "html",
    "document",
    "window",
  ]);
  expect(report.openTargetIsHost).toBe(true);
  expect(report.closedPath).toEqual(["closedHost", "body", "html", "document", "window"]);
  expect(report.closedInsidePath).toEqual([
    "closedTarget",
    "closedRoot",
    "closedHost",
    "body",
    "html",
    "document",
    "window",
  ]);
});

test("shadowRoot.id is an expando and retargeted hosts are AT_TARGET", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    // DocumentFragment and ShadowRoot have no id attribute per spec. Element.prototype.id
    // reads and writes a wasm attribute they do not have, so it is shadowed to an expando.
    const host = document.createElement("div");
    document.body.append(host);
    const root = host.attachShadow({ mode: "closed" });
    const fragment = document.createDocumentFragment();
    const idOf = (node: object): unknown => Reflect.get(node, "id");
    const setId = (node: object, value: unknown): void => {
      Reflect.set(node, "id", value);
    };
    const dropId = (node: object): void => {
      Reflect.deleteProperty(node, "id");
    };
    const ownsId = (node: object): boolean => Object.prototype.hasOwnProperty.call(node, "id");

    const before = {
      rootIsUndefined: idOf(root) === undefined,
      fragmentIsUndefined: idOf(fragment) === undefined,
      rootOwnsId: ownsId(root),
    };
    setId(root, "sr");
    setId(fragment, "frag");
    const afterWrite = {
      root: idOf(root),
      fragment: idOf(fragment),
      rootOwnsId: ownsId(root),
    };
    setId(root, "sr2");
    const afterUpdate = idOf(root);
    dropId(root);
    const afterDelete = { rootIsUndefined: idOf(root) === undefined, rootOwnsId: ownsId(root) };

    // Negative control: a light-DOM Element.id still reflects the id attribute.
    const light = document.createElement("div");
    light.id = "light";
    const elementIdAfterSet = light.id;
    light.setAttribute("id", "attr");
    const elementIdAfterAttr = light.id;

    // WPT capturing-and-bubbling-event-listeners-across-shadow-trees.html test2: the host is
    // AT_TARGET in both passes because the target retargets to it.
    const test2 = document.createElement("div");
    document.body.append(test2);
    const phaseHost = test2.appendChild(document.createElement("div"));
    const phaseRoot = phaseHost.attachShadow({ mode: "open" });
    const phaseTarget = phaseRoot.appendChild(document.createElement("span"));

    const order: string[] = [];
    const log = (name: string, capture: boolean) => (event: Event) => {
      order.push(`${name}(${capture ? "cap" : "bub"},${event.eventPhase})`);
    };
    // Bubble listeners are registered first: registration order must not change the pass order.
    phaseTarget.addEventListener("phase", log("target", false));
    phaseTarget.addEventListener("phase", log("target", true), true);
    phaseRoot.addEventListener("phase", log("shadowRoot", false));
    phaseRoot.addEventListener("phase", log("shadowRoot", true), true);
    phaseHost.addEventListener("phase", log("host", false));
    phaseHost.addEventListener("phase", log("host", true), true);
    test2.addEventListener("phase", log("test2", false));
    test2.addEventListener("phase", log("test2", true), true);
    phaseTarget.dispatchEvent(new Event("phase", { bubbles: true, composed: true }));

    // A composed, non-bubbling event still runs capture and bubble listeners at the target and
    // at each retargeted host, but not at the shadow root or the light ancestors.
    const nonBubbling: string[] = [];
    const logNon = (name: string, capture: boolean) => (event: Event) => {
      nonBubbling.push(`${name}(${capture ? "cap" : "bub"},${event.eventPhase})`);
    };
    phaseTarget.addEventListener("nb", logNon("target", true), true);
    phaseTarget.addEventListener("nb", logNon("target", false));
    phaseRoot.addEventListener("nb", logNon("shadowRoot", true), true);
    phaseRoot.addEventListener("nb", logNon("shadowRoot", false));
    phaseHost.addEventListener("nb", logNon("host", true), true);
    phaseHost.addEventListener("nb", logNon("host", false));
    test2.addEventListener("nb", logNon("test2", true), true);
    test2.addEventListener("nb", logNon("test2", false));
    phaseTarget.dispatchEvent(new Event("nb", { bubbles: false, composed: true }));

    return {
      before,
      afterWrite,
      afterUpdate,
      afterDelete,
      elementIdAfterSet,
      elementIdAfterAttr,
      order,
      nonBubbling,
    };
  })) as {
    before: { rootIsUndefined: boolean; fragmentIsUndefined: boolean; rootOwnsId: boolean };
    afterWrite: { root: unknown; fragment: unknown; rootOwnsId: boolean };
    afterUpdate: unknown;
    afterDelete: { rootIsUndefined: boolean; rootOwnsId: boolean };
    elementIdAfterSet: string;
    elementIdAfterAttr: string;
    order: string[];
    nonBubbling: string[];
  };

  expect(report.before).toEqual({
    rootIsUndefined: true,
    fragmentIsUndefined: true,
    rootOwnsId: false,
  });
  expect(report.afterWrite).toEqual({ root: "sr", fragment: "frag", rootOwnsId: true });
  expect(report.afterUpdate).toBe("sr2");
  expect(report.afterDelete).toEqual({ rootIsUndefined: true, rootOwnsId: false });
  expect(report.elementIdAfterSet).toBe("light");
  expect(report.elementIdAfterAttr).toBe("attr");
  expect(report.order).toEqual([
    "test2(cap,1)",
    "host(cap,2)",
    "shadowRoot(cap,1)",
    "target(cap,2)",
    "target(bub,2)",
    "shadowRoot(bub,3)",
    "host(bub,2)",
    "test2(bub,3)",
  ]);
  expect(report.nonBubbling).toEqual([
    "test2(cap,1)",
    "host(cap,2)",
    "shadowRoot(cap,1)",
    "target(cap,2)",
    "target(bub,2)",
    "host(bub,2)",
  ]);
});
