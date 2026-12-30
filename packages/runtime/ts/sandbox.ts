// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Runtime iframe sandbox flags, ancestor intersection and the wasm bit encoding.

import type { SandboxRestrictions } from "@kitesurf/jsrpc-types/sandbox";
import { parseSandboxAttribute } from "../../script-gate/src/sandbox.ts";

export interface RuntimeSandbox extends SandboxRestrictions {
  popups: boolean;
  modals: boolean;
}

export const SANDBOX_ALL: RuntimeSandbox = Object.freeze({
  scripts: true,
  sameOrigin: true,
  forms: true,
  topNavigation: true,
  popups: true,
  modals: true,
});

/** Chrome's capability set for an iframe sandbox attribute; absent grants every token. */
export function parseSandboxAttributeFull(raw: string | null | undefined): RuntimeSandbox {
  if (raw === null || raw === undefined) return SANDBOX_ALL;
  const base = parseSandboxAttribute(raw);
  const tokens = raw.slice(0, 4096).toLowerCase().split(/\s+/);
  return {
    scripts: base.scripts,
    sameOrigin: base.sameOrigin,
    forms: base.forms,
    topNavigation: base.topNavigation,
    popups: tokens.includes("allow-popups"),
    modals: tokens.includes("allow-modals"),
  };
}

/** NavigateOptions.sandbox; a missing or non-true field is the most restricted. */
export function sandboxFromOption(value: unknown): RuntimeSandbox {
  if (value === null || value === undefined) return SANDBOX_ALL;
  if (typeof value === "string") return parseSandboxAttributeFull(value);
  if (typeof value !== "object") return parseSandboxAttributeFull("");
  const o = value as Record<string, unknown>;
  return {
    scripts: o.scripts === true,
    sameOrigin: o.sameOrigin === true,
    forms: o.forms === true,
    topNavigation: o.topNavigation === true,
    popups: o.popups === true,
    modals: o.modals === true,
  };
}

/** A child keeps only the capabilities both it and every ancestor allow. */
export function intersectSandboxFlags(
  parent: RuntimeSandbox,
  child: RuntimeSandbox,
): RuntimeSandbox {
  return {
    scripts: parent.scripts && child.scripts,
    sameOrigin: parent.sameOrigin && child.sameOrigin,
    forms: parent.forms && child.forms,
    topNavigation: parent.topNavigation && child.topNavigation,
    popups: parent.popups && child.popups,
    modals: parent.modals && child.modals,
  };
}

/** Bitmask passed to the runtime's document start; bits match `SandboxFlags::from_bits`. */
export function sandboxBits(flags: RuntimeSandbox): number {
  return (
    (flags.scripts ? 1 : 0) |
    (flags.sameOrigin ? 2 : 0) |
    (flags.forms ? 4 : 0) |
    (flags.topNavigation ? 8 : 0) |
    (flags.popups ? 16 : 0) |
    (flags.modals ? 32 : 0)
  );
}
