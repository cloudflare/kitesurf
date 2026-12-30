// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The hostile page replaces every reachable built-in with a recorder. Its call set must not
// exceed what local Chrome records for the same page, and window, document and navigator must
// not expose own properties Chrome lacks.

import { expect, test } from "./harness";
import {
  driveHostilePage,
  readOwnProperties,
  validateOwnProperties,
  validateRecording,
} from "./hostile-builtins-driver";
import chromeRecording from "./fixtures/hostile-builtins-chrome.json";
import chromeOwnProperties from "./fixtures/hostile-own-properties-chrome.json";

const ORIGIN = "https://ks.invalid";

interface ExtraCall {
  name: string;
  engine: number;
  chrome: number;
  stack: string;
}

function extraNames(names: string[], chromeNames: string[]): string[] {
  const allowed = new Set(chromeNames);
  return names.filter((name) => !allowed.has(name)).sort();
}

test("the hostile page makes no built-in calls Chrome does not make", async ({ page }) => {
  const recording = await driveHostilePage(page, `${ORIGIN}/__fixtures/hostile-builtins.html`);
  expect(recording.counts["window.fetch"] ?? 0).toBeGreaterThan(0);
  expect(recording.counts["window.setTimeout"] ?? 0).toBeGreaterThan(0);
  const chrome = validateRecording(chromeRecording);
  const extras: ExtraCall[] = [];
  for (const [name, count] of Object.entries(recording.counts)) {
    const chromeCount = Object.hasOwn(chrome.counts, name) ? (chrome.counts[name] ?? 0) : 0;
    if (count <= chromeCount) continue;
    const samples = recording.samples[name] ?? [];
    const stack = samples[Math.min(samples.length - 1, chromeCount)] ?? samples[0] ?? "";
    extras.push({ name, engine: count, chrome: chromeCount, stack });
  }
  extras.sort((a, b) => b.engine - b.chrome - (a.engine - a.chrome));
  expect(extras).toEqual([]);
}, 120_000);

test("window, document and navigator expose no own properties Chrome lacks", async ({ page }) => {
  const own = await readOwnProperties(page, `${ORIGIN}/__fixtures/own-properties.html`);
  const chrome = validateOwnProperties(chromeOwnProperties);
  expect({
    window: extraNames(own.window, chrome.window),
    document: extraNames(own.document, chrome.document),
    navigator: extraNames(own.navigator, chrome.navigator),
  }).toEqual({ window: [], document: [], navigator: [] });
}, 60_000);
