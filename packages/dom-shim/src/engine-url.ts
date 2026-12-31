// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Captured URL intrinsics: page code can replace URL.prototype accessors, so engine reads and
// writes apply the originals captured at load. Never hand an EngineURL instance to a page.
const reflectGet = Reflect.get;
const NativeURL = reflectGet(globalThis, "URL") as typeof URL;
const apply = Reflect.apply;
const gopd = Object.getOwnPropertyDescriptor;
const define = Object.defineProperty;

const nativeHref = gopd(NativeURL.prototype, "href")?.get;
if (typeof nativeHref !== "function") throw new TypeError("URL.prototype.href getter unavailable");

export class EngineURL extends NativeURL {}

const URL_PROPERTIES =
  "origin protocol username password host hostname port pathname search hash href searchParams";
for (const name of URL_PROPERTIES.split(" ")) {
  const descriptor = gopd(NativeURL.prototype, name);
  if (typeof descriptor?.get !== "function") continue;
  const getter = descriptor.get;
  const setter = descriptor.set;
  const accessor: PropertyDescriptor = {
    configurable: true,
    enumerable: true,
    get: function (this: unknown): unknown {
      return apply(getter, this, []);
    },
  };
  if (typeof setter === "function") {
    accessor.set = function (this: unknown, value: unknown): void {
      apply(setter, this, [value]);
    };
  }
  define(EngineURL.prototype, name, accessor);
}

for (const name of ["toString", "toJSON"]) {
  const method = gopd(NativeURL.prototype, name)?.value;
  if (typeof method !== "function") continue;
  define(EngineURL.prototype, name, {
    configurable: true,
    enumerable: true,
    writable: true,
    value: function (this: unknown, ...args: unknown[]): unknown {
      return apply(method, this, args);
    },
  });
}

define(EngineURL, Symbol.hasInstance, {
  configurable: true,
  value: function (value: unknown): boolean {
    if (typeof value !== "object" || value === null) return false;
    try {
      apply(nativeHref, value, []);
      return true;
    } catch {
      return false;
    }
  },
});
export { EngineURL as URL };
