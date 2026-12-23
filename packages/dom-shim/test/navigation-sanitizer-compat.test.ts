// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Behavioral depth for the Navigation API (window.stop, precommit redirects, guards).
import { describe, expect, it } from "vitest";
import { KsErrorEvent } from "../src/events/event.js";
import {
  NavigateEvent,
  NavigationTransition,
  createNavigation,
  type NavigationHost,
  type NavigationPrecommitController,
  type NavigationResult,
} from "../src/navigation.js";

const START_URL = "https://example.com/start";
const eq = (a: unknown, b: unknown) => expect(a).toEqual(b);

function navigationHost(initialUrl = START_URL) {
  let current = initialUrl;
  const updates: Array<{ url: string; reason: string }> = [];
  const host: NavigationHost = {
    getCurrentUrl: () => current,
    getDocumentUrl: () => initialUrl,
    setCurrentUrl: (url, reason) => {
      current = url;
      updates.push({ url, reason });
    },
    scrollTo: () => {},
  };
  return { host, updates, current: () => current };
}
function setupNav(initialUrl = START_URL) {
  const env = navigationHost(initialUrl);
  const controller = createNavigation(env.host);
  return { env, controller, navigation: controller.navigation };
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

describe("Navigation API: abort and precommit", () => {
  it("aborts precommit, fragment, and post-commit navigations with AbortError", async () => {
    const { env, controller, navigation } = setupNav();
    const events: string[] = [];
    const errors: KsErrorEvent[] = [];
    const signals: AbortSignal[] = [];
    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      signals.push(event.signal);
      event.intercept({ precommitHandler: async () => {} });
    };
    navigation.onnavigateerror = (event) => {
      events.push("navigateerror");
      if (event instanceof KsErrorEvent) errors.push(event);
    };
    navigation.onnavigatesuccess = () => events.push("navigatesuccess");
    const result = navigation.navigate("?ShouldNotCommit");
    controller.abortOngoing();
    eq(await resultNames(result), ["AbortError", "AbortError"]);
    eq(events, ["navigateerror"]);
    eq([signals[0].aborted, navigation.currentEntry?.url], [true, START_URL]);
    eq([env.current(), navigation.transition], [START_URL, null]);
    expect(errors[0].error instanceof DOMException).toBe(true);
    expect(errors[0].message).toBe("Navigation was aborted.");

    const fragment = setupNav();
    fragment.navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) {
        event.intercept({ precommitHandler: async () => {} });
      }
    };
    const fragmentResult = fragment.navigation.navigate("#ShouldCommit");
    fragment.controller.abortOngoing();
    eq(await resultNames(fragmentResult), ["AbortError", "AbortError"]);
    expect(fragment.navigation.currentEntry?.url).toBe(START_URL);

    const post = setupNav();
    let release: () => void = () => {};
    const pending = new Promise<void>((resolve) => {
      release = resolve;
    });
    post.navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) event.intercept({ handler: () => pending });
    };
    const postResult = post.navigation.navigate("/committed");
    await expect(postResult.committed).resolves.toBe(post.navigation.currentEntry);
    post.controller.abortOngoing();
    await expect(postResult.finished).rejects.toBeInstanceOf(DOMException);
    expect(post.navigation.transition).toBeNull();
    release();

    const idle = setupNav();
    let idleErrors = 0;
    idle.navigation.onnavigateerror = () => {
      idleErrors += 1;
    };
    expect(() => idle.controller.abortOngoing()).not.toThrow();
    eq([idleErrors, idle.navigation.entries().length], [0, 1]);
  });

  it("redirects, runs addHandler, rejects invalid redirects, and guards canIntercept", async () => {
    const { navigation } = setupNav();
    const observed: string[] = [];
    const order: string[] = [];
    const state = { deep: { value: 1 } };
    const controllers: Array<{ addHandler: (handler: () => void) => void }> = [];
    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      event.intercept({
        precommitHandler: (controller) => {
          const before = navigation.transition;
          if (before instanceof NavigationTransition) {
            observed.push(`before:${before.navigationType}:${before.to.url}`);
          }
          controller.redirect("/redirected", { history: "replace", state });
          controller.addHandler(() => {
            order.push("post-commit");
          });
          controllers.push(controller);
          const after = navigation.transition;
          if (after instanceof NavigationTransition) {
            observed.push(`after:${after.navigationType}:${after.to.url}`);
          }
        },
      });
    };
    navigation.oncurrententrychange = () => order.push("committed");
    const navigationResult = navigation.navigate("/original");
    const result = await navigationResult.committed;
    state.deep.value = 2;
    await navigationResult.finished;
    eq(observed, [
      "before:push:https://example.com/original",
      "after:replace:https://example.com/redirected",
    ]);
    expect(result.url).toBe("https://example.com/redirected");
    eq(result.getState(), { deep: { value: 1 } });
    eq([navigation.currentEntry === result, navigation.transition], [true, null]);
    eq(order, ["committed", "post-commit"]);
    expect(errorName(() => controllers[0].addHandler(() => {}))).toBe("InvalidStateError");

    const invalid = setupNav();
    const names: string[] = [];
    const list: NavigationPrecommitController[] = [];
    invalid.navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      event.intercept({
        precommitHandler: (controller) => {
          list.push(controller);
          names.push(errorName(() => controller.redirect("https://other.example/")));
          names.push(errorName(() => controller.redirect("https://example.com\u0000mozilla.org")));
          names.push(errorName(() => controller.redirect("/ok", { history: "sideways" as never })));
          controller.redirect("/ok");
        },
      });
    };
    await invalid.navigation.navigate("/start").finished;
    eq(names, ["SecurityError", "SyntaxError", "TypeError"]);
    expect(invalid.navigation.currentEntry?.url).toBe("https://example.com/ok");
    invalid.navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) {
        event.intercept({ precommitHandler: (controller) => list.push(controller) });
      }
    };
    await invalid.navigation.navigate("#hash").finished;
    expect(errorName(() => list[1].redirect("/later"))).toBe("InvalidStateError");
    await invalid.navigation.reload().finished;
    expect(errorName(() => list[2].redirect("/later"))).toBe("InvalidStateError");
    await invalid.navigation.navigate("/one").finished;
    await invalid.navigation.navigate("/two").finished;
    await invalid.navigation.back().finished;
    expect(errorName(() => list[5].redirect("/later"))).toBe("InvalidStateError");

    const guard = setupNav();
    const flags: boolean[] = [];
    guard.navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) flags.push(event.canIntercept);
    };
    // The second navigation aborts the first, whose result promises reject with an
    // AbortError; nothing awaits them here, so mark them handled.
    const aborted = guard.navigation.navigate("/next");
    void aborted.committed.catch(() => {});
    void aborted.finished.catch(() => {});
    guard.navigation.navigate("javascript:void(0)");
    eq(flags, [true, false]);
    const opaque = setupNav("about:blank");
    const opaqueFlags: boolean[] = [];
    opaque.navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) opaqueFlags.push(event.canIntercept);
    };
    opaque.navigation.navigate("about:blank#fragment");
    opaque.navigation.navigate("data:text/html,hi");
    eq(opaqueFlags, [false, false]);
  });
});
