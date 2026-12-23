// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Normalizes supported scrollTo/scrollBy and scrollIntoView argument forms into one request.

export type ScrollBehavior = "auto" | "instant" | "smooth";
export type ScrollLogicalPosition = "start" | "center" | "end" | "nearest";
export type ScrollIntoViewContainer = "all" | "nearest";

export interface NormalizedScrollArgs {
  left: number | null;
  top: number | null;
  behavior: ScrollBehavior;
}

export interface NormalizedScrollIntoViewOptions {
  behavior: ScrollBehavior;
  block: ScrollLogicalPosition;
  inline: ScrollLogicalPosition;
  container: ScrollIntoViewContainer;
}

const SCROLL_BEHAVIORS: readonly ScrollBehavior[] = ["auto", "instant", "smooth"];
const SCROLL_LOGICAL_POSITIONS: readonly ScrollLogicalPosition[] = [
  "start",
  "center",
  "end",
  "nearest",
];
const SCROLL_INTO_VIEW_CONTAINERS: readonly ScrollIntoViewContainer[] = ["all", "nearest"];

const DEFAULT_SCROLL_INTO_VIEW_OPTIONS: NormalizedScrollIntoViewOptions = {
  behavior: "auto",
  block: "start",
  inline: "nearest",
  container: "all",
};

// WebIDL enum conversion: an absent member takes the dictionary default, any other value is
// stringified and must name one of the allowed values.
function enumMember<T extends string>(
  value: unknown,
  allowed: readonly T[],
  fallback: T,
  fnName: string,
  member: string,
): T {
  if (value === undefined) return fallback;
  if (typeof value === "string" && (allowed as readonly string[]).includes(value)) {
    return value as T;
  }
  throw new TypeError(
    fnName +
      ": " +
      member +
      " must be one of " +
      allowed.join(", ") +
      " (got " +
      String(value) +
      ")",
  );
}

// An absent axis member keeps the current offset; any other value coerces through Number, and a
// non-finite result normalizes to 0 per CSSOM View's scroll algorithm.
function scrollAxisValue(value: unknown): number | null {
  if (value === undefined) return null;
  const numeric = Number(value);
  return Number.isFinite(numeric) ? numeric : 0;
}

function isObjectLike(value: unknown): boolean {
  return typeof value === "object" || typeof value === "function";
}

export function normalizeScrollArgs(
  argsList: ArrayLike<unknown>,
  fnName: string,
): NormalizedScrollArgs | null {
  const len = argsList.length;
  // No arguments is the legacy no-op form; null tells callers to return without writing, which
  // keeps a zero-argument scrollTo/scrollBy from cancelling an in-flight smooth scroll.
  if (len === 0) return null;
  if (len === 1) {
    const arg = argsList[0];
    // An absent or null argument converts to the default dictionary, so it is a no-op.
    if (arg === undefined || arg === null) return { left: null, top: null, behavior: "auto" };
    if (!isObjectLike(arg)) {
      throw new TypeError(fnName + ": single argument must be a ScrollToOptions dictionary");
    }
    const options = arg as { behavior?: unknown; left?: unknown; top?: unknown };
    return {
      left: scrollAxisValue(options.left),
      top: scrollAxisValue(options.top),
      behavior: enumMember(options.behavior, SCROLL_BEHAVIORS, "auto", fnName, "behavior"),
    };
  }
  // 2+ args: numeric (x, y) form. WebIDL coerces to double.
  const x = Number(argsList[0]);
  const y = Number(argsList[1]);
  return {
    left: Number.isFinite(x) ? x : 0,
    top: Number.isFinite(y) ? y : 0,
    behavior: "auto",
  };
}

// Resolves a ScrollToOptions behavior against the element's computed `scroll-behavior`.
export function resolveScrollBehavior(
  optionBehavior: ScrollBehavior,
  computedCssScrollBehavior: string | null | undefined,
): "instant" | "smooth" {
  if (optionBehavior === "instant") return "instant";
  if (optionBehavior === "smooth") return "smooth";
  return computedCssScrollBehavior?.trim().toLowerCase() === "smooth" ? "smooth" : "instant";
}

// Parses the boolean-or-dictionary scrollIntoView argument, validating every enum member.
export function normalizeScrollIntoViewOptions(arg: unknown): NormalizedScrollIntoViewOptions {
  if (arg === undefined || arg === null || arg === true) {
    return { ...DEFAULT_SCROLL_INTO_VIEW_OPTIONS };
  }
  if (arg === false) {
    return { ...DEFAULT_SCROLL_INTO_VIEW_OPTIONS, block: "end" };
  }
  if (!isObjectLike(arg)) {
    // The union's boolean branch: a non-object primitive coerces through ToBoolean.
    return arg
      ? { ...DEFAULT_SCROLL_INTO_VIEW_OPTIONS }
      : { ...DEFAULT_SCROLL_INTO_VIEW_OPTIONS, block: "end" };
  }
  const options = arg as {
    behavior?: unknown;
    block?: unknown;
    inline?: unknown;
    container?: unknown;
  };
  return {
    behavior: enumMember(options.behavior, SCROLL_BEHAVIORS, "auto", "scrollIntoView", "behavior"),
    block: enumMember(options.block, SCROLL_LOGICAL_POSITIONS, "start", "scrollIntoView", "block"),
    inline: enumMember(
      options.inline,
      SCROLL_LOGICAL_POSITIONS,
      "nearest",
      "scrollIntoView",
      "inline",
    ),
    container: enumMember(
      options.container,
      SCROLL_INTO_VIEW_CONTAINERS,
      "all",
      "scrollIntoView",
      "container",
    ),
  };
}
