// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

export interface SecurityPolicyViolationEventCtor {
  new (
    type?: string,
    eventInitDict?: Readonly<Record<string, unknown>> | null,
  ): SecurityPolicyViolationEventLike;
  readonly prototype: object;
}

export interface SecurityCompatEnv {
  readonly global: Record<PropertyKey, unknown>;
  readonly window?: object | null;
  readonly Event?: new (
    type: string,
    init?: { bubbles?: boolean; cancelable?: boolean; composed?: boolean },
  ) => object;
}

function constructError(detail: string): TypeError {
  return new TypeError(`Failed to construct 'SecurityPolicyViolationEvent': ${detail}`);
}

function readString(init: object, key: string): string {
  const raw: unknown = Reflect.get(init, key);
  return raw === undefined ? "" : String(raw);
}

function readDisposition(init: object): "enforce" | "report" {
  const raw: unknown = Reflect.get(init, "disposition");
  if (raw === undefined) return "enforce";
  const value = String(raw);
  if (value === "enforce" || value === "report") return value;
  throw constructError(
    `The provided value '${value}' is not a valid enum value of type ` +
      "SecurityPolicyViolationEventDisposition.",
  );
}

function buildState(init: object, disposition: "enforce" | "report") {
  return {
    documentURI: readString(init, "documentURI"),
    referrer: readString(init, "referrer"),
    blockedURI: readString(init, "blockedURI"),
    effectiveDirective: readString(init, "effectiveDirective"),
    violatedDirective: readString(init, "violatedDirective"),
    originalPolicy: readString(init, "originalPolicy"),
    sourceFile: readString(init, "sourceFile"),
    sample: readString(init, "sample"),
    disposition,
    statusCode: Number(Reflect.get(init, "statusCode")) & 0xffff,
    lineNumber: Number(Reflect.get(init, "lineNumber")) >>> 0,
    columnNumber: Number(Reflect.get(init, "columnNumber")) >>> 0,
  };
}

export type SecurityPolicyViolationEventLike = Readonly<ReturnType<typeof buildState>>;

const EVENT_ATTRIBUTES = [
  "documentURI",
  "referrer",
  "blockedURI",
  "effectiveDirective",
  "violatedDirective",
  "originalPolicy",
  "sourceFile",
  "sample",
  "disposition",
  "statusCode",
  "lineNumber",
  "columnNumber",
] as const;

export function installSecurityCompat(env: SecurityCompatEnv): SecurityPolicyViolationEventCtor {
  const states = new WeakMap<object, SecurityPolicyViolationEventLike>();

  function stateOf(event: object): SecurityPolicyViolationEventLike {
    const found = states.get(event);
    if (found === undefined) throw new TypeError("Illegal invocation");
    return found;
  }

  const BaseEvent: NonNullable<SecurityCompatEnv["Event"]> = env.Event ?? Event;

  class SecurityPolicyViolationEvent extends BaseEvent {
    declare readonly documentURI: string;
    declare readonly referrer: string;
    declare readonly blockedURI: string;
    declare readonly effectiveDirective: string;
    declare readonly violatedDirective: string;
    declare readonly originalPolicy: string;
    declare readonly sourceFile: string;
    declare readonly sample: string;
    declare readonly disposition: "enforce" | "report";
    declare readonly statusCode: number;
    declare readonly lineNumber: number;
    declare readonly columnNumber: number;

    constructor(type?: string, eventInitDict: Readonly<Record<string, unknown>> | null = {}) {
      if (arguments.length < 1) throw constructError("1 argument required, but only 0 present.");
      const init = eventInitDict ?? {};
      if (typeof init !== "object" && typeof init !== "function") {
        throw constructError(
          "The provided value is not of type 'SecurityPolicyViolationEventInit'.",
        );
      }
      const disposition = readDisposition(init);
      super(String(type), {
        bubbles: Boolean(Reflect.get(init, "bubbles")),
        cancelable: Boolean(Reflect.get(init, "cancelable")),
        composed: Boolean(Reflect.get(init, "composed")),
      });
      states.set(this, buildState(init, disposition));
    }
  }

  for (const key of EVENT_ATTRIBUTES) {
    // Method shorthand keeps the accessor functions non-constructable, as class getters are.
    const getter = {
      get(this: object): unknown {
        return Reflect.get(stateOf(this), key);
      },
    }.get;
    Object.defineProperty(getter, "name", { value: `get ${key}`, configurable: true });
    Object.defineProperty(SecurityPolicyViolationEvent.prototype, key, {
      get: getter,
      configurable: true,
    });
  }
  Object.defineProperty(SecurityPolicyViolationEvent.prototype, Symbol.toStringTag, {
    value: "SecurityPolicyViolationEvent",
    configurable: true,
  });
  const descriptor: PropertyDescriptor = {
    value: SecurityPolicyViolationEvent,
    writable: true,
    enumerable: false,
    configurable: true,
  };
  for (const target of new Set([env.global, env.window])) {
    if (target != null) Object.defineProperty(target, "SecurityPolicyViolationEvent", descriptor);
  }
  return SecurityPolicyViolationEvent;
}
