// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// URL.parse and URL.canParse (WHATWG URL §6.1), which workerd's URL does not publish.

type UrlConstructor<T extends object> = new (url: string, base?: string) => T;

function hasNativeStatics(ctor: object): boolean {
  const canParse: unknown = Reflect.get(ctor, "canParse");
  if (typeof Reflect.get(ctor, "parse") !== "function" || typeof canParse !== "function") {
    return false;
  }
  try {
    // A spec-compliant canParse accepts a missing URL and an invalid base.
    return Reflect.apply(canParse, undefined, [undefined, "aaa:/b"]) === true;
  } catch {
    return false;
  }
}

function urlText(value: unknown, operation: string): string {
  if (typeof value === "symbol") {
    throw new TypeError(`${operation}: a Symbol cannot be converted to a string.`);
  }
  return String(value);
}

function tryParse<T extends object>(
  ctor: UrlConstructor<T>,
  url: unknown,
  base: unknown,
  operation: string,
): T | null {
  const text = urlText(url, operation);
  const baseText = base === undefined ? undefined : urlText(base, operation);
  try {
    return baseText === undefined ? new ctor(text) : new ctor(text, baseText);
  } catch {
    return null;
  }
}

/** Installs parse and canParse on a URL constructor that lacks spec-shaped ones. */
export function installUrlStatics<T extends object>(ctor: UrlConstructor<T>): void {
  if (hasNativeStatics(ctor)) return;
  const parse = function parse(url: unknown, base?: unknown): T | null {
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'parse' on 'URL': 1 argument required, but only 0 present.",
      );
    }
    return tryParse(ctor, url, base, "URL.parse");
  };
  const canParse = function canParse(url: unknown, base?: unknown): boolean {
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'canParse' on 'URL': 1 argument required, but only 0 present.",
      );
    }
    return tryParse(ctor, url, base, "URL.canParse") !== null;
  };
  for (const [name, value] of [
    ["parse", parse],
    ["canParse", canParse],
  ] as const) {
    Object.defineProperty(ctor, name, {
      value,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  }
}
