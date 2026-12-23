// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, expect, it, vi } from "vitest";
import { buildDocument, resetInlineHandlerHydration } from "../src/index.js";
import { Element, HTMLElement } from "../src/element/index.js";
import { liveDocument, WINDOW_KEY } from "../src/state.js";
import {
  addListener,
  callbackRealmOf,
  dispatchOnKey,
  propagationPath,
  removeListener,
  reportException,
  setIdlHandler,
  tagCallbackRealm,
} from "../src/events/dispatch.js";
import { EMPTY_ROOT_CHAIN, KsEvent, KsMouseEvent } from "../src/events/event.js";
import { collectGarbage } from "./collect-garbage.js";
import { FakeDom } from "./fake-dom.js";

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function freshTarget() {
  return {
    addEventListener() {},
    removeEventListener() {},
    dispatchEvent() {
      return false;
    },
  };
}

let activePage: FakeDom | null = null;

class PageDom extends FakeDom {
  override setAttribute(id: number, name: string, value: string): boolean {
    return FakeDom.prototype.setAttribute.call(activePage ?? this, id, name, value);
  }
  override removeAttribute(id: number, name: string): boolean {
    return FakeDom.prototype.removeAttribute.call(activePage ?? this, id, name);
  }
}

function makePage(): FakeDom {
  const page = new PageDom();
  activePage = page;
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = page as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
  return page;
}

function makeListenerTarget(): WeakRef<object> {
  const target = freshTarget();
  addListener(target, "click", () => {}, false);
  setIdlHandler(target, "click", () => {});
  return new WeakRef(target);
}

it("builds a single window hop for the window target", () => {
  const path = propagationPath(WINDOW_KEY);
  expect(path).toHaveLength(1);
  expect(path[0]).toMatchObject({
    key: WINDOW_KEY,
    target: WINDOW_KEY,
    relatedTarget: null,
    inShadowTree: false,
  });
  expect(path[0].rootChain).toBe(EMPTY_ROOT_CHAIN);
});

it("keeps an object EventTarget as the only hop", () => {
  const target = {
    addEventListener() {},
    removeEventListener() {},
    dispatchEvent() {
      return false;
    },
  };
  const path = propagationPath(target);
  expect(path).toHaveLength(1);
  expect(path[0].key).toBe(target);
  expect(path[0].target).toBe(target);
});

it("reports a throw to the target window's onerror once", () => {
  const calls: unknown[][] = [];
  const win = {
    onerror(...args: unknown[]) {
      calls.push(args);
      return true;
    },
  };
  const thrown = new Error("boom");
  reportException(thrown, win);
  expect(calls).toHaveLength(1);
  expect(calls[0]).toEqual(["Uncaught Error: boom", "", 0, 0, thrown]);
});

it("exposes the error event on the reporting realm", () => {
  let seen: unknown;
  const win = {
    onerror() {
      seen = (this as { event?: unknown }).event;
      return true;
    },
  };
  const thrown = new Error("boom");
  reportException(thrown, win);
  expect(seen).toMatchObject({ type: "error", error: thrown });
});

it("does not report the same throw recursively", () => {
  let calls = 0;
  const win = {
    onerror() {
      calls += 1;
      reportException(new Error("inner"), win);
      return true;
    },
  };
  reportException(new Error("outer"), win);
  expect(calls).toBe(1);
});

it("tags a callback with the window that owns its realm", () => {
  const win = {};
  const fn = () => {};
  expect(callbackRealmOf(fn)).toBeUndefined();
  tagCallbackRealm(fn, win);
  expect(callbackRealmOf(fn)).toBe(win);
});

it("rejects a signal that is not an AbortSignal", () => {
  const options: Record<string, unknown> = {};
  options.signal = 1;
  expect(() => addListener("events-dispatch-test", "click", () => {}, options)).toThrow(TypeError);
});

it("rejects a null signal and ignores an undefined signal", () => {
  expect(() => addListener("events-dispatch-test", "click", () => {}, { signal: null })).toThrow(
    TypeError,
  );
  expect(() =>
    addListener("events-dispatch-test", "click", () => {}, { signal: undefined }),
  ).not.toThrow();
});

it("orders capture and bubble listeners and ignores duplicate registrations", () => {
  const target = freshTarget();
  const log: string[] = [];
  const capture = () => log.push("capture");
  const bubble = () => log.push("bubble");
  const shared = () => log.push("shared");
  addListener(target, "click", capture, true);
  addListener(target, "click", bubble, false);
  addListener(target, "click", bubble, false);
  addListener(target, "click", shared, true);
  addListener(target, "click", shared, false);
  addListener(target, "click", shared, false);
  addListener(target, "click", shared, { once: false });
  dispatchOnKey(target, new KsEvent("click"));
  expect(log).toEqual(["capture", "shared", "bubble", "shared"]);
});

it("promotes listener stores to a map and demotes them back as listeners are removed", () => {
  const target = freshTarget();
  const log: string[] = [];
  const listeners: Array<() => void> = [];
  for (let i = 0; i < 20; i++) {
    const type = i % 2 === 0 ? "click" : "input";
    const fn = () => log.push(`${type}${i}`);
    listeners.push(fn);
    addListener(target, type, fn, false);
  }
  dispatchOnKey(target, new KsEvent("click"));
  expect(log).toEqual(Array.from({ length: 10 }, (_, i) => `click${i * 2}`));
  log.length = 0;
  dispatchOnKey(target, new KsEvent("input"));
  expect(log).toEqual(Array.from({ length: 10 }, (_, i) => `input${i * 2 + 1}`));
  for (let i = 0; i < 20; i++) {
    if (i === 18) continue;
    removeListener(target, i % 2 === 0 ? "click" : "input", listeners[i], false);
  }
  log.length = 0;
  dispatchOnKey(target, new KsEvent("click"));
  expect(log).toEqual(["click18"]);
  log.length = 0;
  dispatchOnKey(target, new KsEvent("input"));
  expect(log).toEqual([]);
  removeListener(target, "click", listeners[18], false);
  log.length = 0;
  dispatchOnKey(target, new KsEvent("click"));
  expect(log).toEqual([]);
  const pair = freshTarget();
  const kept = () => log.push("kept");
  const dropped = () => log.push("dropped");
  addListener(pair, "click", dropped, false);
  addListener(pair, "click", kept, false);
  removeListener(pair, "click", dropped, false);
  dispatchOnKey(pair, new KsEvent("click"));
  expect(log).toEqual(["kept"]);
});

it("honors once, passive, and signal removal across reentrant dispatch", () => {
  const target = freshTarget();
  let onceCalls = 0;
  const abort = new AbortController();
  const removeAbort = vi.spyOn(abort.signal, "removeEventListener");
  const once = () => {
    onceCalls++;
    dispatchOnKey(target, new KsEvent("click"));
  };
  addListener(target, "click", once, { once: true, signal: abort.signal });
  dispatchOnKey(target, new KsEvent("click"));
  expect(onceCalls).toBe(1);
  expect(removeAbort).toHaveBeenCalledWith("abort", expect.any(Function));

  const passiveTarget = freshTarget();
  let passiveCalls = 0;
  addListener(
    passiveTarget,
    "click",
    (event: KsEvent) => {
      passiveCalls++;
      event.preventDefault();
    },
    { passive: true },
  );
  const passiveEvent = new KsEvent("click", { cancelable: true });
  dispatchOnKey(passiveTarget, passiveEvent);
  expect(passiveCalls).toBe(1);
  expect(passiveEvent.defaultPrevented).toBe(false);

  const abortedBefore = new AbortController();
  const abortedTarget = freshTarget();
  let beforeCalls = 0;
  addListener(abortedTarget, "click", () => beforeCalls++, { signal: abortedBefore.signal });
  abortedBefore.abort();
  dispatchOnKey(abortedTarget, new KsEvent("click"));
  expect(beforeCalls).toBe(0);

  const midTarget = freshTarget();
  const midAbort = new AbortController();
  const log: string[] = [];
  addListener(
    midTarget,
    "click",
    () => {
      log.push("first");
      midAbort.abort();
    },
    false,
  );
  addListener(midTarget, "click", () => log.push("second"), { signal: midAbort.signal });
  dispatchOnKey(midTarget, new KsEvent("click"));
  expect(log).toEqual(["first"]);
});

it("skips a listener removed and re-added during dispatch until the next dispatch", () => {
  const target = freshTarget();
  const log: string[] = [];
  let acted = false;
  const second = () => log.push("second");
  const first = () => {
    log.push("first");
    if (acted) return;
    acted = true;
    removeListener(target, "click", second, false);
    addListener(target, "click", second, false);
  };
  addListener(target, "click", first, false);
  addListener(target, "click", second, false);
  dispatchOnKey(target, new KsEvent("click"));
  expect(log).toEqual(["first"]);
  log.length = 0;
  dispatchOnKey(target, new KsEvent("click"));
  expect(log).toEqual(["first", "second"]);
});

it("replaces IDL handlers in order, isolates them from listeners, and clears content attributes", () => {
  const page = makePage();
  const element = liveDocument().createElement("div");
  const log: string[] = [];
  const fn1 = () => log.push("fn1");
  const fn2 = () => log.push("fn2");
  const fn3 = () => log.push("fn3");
  Reflect.set(element, "onclick", fn1);
  element.addEventListener("click", fn2);
  Reflect.set(element, "onclick", fn3);
  element.dispatchEvent(new KsEvent("click"));
  expect(log).toEqual(["fn2", "fn3"]);

  const sharedLog: string[] = [];
  const shared = () => sharedLog.push("shared");
  const sharedElement = liveDocument().createElement("div");
  Reflect.set(sharedElement, "onclick", shared);
  sharedElement.addEventListener("click", shared);
  sharedElement.dispatchEvent(new KsEvent("click"));
  expect(sharedLog).toEqual(["shared", "shared"]);
  sharedElement.removeEventListener("click", shared);
  sharedElement.dispatchEvent(new KsEvent("click"));
  expect(sharedLog).toEqual(["shared", "shared", "shared"]);
  expect(Reflect.get(sharedElement, "onclick")).toBe(shared);

  const seen: string[] = [];
  vi.stubGlobal("fromAttribute", () => seen.push("attribute"));
  const cleared = liveDocument().createElement("div");
  page.nodes[cleared._id].attributes.push("onclick", "fromAttribute()");
  Reflect.set(cleared, "onclick", () => seen.push("own"));
  Reflect.set(cleared, "onclick", null);
  cleared.addEventListener("click", () => seen.push("listener"));
  resetInlineHandlerHydration();
  cleared.dispatchEvent(new KsEvent("click"));
  expect(seen).toEqual(["listener"]);
  expect(Reflect.get(cleared, "onclick")).toBe(null);
});

it("skips window proxy named access on clicks and hydrates window-forwarded attributes", () => {
  const page = makePage();
  const querySelectorAll = vi.spyOn(page, "querySelectorAll");
  const getElementById = vi.spyOn(page, "getElementById");
  const body = liveDocument().body;
  if (!body) throw new Error("missing body");

  const button = liveDocument().createElement("button");
  body.appendChild(button);
  button.click();
  const sibling = liveDocument().createElement("span");
  body.appendChild(sibling);
  body.removeChild(sibling);
  button.click();

  expect(querySelectorAll.mock.calls.filter(([selector]) => selector === "iframe")).toEqual([]);
  expect(getElementById.mock.calls.filter(([id]) => id === "getAttribute")).toEqual([]);

  let loads = 0;
  vi.stubGlobal("onBodyLoad", () => {
    loads += 1;
  });
  vi.stubGlobal("onload", null);
  body.setAttribute("onload", "onBodyLoad()");
  dispatchOnKey(WINDOW_KEY, new KsEvent("load"));
  expect(loads).toBe(1);
  expect(getElementById.mock.calls.filter(([id]) => id === "getAttribute")).toEqual([]);
});

it("skips disabled reads on non-disableable tags, activates checkboxes once, and brand-checks click", () => {
  const page = makePage();
  const attributeList = vi.spyOn(page, "attributeList");
  const body = liveDocument().body;
  if (!body) throw new Error("missing body");

  const anchor = liveDocument().createElement("a");
  const span = liveDocument().createElement("span");
  anchor.setAttribute("disabled", "");
  span.setAttribute("disabled", "");
  Reflect.set(anchor, "onclick", () => {});
  Reflect.set(span, "onclick", () => {});
  let anchorClicks = 0;
  let spanClicks = 0;
  anchor.addEventListener("click", (event) => {
    anchorClicks += 1;
    event.preventDefault();
  });
  span.addEventListener("click", () => {
    spanClicks += 1;
  });
  body.append(anchor, span);
  attributeList.mockClear();
  anchor.click();
  span.click();
  expect(anchorClicks).toBe(1);
  expect(spanClicks).toBe(1);
  expect(attributeList.mock.calls.filter(([id]) => id === anchor._id || id === span._id)).toEqual(
    [],
  );

  const button = liveDocument().createElement("button");
  button.setAttribute("disabled", "");
  let buttonClicks = 0;
  button.addEventListener("click", () => {
    buttonClicks += 1;
  });
  body.appendChild(button);
  button.click();
  expect(buttonClicks).toBe(0);

  const input = liveDocument().createElement("input");
  input.setAttribute("type", "checkbox");
  body.appendChild(input);
  const events: string[] = [];
  for (const type of ["click", "input", "change"]) {
    input.addEventListener(type, () => events.push(type));
  }
  input.click();
  expect(input.checked).toBe(true);
  expect(events).toEqual(["click", "input", "change"]);
  events.length = 0;
  input.dispatchEvent(new KsMouseEvent("click"));
  expect(input.checked).toBe(false);
  expect(events).toEqual(["click", "input", "change"]);

  expect(HTMLElement.prototype.click).not.toBe(Element.prototype.click);
  expect(HTMLElement.prototype.click.name).toBe("click");
  expect(HTMLElement.prototype.click.length).toBe(0);
  expect(() => HTMLElement.prototype.click.call({})).toThrow(TypeError);
});

it("collects detached object targets that have listeners and IDL handlers", async () => {
  const weak = makeListenerTarget();
  await collectGarbage();
  for (let i = 0; i < 3 && weak.deref() !== undefined; i++) await collectGarbage();
  expect(weak.deref()).toBeUndefined();
}, 60_000);
