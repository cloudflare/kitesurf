// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Cookie Store API behavior over the page's document.cookie backing.

import { beforeEach, expect, it } from "vitest";

import { installCookieStore, type CookieStoreEnv } from "../../page-script/src/cookie-store.ts";
import {
  readDocumentCookie,
  setCookieWriteObserver,
  writeDocumentCookie,
} from "../../dom-shim/src/document.ts";
import { cookieString, setCookieString } from "../../dom-shim/src/state.ts";

type CookieItemLike = { readonly name: string; readonly value: string };
type CookieList = readonly CookieItemLike[];
type ChangeEventLike = Event & { changed: CookieList; deleted: CookieList };
type ChangeEventCtor = new (type: string, init?: unknown) => ChangeEventLike;

interface CookieStoreLike {
  get(nameOrOptions?: unknown): Promise<CookieItemLike | null>;
  getAll(nameOrOptions?: unknown): Promise<CookieList>;
  set(...args: unknown[]): Promise<undefined>;
  delete(...args: unknown[]): Promise<undefined>;
  onchange: unknown;
  addEventListener(type: string, listener: (event: ChangeEventLike) => void): void;
  removeEventListener(type: string, listener: (event: ChangeEventLike) => void): void;
}

interface Realm {
  readonly store: CookieStoreLike | null;
  readonly document: { cookie: string };
  readonly writes: string[];
  readonly global: Record<PropertyKey, unknown>;
  readonly observer: { current: unknown };
}

function install(options: { secure?: boolean; opaque?: boolean; url?: string } = {}): Realm {
  const global: Record<PropertyKey, unknown> = {};
  const writes: string[] = [];
  const observer: { current: unknown } = { current: null };
  // The cookie accessor sits on the prototype, as in DocumentImpl, so a page patch runs first.
  class TestDocument {
    get cookie(): string {
      return readDocumentCookie();
    }
    set cookie(raw: string) {
      writeDocumentCookie(raw);
    }
  }
  const document = new TestDocument();
  const env: CookieStoreEnv = {
    global,
    EventTarget,
    Event,
    DOMException,
    isSecureContext: options.secure ?? true,
    isOpaqueOrigin: () => options.opaque === true,
    getCurrentUrl: () => options.url ?? "https://example.test/p",
    readCookie: readDocumentCookie,
    writeCookie: (raw) => {
      writes.push(raw);
      writeDocumentCookie(raw);
    },
    setCookieWriteObserver: (hook) => {
      observer.current = hook;
      setCookieWriteObserver(hook);
    },
  };
  const store = installCookieStore(env) as CookieStoreLike | null;
  return { store, document, writes, global, observer };
}

function storeOf(realm: Realm): CookieStoreLike {
  if (realm.store === null) throw new Error("cookieStore is not installed");
  return realm.store;
}

beforeEach(() => {
  setCookieString("");
  setCookieWriteObserver(null);
});

it("exposes the store and its interfaces only in a secure context", () => {
  const realm = install();
  expect(realm.global.cookieStore).toBe(realm.store);
  expect(typeof realm.global.CookieStore).toBe("function");
  expect(typeof realm.global.CookieChangeEvent).toBe("function");
  expect(install({ secure: false }).global.cookieStore).toBeUndefined();
});

it("constructs a CookieChangeEvent with frozen lists and event flags", () => {
  const realm = install();
  const Ctor = realm.global.CookieChangeEvent as ChangeEventCtor;
  const lists = { changed: [{ name: "a", value: "1" }], deleted: [{ name: "b" }] };
  const event = new Ctor("change", { ...lists, bubbles: true, cancelable: true, composed: true });
  expect(event.type).toBe("change");
  expect(event.changed).toEqual([{ name: "a", value: "1" }]);
  expect(event.deleted).toEqual([{ name: "b", value: "" }]);
  expect(Object.isFrozen(event.changed)).toBe(true);
  expect([event.bubbles, event.cancelable, event.composed]).toEqual([true, true, true]);
});

it("reads the visible document.cookie pairs by name, list and document url", async () => {
  setCookieString("a=1; b=2");
  const store = storeOf(install());
  const own = "https://example.test/p";
  expect(await store.get("a")).toEqual({ name: "a", value: "1" });
  expect(await store.get({ name: "a", url: own })).toEqual({ name: "a", value: "1" });
  expect(await store.get("missing")).toBeNull();
  expect(await store.getAll()).toEqual([
    { name: "a", value: "1" },
    { name: "b", value: "2" },
  ]);
  expect(await store.getAll("b")).toEqual([{ name: "b", value: "2" }]);
  await expect(store.get({ name: "a", url: "https://example.test/x" })).rejects.toThrow(TypeError);
  await expect(store.get({ name: "a", url: "https://other.test/p" })).rejects.toThrow(TypeError);
});

it("writes positional and dictionary cookies through the internal write path", async () => {
  const realm = install();
  const store = storeOf(realm);
  await store.set("a", "1");
  expect(realm.document.cookie).toBe("a=1");
  expect(realm.writes).toEqual(["a=1; Path=/; SameSite=Strict; Secure"]);
  const options = { name: "b", value: "2", path: "/app", domain: "example.test", sameSite: "lax" };
  await store.set({ ...options, expires: Date.now() + 60_000 });
  const line = realm.writes[1] ?? "";
  expect(line).toMatch(/^b=2; Path=\/app; Domain=example\.test; Expires=.+; SameSite=Lax; Secure$/);
  expect(await store.get("b")).toEqual({ name: "b", value: "2" });
});

it("deletes by writing the cookie expired, honouring the path option", async () => {
  setCookieString("a=1; b=2");
  const realm = install();
  const store = storeOf(realm);
  await store.delete("a");
  expect(cookieString).toBe("b=2");
  expect(realm.writes[0]).toContain("a=; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT");
  await store.delete({ name: "b", path: "/app" });
  expect(cookieString).toBe("");
  expect(realm.writes[1]).toContain("Path=/app");
});

it("requires name and value members and converts them as DOMStrings", async () => {
  const store = storeOf(install());
  await expect(store.set({ name: "a" })).rejects.toThrow(TypeError);
  await expect(store.set({ value: "1" })).rejects.toThrow(TypeError);
  await store.set({ name: null, value: null });
  expect(await store.get("null")).toEqual({ name: "null", value: "null" });
  await expect(store.set({ name: "p", value: "1", path: null })).rejects.toThrow(TypeError);
});

it("ignores write-only members when deleting", async () => {
  setCookieString("a=1");
  const store = storeOf(install());
  await store.delete({ name: "a", sameSite: "bogus", expires: Number.NaN, value: "x" });
  expect(cookieString).toBe("");
});

it("rejects names, values, domains and paths the API forbids", async () => {
  const store = storeOf(install());
  const rejected: unknown[][] = [
    ["", "1"],
    ["a;b", "1"],
    ["a", "b;c"],
    ["a", "b\u0007"],
    [{ name: "a", domain: ".example.test" }],
    [{ name: "a", domain: "other.test" }],
    [{ name: "a", path: "app" }],
    [{ name: "__Host-a", domain: "example.test" }],
    [{ name: "__Host-a", path: "/app" }],
    [{ name: "a", sameSite: "bogus" }],
  ];
  for (const args of rejected) await expect(store.set(...args)).rejects.toThrow(TypeError);
  expect(cookieString).toBe("");
});

it("rejects every operation in an opaque origin with SecurityError", async () => {
  const store = storeOf(install({ opaque: true }));
  await expect(store.get("a")).rejects.toMatchObject({ name: "SecurityError" });
  await expect(store.getAll()).rejects.toMatchObject({ name: "SecurityError" });
  await expect(store.set("a", "1")).rejects.toMatchObject({ name: "SecurityError" });
  await expect(store.delete("a")).rejects.toMatchObject({ name: "SecurityError" });
});

it("never writes the HttpOnly attribute and reports only visible pairs", async () => {
  setCookieString("vis=ible");
  const realm = install();
  const store = storeOf(realm);
  expect(await store.get("sid")).toBeNull();
  await store.set("sid", "new");
  expect(realm.writes).toEqual([expect.not.stringContaining("HttpOnly")]);
});

it("fires for both write paths and unregisters when unobserved", async () => {
  const realm = install();
  const store = storeOf(realm);
  const seen: ChangeEventLike[] = [];
  const listener = (event: ChangeEventLike): void => {
    seen.push(event);
  };
  expect(realm.observer.current).toBeNull();
  store.addEventListener("change", listener);
  expect(realm.observer.current).not.toBeNull();
  await store.set("a", "1");
  expect(seen[0]?.type).toBe("change");
  expect(seen[0]?.changed).toEqual([{ name: "a", value: "1" }]);
  expect(seen[0]?.deleted).toEqual([]);
  seen.length = 0;
  realm.document.cookie = "b=2";
  expect(seen[0]?.changed).toEqual([{ name: "b", value: "2" }]);
  seen.length = 0;
  await store.delete("a");
  expect(seen[0]?.changed).toEqual([]);
  expect(seen[0]?.deleted).toEqual([{ name: "a", value: "" }]);
  seen.length = 0;
  await store.set("b", "2");
  expect(seen).toHaveLength(0);
  store.removeEventListener("change", listener);
  expect(realm.observer.current).toBeNull();
  store.onchange = listener;
  expect(realm.observer.current).not.toBeNull();
  await store.set("c", "3");
  expect(seen).toHaveLength(1);
});

it("leaves document.cookie patchable and keeps its own access out of sight", async () => {
  const realm = install();
  const store = storeOf(realm);
  expect(Object.hasOwn(realm.document, "cookie")).toBe(false);
  const prototype = Object.getPrototypeOf(realm.document) as object;
  const descriptor = Object.getOwnPropertyDescriptor(prototype, "cookie");
  if (descriptor?.set === undefined) throw new Error("no accessor");
  const originalSet = descriptor.set;
  const calls: string[] = [];
  Object.defineProperty(prototype, "cookie", {
    get: descriptor.get,
    set(this: object, raw: string) {
      calls.push(raw);
      Reflect.apply(originalSet, this, [raw]);
    },
    configurable: true,
  });
  const seen: ChangeEventLike[] = [];
  store.addEventListener("change", (event) => {
    seen.push(event);
  });
  realm.document.cookie = "a=1";
  expect(calls).toEqual(["a=1"]);
  expect(seen[0]?.changed).toEqual([{ name: "a", value: "1" }]);
  calls.length = 0;
  seen.length = 0;
  await store.set("b", "2");
  expect(await store.get("b")).toEqual({ name: "b", value: "2" });
  expect(calls).toEqual([]);
  expect(seen[0]?.changed).toEqual([{ name: "b", value: "2" }]);
});
