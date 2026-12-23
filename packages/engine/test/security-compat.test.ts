// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Trusted Types branding, CSP directive enforcement, sink tables, SecurityPolicyViolationEvent
// defaults, and the report buffer. The module is self-contained, so it loads directly.

import { describe, expect, it } from "vitest";

import {
  MAX_REPORT_QUEUE_DEPTH,
  MAX_VIOLATION_SAMPLE_LENGTH,
  installSecurityCompat,
  type CspPolicyLike,
  type SecurityCompatEnv,
  type SecurityCompatHandle,
} from "../../page-script/src/security-compat.ts";

const XHTML_NAMESPACE = "http://www.w3.org/1999/xhtml";
const SVG_NAMESPACE = "http://www.w3.org/2000/svg";
const MATHML_NAMESPACE = "http://www.w3.org/1998/Math/MathML";
const XLINK_NAMESPACE = "http://www.w3.org/1999/xlink";
const FOREIGN_NAMESPACE = "https://example.com/namespace";

interface TestRealmOptions {
  readonly enforcing?: readonly CspPolicyLike[];
  readonly reportOnly?: readonly CspPolicyLike[];
}

interface TestRealm {
  readonly global: Record<PropertyKey, unknown>;
  readonly window: object;
  readonly document: object;
  readonly events: object[];
  readonly handle: SecurityCompatHandle;
}

function cspPolicy(text: string, tokens: readonly string[]): CspPolicyLike {
  return { directives: new Map([["trusted-types", [...tokens]]]), text };
}

function createRealm(options: TestRealmOptions = {}): TestRealm {
  const globalTarget: Record<PropertyKey, unknown> = {};
  const windowTarget: object = {};
  const documentTarget: object = {};
  const events: object[] = [];
  const env: SecurityCompatEnv = {
    global: globalTarget,
    window: windowTarget,
    document: documentTarget,
    dispatchTrustedEvent: (_target, event) => {
      events.push(event);
      return true;
    },
    getCspPolicies: () => ({
      enforcing: options.enforcing ?? [],
      reportOnly: options.reportOnly ?? [],
    }),
  };
  return {
    global: globalTarget,
    window: windowTarget,
    document: documentTarget,
    events,
    handle: installSecurityCompat(env),
  };
}

function readField(value: unknown, key: PropertyKey): unknown {
  if (typeof value !== "object" || value === null) {
    throw new Error(`Expected an object holding ${String(key)}`);
  }
  return Reflect.get(value, key);
}

function expectIllegalConstructor(Ctor: Function): void {
  expect(() => Reflect.construct(Ctor, [])).toThrow(TypeError);
  expect(() => Reflect.construct(Ctor, [])).toThrow("Illegal constructor");
}

// ReportBody carries its fields behind toJSON(), matching dom-shim's ReportBodyImpl.
function readJSON(value: unknown): unknown {
  const toJSON = readField(value, "toJSON");
  if (typeof toJSON !== "function") throw new Error("Expected a toJSON method");
  return Reflect.apply(toJSON, value, []);
}

describe("trusted types branding", () => {
  it("brands only values minted through a policy", () => {
    const { handle } = createRealm();
    const trustedTypes = handle.trustedTypes;

    expect(trustedTypes instanceof handle.TrustedTypePolicyFactory).toBe(true);
    expect(trustedTypes.isHTML(trustedTypes.emptyHTML)).toBe(true);
    expect(trustedTypes.emptyHTML.toString()).toBe("");
    expect(trustedTypes.isScript(trustedTypes.emptyScript)).toBe(true);
    expect(trustedTypes.emptyScript.toString()).toBe("");

    const policy = trustedTypes.createPolicy("branding", {
      createHTML: (input) => input,
      createScript: (input) => input,
      createScriptURL: (input) => input,
    });
    const html = policy.createHTML("<b>x</b>");
    const script = policy.createScript("x()");
    const scriptUrl = policy.createScriptURL("https://example.com/a.js");
    expect(trustedTypes.isHTML(html)).toBe(true);
    expect(trustedTypes.isScript(script)).toBe(true);
    expect(trustedTypes.isScriptURL(scriptUrl)).toBe(true);
    expect(html.toJSON()).toBe("<b>x</b>");

    const htmlSpoof: object = Object.create(html);
    expect(htmlSpoof instanceof handle.TrustedHTML).toBe(true);
    expect(trustedTypes.isHTML(htmlSpoof)).toBe(false);
    expect(() => handle.TrustedHTML.prototype.toString.call(htmlSpoof)).toThrow(
      "Illegal invocation",
    );

    const scriptSpoof: object = Object.create(script);
    expect(scriptSpoof instanceof handle.TrustedScript).toBe(true);
    expect(trustedTypes.isScript(scriptSpoof)).toBe(false);
    expect(() => handle.TrustedScript.prototype.toString.call(scriptSpoof)).toThrow(
      "Illegal invocation",
    );

    const urlSpoof: object = Object.create(scriptUrl);
    expect(urlSpoof instanceof handle.TrustedScriptURL).toBe(true);
    expect(trustedTypes.isScriptURL(urlSpoof)).toBe(false);
    expect(() => handle.TrustedScriptURL.prototype.toString.call(urlSpoof)).toThrow(
      "Illegal invocation",
    );

    const assigned: object = Object.assign({}, html, { toString: () => "fake" });
    expect(trustedTypes.isHTML(assigned)).toBe(false);
  });

  it("rejects illegal constructors and tags every interface", () => {
    const { handle } = createRealm();
    expectIllegalConstructor(handle.TrustedTypePolicyFactory);
    expectIllegalConstructor(handle.TrustedTypePolicy);
    expectIllegalConstructor(handle.TrustedHTML);
    expectIllegalConstructor(handle.TrustedScript);
    expectIllegalConstructor(handle.TrustedScriptURL);

    const trustedTypes = handle.trustedTypes;
    const policy = trustedTypes.createPolicy("tagged", {
      createScriptURL: (input) => input,
    });
    expect(readField(trustedTypes, Symbol.toStringTag)).toBe("TrustedTypePolicyFactory");
    expect(readField(policy, Symbol.toStringTag)).toBe("TrustedTypePolicy");
    expect(readField(trustedTypes.emptyHTML, Symbol.toStringTag)).toBe("TrustedHTML");
    expect(readField(trustedTypes.emptyScript, Symbol.toStringTag)).toBe("TrustedScript");
    expect(readField(policy.createScriptURL("x"), Symbol.toStringTag)).toBe("TrustedScriptURL");
  });

  it("passes arguments through and maps empty callback results", () => {
    const { handle } = createRealm();
    const policy = handle.trustedTypes.createPolicy("arguments", {
      createHTML: (input, ...args) => `${input}|${args.join(",")}`,
      createScript: () => null,
      createScriptURL: () => undefined,
    });
    expect(policy.createHTML("a", 1, 2).toString()).toBe("a|1,2");
    expect(policy.createScript("x").toString()).toBe("");
    expect(policy.createScriptURL("x").toString()).toBe("");

    const htmlOnly = handle.trustedTypes.createPolicy("htmlOnly", {
      createHTML: (input) => input,
    });
    expect(() => htmlOnly.createScript("x")).toThrow(TypeError);
  });

  it("accepts any argument in isHTML/isScript/isScriptURL", () => {
    const { handle } = createRealm();
    const trustedTypes = handle.trustedTypes;
    for (const value of [null, undefined, 123, 0.5, "test", {}]) {
      expect(trustedTypes.isHTML(value)).toBe(false);
      expect(trustedTypes.isScript(value)).toBe(false);
      expect(trustedTypes.isScriptURL(value)).toBe(false);
    }
  });

  it("keeps emptyHTML read-only", () => {
    const { handle } = createRealm();
    expect(Reflect.set(handle.trustedTypes, "emptyHTML", "fake")).toBe(false);
    expect(handle.trustedTypes.isHTML(handle.trustedTypes.emptyHTML)).toBe(true);
    expect(handle.trustedTypes.emptyHTML.toString()).toBe("");
  });
});

describe("trusted types policy names", () => {
  it("allows duplicates and arbitrary names without CSP", () => {
    const { handle } = createRealm();
    const trustedTypes = handle.trustedTypes;
    const first = trustedTypes.createPolicy("duplicate", {});
    const second = trustedTypes.createPolicy("duplicate", {});
    expect(first).not.toBe(second);
    expect(first instanceof handle.TrustedTypePolicy).toBe(true);
    expect(second instanceof handle.TrustedTypePolicy).toBe(true);
    expect(trustedTypes.createPolicy("", {}).name).toBe("");
    expect(trustedTypes.createPolicy("pølicy", {}).name).toBe("pølicy");
    expect(trustedTypes.createPolicy("𝒑olicy", {}).name).toBe("𝒑olicy");
  });

  it("never allows a second default policy", () => {
    const { handle } = createRealm();
    const trustedTypes = handle.trustedTypes;
    expect(trustedTypes.defaultPolicy).toBeNull();
    expect(trustedTypes.createPolicy("default", {}).name).toBe("default");
    expect(trustedTypes.defaultPolicy?.name).toBe("default");
    expect(() => trustedTypes.createPolicy("default", {})).toThrow(TypeError);
  });

  it("enforces an enforcing trusted-types directive", () => {
    const realm = createRealm({ enforcing: [cspPolicy("trusted-types A B", ["A", "B"])] });
    const trustedTypes = realm.handle.trustedTypes;
    expect(trustedTypes.createPolicy("A", {}).name).toBe("A");
    expect(() => trustedTypes.createPolicy("C", {})).toThrow(TypeError);
    expect(realm.events.length).toBe(1);
    expect(readField(realm.events[0], "effectiveDirective")).toBe("trusted-types");
    expect(readField(realm.events[0], "violatedDirective")).toBe("trusted-types");
    expect(readField(realm.events[0], "originalPolicy")).toBe("trusted-types A B");
    expect(readField(realm.events[0], "sample")).toBe("C");
    expect(readField(realm.events[0], "disposition")).toBe("enforce");
    expect(realm.queued.length).toBe(1);
    expect(readField(realm.queued[0], "type")).toBe("csp-violation");
    expect(() => trustedTypes.createPolicy("A", {})).toThrow(TypeError);
    expect(realm.events.length).toBe(2);
  });

  it("honours allow-duplicates but still rejects a second default", () => {
    const realm = createRealm({
      enforcing: [
        cspPolicy("trusted-types 'allow-duplicates' A default", [
          "'allow-duplicates'",
          "A",
          "default",
        ]),
      ],
    });
    const trustedTypes = realm.handle.trustedTypes;
    expect(trustedTypes.createPolicy("A", {}).name).toBe("A");
    expect(trustedTypes.createPolicy("A", {}).name).toBe("A");
    expect(trustedTypes.createPolicy("default", {}).name).toBe("default");
    expect(() => trustedTypes.createPolicy("default", {})).toThrow(TypeError);
    expect(realm.events.length).toBe(0);
  });

  it("reports without throwing under a report-only directive", () => {
    const realm = createRealm({ reportOnly: [cspPolicy("trusted-types A", ["A"])] });
    expect(realm.handle.trustedTypes.createPolicy("C", {}).name).toBe("C");
    expect(realm.events.length).toBe(1);
    expect(readField(realm.events[0], "disposition")).toBe("report");
    expect(realm.queued.length).toBe(1);
  });

  it("clips long violation samples", () => {
    const realm = createRealm({ enforcing: [cspPolicy("trusted-types A", ["A"])] });
    const longName = "x".repeat(MAX_VIOLATION_SAMPLE_LENGTH + 8);
    expect(() => realm.handle.trustedTypes.createPolicy(longName, {})).toThrow(TypeError);
    expect(readField(realm.events[0], "sample")).toBe(
      longName.slice(0, MAX_VIOLATION_SAMPLE_LENGTH),
    );
  });
});

describe("trusted type sink tables", () => {
  it("reports attribute sinks", () => {
    const trustedTypes = createRealm().handle.trustedTypes;
    expect(trustedTypes.getAttributeType("iframe", "srcdoc")).toBe("TrustedHTML");
    expect(trustedTypes.getAttributeType("IFRAME", "SRCDOC")).toBe("TrustedHTML");
    expect(trustedTypes.getAttributeType("iframe", "srcdoc", XHTML_NAMESPACE, "")).toBe(
      "TrustedHTML",
    );
    expect(trustedTypes.getAttributeType("iframe", "srcdoc", null, "")).toBe("TrustedHTML");
    expect(trustedTypes.getAttributeType("iframe", "srcdoc", XHTML_NAMESPACE, null)).toBe(
      "TrustedHTML",
    );
    expect(trustedTypes.getAttributeType("script", "src")).toBe("TrustedScriptURL");
    expect(trustedTypes.getAttributeType("script", "SRC")).toBe("TrustedScriptURL");
    expect(trustedTypes.getAttributeType("img", "onerror")).toBe("TrustedScript");
    expect(trustedTypes.getAttributeType("unknown", "onerror")).toBe("TrustedScript");
    expect(trustedTypes.getAttributeType("g", "ondblclick", SVG_NAMESPACE)).toBe("TrustedScript");
    expect(trustedTypes.getAttributeType("mrow", "onmousedown", MATHML_NAMESPACE)).toBe(
      "TrustedScript",
    );
    expect(trustedTypes.getAttributeType("div", "data-onclick")).toBeNull();
    expect(trustedTypes.getAttributeType("div", "ondoesnotexist")).toBeNull();
    expect(trustedTypes.getAttributeType("div", "onclick", FOREIGN_NAMESPACE)).toBeNull();
    expect(trustedTypes.getAttributeType("div", "onclick", "", FOREIGN_NAMESPACE)).toBeNull();
    expect(trustedTypes.getAttributeType("script", "href")).toBeNull();
    expect(trustedTypes.getAttributeType("script", "href", SVG_NAMESPACE)).toBe("TrustedScriptURL");
    expect(trustedTypes.getAttributeType("script", "href", SVG_NAMESPACE, XLINK_NAMESPACE)).toBe(
      "TrustedScriptURL",
    );
    expect(
      trustedTypes.getAttributeType("script", "xlink:href", SVG_NAMESPACE, XLINK_NAMESPACE),
    ).toBeNull();
    expect(
      trustedTypes.getAttributeType("script", "href", SVG_NAMESPACE, FOREIGN_NAMESPACE),
    ).toBeNull();
    expect(trustedTypes.getAttributeType("script", "src", SVG_NAMESPACE)).toBeNull();
    expect(trustedTypes.getAttributeType("a", "href", "", FOREIGN_NAMESPACE)).toBeNull();
  });

  it("reports property sinks", () => {
    const trustedTypes = createRealm().handle.trustedTypes;
    expect(trustedTypes.getPropertyType("div", "innerHTML")).toBe("TrustedHTML");
    expect(trustedTypes.getPropertyType("foo", "outerHTML", FOREIGN_NAMESPACE)).toBe("TrustedHTML");
    expect(trustedTypes.getPropertyType("script", "text")).toBe("TrustedScript");
    expect(trustedTypes.getPropertyType("script", "innerText")).toBe("TrustedScript");
    expect(trustedTypes.getPropertyType("script", "textContent")).toBe("TrustedScript");
    expect(trustedTypes.getPropertyType("script", "src")).toBe("TrustedScriptURL");
    expect(trustedTypes.getPropertyType("SCRIPT", "src")).toBe("TrustedScriptURL");
    expect(trustedTypes.getPropertyType("script", "sRc")).toBeNull();
    expect(trustedTypes.getPropertyType("div", "innerhtml")).toBeNull();
    expect(trustedTypes.getPropertyType("iframe", "srcDoc")).toBeNull();
    expect(trustedTypes.getPropertyType("iframe", "srcdoc")).toBe("TrustedHTML");
    expect(trustedTypes.getPropertyType("iframe", "srcdoc", XHTML_NAMESPACE)).toBe("TrustedHTML");
    expect(trustedTypes.getPropertyType("iframe", "srcdoc", null)).toBe("TrustedHTML");
    expect(trustedTypes.getPropertyType("iframe", "srcdoc", SVG_NAMESPACE)).toBeNull();
    expect(
      trustedTypes.getPropertyType("iframe", "srcdoc", XHTML_NAMESPACE.toUpperCase()),
    ).toBeNull();
    expect(trustedTypes.getPropertyType("img", "onerror")).toBeNull();
  });

  it("folds ASCII only for tag and attribute names", () => {
    const trustedTypes = createRealm().handle.trustedTypes;
    expect(trustedTypes.getPropertyType("Script", "src")).toBe("TrustedScriptURL");
    expect(trustedTypes.getPropertyType("ſcript", "src")).toBeNull();
    expect(trustedTypes.getAttributeType("Script", "src")).toBe("TrustedScriptURL");
    expect(trustedTypes.getAttributeType("ſcript", "src")).toBeNull();
    expect(trustedTypes.getAttributeType("script", "Src")).toBe("TrustedScriptURL");
    expect(trustedTypes.getAttributeType("script", "ſrc")).toBeNull();
  });
});

describe("SecurityPolicyViolationEvent", () => {
  it("requires a type argument", () => {
    const { handle } = createRealm();
    expect(() => new handle.SecurityPolicyViolationEvent()).toThrow(TypeError);
  });

  it("defaults every init member", () => {
    const { handle } = createRealm();
    const event = new handle.SecurityPolicyViolationEvent("securitypolicyviolation");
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
    const { handle } = createRealm();
    const effectiveOnly = new handle.SecurityPolicyViolationEvent("securitypolicyviolation", {
      effectiveDirective: "script-src",
    });
    expect(effectiveOnly.violatedDirective).toBe("");
    expect(effectiveOnly.effectiveDirective).toBe("script-src");
    const violatedOnly = new handle.SecurityPolicyViolationEvent("securitypolicyviolation", {
      violatedDirective: "script-src",
    });
    expect(violatedOnly.effectiveDirective).toBe("");
    expect(violatedOnly.violatedDirective).toBe("script-src");
  });

  it("validates disposition and coerces unsigned integers", () => {
    const { handle } = createRealm();
    const Ctor = handle.SecurityPolicyViolationEvent;
    expect(() => new Ctor("securitypolicyviolation", { disposition: "invalid" })).toThrow(
      TypeError,
    );
    expect(new Ctor("securitypolicyviolation", { statusCode: 65537 }).statusCode).toBe(1);
    expect(new Ctor("securitypolicyviolation", { lineNumber: 4294967301 }).lineNumber).toBe(5);
    expect(new Ctor("securitypolicyviolation", { columnNumber: -1 }).columnNumber).toBe(4294967295);
  });

  it("brands its getters", () => {
    const { handle } = createRealm();
    const descriptor = Object.getOwnPropertyDescriptor(
      handle.SecurityPolicyViolationEvent.prototype,
      "documentURI",
    );
    const getter = descriptor?.get;
    if (getter === undefined) throw new Error("documentURI getter is missing");
    expect(() => Reflect.apply(getter, {}, [])).toThrow("Illegal invocation");
  });
});

describe("reporting seam", () => {
  it("retains supplied Report and ReportBody on handle without exposing them globally", () => {
    class TestReportBody {
      toJSON(): Record<string, unknown> {
        return {};
      }
    }
    class TestReport {
      get type(): string {
        return "";
      }
    }
    const globalTarget: Record<PropertyKey, unknown> = {};
    const windowTarget: object = {};
    const handle = installSecurityCompat({
      global: globalTarget,
      window: windowTarget,
      Report: TestReport,
      ReportBody: TestReportBody,
    });
    expect("Report" in globalTarget).toBe(false);
    expect("ReportBody" in globalTarget).toBe(false);
    expect("Report" in windowTarget).toBe(false);
    expect("ReportBody" in windowTarget).toBe(false);
    expect(handle.Report).toBe(TestReport);
    expect(handle.ReportBody).toBe(TestReportBody);
  });

  it("dispatches a violation and queues a csp-violation report", () => {
    const realm = createRealm();
    const sample = "s".repeat(MAX_VIOLATION_SAMPLE_LENGTH + 10);
    const event = realm.handle.emitCspViolation(
      {
        effectiveDirective: "script-src",
        blockedURI: "https://example.com/x.js",
        sample,
      },
      realm.document,
    );
    expect(realm.events.length).toBe(1);
    expect(realm.events[0]).toBe(event);
    expect(readField(event, "effectiveDirective")).toBe("script-src");
    expect(readField(event, "violatedDirective")).toBe("script-src");
    expect(readField(event, "blockedURI")).toBe("https://example.com/x.js");
    expect(readField(event, "sample")).toBe(sample.slice(0, MAX_VIOLATION_SAMPLE_LENGTH));
    expect(readField(event, "statusCode")).toBe(200);
    expect(readField(event, "bubbles")).toBe(true);
    const queued = realm.handle.takeQueuedReports();
    expect(queued.length).toBe(1);
    expect(readField(queued[0], "type")).toBe("csp-violation");
    expect(readField(queued[0], "url")).toBe("");
    const body = readJSON(readField(queued[0], "body"));
    expect(readField(body, "documentURL")).toBe("");
    expect(readField(body, "blockedURL")).toBe("https://example.com/x.js");
    expect(readField(body, "effectiveDirective")).toBe("script-src");
    expect(readField(body, "disposition")).toBe("enforce");
    expect(readField(body, "lineNumber")).toBeNull();
    expect(readField(body, "sample")).toBe(sample.slice(0, MAX_VIOLATION_SAMPLE_LENGTH));
  });

  it("buffers emitted reports", () => {
    const realm = createRealm();
    realm.handle.emitCspViolation({ effectiveDirective: "script-src" });
    expect(realm.handle.takeQueuedReports().length).toBe(1);
    for (let index = 0; index < MAX_REPORT_QUEUE_DEPTH + 5; index += 1) {
      realm.handle.emitCspViolation({ effectiveDirective: "script-src" });
    }
    const buffered = realm.handle.takeQueuedReports();
    expect(buffered.length).toBe(MAX_REPORT_QUEUE_DEPTH);
    expect(readField(buffered[0], "type")).toBe("csp-violation");
  });

  it("resets policy and report state", () => {
    const realm = createRealm({
      enforcing: [cspPolicy("trusted-types A default", ["A", "default"])],
    });
    const trustedTypes = realm.handle.trustedTypes;
    expect(trustedTypes.createPolicy("A", {}).name).toBe("A");
    expect(() => trustedTypes.createPolicy("A", {})).toThrow(TypeError);
    expect(trustedTypes.createPolicy("default", {}).name).toBe("default");
    realm.handle.emitCspViolation({ effectiveDirective: "script-src" });
    realm.handle.reset();
    expect(trustedTypes.defaultPolicy).toBeNull();
    expect(realm.handle.takeQueuedReports().length).toBe(0);
    expect(trustedTypes.createPolicy("A", {}).name).toBe("A");
    expect(trustedTypes.createPolicy("default", {}).name).toBe("default");
  });

  it("hides window.trustedTypes when exposeTrustedTypes is false while exposing SecurityPolicyViolationEvent", () => {
    const globalObj: Record<PropertyKey, unknown> = {};
    installSecurityCompat({
      global: globalObj,
      Event,
      exposeTrustedTypes: false,
    });
    expect("trustedTypes" in globalObj).toBe(false);
    expect("TrustedTypePolicyFactory" in globalObj).toBe(false);
    expect(typeof globalObj.SecurityPolicyViolationEvent).toBe("function");
  });

  it("fails closed once the tracked policy name cap is reached", () => {
    const realm = createRealm();
    const trustedTypes = realm.handle.trustedTypes;
    for (let i = 0; i < 4096; i++) {
      trustedTypes.createPolicy(`p-${i}`, {});
    }
    expect(() => trustedTypes.createPolicy("p-4096", {})).toThrow(TypeError);
  });
});
