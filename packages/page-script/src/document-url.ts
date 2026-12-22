// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { DomHandle } from "./types.ts";

export type SameDocumentUrlChange =
  | "hash"
  | "hashReplace"
  | "pushState"
  | "replaceState"
  | "traverse";

// A fragment navigation or a history traversal moves `:target` with the URL, while pushState and
// replaceState only move what relative URLs resolve against. True on a navigation.
export function applyDocumentUrl(
  dom: Pick<DomHandle, "setUrl" | "setHistoryUrl">,
  url: string,
  kind: SameDocumentUrlChange,
): boolean {
  if (kind === "pushState" || kind === "replaceState") {
    dom.setHistoryUrl(url);
    return false;
  }
  return dom.setUrl(url);
}
