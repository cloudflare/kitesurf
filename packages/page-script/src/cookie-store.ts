// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Installs the Cookie Store API over dom-shim's cookie string and write path; lists carry only a
// name and a value. The write-path observer is installed only while a listener or handler exists.

import {
  constructInterface,
  defineGlobal,
  defineMethod,
  defineStateGetter,
  domExceptionFactory,
  isObjectLike,
  makeInterface,
  stateOf,
  toDomString,
} from "@kitesurf/dom-shim/idl-install";
import { defineEventHandlerAttributes, hasEventHandlerSlots } from "./event-handler-attributes.ts";

export interface CookieStoreEnv {
  readonly global: Record<PropertyKey, unknown>;
  readonly window?: object | null;
  readonly EventTarget: { new (): EventTarget; readonly prototype: EventTarget };
  readonly Event: { new (type: string, init?: EventInitLike): Event };
  readonly DOMException?: new (message?: string, name?: string) => Error;
  readonly isSecureContext: boolean | (() => boolean);
  readonly isOpaqueOrigin?: () => boolean;
  readonly getCurrentUrl: () => string;
  readonly readCookie: () => string;
  readonly writeCookie: (raw: string) => void;
  readonly setCookieWriteObserver: (observer: CookieWriteObserver | null) => void;
}

export interface CookieListItem {
  readonly name: string;
  readonly value: string;
}

type EventInitLike = { bubbles?: boolean; cancelable?: boolean; composed?: boolean };
type CookieWriteObserver = (before: string, after: string) => void;
type CookieWrite = {
  readonly name: string;
  readonly value: string;
  readonly domain: string | null;
  readonly path: string;
  readonly expires: number | null;
  readonly sameSite: string;
};
type CookieLists = { changed: readonly CookieListItem[]; deleted: readonly CookieListItem[] };

const COOKIE_DEFAULTS = { domain: null, path: "/", expires: null, sameSite: "Strict" } as const;
const SAME_SITE_LABELS: Record<string, string> = { strict: "Strict", lax: "Lax", none: "None" };
// The API rejects ';' and control characters; every other character rule stays with the jar.
const FORBIDDEN_CHARACTERS = /[;\u0000-\u001f\u007f]/;

const storeStates = new WeakMap<object, object>();
const text = (value: unknown): string => (value == null ? "" : toDomString(value));
const item = (name: string, value: string): CookieListItem => Object.freeze({ name, value });

function parseUrl(raw: string): URL | null {
  try {
    const url = new URL(raw);
    if (url.protocol === "http:" || url.protocol === "https:") return url;
  } catch {}
  return null;
}

function requireDocumentUrl(raw: string, current: URL): void {
  const url = parseUrl(raw);
  if (url === null || url.origin !== current.origin || url.pathname !== current.pathname)
    throw new TypeError("The url option must be same-origin and use the document's path.");
}

// The pairs the cookie string reports: already filtered for HttpOnly, Secure and path.
function cookiePairs(raw: string): Map<string, string> {
  const cookies = new Map<string, string>();
  for (const pair of raw.split("; ")) {
    const equals = pair.indexOf("=");
    if (equals > 0) cookies.set(pair.slice(0, equals), pair.slice(equals + 1));
  }
  return cookies;
}

function readChangeItems(raw: unknown): readonly CookieListItem[] {
  if (raw == null) return Object.freeze([]);
  if (!isObjectLike(raw)) throw new TypeError("The provided value is not a sequence.");
  const items = [...(raw as Iterable<unknown>)].map((entry) => {
    if (!isObjectLike(entry)) throw new TypeError("A CookieListItem must be an object.");
    return item(text(Reflect.get(entry, "name")), text(Reflect.get(entry, "value")));
  });
  return Object.freeze(items);
}

/** Returns why the API rejects a write, or null when the jar's own rules are left to decide. */
function cookieWriteError(write: CookieWrite, url: URL): string | null {
  if (write.name === "") return "The cookie name is empty.";
  if (FORBIDDEN_CHARACTERS.test(write.name)) return "The name has ';' or a control character.";
  if (FORBIDDEN_CHARACTERS.test(write.value)) return "The value has ';' or a control character.";
  const domain = write.domain?.toLowerCase() ?? null;
  if (domain?.startsWith(".")) return "The cookie domain must not start with a dot.";
  const host = url.hostname.toLowerCase();
  if (domain && host !== domain && !host.endsWith(`.${domain}`)) return "Domain is not this host.";
  if (!write.path.startsWith("/")) return "The cookie path must start with '/'.";
  // A secure context makes every cookie Secure, so only the __Host- rules can still fail.
  const hostCookie = write.name.startsWith("__Host-");
  if (hostCookie && (domain || write.path !== "/")) return "__Host- needs Path=/ and no Domain.";
  return null;
}

export function installCookieStore(env: CookieStoreEnv): object | null {
  const isSecure = env.isSecureContext;
  if (!(typeof isSecure === "function" ? isSecure() : isSecure)) return null;
  const BaseEventTarget = env.EventTarget;
  const BaseEvent = env.Event;
  const makeDomException = domExceptionFactory(() => env.DOMException);
  const changeStates = new WeakMap<object, CookieLists>();

  class CookieChangeEvent extends BaseEvent {
    constructor(type: unknown, init: unknown = {}) {
      const dict = isObjectLike(init) ? init : {};
      super(toDomString(type), {
        bubbles: Reflect.get(dict, "bubbles") === true,
        cancelable: Reflect.get(dict, "cancelable") === true,
        composed: Reflect.get(dict, "composed") === true,
      });
      const list = (key: string) => readChangeItems(Reflect.get(dict, key));
      changeStates.set(this, { changed: list("changed"), deleted: list("deleted") });
    }
  }
  defineStateGetter(CookieChangeEvent.prototype, "changed", changeStates, (state) => state.changed);
  defineStateGetter(CookieChangeEvent.prototype, "deleted", changeStates, (state) => state.deleted);

  const cookieStoreInterface = makeInterface(
    "CookieStore",
    (newTarget) => Reflect.construct(BaseEventTarget, [], newTarget),
    BaseEventTarget,
  );
  const cookieStore = constructInterface(cookieStoreInterface);
  storeStates.set(cookieStore, cookieStore);
  const proto = cookieStoreInterface.prototype;

  // The internal read and write skip document.cookie, so a page patch neither breaks nor sees us.
  const currentUrl = (): URL => {
    const url = env.isOpaqueOrigin?.() === true ? null : parseUrl(env.getCurrentUrl());
    if (url !== null) return url;
    throw makeDomException("The cookie store needs a non-opaque HTTP document.", "SecurityError");
  };

  const queryName = (args: readonly unknown[]): string | undefined => {
    const url = currentUrl();
    const arg = args[0];
    if (arg == null) return undefined;
    if (!isObjectLike(arg)) return text(arg);
    const rawUrl: unknown = Reflect.get(arg, "url");
    if (rawUrl != null) requireDocumentUrl(toDomString(rawUrl), url);
    const name: unknown = Reflect.get(arg, "name");
    return name == null ? undefined : toDomString(name);
  };

  const getCookie = (args: readonly unknown[]): CookieListItem | null => {
    const name = queryName(args);
    if (!name) throw new TypeError("The name is required.");
    const value = cookiePairs(env.readCookie()).get(name);
    return value === undefined ? null : item(name, value);
  };

  const getAllCookies = (args: readonly unknown[]): readonly CookieListItem[] => {
    const name = queryName(args);
    const pairs = [...cookiePairs(env.readCookie())];
    const matching = name === undefined ? pairs : pairs.filter(([key]) => key === name);
    return Object.freeze(matching.map(([key, value]) => item(key, value)));
  };

  // A write requires both name and value; a delete reads only name, domain and path, so the
  // write-only members (value, sameSite, expires) are ignored there.
  const readOptions = (arg: object, forWrite: boolean): CookieWrite => {
    const read = (key: string): unknown => Reflect.get(arg, key);
    const rawName = read("name");
    if (rawName === undefined) throw new TypeError("The name member is required.");
    let value = "";
    let sameSite: string = COOKIE_DEFAULTS.sameSite;
    let expires: number | null = null;
    if (forWrite) {
      const rawValue = read("value");
      if (rawValue === undefined) throw new TypeError("The value member is required.");
      value = toDomString(rawValue);
      const label = SAME_SITE_LABELS[text(read("sameSite")) || "strict"];
      if (label === undefined) throw new TypeError("sameSite must be strict, lax or none.");
      sameSite = label;
      const rawExpires = read("expires");
      expires = rawExpires == null ? null : Number(rawExpires);
      if (expires !== null && !Number.isFinite(expires)) {
        throw new TypeError("expires must be finite");
      }
    }
    const rawDomain = read("domain");
    const rawPath = read("path");
    return {
      name: toDomString(rawName),
      value,
      domain: rawDomain == null ? null : toDomString(rawDomain),
      path: rawPath === undefined ? "/" : toDomString(rawPath),
      expires,
      sameSite,
    };
  };

  const readWrite = (args: readonly unknown[]): CookieWrite => {
    if (isObjectLike(args[0])) return readOptions(args[0], true);
    if (args.length < 2) throw new TypeError("set() needs a name and a value.");
    return { ...COOKIE_DEFAULTS, name: toDomString(args[0]), value: toDomString(args[1]) };
  };

  const readDelete = (args: readonly unknown[]): CookieWrite => {
    if (isObjectLike(args[0])) return { ...readOptions(args[0], false), value: "", expires: 0 };
    if (args.length < 1) throw new TypeError("delete() needs a name.");
    return { ...COOKIE_DEFAULTS, name: toDomString(args[0]), value: "", expires: 0 };
  };

  const writeCookie = (write: CookieWrite): void => {
    const error = cookieWriteError(write, currentUrl());
    if (error !== null) throw new TypeError(error);
    const segments = [`${write.name}=${write.value}`, `Path=${write.path}`];
    if (write.domain !== null) segments.push(`Domain=${write.domain}`);
    if (write.expires !== null) segments.push(`Expires=${new Date(write.expires).toUTCString()}`);
    segments.push(`SameSite=${write.sameSite}`, "Secure");
    env.writeCookie(segments.join("; "));
  };

  // The observer sees writes from both APIs and stays null until a listener or onchange exists.
  const changeListeners = new Map<unknown, number>();
  const notifyWrite = (before: string, after: string): void => {
    const previous = cookiePairs(before);
    const next = cookiePairs(after);
    const changed = [...next].filter(([key, value]) => previous.get(key) !== value);
    const deleted = [...previous.keys()].filter((key) => !next.has(key));
    if (changed.length === 0 && deleted.length === 0) return;
    const lists = {
      changed: changed.map(([name, value]) => item(name, value)),
      deleted: deleted.map((name) => item(name, "")),
    };
    const event = new CookieChangeEvent("change", lists);
    Reflect.apply(BaseEventTarget.prototype.dispatchEvent, cookieStore, [event]);
  };
  const updateObserver = (): void => {
    const listening = changeListeners.size > 0 || hasEventHandlerSlots(cookieStore);
    env.setCookieWriteObserver(listening ? notifyWrite : null);
  };
  // A listener added with once or an AbortSignal is removed by the runtime without calling
  // removeEventListener, so the observer stays installed in those cases.
  const trackChange = (method: Function, delta: number) =>
    function (this: unknown, ...args: unknown[]): unknown {
      stateOf(storeStates, this);
      if (args[0] === "change" && args[1] != null) {
        const count = (changeListeners.get(args[1]) ?? 0) + delta;
        if (count > 0) changeListeners.set(args[1], count);
        else changeListeners.delete(args[1]);
      }
      updateObserver();
      return Reflect.apply(method, this, args);
    };
  const addListener = BaseEventTarget.prototype.addEventListener;
  const removeListener = BaseEventTarget.prototype.removeEventListener;
  defineMethod(proto, "addEventListener", trackChange(addListener, 1), 2);
  defineMethod(proto, "removeEventListener", trackChange(removeListener, -1), 2);

  defineEventHandlerAttributes({
    proto,
    types: ["change"],
    EventTarget: BaseEventTarget,
    requireReceiver: (receiver) => stateOf(storeStates, receiver),
    onHandlerChange: updateObserver,
  });
  const method = (run: (args: readonly unknown[]) => unknown) =>
    function (this: unknown, ...args: unknown[]): Promise<unknown> {
      stateOf(storeStates, this);
      return Promise.resolve().then(() => run(args));
    };
  const setCookie = (args: readonly unknown[]): void => writeCookie(readWrite(args));
  const deleteCookie = (args: readonly unknown[]): void => writeCookie(readDelete(args));
  defineMethod(proto, "get", method(getCookie), 1);
  defineMethod(proto, "getAll", method(getAllCookies), 1);
  defineMethod(proto, "set", method(setCookie), 1);
  defineMethod(proto, "delete", method(deleteCookie), 1);

  for (const target of [env.global, env.window]) {
    if (target == null) continue;
    const bag = target as Record<PropertyKey, unknown>;
    defineGlobal(bag, "CookieStore", cookieStoreInterface);
    defineGlobal(bag, "CookieChangeEvent", CookieChangeEvent);
    defineGlobal(bag, "cookieStore", cookieStore);
  }
  return cookieStore;
}
