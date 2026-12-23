// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Shared mocks for the page-script compatibility tests.

export const mockState = {
  imports: [] as Array<{ url: string; base: string }>,
  evals: [] as Array<{ source: string; url?: string }>,
};

export function resetMockState(): void {
  mockState.imports = [];
  mockState.evals = [];
}

export interface WasmGlueMock {
  readonly __setBridgeFetchResource: () => void;
  readonly ks_bridge_ever_minted: () => boolean;
  readonly ks_run_page_jobs: () => void;
  readonly ks_eval_page: (source: string) => number;
  readonly ks_eval_page_at: (source: string, url: string) => number;
  readonly ks_import: (url: string, base: string) => Promise<void>;
  readonly DomHandle: {
    readonly prototype: {
      readonly deliverResource: () => boolean;
      readonly deliverFontResource: () => boolean;
    };
  };
}

export function wasmGlueMock(): WasmGlueMock {
  return {
    __setBridgeFetchResource: () => {},
    ks_bridge_ever_minted: () => false,
    ks_run_page_jobs: () => {},
    ks_eval_page: (source: string) => mockState.evals.push({ source }),
    ks_eval_page_at: (source: string, url: string) => mockState.evals.push({ source, url }),
    ks_import: (url: string, base: string) => {
      mockState.imports.push({ url, base });
      return Promise.resolve();
    },
    DomHandle: {
      prototype: {
        deliverResource: () => true,
        deliverFontResource: () => true,
      },
    },
  };
}

export interface StartupProbeMock {
  readonly startupCsp: unknown[];
  readonly startupMetaCsp: unknown[];
  readonly startupInsertedBaked: unknown[];
  readonly importModule: () => Promise<undefined>;
}

export function startupProbeMock(): StartupProbeMock {
  return {
    startupCsp: [],
    startupMetaCsp: [],
    startupInsertedBaked: [],
    importModule: async () => undefined,
  };
}
