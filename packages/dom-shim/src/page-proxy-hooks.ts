// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Reads the bridge's page-proxy WeakSet through the hooks it publishes on
// globalThis before page code runs, then removes the property again.
const HOOK_KEY = Symbol.for("kitesurf.bridge.pageProxies");
const getOwnDescriptor = Object.getOwnPropertyDescriptor;
const deleteProperty = Reflect.deleteProperty;

interface ProxyHooks {
  mark(proxy: object): void;
  isProxy(value: unknown): boolean;
}

function isProxyHooks(value: unknown): value is ProxyHooks {
  return (
    typeof value === "object" &&
    value !== null &&
    "mark" in value &&
    "isProxy" in value &&
    typeof value.mark === "function" &&
    typeof value.isProxy === "function"
  );
}

let hooks: ProxyHooks | undefined;

function resolveHooks(): ProxyHooks | undefined {
  if (hooks !== undefined) return hooks;
  const descriptor = getOwnDescriptor(globalThis, HOOK_KEY);
  const candidate: unknown = descriptor?.value;
  if (!isProxyHooks(candidate)) return undefined;
  hooks = candidate;
  try {
    deleteProperty(globalThis, HOOK_KEY);
  } catch {}
  return hooks;
}

export function markPageProxy<T extends object>(proxy: T): T {
  resolveHooks()?.mark(proxy);
  return proxy;
}

export function isPageProxy(value: unknown): boolean {
  return resolveHooks()?.isProxy(value) ?? false;
}
