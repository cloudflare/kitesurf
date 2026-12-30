// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { state } from "./state.ts";
function resolveCacheInput(input: unknown): unknown {
  if (typeof input !== "string" && !(input instanceof URL)) return input;
  const base = state.document?.baseURI || state.pageUrl || undefined;
  try {
    return new URL(String(input), base).href;
  } catch {
    return input;
  }
}
function patchMethod(proto: object | undefined, name: string): void {
  if (!proto) return;
  const original = Reflect.get(proto, name);
  if (typeof original !== "function") return;
  const wrapped = function (this: unknown, input: unknown, ...rest: unknown[]) {
    return Reflect.apply(original, this, [resolveCacheInput(input), ...rest]);
  };
  Object.defineProperty(wrapped, "name", { value: name, configurable: true });
  Object.defineProperty(wrapped, "length", { value: original.length, configurable: true });
  Object.defineProperty(proto, name, {
    value: wrapped,
    writable: true,
    enumerable: true,
    configurable: true,
  });
}

export function installCacheShim(): void {
  const globals = globalThis as {
    Cache?: { prototype?: object };
    CacheStorage?: { prototype?: object };
  };
  for (const name of ["add", "match", "put"]) patchMethod(globals.Cache?.prototype, name);
  patchMethod(globals.CacheStorage?.prototype, "match");
}
