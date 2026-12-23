// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Worker-realm parity for the APIs the worker scope installs over workerd: URL.parse/canParse,
// reportError and navigator.locks. The modules load through vi.importActual so installScope runs
// against this isolate's globalThis.

import { beforeAll, describe, expect, it, vi } from "vitest";

interface WorkerNavigatorInfoLike {
  userAgent: string;
  language: string;
  languages: string[];
  platform: string;
}

interface WorkerStartParamsLike {
  url: string;
  baseUrl: string;
  origin: string;
  name: string;
  navigator: WorkerNavigatorInfoLike;
  connectionId: string;
  frameId: string;
  cookieKey: string;
  timeOrigin: number;
  importBase: string;
  imports: Array<{ url: string; muted: boolean }>;
}

interface WorkerScopeModule {
  installScope(params: WorkerStartParamsLike, send: (message: unknown) => void): void;
}

interface UrlStaticModule {
  installUrlStatics(ctor: new (url: string, base?: string) => object): void;
}

interface UrlLike {
  readonly href: string;
}

interface LockLike {
  readonly name: string;
  readonly mode: string;
}

interface LockInfoLike {
  readonly name: string;
  readonly mode: string;
  readonly clientId: string;
}

interface LockManagerLike {
  request(name: string, callback: (lock: LockLike | null) => unknown): Promise<unknown>;
  query(): Promise<{ held: LockInfoLike[]; pending: LockInfoLike[] }>;
}

const sent = vi.fn();

let scopeModule: WorkerScopeModule;
let urlStatics: UrlStaticModule;

function member(name: string): unknown {
  return Reflect.get(globalThis, name);
}

function globalCall(name: string, args: unknown[]): unknown {
  const operation: unknown = Reflect.get(globalThis, name);
  if (typeof operation !== "function") throw new Error(`${name} is not a function`);
  return Reflect.apply(operation, globalThis, args);
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, ms);
  });
}

function lockManager(): LockManagerLike {
  const navigator = member("navigator") as object;
  const manager: unknown = Reflect.get(navigator, "locks");
  if (typeof manager !== "object" || manager === null) throw new Error("navigator.locks missing");
  return manager as LockManagerLike;
}

beforeAll(async () => {
  scopeModule = (await vi.importActual("../../worker-script/src/scope.ts")) as WorkerScopeModule;
  urlStatics = (await vi.importActual("../../worker-script/src/url-statics.ts")) as UrlStaticModule;
  scopeModule.installScope(
    {
      url: "https://worker.test/worker.js",
      baseUrl: "https://page.test/",
      origin: "https://worker.test",
      name: "realm-parity",
      navigator: {
        userAgent: "Mozilla/5.0 (Macintosh) kitesurf-worker",
        language: "en-US",
        languages: ["en-US", "en"],
        platform: "MacIntel",
      },
      connectionId: "worker-realm-parity",
      frameId: "",
      cookieKey: "",
      timeOrigin: 0,
      importBase: "https://worker.test/worker.js",
      imports: [],
    },
    sent,
  );
});

describe("URL.parse and URL.canParse", () => {
  const CASES: ReadonlyArray<readonly [unknown, unknown, boolean]> = [
    [undefined, undefined, false],
    ["aaa:b", undefined, true],
    [undefined, "aaa:b", false],
    [undefined, "https://test:test/", false],
    ["aaa:/b", undefined, true],
    [undefined, "aaa:/b", true],
    ["https://test:test", undefined, false],
    ["a", "https://b/", true],
  ];

  it("installs both statics on a URL constructor that has neither", () => {
    class BareUrl {
      readonly href: string;
      constructor(url: string, base?: string) {
        this.href = base === undefined ? new URL(url).href : new URL(url, base).href;
      }
    }
    urlStatics.installUrlStatics(BareUrl);
    const parse = Reflect.get(BareUrl, "parse") as (url: unknown, base?: unknown) => UrlLike | null;
    const canParse = Reflect.get(BareUrl, "canParse") as (url: unknown, base?: unknown) => boolean;
    for (const [url, base, expected] of CASES) {
      expect(canParse(url, base)).toBe(expected);
      const parsed = parse(url, base);
      if (!expected) {
        expect(parsed).toBeNull();
        continue;
      }
      expect(parsed?.href).toBe(
        new URL(String(url), base === undefined ? undefined : String(base)).href,
      );
    }
    expect(parse("https://example/")).not.toBe(parse("https://example/"));
    expect(() => parse(Symbol("x"))).toThrow(TypeError);
    expect(() => canParse(Symbol("x"))).toThrow(TypeError);
    expect(() => Reflect.apply(parse, BareUrl, [])).toThrow(TypeError);
    expect(() => Reflect.apply(canParse, BareUrl, [])).toThrow(TypeError);
  });
});

describe("reportError", () => {
  it("requires one argument", () => {
    expect(() => globalCall("reportError", [])).toThrow(TypeError);
  });

  it("dispatches a cancelable ErrorEvent and reports it when unhandled", () => {
    const seen: Array<{ cancelable: boolean; message: unknown; error: unknown }> = [];
    const listener = (event: unknown): void => {
      seen.push({
        cancelable: Reflect.get(event as object, "cancelable") === true,
        message: Reflect.get(event as object, "message"),
        error: Reflect.get(event as object, "error"),
      });
    };
    globalCall("addEventListener", ["error", listener]);
    const error = new Error("boom");
    globalCall("reportError", [error]);
    globalCall("removeEventListener", ["error", listener]);
    expect(seen).toEqual([{ cancelable: true, message: "Uncaught Error: boom", error }]);
    expect(sent).toHaveBeenCalledTimes(1);
    sent.mockClear();
  });

  it("does not recurse when a listener reports again", () => {
    let calls = 0;
    const listener = (): void => {
      calls += 1;
      globalCall("reportError", [new Error("nested")]);
    };
    globalCall("addEventListener", ["error", listener]);
    globalCall("reportError", [new Error("outer")]);
    globalCall("removeEventListener", ["error", listener]);
    expect(calls).toBe(1);
    sent.mockClear();
  });
});

describe("navigator.locks", () => {
  it("serializes exclusive locks and reports held and pending", async () => {
    const manager = lockManager();
    const order: string[] = [];
    const first = manager.request("exclusive", async (lock) => {
      order.push("first-start");
      expect(lock?.mode).toBe("exclusive");
      await delay(10);
      order.push("first-end");
      return "first";
    });
    const second = manager.request("exclusive", (lock) => {
      order.push("second-start");
      expect(lock).not.toBeNull();
      return "second";
    });
    await delay(0);
    const snapshot = await manager.query();
    expect(snapshot.held.map((info) => info.name)).toContain("exclusive");
    expect(snapshot.pending.map((info) => info.name)).toContain("exclusive");
    await expect(first).resolves.toBe("first");
    await expect(second).resolves.toBe("second");
    expect(order).toEqual(["first-start", "first-end", "second-start"]);
  });
});
