// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Window compatibility gaps: screen geometry, non-throwing prompts, reportError, find/print/stop
// and URL statics.

import { defineMethod, toDomString } from "@kitesurf/dom-shim/idl-install";

type ErrorInit = {
  bubbles?: boolean;
  cancelable?: boolean;
  message?: string;
  filename?: string;
  lineno?: number;
  colno?: number;
  error?: unknown;
};

export interface WindowCompatEnv {
  readonly global: Record<PropertyKey, unknown>;
  readonly window: object;
  readonly Event: new (type: string, init?: { bubbles?: boolean; cancelable?: boolean }) => object;
  readonly ErrorEvent?: new (type: string, init?: ErrorInit) => object;
  readonly URL: { new (url: string, base?: string): { href: string }; readonly prototype: object };
  readonly getDocumentUrl: () => string;
  readonly getInnerDims: () => { width: number; height: number };
  readonly dispatchTrustedEvent: (target: object, event: object) => boolean;
}

const MAX_REPORT_ERROR_DEPTH = 16;
const MAX_STACK_CHARACTERS = 8192;
const MAX_STACK_LINES = 32;
const STACK_FRAME = /([a-zA-Z][a-zA-Z0-9+.-]*:\S*?):(\d+):(\d+)\)?$/;
const NativeError = Error;
const installedStops = new WeakSet<Function>();
let reportErrorDepth = 0;
let isPrinting = false;

function clampNonNegative(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) ? Math.max(0, Math.trunc(value)) : 0;
}

function innerDims(env: WindowCompatEnv): { width: number; height: number } {
  const dims = env.getInnerDims();
  return { width: clampNonNegative(dims.width), height: clampNonNegative(dims.height) };
}

function defineReplaceable(target: object, name: string, getter: () => number): void {
  const shadow = function (this: object, value: unknown): void {
    Object.defineProperty(this, name, {
      value,
      writable: true,
      enumerable: true,
      configurable: true,
    });
  };
  Object.defineProperty(target, name, {
    get: getter,
    set: shadow,
    enumerable: true,
    configurable: true,
  });
}

function installGeometry(target: object, env: WindowCompatEnv): void {
  for (const name of ["screenX", "screenLeft", "screenY", "screenTop"]) {
    defineReplaceable(target, name, () => 0);
  }
  defineReplaceable(target, "outerWidth", () => innerDims(env).width);
  defineReplaceable(target, "outerHeight", () => innerDims(env).height);
}

function ensureWindowReceiver(receiver: unknown, env: WindowCompatEnv): void {
  if (
    receiver !== undefined &&
    receiver !== null &&
    receiver !== env.global &&
    receiver !== env.window
  ) {
    throw new TypeError("Illegal invocation");
  }
}

function createSimpleMethod(env: WindowCompatEnv, coerceArgs: number, result: boolean | null) {
  return function (this: unknown, ...args: unknown[]): boolean | null {
    ensureWindowReceiver(this, env);
    for (let index = 0; index < coerceArgs && index < args.length; index++) {
      if (args[index] !== undefined) toDomString(args[index]);
    }
    return result;
  };
}

function dispatchEventToWindow(env: WindowCompatEnv, event: object): void {
  env.dispatchTrustedEvent(env.window, event);
}

function ownStringData(value: object, key: string): string | undefined {
  const descriptor = Object.getOwnPropertyDescriptor(value, key);
  return descriptor !== undefined && "value" in descriptor && typeof descriptor.value === "string"
    ? descriptor.value
    : undefined;
}

function reportErrorMessage(error: unknown): string {
  if (error === null || (typeof error !== "object" && typeof error !== "function")) {
    const text =
      typeof error === "symbol" ? Symbol.prototype.toString.call(error) : toDomString(error);
    return `Uncaught ${text}`;
  }
  if (!(error instanceof NativeError)) return "Uncaught Object";
  const name = ownStringData(error, "name");
  const message = ownStringData(error, "message");
  if (name === undefined && message === undefined)
    return `Uncaught ${Object.prototype.toString.call(error)}`;
  return message === undefined
    ? `Uncaught ${name ?? "Error"}`
    : `Uncaught ${name ?? "Error"}: ${message}`;
}

function locationFromStack(
  stack: string,
): { filename: string; lineno: number; colno: number } | null {
  const lines = stack.slice(0, MAX_STACK_CHARACTERS).split("\n");
  for (let index = 0; index < Math.min(lines.length, MAX_STACK_LINES); index += 1) {
    const match = STACK_FRAME.exec(lines[index] ?? "");
    if (match === null) continue;
    const lineno = Number(match[2]);
    const colno = Number(match[3]);
    if (lineno > 0 && colno > 0) return { filename: match[1] ?? "", lineno, colno };
  }
  return null;
}

function reportErrorDetails(
  env: WindowCompatEnv,
  error: unknown,
): { message: string; filename: string; lineno: number; colno: number } {
  const stack = error instanceof NativeError ? ownStringData(error, "stack") : undefined;
  let location = stack === undefined ? null : locationFromStack(stack);
  if (location === null) {
    const filename = env.getDocumentUrl();
    location =
      filename === "" ? { filename: "", lineno: 0, colno: 0 } : { filename, lineno: 1, colno: 1 };
  }
  return { message: reportErrorMessage(error), ...location };
}

function createErrorEvent(
  env: WindowCompatEnv,
  details: ReturnType<typeof reportErrorDetails>,
  error: unknown,
): object {
  if (env.ErrorEvent !== undefined) {
    return new env.ErrorEvent("error", { bubbles: false, cancelable: true, ...details, error });
  }
  const event = new env.Event("error", { bubbles: false, cancelable: true });
  Object.defineProperties(event, {
    message: { value: details.message, enumerable: true, configurable: true },
    filename: { value: details.filename, enumerable: true, configurable: true },
    lineno: { value: details.lineno, enumerable: true, configurable: true },
    colno: { value: details.colno, enumerable: true, configurable: true },
    error: { value: error, enumerable: true, configurable: true },
  });
  return event;
}

function createReportError(env: WindowCompatEnv): (this: unknown, error?: unknown) => void {
  return function reportError(this: unknown, error?: unknown): void {
    ensureWindowReceiver(this, env);
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'reportError' on 'Window': 1 argument required, but only 0 present.",
      );
    }
    if (reportErrorDepth >= MAX_REPORT_ERROR_DEPTH) return;
    reportErrorDepth += 1;
    try {
      dispatchEventToWindow(env, createErrorEvent(env, reportErrorDetails(env, error), error));
    } finally {
      reportErrorDepth = Math.max(0, reportErrorDepth - 1);
    }
  };
}

function createPrintEvent(env: WindowCompatEnv, type: string): object {
  return new env.Event(type, { bubbles: false, cancelable: false });
}

function createPrint(env: WindowCompatEnv): (this: unknown) => void {
  return function print(this: unknown): void {
    ensureWindowReceiver(this, env);
    if (isPrinting) return;
    isPrinting = true;
    try {
      dispatchEventToWindow(env, createPrintEvent(env, "beforeprint"));
    } finally {
      try {
        dispatchEventToWindow(env, createPrintEvent(env, "afterprint"));
      } finally {
        isPrinting = false;
      }
    }
  };
}

function createStop(env: WindowCompatEnv, target: object): (this: unknown) => void {
  const previous: unknown = Reflect.get(target, "stop");
  const prior = typeof previous === "function" && !installedStops.has(previous) ? previous : null;
  const stop = function stop(this: unknown): void {
    ensureWindowReceiver(this, env);
    if (prior !== null) Reflect.apply(prior, target, []);
  };
  installedStops.add(stop);
  return stop;
}

function installUrlStatics(env: WindowCompatEnv): void {
  const UrlCtor = env.URL;
  for (const name of ["parse", "canParse"] as const) {
    defineMethod(
      UrlCtor,
      name,
      function (this: unknown, url?: unknown, base?: unknown): { href: string } | boolean | null {
        if (arguments.length < 1) {
          throw new TypeError(
            `Failed to execute '${name}' on 'URL': 1 argument required, but only 0 present.`,
          );
        }
        const target = toDomString(url);
        const baseText =
          arguments.length >= 2 && base !== undefined ? toDomString(base) : undefined;
        let parsed: { href: string } | null = null;
        try {
          parsed = baseText === undefined ? new UrlCtor(target) : new UrlCtor(target, baseText);
        } catch {
          parsed = null;
        }
        return name === "parse" ? parsed : parsed !== null;
      },
      1,
    );
  }
}

export function installWindowCompat(env: WindowCompatEnv): void {
  const global = env.global;
  const targets = env.window === global ? [global] : [env.window, global];
  const confirm = createSimpleMethod(env, 1, false);
  const prompt = createSimpleMethod(env, 2, null);
  const find = createSimpleMethod(env, 0, false);
  const reportError = createReportError(env);
  const print = createPrint(env);
  for (const target of targets) {
    installGeometry(target, env);
    for (const [name, method, length] of [
      ["confirm", confirm, 0],
      ["prompt", prompt, 0],
      ["reportError", reportError, 1],
      ["find", find, 0],
      ["print", print, 0],
      ["stop", createStop(env, target), 0],
    ] as const) {
      defineMethod(target, name, method, length);
    }
  }
  installUrlStatics(env);
}
