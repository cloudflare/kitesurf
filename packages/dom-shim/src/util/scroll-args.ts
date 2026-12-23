// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Normalizes supported scrollTo/scrollBy argument forms into one scroll request.

export type ScrollBehavior = "auto" | "instant" | "smooth";

export interface NormalizedScrollArgs {
  left: number | null;
  top: number | null;
  behavior: ScrollBehavior;
}

// WebIDL enum conversion: an absent member takes the dictionary default, any other value is
// stringified and must name one of the allowed values.
function scrollBehavior(value: unknown, fnName: string): ScrollBehavior {
  if (value === undefined) return "auto";
  if (value === "auto" || value === "instant" || value === "smooth") return value;
  throw new TypeError(
    fnName + ": behavior must be one of auto, instant, smooth (got " + String(value) + ")",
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
  // No arguments is the legacy no-op form; null tells callers to return without writing.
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
      behavior: scrollBehavior(options.behavior, fnName),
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
