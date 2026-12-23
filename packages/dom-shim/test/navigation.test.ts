// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import { KsErrorEvent, KsEvent } from "../src/events/event.js";
import {
  NAVIGATION_INTERFACES,
  NavigateEvent,
  Navigation,
  NavigationActivation,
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

interface TestHost {
  readonly host: NavigationHost;
  readonly updates: Array<{ url: string; reason: string }>;
  readonly scrolls: Array<{ x: number; y: number }>;
  readonly unintercepted: string[];
  current(): string;
  setActive(value: boolean): void;
}

function testHost(initialUrl = START_URL): TestHost {
  let current = initialUrl;
  let active = true;
  const updates: Array<{ url: string; reason: string }> = [];
  const scrolls: Array<{ x: number; y: number }> = [];
  const unintercepted: string[] = [];
  const host: NavigationHost = {
    getCurrentUrl: () => current,
    getDocumentUrl: () => initialUrl,
    setCurrentUrl: (url, reason) => {
      current = url;
      updates.push({ url, reason });
    },
    scrollTo: (x, y) => {
      scrolls.push({ x, y });
    },
    getScrollOffset: () => ({ x: 0, y: 0 }),
    isDocumentFullyActive: () => active,
    hasTransientActivation: () => false,
    onUninterceptedNavigation: (url) => {
      unintercepted.push(url);
    },
  };
  return {
    host,
    updates,
    scrolls,
    unintercepted,
    current: () => current,
    setActive: (value) => {
      active = value;
    },
  };
}

function currentEntryOf(navigation: Navigation): NavigationHistoryEntry {
  const entry = navigation.currentEntry;
  if (!entry) throw new Error("expected a current entry");
  return entry;
}

// The constructor's dictionary is validated at runtime, so the negative controls below feed it
// values the IDL types do not admit.
function constructNavigateEvent(type: string, init: Record<string, unknown>): NavigateEvent {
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

type InterfaceObject = Function & { readonly prototype: object };

interface InterfaceShape {
  readonly ctor: InterfaceObject;
  readonly name: string;
  readonly length: number;
  readonly parent: InterfaceObject | null;
  readonly attributes: readonly string[];
  readonly writableAttributes: readonly string[];
  readonly operations: Readonly<Record<string, number>>;
}

const SHAPES: readonly InterfaceShape[] = [
  {
    ctor: Navigation,
    name: "Navigation",
    length: 0,
    parent: KsEventTarget,
    attributes: ["currentEntry", "transition", "activation", "canGoBack", "canGoForward"],
    writableAttributes: [
      "onnavigate",
      "onnavigatesuccess",
      "onnavigateerror",
      "oncurrententrychange",
    ],
    operations: {
      entries: 0,
      updateCurrentEntry: 1,
      navigate: 1,
      reload: 0,
      traverseTo: 1,
      back: 0,
      forward: 0,
    },
  },
  {
    ctor: NavigateEvent,
    name: "NavigateEvent",
    length: 2,
    parent: KsEvent,
    attributes: [
      "navigationType",
      "destination",
      "canIntercept",
      "userInitiated",
      "hashChange",
      "signal",
      "formData",
      "downloadRequest",
      "info",
      "hasUAVisualTransition",
      "sourceElement",
    ],
    writableAttributes: [],
    operations: { intercept: 0, scroll: 0 },
  },
  {
    ctor: NavigationHistoryEntry,
    name: "NavigationHistoryEntry",
    length: 0,
    parent: KsEventTarget,
    attributes: ["url", "key", "id", "index", "sameDocument"],
    writableAttributes: ["ondispose"],
    operations: { getState: 0 },
  },
  {
    ctor: NavigationDestination,
    name: "NavigationDestination",
    length: 0,
    parent: null,
    attributes: ["url", "key", "id", "index", "sameDocument"],
    writableAttributes: [],
    operations: { getState: 0 },
  },
  {
    ctor: NavigationTransition,
    name: "NavigationTransition",
    length: 0,
    parent: null,
    attributes: ["navigationType", "from", "to", "committed", "finished"],
    writableAttributes: [],
    operations: {},
  },
  {
    ctor: NavigationActivation,
    name: "NavigationActivation",
    length: 0,
    parent: null,
    attributes: ["from", "entry", "navigationType"],
    writableAttributes: [],
    operations: {},
  },
  {
    ctor: NavigationCurrentEntryChangeEvent,
    name: "NavigationCurrentEntryChangeEvent",
    length: 2,
    parent: KsEvent,
    attributes: ["navigationType", "from"],
    writableAttributes: [],
    operations: {},
  },
  {
    ctor: NavigationPrecommitController,
    name: "NavigationPrecommitController",
    length: 0,
    parent: null,
    attributes: [],
    writableAttributes: [],
    operations: { redirect: 1, addHandler: 1 },
  },
];

const NON_CONSTRUCTIBLE: readonly InterfaceObject[] = [
  Navigation,
  NavigationHistoryEntry,
  NavigationDestination,
  NavigationTransition,
  NavigationActivation,
  NavigationPrecommitController,
];

describe("WebIDL shape", () => {
  for (const shape of SHAPES) {
    it(`${shape.name} matches the pinned interface`, () => {
      expect(shape.ctor.name).toBe(shape.name);
      expect(shape.ctor.length).toBe(shape.length);
      expect(Object.prototype.toString.call(shape.ctor.prototype)).toBe(`[object ${shape.name}]`);
      expect(Object.getPrototypeOf(shape.ctor)).toBe(shape.parent ?? Function.prototype);
      expect(Object.getPrototypeOf(shape.ctor.prototype)).toBe(
        shape.parent ? shape.parent.prototype : Object.prototype,
      );
      for (const name of [...shape.attributes, ...shape.writableAttributes]) {
        const descriptor = Object.getOwnPropertyDescriptor(shape.ctor.prototype, name);
        expect(descriptor, name).toBeDefined();
        expect(descriptor?.enumerable, name).toBe(true);
        expect(typeof descriptor?.get, name).toBe("function");
        if (shape.writableAttributes.includes(name)) {
          expect(typeof descriptor?.set, name).toBe("function");
        } else {
          expect(descriptor?.set, name).toBeUndefined();
        }
      }
      for (const [name, length] of Object.entries(shape.operations)) {
        const descriptor = Object.getOwnPropertyDescriptor(shape.ctor.prototype, name);
        expect(descriptor, name).toBeDefined();
        expect(descriptor?.enumerable, name).toBe(true);
        expect(typeof descriptor?.value, name).toBe("function");
        expect(descriptor?.value.length, name).toBe(length);
      }
    });
  }

  it("exposes NAVIGATION_INTERFACES with every name", () => {
    expect(Object.keys(NAVIGATION_INTERFACES).sort()).toEqual(
      SHAPES.map((shape) => shape.name).sort(),
    );
  });

  it("refuses to construct the non-constructible interfaces", () => {
    for (const ctor of NON_CONSTRUCTIBLE) {
      expect(() => Reflect.construct(ctor, []), ctor.name).toThrow(
        new TypeError("Illegal constructor"),
      );
    }
  });

  it("brand-checks every accessor and operation", () => {
    for (const shape of SHAPES) {
      for (const name of [...shape.attributes, ...shape.writableAttributes]) {
        const getter = Object.getOwnPropertyDescriptor(shape.ctor.prototype, name)?.get;
        if (typeof getter !== "function") throw new Error(`${shape.name}.${name} has no getter`);
        expect(() => Reflect.apply(getter, {}, []), `${shape.name}.${name}`).toThrow(
          new TypeError("Illegal invocation"),
        );
      }
      for (const name of Object.keys(shape.operations)) {
        const operation = Object.getOwnPropertyDescriptor(shape.ctor.prototype, name)?.value;
        if (typeof operation !== "function")
          throw new Error(`${shape.name}.${name} is not a method`);
        expect(() => Reflect.apply(operation, {}, []), `${shape.name}.${name}`).toThrow(
          new TypeError("Illegal invocation"),
        );
      }
    }
  });
});

describe("initial state", () => {
  it("starts with one same-document entry and no history", () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);

    const entries = navigation.entries();
    expect(entries).toHaveLength(1);
    const entry = entries[0];
    expect(entry.url).toBe(START_URL);
    expect(entry.index).toBe(0);
    expect(entry.sameDocument).toBe(true);
    expect(entry.key).not.toBe("");
    expect(entry.id).not.toBe("");
    expect(entry.getState()).toBeUndefined();
    expect(navigation.currentEntry).toBe(entry);
    expect(navigation.canGoBack).toBe(false);
    expect(navigation.canGoForward).toBe(false);
    expect(navigation.transition).toBeNull();
    expect(navigation.activation.entry).toBe(entry);
    expect(navigation.activation.from).toBeNull();
    expect(navigation.activation.navigationType).toBe("push");
    expect(env.current()).toBe(START_URL);
  });

  it("reports an empty entry list when the document is not fully active", () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    env.setActive(false);
    expect(navigation.entries()).toEqual([]);
    expect(navigation.currentEntry).toBeNull();
    env.setActive(true);
    expect(navigation.entries()).toHaveLength(1);
  });
});

describe("updateCurrentEntry", () => {
  it("stores a clone and reports the change with a null navigation type", () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const changes: Array<{ navigationType: string | null; from: NavigationHistoryEntry }> = [];
    navigation.addEventListener("currententrychange", (event) => {
      if (!(event instanceof NavigationCurrentEntryChangeEvent)) return;
      changes.push({ navigationType: event.navigationType, from: event.from });
    });

    const entry = currentEntryOf(navigation);
    const state = { nested: { count: 1 } };
    navigation.updateCurrentEntry({ state });

    expect(changes).toEqual([{ navigationType: null, from: entry }]);
    expect(entry.getState()).toEqual({ nested: { count: 1 } });

    const first = entry.getState();
    if (first === null || typeof first !== "object") throw new Error("expected an object state");
    Reflect.set(first, "nested", { count: 99 });
    expect(entry.getState()).toEqual({ nested: { count: 1 } });
  });

  it("rejects unclonable state without touching the stored snapshot", () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const entry = currentEntryOf(navigation);
    navigation.updateCurrentEntry({ state: { keep: true } });

    expect(errorName(() => navigation.updateCurrentEntry({ state: () => {} }))).toBe(
      "DataCloneError",
    );
    expect(entry.getState()).toEqual({ keep: true });
    expect(errorName(() => Reflect.apply(navigation.updateCurrentEntry, navigation, []))).toBe(
      "TypeError",
    );
    expect(errorName(() => Reflect.apply(navigation.updateCurrentEntry, navigation, [{}]))).toBe(
      "TypeError",
    );
  });
});

describe("same-document navigation", () => {
  it("intercept() commits synchronously and settles after the handler", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const log: string[] = [];
    const signals: AbortSignal[] = [];
    const infos: unknown[] = [];
    let release: () => void = () => {};
    const pending = new Promise<void>((resolve) => {
      release = resolve;
    });

    navigation.addEventListener("navigate", (event) => {
      if (!(event instanceof NavigateEvent)) return;
      log.push(`navigate:${event.navigationType}:${event.destination.url}:${event.canIntercept}`);
      signals.push(event.signal);
      infos.push(event.info);
      event.intercept({ handler: () => pending });
    });
    navigation.addEventListener("currententrychange", (event) => {
      if (!(event instanceof NavigationCurrentEntryChangeEvent)) return;
      log.push(`change:${String(event.navigationType)}`);
    });
    navigation.addEventListener("navigatesuccess", () => log.push("navigatesuccess"));

    const result = navigation.navigate("/next", {
      state: { page: 2 },
      info: { trigger: "click" },
    });

    expect(log).toEqual(["navigate:push:https://example.com/next:true", "change:push"]);
    expect(infos).toEqual([{ trigger: "click" }]);
    expect(navigation.currentEntry?.url).toBe("https://example.com/next");
    expect(navigation.currentEntry?.getState()).toEqual({ page: 2 });
    expect(env.current()).toBe("https://example.com/next");
    expect(env.updates).toEqual([{ url: "https://example.com/next", reason: "pushState" }]);

    const transition = navigation.transition;
    expect(transition).toBeInstanceOf(NavigationTransition);
    if (!(transition instanceof NavigationTransition)) return;
    expect(transition.navigationType).toBe("push");
    expect(transition.to.url).toBe("https://example.com/next");
    expect(transition.from.url).toBe(START_URL);

    await expect(result.committed).resolves.toBe(navigation.currentEntry);
    release();
    await expect(result.finished).resolves.toBe(navigation.currentEntry);
    await expect(transition.committed).resolves.toBeUndefined();
    await expect(transition.finished).resolves.toBeUndefined();
    expect(log.at(-1)).toBe("navigatesuccess");
    expect(navigation.transition).toBeNull();
    expect(signals[0].aborted).toBe(false);
  });

  it("history: replace keeps the entry key and disposes the replaced entry", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const before = currentEntryOf(navigation);
    const disposed: string[] = [];
    before.ondispose = () => disposed.push("dispose");
    let release: () => void = () => {};
    const pending = new Promise<void>((resolve) => {
      release = resolve;
    });
    navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) event.intercept({ handler: () => pending });
    };

    const result = navigation.navigate("/replaced", { history: "replace" });
    const after = currentEntryOf(navigation);

    expect(after.key).toBe(before.key);
    expect(after.id).not.toBe(before.id);
    expect(after.index).toBe(0);
    expect(before.index).toBe(-1);
    expect(disposed).toEqual(["dispose"]);
    expect(navigation.entries()).toHaveLength(1);
    expect(env.updates).toEqual([{ url: "https://example.com/replaced", reason: "replaceState" }]);

    release();
    await result.finished;
  });

  it("a rejected intercept handler aborts the navigation", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const signals: AbortSignal[] = [];
    const failures: Array<{ message: string; name: string }> = [];
    const failure = new Error("boom");
    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      signals.push(event.signal);
      event.intercept({ handler: () => Promise.reject(failure) });
    };
    navigation.addEventListener("navigateerror", (event) => {
      if (!(event instanceof KsErrorEvent)) return;
      failures.push({
        message: event.message,
        name: event.error instanceof Error ? event.error.name : "",
      });
    });

    const result = navigation.navigate("/fail");
    await expect(result.committed).resolves.toBe(navigation.currentEntry);
    await expect(result.finished).rejects.toBe(failure);

    expect(signals[0].aborted).toBe(true);
    expect(navigation.transition).toBeNull();
    expect(failures).toEqual([{ message: "boom", name: "Error" }]);
  });

  it("caps intercept handlers at the documented bound", () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const names: string[] = [];
    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      for (let index = 0; index < 257; index++) {
        names.push(errorName(() => event.intercept({ handler: () => {} })));
      }
    };

    navigation.navigate("/many-handlers");

    expect(names.slice(0, 256)).toEqual(Array(256).fill("no error"));
    expect(names[256]).toBe("InvalidStateError");
  });

  it("scroll() runs the host scroll hook once the navigation is committed", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const events: NavigateEvent[] = [];
    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      events.push(event);
      event.intercept({ handler: () => {} });
    };

    const result = navigation.navigate("/scrolled");
    await result.committed;

    events[0].scroll();
    expect(env.scrolls).toEqual([{ x: 0, y: 0 }]);
    expect(errorName(() => events[0].scroll())).toBe("InvalidStateError");

    await result.finished;
  });

  it("a same-document hash navigation commits and reports success", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const hashFlags: boolean[] = [];
    const successes: string[] = [];
    navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) hashFlags.push(event.hashChange);
    };
    navigation.onnavigatesuccess = () => successes.push("success");

    await navigation.navigate("#section").finished;

    expect(hashFlags).toEqual([true]);
    expect(successes).toEqual(["success"]);
    expect(navigation.currentEntry?.url).toBe("https://example.com/start#section");
    expect(env.updates).toEqual([{ url: "https://example.com/start#section", reason: "hash" }]);
  });

  it("an unintercepted navigation reports to the host and settles", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);

    const result = navigation.navigate("https://other.example/page");
    await expect(result.committed).resolves.toBe(navigation.currentEntry);
    await expect(result.finished).resolves.toBe(navigation.currentEntry);

    expect(env.unintercepted).toEqual(["https://other.example/page"]);
    expect(env.updates).toEqual([{ url: "https://other.example/page", reason: "pushState" }]);
    expect(navigation.transition).toBeNull();
  });
});

describe("precommit handlers", () => {
  it("redirects and adds a post-commit handler", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const log: string[] = [];
    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      event.intercept({
        precommitHandler: (controller) => {
          log.push(`precommit:${event.destination.url}`);
          controller.redirect("/redirected", { state: { r: 1 } });
          log.push(`redirected:${event.destination.url}`);
          controller.addHandler(() => {
            log.push("post-commit");
          });
        },
      });
    };
    navigation.oncurrententrychange = () => log.push("committed");

    const result = navigation.navigate("/original");

    expect(log).toEqual([
      "precommit:https://example.com/original",
      "redirected:https://example.com/redirected",
    ]);
    expect(navigation.currentEntry?.url).toBe(START_URL);

    const committed = await result.committed;
    await result.finished;
    expect(committed).toBe(navigation.currentEntry);

    expect(log).toEqual([
      "precommit:https://example.com/original",
      "redirected:https://example.com/redirected",
      "committed",
      "post-commit",
    ]);
    expect(navigation.currentEntry?.url).toBe("https://example.com/redirected");
    expect(navigation.currentEntry?.getState()).toEqual({ r: 1 });
  });

  it("rejects cross-origin, malformed, and post-commit redirects", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const controllers: NavigationPrecommitController[] = [];
    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      event.intercept({
        precommitHandler: (controller) => {
          controllers.push(controller);
          expect(errorName(() => controller.redirect("https://other.example/"))).toBe(
            "SecurityError",
          );
          expect(errorName(() => controller.redirect("http://[invalid"))).toBe("SyntaxError");
          expect(errorName(() => Reflect.apply(controller.redirect, controller, []))).toBe(
            "TypeError",
          );
          expect(errorName(() => Reflect.apply(controller.addHandler, controller, []))).toBe(
            "TypeError",
          );
        },
      });
    };

    await navigation.navigate("/next").finished;

    const controller = controllers[0];
    expect(errorName(() => controller.redirect("/later"))).toBe("InvalidStateError");
    expect(errorName(() => controller.addHandler(() => {}))).toBe("InvalidStateError");
    expect(navigation.currentEntry?.url).toBe("https://example.com/next");
  });

  it("caps precommit redirects", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const names: string[] = [];
    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      event.intercept({
        precommitHandler: (controller) => {
          for (let index = 0; index < 21; index++) {
            names.push(errorName(() => controller.redirect(`/r${index}`)));
          }
        },
      });
    };

    await navigation.navigate("/redirects").finished;

    expect(names.slice(0, 20)).toEqual(Array(20).fill("no error"));
    expect(names[20]).toBe("InvalidStateError");
    expect(navigation.currentEntry?.url).toBe("https://example.com/r19");
  });

  it("a rejected precommit handler aborts before commit", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      event.intercept({
        precommitHandler: () => {
          throw new Error("precommit failed");
        },
      });
    };

    const result = navigation.navigate("/never");
    expect(await resultNames(result)).toEqual(["Error", "Error"]);
    expect(navigation.currentEntry?.url).toBe(START_URL);
    expect(env.updates).toEqual([]);
  });
});

describe("traversal and reload", () => {
  it("back(), forward(), and traverseTo() move the current entry", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    await navigation.navigate("/one").finished;
    await navigation.navigate("/two").finished;

    const [first, second, third] = navigation.entries();
    expect(navigation.currentEntry).toBe(third);
    expect(navigation.canGoBack).toBe(true);
    expect(navigation.canGoForward).toBe(false);

    await navigation.back().finished;
    expect(navigation.currentEntry).toBe(second);
    expect(navigation.canGoBack).toBe(true);
    expect(navigation.canGoForward).toBe(true);

    await navigation.forward().finished;
    expect(navigation.currentEntry).toBe(third);
    expect(env.current()).toBe("https://example.com/two");

    await navigation.traverseTo(first.key).finished;
    expect(navigation.currentEntry).toBe(first);
    expect(navigation.canGoBack).toBe(false);
    expect(navigation.canGoForward).toBe(true);
    expect(env.current()).toBe(START_URL);
    expect(env.updates.at(-1)).toEqual({ url: START_URL, reason: "historyApi" });
  });

  it("pushing after going back disposes the truncated entries", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    await navigation.navigate("/one").finished;
    await navigation.navigate("/two").finished;
    const [, , third] = navigation.entries();
    const disposed: number[] = [];
    third.ondispose = () => disposed.push(third.index);

    await navigation.back().finished;
    await navigation.navigate("/three").finished;

    expect(disposed).toHaveLength(1);
    expect(third.index).toBe(-1);
    expect(navigation.entries().map((entry) => entry.url)).toEqual([
      START_URL,
      "https://example.com/one",
      "https://example.com/three",
    ]);
  });

  it("traverseTo(currentEntry.key) settles without a navigate event", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    let navigations = 0;
    navigation.onnavigate = () => {
      navigations += 1;
    };
    const current = currentEntryOf(navigation);

    const result = navigation.traverseTo(current.key);

    await expect(result.committed).resolves.toBe(current);
    await expect(result.finished).resolves.toBe(current);
    expect(navigations).toBe(0);
  });

  it("rejects out-of-range traversal", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);

    expect(await resultNames(navigation.back())).toEqual([
      "InvalidStateError",
      "InvalidStateError",
    ]);
    expect(await resultNames(navigation.forward())).toEqual([
      "InvalidStateError",
      "InvalidStateError",
    ]);
    expect(await resultNames(navigation.traverseTo("missing"))).toEqual([
      "InvalidStateError",
      "InvalidStateError",
    ]);
  });

  it("reload() keeps or replaces the current entry state", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    navigation.updateCurrentEntry({ state: { a: 1 } });

    await navigation.reload().finished;
    expect(navigation.currentEntry?.getState()).toEqual({ a: 1 });
    expect(navigation.entries()).toHaveLength(1);

    await navigation.reload({ state: { b: 2 } }).finished;
    expect(navigation.currentEntry?.getState()).toEqual({ b: 2 });
    expect(navigation.entries()).toHaveLength(1);
    expect(env.updates.at(-1)).toEqual({ url: START_URL, reason: "historyApi" });
  });
});

describe("cancellation", () => {
  it("preventDefault() aborts without touching the entry list", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const before = currentEntryOf(navigation);
    const signals: AbortSignal[] = [];
    let errors = 0;
    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      signals.push(event.signal);
      event.preventDefault();
    };
    navigation.onnavigateerror = () => {
      errors += 1;
    };

    const result = navigation.navigate("/blocked");

    expect(await resultNames(result)).toEqual(["AbortError", "AbortError"]);
    expect(signals[0].aborted).toBe(true);
    expect(errors).toBe(1);
    expect(navigation.currentEntry).toBe(before);
    expect(navigation.entries()).toHaveLength(1);
    expect(env.current()).toBe(START_URL);
  });

  it("a new navigation aborts the pending one", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const signals: AbortSignal[] = [];
    let release: () => void = () => {};
    const pending = new Promise<void>((resolve) => {
      release = resolve;
    });
    let navigations = 0;
    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      signals.push(event.signal);
      navigations += 1;
      if (navigations === 1) event.intercept({ handler: () => pending });
    };

    const first = navigation.navigate("/first");
    await first.committed;
    const second = navigation.navigate("/second");

    expect(await rejectionName(first.finished)).toBe("AbortError");
    await second.finished;

    expect(signals[0].aborted).toBe(true);
    expect(signals[1].aborted).toBe(false);
    expect(navigation.currentEntry?.url).toBe("https://example.com/second");

    release();
    await Promise.resolve();
    expect(navigation.currentEntry?.url).toBe("https://example.com/second");
  });
});

describe("negative controls", () => {
  it("a page-constructed NavigateEvent cannot intercept or scroll", () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const destinations: NavigationDestination[] = [];
    navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) destinations.push(event.destination);
    };
    navigation.navigate("/manual");

    const event = new NavigateEvent("navigate", {
      destination: destinations[0],
      signal: new AbortController().signal,
    });

    expect(event.isTrusted).toBe(false);
    expect(errorName(() => event.intercept())).toBe("SecurityError");
    expect(errorName(() => event.scroll())).toBe("SecurityError");
  });

  it("intercept() after dispatch throws InvalidStateError", () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const events: NavigateEvent[] = [];
    navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) events.push(event);
    };

    navigation.navigate("/late");

    expect(events).toHaveLength(1);
    expect(errorName(() => events[0].intercept())).toBe("InvalidStateError");
  });

  it("a cross-origin navigate() cannot be intercepted", () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const flags: boolean[] = [];
    const events: NavigateEvent[] = [];
    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      flags.push(event.canIntercept);
      events.push(event);
    };

    navigation.navigate("https://other.example/page");

    expect(flags).toEqual([false]);
    expect(errorName(() => events[0].intercept())).toBe("SecurityError");
    expect(navigation.currentEntry?.url).toBe("https://other.example/page");
  });

  it("an unparseable navigate() URL rejects with SyntaxError", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);

    expect(await resultNames(navigation.navigate("http://[bad"))).toEqual([
      "SyntaxError",
      "SyntaxError",
    ]);
    expect(navigation.currentEntry?.url).toBe(START_URL);
  });
});

describe("event handler attributes", () => {
  it("keeps listener registration order when the handler is replaced", () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const log: string[] = [];
    navigation.addEventListener("currententrychange", (event) => {
      log.push(`first:${event.defaultPrevented}`);
    });
    navigation.oncurrententrychange = () => {
      log.push("handler");
    };
    navigation.addEventListener("currententrychange", (event) => {
      log.push(`second:${event.defaultPrevented}`);
    });

    navigation.updateCurrentEntry({ state: 1 });
    expect(log).toEqual(["first:false", "handler", "second:false"]);

    navigation.oncurrententrychange = null;
    expect(navigation.oncurrententrychange).toBeNull();
    navigation.updateCurrentEntry({ state: 2 });
    expect(log).toEqual(["first:false", "handler", "second:false", "first:false", "second:false"]);
  });

  it("a handler returning false cancels the event", async () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    navigation.onnavigate = () => false;

    const result = navigation.navigate("/blocked");

    expect(await resultNames(result)).toEqual(["AbortError", "AbortError"]);
    expect(navigation.currentEntry?.url).toBe(START_URL);
  });

  it("accepts an object with handleEvent", () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const seen: string[] = [];
    const handler = {
      handleEvent: (event: KsEvent) => {
        seen.push(event.type);
      },
    };

    expect(Reflect.set(navigation, "oncurrententrychange", handler)).toBe(true);
    navigation.updateCurrentEntry({ state: 1 });

    expect(seen).toEqual(["currententrychange"]);
  });
});

describe("resource bounds", () => {
  it("evicts the oldest entries past the bound", () => {
    const env = testHost();
    const controller = createNavigation(env.host);
    const { navigation } = controller;
    let disposed = 0;
    currentEntryOf(navigation).ondispose = () => {
      disposed += 1;
    };

    for (let index = 0; index < 1005; index++) {
      const entry = controller.syncPush(`https://example.com/p${index}`);
      entry.ondispose = () => {
        disposed += 1;
      };
    }

    const entries = navigation.entries();
    expect(entries).toHaveLength(1000);
    expect(disposed).toBe(6);
    expect(entries[0].index).toBe(0);
    expect(entries[999].index).toBe(999);
    expect(navigation.currentEntry?.index).toBe(999);
    expect(navigation.canGoBack).toBe(true);
    expect(navigation.canGoForward).toBe(false);
  });

  it("syncPush, syncReplace, and syncTraverse keep entries in sync without navigate", () => {
    const env = testHost();
    const controller = createNavigation(env.host);
    const { navigation } = controller;
    let navigations = 0;
    navigation.onnavigate = () => {
      navigations += 1;
    };
    const first = currentEntryOf(navigation);

    const pushed = controller.syncPush("https://example.com/one", { n: 1 });
    expect(navigation.currentEntry).toBe(pushed);
    expect(navigation.entries()).toHaveLength(2);
    expect(pushed.getState()).toEqual({ n: 1 });
    expect(navigation.canGoBack).toBe(true);

    const replaced = controller.syncReplace("https://example.com/two", { n: 2 });
    expect(replaced.key).toBe(pushed.key);
    expect(pushed.index).toBe(-1);
    expect(navigation.currentEntry).toBe(replaced);
    expect(replaced.getState()).toEqual({ n: 2 });

    expect(controller.syncTraverse(0)).toBe(first);
    expect(navigation.currentEntry).toBe(first);
    expect(controller.syncTraverse(9)).toBeNull();
    expect(navigations).toBe(0);
  });
});

describe("event construction", () => {
  it("constructs NavigateEvent with defaults and provided members", () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const destinations: NavigationDestination[] = [];
    navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) destinations.push(event.destination);
    };
    navigation.navigate("/dest");
    const destination = destinations[0];
    const controller = new AbortController();

    const event = new NavigateEvent("navigate", {
      destination,
      signal: controller.signal,
    });
    expect(event.type).toBe("navigate");
    expect(event.bubbles).toBe(false);
    expect(event.cancelable).toBe(false);
    expect(event.navigationType).toBe("push");
    expect(event.destination).toBe(destination);
    expect(event.canIntercept).toBe(false);
    expect(event.userInitiated).toBe(false);
    expect(event.hashChange).toBe(false);
    expect(event.signal).toBe(controller.signal);
    expect(event.formData).toBeNull();
    expect(event.downloadRequest).toBeNull();
    expect(event.info).toBeUndefined();
    expect(event.hasUAVisualTransition).toBe(false);
    expect(event.sourceElement).toBeNull();

    const full = constructNavigateEvent("navigate", {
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
    expect(full.bubbles).toBe(true);
    expect(full.cancelable).toBe(true);
    expect(full.navigationType).toBe("replace");
    expect(full.canIntercept).toBe(true);
    expect(full.userInitiated).toBe(true);
    expect(full.hashChange).toBe(true);
    expect(full.formData).toEqual({ marker: "form" });
    expect(full.downloadRequest).toBe("12");
    expect(full.info).toEqual({ a: 1 });
    expect(full.hasUAVisualTransition).toBe(true);
    expect(full.sourceElement).toEqual({ marker: "element" });
  });

  it("rejects invalid NavigateEvent dictionaries", () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const destinations: NavigationDestination[] = [];
    navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) destinations.push(event.destination);
    };
    navigation.navigate("/dest");
    const destination = destinations[0];
    const signal = new AbortController().signal;

    expect(() => Reflect.construct(NavigateEvent, ["navigate"])).toThrow(TypeError);
    expect(errorName(() => constructNavigateEvent("navigate", { signal }))).toBe("TypeError");
    expect(errorName(() => constructNavigateEvent("navigate", { destination }))).toBe("TypeError");
    expect(errorName(() => constructNavigateEvent("navigate", { destination, signal: {} }))).toBe(
      "TypeError",
    );
    expect(
      errorName(() =>
        constructNavigateEvent("navigate", { destination, signal, navigationType: "sideways" }),
      ),
    ).toBe("TypeError");
    expect(
      errorName(() => constructNavigateEvent("navigate", { destination, signal, formData: 5 })),
    ).toBe("TypeError");
    expect(
      errorName(() =>
        constructNavigateEvent("navigate", { destination, signal, sourceElement: 5 }),
      ),
    ).toBe("TypeError");
  });

  it("constructs NavigationCurrentEntryChangeEvent", () => {
    const env = testHost();
    const { navigation } = createNavigation(env.host);
    const entry = currentEntryOf(navigation);

    const event = new NavigationCurrentEntryChangeEvent("currententrychange", { from: entry });
    expect(event.type).toBe("currententrychange");
    expect(event.navigationType).toBeNull();
    expect(event.from).toBe(entry);

    const typed = new NavigationCurrentEntryChangeEvent("currententrychange", {
      from: entry,
      navigationType: "traverse",
      cancelable: true,
    });
    expect(typed.navigationType).toBe("traverse");
    expect(typed.cancelable).toBe(true);

    expect(() =>
      Reflect.construct(NavigationCurrentEntryChangeEvent, ["currententrychange"]),
    ).toThrow(TypeError);
    expect(
      errorName(() => Reflect.construct(NavigationCurrentEntryChangeEvent, ["change", {}])),
    ).toBe("TypeError");
    expect(
      errorName(() =>
        Reflect.construct(NavigationCurrentEntryChangeEvent, [
          "change",
          { from: entry, navigationType: "sideways" },
        ]),
      ),
    ).toBe("TypeError");
  });
});
