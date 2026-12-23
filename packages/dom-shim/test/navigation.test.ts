// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import { KsErrorEvent, KsEvent } from "../src/events/event.js";
import { WEBIDL_MODEL } from "../src/idl/model.generated.js";
import {
  NAVIGATION_INTERFACES,
  NavigateEvent,
  Navigation,
  NavigationCurrentEntryChangeEvent,
  NavigationDestination,
  NavigationHistoryEntry,
  NavigationPrecommitController,
  NavigationTransition,
  createNavigation,
  type NavigationHost,
  type NavigationResult,
} from "../src/navigation.js";
import { KsEventTarget } from "../src/node-base.js";

const START_URL = "https://example.com/start";
const eq = (a: unknown, b: unknown) => expect(a).toEqual(b);

function testHost(initialUrl = START_URL) {
  let current = initialUrl;
  const updates: Array<{ url: string; reason: string }> = [];
  const scrolls: Array<{ x: number; y: number }> = [];
  const host: NavigationHost = {
    getCurrentUrl: () => current,
    getDocumentUrl: () => initialUrl,
    setCurrentUrl: (url, reason) => {
      current = url;
      updates.push({ url, reason });
    },
    scrollTo: (x, y) => scrolls.push({ x, y }),
  };
  return { host, updates, scrolls, current: () => current };
}
function setup(initialUrl = START_URL) {
  const env = testHost(initialUrl);
  const controller = createNavigation(env.host);
  return { env, controller, navigation: controller.navigation };
}
function entryOf(navigation: Navigation): NavigationHistoryEntry {
  const entry = navigation.currentEntry;
  if (!entry) throw new Error("expected a current entry");
  return entry;
}
function constructEvent(type: string, init: Record<string, unknown>): NavigateEvent {
  const event: unknown = Reflect.construct(NavigateEvent, [type, init]);
  if (!(event instanceof NavigateEvent)) throw new TypeError("NavigateEvent construction failed");
  return event;
}
function errorName(fn: () => unknown): string {
  try {
    fn();
  } catch (error) {
    return error instanceof Error ? error.name : String(error);
  }
  return "no error";
}
async function rejectionName(promise: Promise<unknown>): Promise<string> {
  try {
    await promise;
  } catch (error) {
    return error instanceof Error ? error.name : String(error);
  }
  return "resolved";
}
async function resultNames(result: NavigationResult): Promise<[string, string]> {
  return Promise.all([rejectionName(result.committed), rejectionName(result.finished)]);
}
const NON_CONSTRUCTIBLE = [
  Navigation,
  NavigationHistoryEntry,
  NavigationDestination,
  NavigationTransition,
  NAVIGATION_INTERFACES.NavigationActivation,
  NavigationPrecommitController,
];

describe("Navigation API", () => {
  it("matches the pinned WebIDL shape and brand-checks members", () => {
    const names = [
      "NavigateEvent",
      "Navigation",
      "NavigationActivation",
      "NavigationCurrentEntryChangeEvent",
      "NavigationDestination",
      "NavigationHistoryEntry",
      "NavigationPrecommitController",
      "NavigationTransition",
    ];
    eq(Object.keys(NAVIGATION_INTERFACES).sort(), names);
    for (const [name, ctor] of Object.entries(NAVIGATION_INTERFACES)) {
      const model = WEBIDL_MODEL[name as keyof typeof WEBIDL_MODEL] as {
        length: number;
        parent?: string;
        attributes?: Record<string, { readonly?: boolean }>;
        operations?: Record<string, { length: number }>;
      };
      const parent =
        model.parent === "EventTarget" ? KsEventTarget : model.parent === "Event" ? KsEvent : null;
      const proto = ctor.prototype;
      const attrs = model.attributes ?? {};
      const ops = model.operations ?? {};
      expect(ctor.name).toBe(name);
      expect(ctor.length).toBe(model.length);
      expect(Object.getPrototypeOf(ctor)).toBe(parent ?? Function.prototype);
      expect(Object.getPrototypeOf(proto)).toBe(parent ? parent.prototype : Object.prototype);
      expect(Object.prototype.toString.call(proto)).toBe(`[object ${name}]`);
      const members = Object.getOwnPropertyNames(proto).filter(
        (n) => n !== "constructor" && !n.startsWith("_"),
      );
      eq(members.sort(), [...Object.keys(attrs), ...Object.keys(ops)].sort());
      for (const attr of Object.keys(attrs)) {
        const d = Object.getOwnPropertyDescriptor(proto, attr);
        expect(d?.enumerable, attr).toBe(true);
        expect(typeof d?.get, attr).toBe("function");
        const writable = !attrs[attr].readonly;
        expect(typeof d?.set, attr).toBe(writable ? "function" : "undefined");
        const getter = d?.get;
        if (typeof getter === "function") {
          expect(() => Reflect.apply(getter, {}, []), attr).toThrow(TypeError);
        }
      }
      for (const [op, meta] of Object.entries(ops)) {
        const d = Object.getOwnPropertyDescriptor(proto, op);
        expect(d?.enumerable, op).toBe(true);
        expect(d?.value.length, op).toBe(meta.length);
        const fn = d?.value;
        if (typeof fn === "function") {
          expect(() => Reflect.apply(fn, {}, []), op).toThrow(TypeError);
        }
      }
    }
    for (const ctor of NON_CONSTRUCTIBLE) {
      expect(() => Reflect.construct(ctor, [])).toThrow(TypeError);
    }
  });

  it("starts with one entry and clones/reports updateCurrentEntry state", () => {
    const { env, navigation: n } = setup();
    const [entry] = n.entries();
    expect(n.entries()).toHaveLength(1);
    eq([entry.url, entry.index, entry.sameDocument], [START_URL, 0, true]);
    eq([entry.key.length > 0, entry.id.length > 0], [true, true]);
    eq([entry.getState(), n.currentEntry], [undefined, entry]);
    eq([n.canGoBack, n.canGoForward, n.transition], [false, false, null]);
    eq([n.activation.entry, n.activation.from], [entry, null]);
    expect(n.activation.navigationType).toBe("push");
    expect(env.current()).toBe(START_URL);
    const changes: Array<{ navigationType: string | null; from: NavigationHistoryEntry }> = [];
    n.addEventListener("currententrychange", (event) => {
      if (!(event instanceof NavigationCurrentEntryChangeEvent)) return;
      changes.push({ navigationType: event.navigationType, from: event.from });
    });
    n.updateCurrentEntry({ state: { nested: { count: 1 } } });
    eq(changes, [{ navigationType: null, from: entry }]);
    eq(entry.getState(), { nested: { count: 1 } });
    const copy = entry.getState();
    if (copy === null || typeof copy !== "object") throw new Error("expected object state");
    Reflect.set(copy, "nested", { count: 99 });
    eq(entry.getState(), { nested: { count: 1 } });
    expect(errorName(() => n.updateCurrentEntry({ state: () => {} }))).toBe("DataCloneError");
    eq(entry.getState(), { nested: { count: 1 } });
    const call = (args: unknown[]) => Reflect.apply(n.updateCurrentEntry, n, args);
    expect(errorName(() => call([]))).toBe("TypeError");
    expect(errorName(() => call([{}]))).toBe("TypeError");
  });

  it("commits intercepted navigation synchronously and settles after handlers", async () => {
    const { env, navigation: n } = setup();
    const log: string[] = [];
    const signals: AbortSignal[] = [];
    let release: () => void = () => {};
    const pending = new Promise<void>((resolve) => {
      release = resolve;
    });
    n.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      log.push(`${event.navigationType}:${event.destination.url}:${event.canIntercept}`);
      signals.push(event.signal);
      eq(event.info, { trigger: "click" });
      event.intercept({ handler: () => pending });
    };
    n.oncurrententrychange = (event) => {
      if (event instanceof NavigationCurrentEntryChangeEvent) {
        log.push(`change:${String(event.navigationType)}`);
      }
    };
    n.onnavigatesuccess = () => log.push("success");
    const result = n.navigate("/next", { state: { page: 2 }, info: { trigger: "click" } });
    eq(log, ["push:https://example.com/next:true", "change:push"]);
    eq(n.currentEntry?.url, "https://example.com/next");
    eq(n.currentEntry?.getState(), { page: 2 });
    expect(env.current()).toBe("https://example.com/next");
    eq(env.updates, [{ url: "https://example.com/next", reason: "pushState" }]);
    const transition = n.transition;
    expect(transition).toBeInstanceOf(NavigationTransition);
    if (!(transition instanceof NavigationTransition)) return;
    eq(transition.navigationType, "push");
    expect(transition.to.url).toBe("https://example.com/next");
    expect(transition.from.url).toBe(START_URL);
    await expect(result.committed).resolves.toBe(n.currentEntry);
    release();
    await expect(result.finished).resolves.toBe(n.currentEntry);
    await expect(transition.committed).resolves.toBeUndefined();
    await expect(transition.finished).resolves.toBeUndefined();
    eq([log.at(-1), n.transition, signals[0].aborted], ["success", null, false]);
  });

  it("handles replace, failures, caps, scroll, hash, and precommit", async () => {
    const replace = setup();
    const n = replace.navigation;
    const before = entryOf(n);
    const disposed: string[] = [];
    before.ondispose = () => disposed.push("dispose");
    let release: () => void = () => {};
    const pending = new Promise<void>((resolve) => {
      release = resolve;
    });
    n.onnavigate = (event) => {
      if (event instanceof NavigateEvent) event.intercept({ handler: () => pending });
    };
    const replaceResult = n.navigate("/replaced", { history: "replace" });
    const after = entryOf(n);
    eq([after.key === before.key, after.id === before.id], [true, false]);
    eq([after.index, before.index, disposed], [0, -1, ["dispose"]]);
    eq(replace.env.updates, [{ url: "https://example.com/replaced", reason: "replaceState" }]);
    release();
    await replaceResult.finished;

    const failure = setup();
    const error = new Error("boom");
    const signals: AbortSignal[] = [];
    const failures: Array<{ message: string; name: string }> = [];
    failure.navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      signals.push(event.signal);
      event.intercept({ handler: () => Promise.reject(error) });
    };
    failure.navigation.onnavigateerror = (event) => {
      if (!(event instanceof KsErrorEvent)) return;
      const name = event.error instanceof Error ? event.error.name : "";
      failures.push({ message: event.message, name });
    };
    const failureResult = failure.navigation.navigate("/fail");
    await expect(failureResult.committed).resolves.toBe(failure.navigation.currentEntry);
    await expect(failureResult.finished).rejects.toBe(error);
    eq([signals[0].aborted, failure.navigation.transition], [true, null]);
    eq(failures, [{ message: "boom", name: "Error" }]);

    const capped = setup();
    const names: string[] = [];
    capped.navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      for (let i = 0; i < 257; i++) {
        names.push(errorName(() => event.intercept({ handler: () => {} })));
      }
    };
    capped.navigation.navigate("/many");
    expect(names.slice(0, 256).every((x) => x === "no error")).toBe(true);
    expect(names[256]).toBe("InvalidStateError");

    const scroll = setup();
    const events: NavigateEvent[] = [];
    scroll.navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      events.push(event);
      event.intercept({ handler: () => {} });
    };
    const scrollResult = scroll.navigation.navigate("/scrolled");
    await scrollResult.committed;
    events[0].scroll();
    eq(scroll.env.scrolls, [{ x: 0, y: 0 }]);
    expect(errorName(() => events[0].scroll())).toBe("InvalidStateError");
    await scrollResult.finished;

    const hash = setup();
    const hashFlags: boolean[] = [];
    const successes: string[] = [];
    hash.navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) hashFlags.push(event.hashChange);
    };
    hash.navigation.onnavigatesuccess = () => successes.push("success");
    await hash.navigation.navigate("#section").finished;
    eq([hashFlags, successes], [[true], ["success"]]);
    expect(hash.navigation.currentEntry?.url).toBe("https://example.com/start#section");
    eq(hash.env.updates, [{ url: "https://example.com/start#section", reason: "hash" }]);

    const precommit = setup();
    const redirects: string[] = [];
    const controllers: NavigationPrecommitController[] = [];
    precommit.navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      event.intercept({
        precommitHandler: (controller) => {
          controllers.push(controller);
          for (let i = 0; i < 21; i++) {
            redirects.push(errorName(() => controller.redirect(`/r${i}`)));
          }
        },
      });
    };
    await precommit.navigation.navigate("/redirects").finished;
    expect(redirects.slice(0, 20).every((x) => x === "no error")).toBe(true);
    expect(redirects[20]).toBe("InvalidStateError");
    expect(precommit.navigation.currentEntry?.url).toBe("https://example.com/r19");
    const controller = controllers[0];
    expect(errorName(() => Reflect.apply(controller.redirect, controller, []))).toBe("TypeError");
    expect(errorName(() => Reflect.apply(controller.addHandler, controller, []))).toBe("TypeError");

    const failed = setup();
    failed.navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) {
        event.intercept({
          precommitHandler: () => {
            throw new Error("precommit failed");
          },
        });
      }
    };
    eq(await resultNames(failed.navigation.navigate("/never")), ["Error", "Error"]);
    expect(failed.navigation.currentEntry?.url).toBe(START_URL);
    eq(failed.env.updates, []);
  });

  it("routes cross-document loads to setCurrentUrl(navigate) and keeps promises pending", async () => {
    const navigate = setup();
    let navigateChanges = 0;
    navigate.navigation.oncurrententrychange = () => {
      navigateChanges += 1;
    };
    const before = navigate.navigation.currentEntry;
    const navigateResult = navigate.navigation.navigate("/other");
    const reload = setup();
    let reloadChanges = 0;
    reload.navigation.oncurrententrychange = () => {
      reloadChanges += 1;
    };
    const reloadResult = reload.navigation.reload();
    let settled = false;
    const mark = () => {
      settled = true;
    };
    for (const promise of [
      navigateResult.committed,
      navigateResult.finished,
      reloadResult.committed,
      reloadResult.finished,
    ]) {
      void promise.then(mark, mark);
    }
    await Promise.resolve();
    expect(settled).toBe(false);
    eq([navigateChanges, navigate.navigation.entries().length], [0, 1]);
    expect(navigate.navigation.currentEntry).toBe(before);
    eq(navigate.env.updates, [{ url: "https://example.com/other", reason: "navigate" }]);
    eq([reloadChanges, reload.navigation.entries().length], [0, 1]);
    expect(reload.navigation.currentEntry?.url).toBe(START_URL);
    eq(reload.env.updates, [{ url: START_URL, reason: "navigate" }]);
    const intercepted = setup();
    intercepted.navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) event.intercept({ handler: () => {} });
    };
    await intercepted.navigation.navigate("/other").finished;
    expect(intercepted.navigation.currentEntry?.url).toBe("https://example.com/other");
    expect(intercepted.navigation.entries()).toHaveLength(2);
    eq(intercepted.env.updates, [{ url: "https://example.com/other", reason: "pushState" }]);
  });

  it("moves entries with traversal/reload, disposes truncation, evicts past bound, and cancels", async () => {
    const { env, navigation: n } = setup();
    n.onnavigate = (event) => {
      if (event instanceof NavigateEvent) event.intercept({ handler: () => {} });
    };
    await n.navigate("/one").finished;
    await n.navigate("/two").finished;
    const [first, second, third] = n.entries();
    await n.back().finished;
    eq([n.currentEntry, n.canGoBack, n.canGoForward], [second, true, true]);
    await n.forward().finished;
    eq([n.currentEntry, env.current()], [third, "https://example.com/two"]);
    await n.traverseTo(first.key).finished;
    eq([n.currentEntry, n.canGoBack, n.canGoForward], [first, false, true]);
    expect(env.current()).toBe(START_URL);
    eq(env.updates.at(-1), { url: START_URL, reason: "historyApi" });
    n.updateCurrentEntry({ state: { a: 1 } });
    await n.reload().finished;
    eq([n.entries().length, n.currentEntry?.getState()], [3, { a: 1 }]);
    await n.reload({ state: { b: 2 } }).finished;
    eq([n.entries().length, n.currentEntry?.getState()], [3, { b: 2 }]);

    const empty = setup();
    for (const result of [
      empty.navigation.back(),
      empty.navigation.forward(),
      empty.navigation.traverseTo("missing"),
    ]) {
      eq(await resultNames(result), ["InvalidStateError", "InvalidStateError"]);
    }
    const current = entryOf(empty.navigation);
    let navigations = 0;
    empty.navigation.onnavigate = () => {
      navigations += 1;
    };
    const same = empty.navigation.traverseTo(current.key);
    await expect(same.committed).resolves.toBe(current);
    await expect(same.finished).resolves.toBe(current);
    expect(navigations).toBe(0);

    const trunc = setup();
    trunc.navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) event.intercept({ handler: () => {} });
    };
    await trunc.navigation.navigate("/one").finished;
    await trunc.navigation.navigate("/two").finished;
    const truncThird = trunc.navigation.entries()[2];
    const disposed: number[] = [];
    truncThird.ondispose = () => disposed.push(truncThird.index);
    await trunc.navigation.back().finished;
    await trunc.navigation.navigate("/three").finished;
    eq([disposed, truncThird.index], [[-1], -1]);
    const urls = trunc.navigation.entries().map((entry) => entry.url);
    eq(urls, [START_URL, "https://example.com/one", "https://example.com/three"]);

    const bound = setup();
    let evicted = 0;
    entryOf(bound.navigation).ondispose = () => {
      evicted += 1;
    };
    for (let i = 0; i < 1005; i++) {
      const entry = bound.controller.syncPush(`https://example.com/p${i}`);
      entry.ondispose = () => {
        evicted += 1;
      };
    }
    const entries = bound.navigation.entries();
    eq([entries.length, evicted], [1000, 6]);
    eq([entries[0].index, entries[999].index], [0, 999]);
    eq([bound.navigation.currentEntry?.index, bound.navigation.canGoBack], [999, true]);
    expect(bound.navigation.canGoForward).toBe(false);

    const cancel = setup();
    const cancelBefore = entryOf(cancel.navigation);
    const cancelSignals: AbortSignal[] = [];
    let errors = 0;
    cancel.navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      cancelSignals.push(event.signal);
      event.preventDefault();
    };
    cancel.navigation.onnavigateerror = () => {
      errors += 1;
    };
    const blockedResult = cancel.navigation.navigate("/blocked");
    eq(await resultNames(blockedResult), ["AbortError", "AbortError"]);
    eq([cancelSignals[0].aborted, errors, cancel.navigation.currentEntry], [true, 1, cancelBefore]);
    expect(cancel.navigation.entries()).toHaveLength(1);

    const pending = setup();
    let release: () => void = () => {};
    const wait = new Promise<void>((resolve) => {
      release = resolve;
    });
    let count = 0;
    pending.navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      count += 1;
      event.intercept({ handler: () => (count === 1 ? wait : undefined) });
    };
    const firstNav = pending.navigation.navigate("/first");
    await firstNav.committed;
    const secondNav = pending.navigation.navigate("/second");
    expect(await rejectionName(firstNav.finished)).toBe("AbortError");
    await secondNav.finished;
    expect(pending.navigation.currentEntry?.url).toBe("https://example.com/second");
    release();
    await Promise.resolve();
    expect(pending.navigation.currentEntry?.url).toBe("https://example.com/second");
  });

  it("handles negative controls, handlers, sync hooks, and event construction", async () => {
    const { navigation: n } = setup();
    const destinations: NavigationDestination[] = [];
    const events: NavigateEvent[] = [];
    n.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      destinations.push(event.destination);
      events.push(event);
    };
    n.navigate("#dest");
    const manual = new NavigateEvent("navigate", {
      destination: destinations[0],
      signal: new AbortController().signal,
    });
    eq(manual.isTrusted, false);
    expect(errorName(() => manual.intercept())).toBe("SecurityError");
    expect(errorName(() => manual.scroll())).toBe("SecurityError");
    expect(errorName(() => events[0].intercept())).toBe("InvalidStateError");
    eq(await resultNames(n.navigate("http://[bad")), ["SyntaxError", "SyntaxError"]);
    expect(n.currentEntry?.url).toBe("https://example.com/start#dest");
    const cross = setup();
    const crossEvents: NavigateEvent[] = [];
    cross.navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) crossEvents.push(event);
    };
    cross.navigation.navigate("https://other.example/page");
    eq(crossEvents[0].canIntercept, false);
    expect(errorName(() => crossEvents[0].intercept())).toBe("SecurityError");

    const handlers = setup();
    const hn = handlers.navigation;
    const log: string[] = [];
    hn.addEventListener("currententrychange", (e) => log.push(`first:${e.defaultPrevented}`));
    hn.oncurrententrychange = () => {
      log.push("handler");
    };
    hn.addEventListener("currententrychange", (e) => log.push(`second:${e.defaultPrevented}`));
    hn.updateCurrentEntry({ state: 1 });
    eq(log, ["first:false", "handler", "second:false"]);
    hn.oncurrententrychange = null;
    expect(hn.oncurrententrychange).toBeNull();
    hn.updateCurrentEntry({ state: 2 });
    eq(log, ["first:false", "handler", "second:false", "first:false", "second:false"]);
    const seen: string[] = [];
    const handler = { handleEvent: (e: KsEvent) => seen.push(e.type) };
    expect(Reflect.set(hn, "oncurrententrychange", handler)).toBe(true);
    hn.updateCurrentEntry({ state: 3 });
    eq(seen, ["currententrychange"]);
    const blocked = setup();
    blocked.navigation.onnavigate = () => false;
    eq(await resultNames(blocked.navigation.navigate("/blocked")), ["AbortError", "AbortError"]);

    const synced = setup();
    let navigations = 0;
    synced.navigation.onnavigate = () => {
      navigations += 1;
    };
    const first = entryOf(synced.navigation);
    const pushed = synced.controller.syncPush("https://example.com/one", { n: 1 });
    eq([synced.navigation.currentEntry, synced.navigation.entries().length], [pushed, 2]);
    eq([pushed.getState(), synced.navigation.canGoBack], [{ n: 1 }, true]);
    const replaced = synced.controller.syncReplace("https://example.com/two", { n: 2 });
    eq([replaced.key === pushed.key, pushed.index], [true, -1]);
    eq([synced.navigation.currentEntry, replaced.getState()], [replaced, { n: 2 }]);
    eq([synced.controller.syncTraverse(0), synced.controller.syncTraverse(9)], [first, null]);
    eq([synced.navigation.currentEntry, navigations], [first, 0]);

    const built = setup();
    const builtDestinations: NavigationDestination[] = [];
    built.navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) builtDestinations.push(event.destination);
    };
    built.navigation.navigate("#dest");
    const destination = builtDestinations[0];
    const controller = new AbortController();
    const event = new NavigateEvent("navigate", { destination, signal: controller.signal });
    eq(event.type, "navigate");
    eq([event.bubbles, event.cancelable, event.navigationType], [false, false, "push"]);
    eq([event.destination, event.canIntercept, event.userInitiated], [destination, false, false]);
    eq([event.hashChange, event.signal, event.formData], [false, controller.signal, null]);
    eq([event.downloadRequest, event.info, event.hasUAVisualTransition], [null, undefined, false]);
    expect(event.sourceElement).toBeNull();
    const full = constructEvent("navigate", {
      bubbles: true,
      cancelable: true,
      navigationType: "replace",
      destination,
      canIntercept: true,
      userInitiated: true,
      hashChange: true,
      signal: controller.signal,
      formData: { marker: "form" },
      downloadRequest: 12,
      info: { a: 1 },
      hasUAVisualTransition: true,
      sourceElement: { marker: "element" },
    });
    eq([full.bubbles, full.cancelable, full.navigationType], [true, true, "replace"]);
    eq([full.canIntercept, full.userInitiated, full.hashChange], [true, true, true]);
    eq([full.downloadRequest, full.info, full.hasUAVisualTransition], ["12", { a: 1 }, true]);
    eq([full.formData, full.sourceElement], [{ marker: "form" }, { marker: "element" }]);
    const signal = new AbortController().signal;
    expect(() => Reflect.construct(NavigateEvent, ["navigate"])).toThrow(TypeError);
    const bad = [
      { signal },
      { destination },
      { destination, signal: {} },
      { destination, signal, navigationType: "sideways" },
      { destination, signal, formData: 5 },
      { destination, signal, sourceElement: 5 },
    ];
    for (const init of bad) {
      expect(errorName(() => constructEvent("navigate", init))).toBe("TypeError");
    }
    const entry = entryOf(built.navigation);
    const change = new NavigationCurrentEntryChangeEvent("currententrychange", { from: entry });
    eq([change.type, change.navigationType, change.from], ["currententrychange", null, entry]);
    const typed = new NavigationCurrentEntryChangeEvent("currententrychange", {
      from: entry,
      navigationType: "traverse",
      cancelable: true,
    });
    eq([typed.navigationType, typed.cancelable], ["traverse", true]);
    expect(() => Reflect.construct(NavigationCurrentEntryChangeEvent, ["x"])).toThrow(TypeError);
    expect(errorName(() => Reflect.construct(NavigationCurrentEntryChangeEvent, ["x", {}]))).toBe(
      "TypeError",
    );
    const badType = { from: entry, navigationType: "sideways" };
    expect(
      errorName(() => Reflect.construct(NavigationCurrentEntryChangeEvent, ["x", badType])),
    ).toBe("TypeError");
  });
});
