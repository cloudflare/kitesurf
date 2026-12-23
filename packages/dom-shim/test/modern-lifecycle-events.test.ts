// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DocumentImpl } from "../src/document.js";
import { type Element, HTMLButtonElement, HTMLElement } from "../src/element/index.js";
import { isDialogModal, setToggleEventConstructor } from "../src/element/dialog.js";
import { registerElementClickHook } from "../src/element/element.js";
import { invokeButtonCommand } from "../src/element/forms/button.js";
import { isPopoverOpen } from "../src/element/popover.js";
import type { HTMLDialogElement } from "../src/element/html-classes.js";
import type * as Idl from "../src/idl/types.generated.js";
import {
  DEVICE_EVENT_HANDLERS,
  KsBeforeUnloadEvent,
  KsBeforeUnloadEventInterface,
  KsCommandEvent,
  KsDeviceMotionEvent,
  KsDeviceOrientationEvent,
  KsEvent,
  KsPageTransitionEvent,
  KsToggleEvent,
  installDeviceEventHandlers,
} from "../src/events/event.js";
import { FakeDom, resetTestDom } from "./media-dom-harness.js";

const holder = vi.hoisted(() => ({ dom: null as FakeDom | null }));
vi.mock("../src/state.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/state.js")>();
  return {
    ...actual,
    get dom() {
      return holder.dom;
    },
  };
});

const fakeDom = new FakeDom();
const createdElements: HTMLElement[] = [];
let page: DocumentImpl;
let body: HTMLElement;

type ShimButton = InstanceType<typeof HTMLButtonElement>;
type ShimDialog = InstanceType<typeof HTMLDialogElement>;

setToggleEventConstructor(KsToggleEvent);
registerElementClickHook(invokeButtonCommand);

function nextTask(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

function expectHtmlElement(value: unknown): HTMLElement {
  if (!(value instanceof HTMLElement)) throw new Error("expected an HTMLElement");
  return value;
}

function create<T extends HTMLElement = HTMLElement>(tag: string): T {
  const el = page.createElement(tag);
  if (!(el instanceof HTMLElement)) throw new Error(`expected <${tag}> to be an HTMLElement`);
  createdElements.push(el);
  return el as T;
}

function closeAllInteractives(): void {
  for (const el of createdElements) {
    try {
      if (el.localName === "dialog") {
        if (el.hasAttribute("open")) el.removeAttribute("open");
      } else if (el.hasAttribute("popover")) {
        el.hidePopover();
      }
    } catch {}
  }
  createdElements.length = 0;
}

beforeEach(async () => {
  await nextTask();
  closeAllInteractives();
  await nextTask();
  const dom = resetTestDom(fakeDom, { holder, scopedQueries: true });
  page = dom.page;
  body = expectHtmlElement(dom.makeElement("body"));
  fakeDom.bodyId = body._id;
  fakeDom.appendChildNode(0, body._id);
});

afterEach(() => {
  vi.restoreAllMocks();
});

function appendWithId<T extends HTMLElement>(el: T, id: string): T {
  el.setAttribute("id", id);
  body.appendChild(el);
  return el;
}

function commandButton(target: Element, command: string): ShimButton {
  const id = target.getAttribute("id");
  if (id === null || id === "") throw new Error("command targets need an id");
  const button = create<ShimButton>("button");
  button.setAttribute("commandfor", id);
  button.setAttribute("command", command);
  body.appendChild(button);
  return button;
}

function seenCommand(target: Element): { event: KsCommandEvent | null } {
  const seen: { event: KsCommandEvent | null } = { event: null };
  target.addEventListener("command", (event) => {
    if (event instanceof KsCommandEvent) seen.event = event;
  });
  return seen;
}

describe("button command reflection", () => {
  it("normalizes commands, keeps custom commands, and clears invalid values", () => {
    const button = create<ShimButton>("button");
    for (const [raw, expected] of [
      ["sHoW-MoDaL", "show-modal"],
      ["tOgGlE-pOpOvEr", "toggle-popover"],
      ["hIdE-pOpOvEr", "hide-popover"],
      ["sHoW-pOpOvEr", "show-popover"],
      ["ClOsE", "close"],
      ["rEqUeSt-ClOsE", "request-close"],
      ["--cUsToM", "--cUsToM"],
      ["invalid", ""],
      ["show-invalid", ""],
      ["foo-bar", ""],
      ["-foo", ""],
      ["showmodal", ""],
    ] as const) {
      button.setAttribute("command", raw);
      expect(button.command, raw).toBe(expected);
      expect(button.getAttribute("command"), raw).toBe(raw);
    }
    Reflect.set(button, "command", [1, 2, 3]);
    expect(button.command).toBe("");
  });

  it("reflects explicit references, commandfor ids and errors", () => {
    const button = create<ShimButton>("button");
    body.appendChild(button);
    const div = create("div");
    body.appendChild(div);
    button.commandForElement = div;
    expect(Reflect.get(button, "commandForElement")).toBe(div);
    expect(button.getAttribute("commandfor")).toBe("");
    button.commandForElement = null;
    expect(Reflect.get(button, "commandForElement")).toBe(null);
    expect(button.hasAttribute("commandfor")).toBe(false);
    expect(() => Reflect.set(button, "commandForElement", {})).toThrow(TypeError);
    expect(() => Reflect.set(button, "commandForElement", 7)).toThrow(TypeError);

    const target = appendWithId(create("div"), "command-target");
    expect(Reflect.get(commandButton(target, "--x"), "commandForElement")).toBe(target);
  });

  it("keeps shadow tree boundaries for explicit references", () => {
    const descriptor = Object.getOwnPropertyDescriptor(
      HTMLButtonElement.prototype,
      "commandForElement",
    );
    if (!descriptor?.get || !descriptor.set) throw new Error("missing commandForElement");
    const lightRoot = {};
    const host = { getRootNode: () => lightRoot };
    const shadowRoot = { host };
    const makeButton = (root: object) => {
      const attributes = new Map<string, string>();
      const button = {
        nodeType: 1,
        getAttribute: (name: string) => attributes.get(name) ?? null,
        setAttribute: (name: string, value: string) => attributes.set(name, value),
        removeAttribute: (name: string) => attributes.delete(name),
        getRootNode: () => root,
      };
      return button;
    };
    const lightTarget = { nodeType: 1, getRootNode: () => lightRoot };
    const shadowTarget = { nodeType: 1, getRootNode: () => shadowRoot };
    const shadowButton = makeButton(shadowRoot);
    descriptor.set.call(shadowButton, lightTarget);
    expect(descriptor.get.call(shadowButton)).toBe(lightTarget);
    const lightButton = makeButton(lightRoot);
    descriptor.set.call(lightButton, shadowTarget);
    expect(descriptor.get.call(lightButton)).toBe(null);
  });
});

describe("command dispatch and default actions", () => {
  it("dispatches a trusted CommandEvent and invokes oncommand", () => {
    const target = appendWithId(create("div"), "invokee");
    const button = commandButton(target, "--custom-command");
    const seen = seenCommand(target);
    let handled: KsCommandEvent | null = null;
    Reflect.set(target, "oncommand", (event: KsCommandEvent): void => {
      handled = event;
    });
    button.click();
    expect(seen.event).toBeInstanceOf(KsCommandEvent);
    expect(seen.event?.bubbles).toBe(false);
    expect(seen.event?.cancelable).toBe(true);
    expect(seen.event?.composed).toBe(true);
    expect(seen.event?.isTrusted).toBe(true);
    expect(seen.event?.command).toBe("--custom-command");
    expect(seen.event?.source).toBe(button);
    expect(seen.event?.target).toBe(target);
    expect(handled).toBeInstanceOf(KsCommandEvent);
  });

  it("skips ineligible controls, commands, disabled buttons and canceled clicks", () => {
    const target = appendWithId(create("div"), "invokee");
    const seen = seenCommand(target);
    const input = create("input");
    input.setAttribute("type", "button");
    input.setAttribute("commandfor", "invokee");
    input.setAttribute("command", "--x");
    body.appendChild(input);
    input.click();
    expect(seen.event).toBe(null);

    appendWithId(create("form"), "aform");
    const button = commandButton(target, "--x");
    button.setAttribute("form", "aform");
    button.click();
    expect(seen.event).toBe(null);
    button.setAttribute("type", "button");
    button.click();
    expect(seen.event).toBeInstanceOf(KsCommandEvent);

    seen.event = null;
    for (const raw of ["", "-foo", "foo-bar", "showmodal"]) {
      button.setAttribute("command", raw);
      button.click();
      expect(seen.event, raw).toBe(null);
    }
    const disabled = commandButton(target, "--x");
    disabled.setAttribute("disabled", "");
    disabled.click();
    const canceled = commandButton(target, "--x");
    canceled.addEventListener("click", (event) => event.preventDefault(), { once: true });
    canceled.click();
    expect(seen.event).toBe(null);
  });

  it("runs dialog commands, snapshots the command, and honors cancellation", () => {
    const dialog = appendWithId(create<ShimDialog>("dialog"), "invokee");
    const button = commandButton(dialog, "show-modal");
    dialog.addEventListener("command", () => button.setAttribute("command", "close"), {
      once: true,
    });
    button.setAttribute("command", "sHoW-mOdAl");
    button.click();
    expect(dialog.open).toBe(true);
    expect(isDialogModal(dialog)).toBe(true);

    button.setAttribute("command", "close");
    dialog.returnValue = "test";
    button.click();
    expect(dialog.open).toBe(false);
    expect(dialog.returnValue).toBe("test");
    dialog.show();
    button.setAttribute("value", "custom");
    button.click();
    expect(dialog.returnValue).toBe("custom");

    dialog.show();
    let cancelable = false;
    const preventCancel = (event: Idl.Event): void => {
      cancelable = event.cancelable;
      event.preventDefault();
    };
    dialog.addEventListener("cancel", preventCancel);
    button.setAttribute("command", "request-close");
    button.setAttribute("value", "closing");
    button.click();
    expect(cancelable).toBe(true);
    expect(dialog.open).toBe(true);
    dialog.removeEventListener("cancel", preventCancel);
    button.click();
    expect(dialog.open).toBe(false);
    expect(dialog.returnValue).toBe("closing");

    for (const command of ["show-modal", "close", "request-close"]) {
      const d = appendWithId(create<ShimDialog>("dialog"), `cancel-${command}`);
      const b = commandButton(d, command);
      if (command !== "show-modal") d.show();
      d.addEventListener("command", (event) => event.preventDefault(), { once: true });
      b.click();
      expect(d.open, command).toBe(command !== "show-modal");
    }
  });

  it("runs popover commands, no-ops and cancellation", () => {
    const popover = appendWithId(create("div"), "invokee");
    popover.setAttribute("popover", "manual");
    const button = commandButton(popover, "show-popover");
    button.click();
    expect(isPopoverOpen(popover)).toBe(true);
    button.setAttribute("command", "tOgGlE-pOpOvEr");
    button.click();
    expect(isPopoverOpen(popover)).toBe(false);
    button.click();
    expect(isPopoverOpen(popover)).toBe(true);
    button.setAttribute("command", "hIdE-pOpOvEr");
    button.click();
    expect(isPopoverOpen(popover)).toBe(false);
    popover.showPopover();
    button.setAttribute("command", "show-popover");
    expect(() => button.click()).not.toThrow();
    expect(isPopoverOpen(popover)).toBe(true);
    popover.hidePopover();
    button.setAttribute("command", "hide-popover");
    expect(() => button.click()).not.toThrow();
    expect(isPopoverOpen(popover)).toBe(false);

    for (const command of ["show-popover", "hide-popover", "toggle-popover"]) {
      const p = appendWithId(create("div"), `p-${command}`);
      p.setAttribute("popover", "manual");
      if (command !== "show-popover") p.showPopover();
      const b = commandButton(p, command);
      p.addEventListener("command", (event) => event.preventDefault(), { once: true });
      b.click();
      expect(isPopoverOpen(p), command).toBe(command !== "show-popover");
    }

    const target = appendWithId(create("div"), "no-popover");
    const seen = seenCommand(target);
    commandButton(target, "show-popover").click();
    expect(seen.event).toBe(null);
  });
});

describe("page lifecycle and device events", () => {
  it("validates PageTransitionEvent and makes BeforeUnloadEvent non-constructible", () => {
    expect(() => Reflect.construct(KsPageTransitionEvent, [])).toThrow(TypeError);
    expect(() => Reflect.construct(KsPageTransitionEvent, ["pageshow", 1])).toThrow(TypeError);
    expect(new KsPageTransitionEvent("pageshow", { persisted: true }).persisted).toBe(true);
    const descriptor = Object.getOwnPropertyDescriptor(
      KsPageTransitionEvent.prototype,
      "persisted",
    );
    expect(() => Reflect.apply(descriptor?.get ?? (() => false), {}, [])).toThrow(TypeError);

    expect(() => Reflect.construct(KsBeforeUnloadEventInterface, ["beforeunload"])).toThrow(
      "Illegal constructor",
    );
    expect(KsBeforeUnloadEventInterface.length).toBe(0);
    const event = new KsBeforeUnloadEvent("beforeunload", { cancelable: true });
    expect(event).toBeInstanceOf(KsBeforeUnloadEventInterface);
    expect(event.cancelable).toBe(true);
    event.returnValue = "next";
    expect(event.returnValue).toBe("next");
    Reflect.set(event, "returnValue", 5);
    expect(event.returnValue).toBe("5");
  });

  it("coerces DeviceMotionEvent and DeviceOrientationEvent init tables", () => {
    const motion = (init?: Record<string, unknown>): KsDeviceMotionEvent => {
      const event: unknown = Reflect.construct(KsDeviceMotionEvent, ["", init]);
      if (!(event instanceof KsDeviceMotionEvent)) throw new Error("expected DeviceMotionEvent");
      return event;
    };
    const orientation = (init?: Record<string, unknown>): KsDeviceOrientationEvent => {
      const event: unknown = Reflect.construct(KsDeviceOrientationEvent, ["", init]);
      if (!(event instanceof KsDeviceOrientationEvent)) {
        throw new Error("expected DeviceOrientationEvent");
      }
      return event;
    };
    const empty = new KsDeviceMotionEvent("");
    expect(empty.acceleration).toBe(null);
    expect(empty.interval).toBe(0);
    const nulls = motion({
      acceleration: null,
      accelerationIncludingGravity: null,
      rotationRate: null,
      interval: null,
    });
    expect(nulls.acceleration).toMatchObject({ x: null, y: null, z: null });
    expect(nulls.rotationRate).toMatchObject({ alpha: null, beta: null, gamma: null });
    expect(nulls.interval).toBe(0);
    expect(motion({ acceleration: [], interval: "9" }).acceleration).toMatchObject({
      x: null,
      y: null,
      z: null,
    });
    expect(motion({ interval: "9" }).interval).toBe(9);

    expect(
      () =>
        new KsDeviceMotionEvent("", {
          get acceleration(): never {
            throw new Error("getter");
          },
        }),
    ).toThrow("getter");
    expect(() =>
      Reflect.construct(KsDeviceMotionEvent, [
        "",
        {
          acceleration: {
            x: {
              valueOf(): never {
                throw new Error("valueOf");
              },
            },
          },
        },
      ]),
    ).toThrow("valueOf");
    expect(() => motion({ interval: Infinity })).toThrow(TypeError);
    expect(() => motion({ acceleration: { x: NaN } })).toThrow(TypeError);
    expect(() => Reflect.construct(KsDeviceMotionEvent, [])).toThrow(TypeError);
    expect(() => Reflect.construct(KsDeviceMotionEvent, ["x", 5])).toThrow(TypeError);

    const fromArrays = orientation({ alpha: [], beta: [], gamma: [], absolute: [] });
    expect(fromArrays.alpha).toBe(0);
    expect(fromArrays.absolute).toBe(true);
    const fromEmpty = orientation({ alpha: "", beta: "", gamma: "", absolute: "" });
    expect(fromEmpty.alpha).toBe(0);
    expect(fromEmpty.absolute).toBe(false);
    const fromNulls = orientation({ alpha: null, beta: null, gamma: null, absolute: null });
    expect(fromNulls.alpha).toBe(null);
    expect(fromNulls.absolute).toBe(false);
    expect(new KsDeviceOrientationEvent("x").alpha).toBe(null);
    expect(() => orientation({ alpha: NaN })).toThrow(TypeError);
    expect(() => Reflect.construct(KsDeviceOrientationEvent, [])).toThrow(TypeError);
  });
});

class RecordingTarget {
  readonly listeners = new Map<string, Array<(event: object) => void>>();
  addEventListener(type: string, listener: (event: object) => void): void {
    const list = this.listeners.get(type) ?? [];
    list.push(listener);
    this.listeners.set(type, list);
  }
  removeEventListener(type: string, listener: (event: object) => void): void {
    const list = this.listeners.get(type);
    if (!list) return;
    const index = list.indexOf(listener);
    if (index >= 0) list.splice(index, 1);
  }
  dispatch(type: string): void {
    for (const listener of [...(this.listeners.get(type) ?? [])]) listener(new KsEvent(type));
  }
  count(type: string): number {
    return this.listeners.get(type)?.length ?? 0;
  }
}

describe("device event handlers", () => {
  it("installs handler properties with replace, clear, secure and once semantics", () => {
    const target = new RecordingTarget();
    installDeviceEventHandlers(target);
    for (const name of DEVICE_EVENT_HANDLERS) {
      const eventType = name.slice(2);
      expect(Reflect.get(target, name), name).toBe(null);
      const seen: object[] = [];
      const handler = (event: object): void => {
        seen.push(event);
      };
      Reflect.set(target, name, handler);
      expect(Reflect.get(target, name), name).toBe(handler);
      target.dispatch(eventType);
      expect(seen, name).toHaveLength(1);
      Reflect.set(target, name, (event: object): void => {
        seen.push(event);
      });
      expect(target.count(eventType), name).toBe(1);
      target.dispatch(eventType);
      expect(seen, name).toHaveLength(2);
      Reflect.set(target, name, null);
      expect(Reflect.get(target, name), name).toBe(null);
      expect(target.count(eventType), name).toBe(0);
    }
    const insecure = new RecordingTarget();
    installDeviceEventHandlers(insecure, { isSecureContext: false });
    for (const name of DEVICE_EVENT_HANDLERS) expect(Reflect.get(insecure, name)).toBe(undefined);
    const once = new RecordingTarget();
    installDeviceEventHandlers(once);
    installDeviceEventHandlers(once);
    Reflect.set(once, "ondevicemotion", (): void => undefined);
    expect(once.count("devicemotion")).toBe(1);
  });
});
