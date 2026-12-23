/*
 * Copyright (c) 2026 Cloudflare, Inc.
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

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
