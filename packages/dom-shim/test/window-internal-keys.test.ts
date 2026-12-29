// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, describe, expect, it } from "vitest";
import type { DocumentImpl } from "../src/document.js";
import {
  installWindow,
  isBlockedHostKey,
  isReadOnlyImportKey,
} from "../src/window.js";

// Same table as packages/core/src/js/tests/layer1_security.rs.
const KEY_CASES: readonly (readonly [string, boolean, boolean])[] = [
  ["__ks_import", false, true],
  ["__ks_resolve_import_map", false, true],
  ["__ks_import_0", false, false],
  ["__ks_import_42", false, false],
  ["__ks_import_deadbeef", false, false],
  ["__ks_import_DEADBEEF", false, false],
  ["__ks_import_0a1B2c3D", false, false],
  ["document", false, false],
  ["window", false, false],
  ["fetch", false, false],
  ["Reflect", false, false],
  ["Proxy", false, false],
  ["__proto__", false, false],
  ["_ks_user", false, false],
  ["ks_data", false, false],
  ["__ks_import_", true, false],
  ["__ks_import_map", true, false],
  ["__ks_import_meta", true, false],
  ["__ks_import_here", true, false],
  ["__ks_import_123g", true, false],
  ["__ks_import_12_3", true, false],
  ["__ks_eval_page", true, false],
  ["__ks_init_host_hooks", true, false],
  ["__KS_import", true, false],
  ["__KS_hook", true, false],
  ["__Ks_import", true, false],
  ["__Ks_internal", true, false],
  ["__memprof", true, false],
  ["__memprofDump", true, false],
];

const CLEANUP_KEYS = ["__ks_import_deadbeef", "__ks_eval_page"];

afterEach(() => {
  for (const key of CLEANUP_KEYS) {
    Reflect.deleteProperty(globalThis, key);
  }
});

describe("window internal key filter", () => {
  it("matches the Rust host key table", () => {
    for (const [key, blocked, readonly] of KEY_CASES) {
      expect(isBlockedHostKey(key), key).toBe(blocked);
      expect(isReadOnlyImportKey(key), key).toBe(readonly);
    }
  });

  it("allows rewritten import helpers while keeping core hooks read-only", () => {
    const fakeImport = (): Promise<unknown> => Promise.resolve(null);
    const fakeResolve = (spec: string): string => spec;
    const savedImport = Reflect.getOwnPropertyDescriptor(globalThis, "__ks_import");
    const savedResolve = Reflect.getOwnPropertyDescriptor(globalThis, "__ks_resolve_import_map");
    if (!savedImport) {
      Object.defineProperty(globalThis, "__ks_import", {
        value: fakeImport,
        writable: false,
        enumerable: false,
        configurable: true,
      });
    }
    if (!savedResolve) {
      Object.defineProperty(globalThis, "__ks_resolve_import_map", {
        value: fakeResolve,
        writable: false,
        enumerable: false,
        configurable: true,
      });
    }
    try {
      const { window } = installWindow({} as DocumentImpl);
      expect(Reflect.get(window, "__ks_import")).toBe(savedImport ? savedImport.value : fakeImport);
      expect(Reflect.get(window, "__ks_resolve_import_map")).toBe(
        savedResolve ? savedResolve.value : fakeResolve,
      );
      const importDesc = Object.getOwnPropertyDescriptor(window, "__ks_import");
      expect(importDesc?.writable).toBe(false);
      expect(Object.getOwnPropertyNames(window)).not.toContain("__ks_import");
      expect(Object.getOwnPropertyNames(window)).not.toContain("__ks_resolve_import_map");
      expect(Reflect.set(window, "__ks_import", () => 1)).toBe(false);
      expect(Reflect.defineProperty(window, "__ks_import", { value: 1 })).toBe(false);
      expect(Reflect.deleteProperty(window, "__ks_import")).toBe(false);
      expect(Reflect.set(window, "__ks_resolve_import_map", () => 1)).toBe(false);
      expect(Reflect.defineProperty(window, "__ks_resolve_import_map", { value: 1 })).toBe(false);
      expect(Reflect.deleteProperty(window, "__ks_resolve_import_map")).toBe(false);
      const helper = (): number => 1;
      expect(Reflect.set(window, "__ks_import_deadbeef", helper)).toBe(true);
      expect(Reflect.get(window, "__ks_import_deadbeef")).toBe(helper);
      expect(Reflect.set(window, "__ks_eval_page", helper)).toBe(false);
      expect(Reflect.get(window, "__ks_eval_page")).toBeUndefined();
    } finally {
      if (!savedImport) Reflect.deleteProperty(globalThis, "__ks_import");
      if (!savedResolve) Reflect.deleteProperty(globalThis, "__ks_resolve_import_map");
    }
  });
});
