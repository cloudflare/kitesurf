// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// SecurityPolicyViolationEvent is the only security surface installSecurityCompat publishes.

import { describe, expect, it } from "vitest";

import { installSecurityCompat } from "../../page-script/src/security-compat.ts";

function createRealm() {
  const globalTarget: Record<PropertyKey, unknown> = {};
  const windowTarget: object = {};
  const Ctor = installSecurityCompat({ global: globalTarget, window: windowTarget });
  return { globalTarget, windowTarget, Ctor };
}

describe("SecurityPolicyViolationEvent", () => {
  it("requires a type argument and defaults every init member", () => {
    const { Ctor } = createRealm();
    expect(() => new Ctor()).toThrow(TypeError);
    const event = new Ctor("securitypolicyviolation");
    expect(event.documentURI).toBe("");
    expect(event.referrer).toBe("");
    expect(event.blockedURI).toBe("");
    expect(event.effectiveDirective).toBe("");
    expect(event.violatedDirective).toBe("");
    expect(event.originalPolicy).toBe("");
    expect(event.sourceFile).toBe("");
    expect(event.sample).toBe("");
    expect(event.disposition).toBe("enforce");
    expect(event.statusCode).toBe(0);
    expect(event.lineNumber).toBe(0);
    expect(event.columnNumber).toBe(0);
  });

  it("keeps violatedDirective and effectiveDirective independent", () => {
    const { Ctor } = createRealm();
    const effectiveOnly = new Ctor("securitypolicyviolation", {
      effectiveDirective: "script-src",
    });
    expect(effectiveOnly.violatedDirective).toBe("");
    expect(effectiveOnly.effectiveDirective).toBe("script-src");
    const violatedOnly = new Ctor("securitypolicyviolation", {
      violatedDirective: "script-src",
    });
    expect(violatedOnly.effectiveDirective).toBe("");
    expect(violatedOnly.violatedDirective).toBe("script-src");
  });

  it("validates disposition and coerces unsigned integers", () => {
    const { Ctor } = createRealm();
    expect(() => new Ctor("securitypolicyviolation", { disposition: "invalid" })).toThrow(
      TypeError,
    );
    expect(new Ctor("securitypolicyviolation", { statusCode: 65537 }).statusCode).toBe(1);
    expect(new Ctor("securitypolicyviolation", { lineNumber: 4294967301 }).lineNumber).toBe(5);
    expect(new Ctor("securitypolicyviolation", { columnNumber: -1 }).columnNumber).toBe(4294967295);
  });

  it("brands its getters", () => {
    const { Ctor } = createRealm();
    const descriptor = Object.getOwnPropertyDescriptor(Ctor.prototype, "documentURI");
    const getter = descriptor?.get;
    if (getter === undefined) throw new Error("documentURI getter is missing");
    expect(() => Reflect.apply(getter, {}, [])).toThrow("Illegal invocation");
  });

  it("publishes only the event constructor on global and window", () => {
    const { globalTarget, windowTarget, Ctor } = createRealm();
    expect(Object.getOwnPropertyNames(globalTarget)).toEqual(["SecurityPolicyViolationEvent"]);
    expect(globalTarget.SecurityPolicyViolationEvent).toBe(Ctor);
    expect(Object.getOwnPropertyDescriptor(windowTarget, "SecurityPolicyViolationEvent")).toEqual({
      value: Ctor,
      writable: true,
      enumerable: false,
      configurable: true,
    });
    expect(Ctor.name).toBe("SecurityPolicyViolationEvent");
    expect(Ctor.length).toBe(1);
    const event = new Ctor("securitypolicyviolation");
    expect(Reflect.get(event, Symbol.toStringTag)).toBe("SecurityPolicyViolationEvent");
  });

  it("extends the realm's Event constructor and honours init flags", () => {
    class RealmEvent {
      readonly type: string;
      readonly bubbles: boolean;
      constructor(type: string, init?: { bubbles?: boolean; cancelable?: boolean }) {
        this.type = type;
        this.bubbles = Boolean(init?.bubbles);
      }
    }
    const globalTarget: Record<PropertyKey, unknown> = {};
    const Ctor = installSecurityCompat({ global: globalTarget, Event: RealmEvent });
    const event = new Ctor("securitypolicyviolation", { bubbles: true });
    expect(event).toBeInstanceOf(RealmEvent);
    expect(event).toBeInstanceOf(Ctor);
  });
});
