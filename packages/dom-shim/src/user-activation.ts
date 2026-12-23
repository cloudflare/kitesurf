// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTML §6.4.4 User activation tracking and Navigator.userActivation.

import type * as Idl from "./idl/types.generated.js";

const TRANSIENT_ACTIVATION_DURATION_MS = 5_000;
const INTERNAL_CONSTRUCT = Symbol("UserActivation");

let lastActivationTimestamp: number | null = null;
let lastHistoryActionTimestamp: number | null = null;
let singleton: KsUserActivation | null = null;

export function resetUserActivation(): void {
  lastActivationTimestamp = null;
  lastHistoryActionTimestamp = null;
  singleton = null;
}

export function notifyUserActivation(): void {
  const now = Date.now();
  lastActivationTimestamp = now;
  lastHistoryActionTimestamp = now;
}

export function hasStickyUserActivation(): boolean {
  return lastActivationTimestamp !== null;
}

export function hasTransientUserActivation(): boolean {
  if (lastActivationTimestamp === null || lastActivationTimestamp === -Infinity) return false;
  return Date.now() - lastActivationTimestamp < TRANSIENT_ACTIVATION_DURATION_MS;
}

export function hasHistoryActionActivation(): boolean {
  return lastHistoryActionTimestamp !== null && lastHistoryActionTimestamp !== -Infinity;
}

export function consumeHistoryActionUserActivation(): boolean {
  const had = hasHistoryActionActivation();
  if (had) lastHistoryActionTimestamp = -Infinity;
  return had;
}

export function consumeUserActivation(): boolean {
  const had = hasTransientUserActivation();
  if (had) lastActivationTimestamp = -Infinity;
  lastHistoryActionTimestamp = -Infinity;
  return had;
}

export class KsUserActivation implements Idl.UserActivation {
  constructor(token?: symbol) {
    if (token !== INTERNAL_CONSTRUCT) {
      throw new TypeError("Illegal constructor");
    }
  }

  get hasBeenActive(): boolean {
    return hasStickyUserActivation();
  }

  get isActive(): boolean {
    return hasTransientUserActivation();
  }
}

export function getUserActivation(): KsUserActivation {
  if (!singleton) {
    singleton = new KsUserActivation(INTERNAL_CONSTRUCT);
  }
  return singleton;
}
