// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Navigation phases are durations on one clock. The page's performance object counts from its own
// install, so a phase timed across that swap came out near minus the Unix epoch in milliseconds.
import { expect, test } from "./harness";

test("every navigation phase is a non-negative duration", async ({ page, cdpSession }) => {
  await page.goto("https://ks.invalid/__fixtures/inline-script.html", { waitUntil: "load" });

  const reply = await cdpSession.send("Kitesurf.getNavigatePhases");
  const phases = "byTarget" in reply ? Object.values(reply.byTarget) : [reply.phases];
  const durations = phases.flatMap((byName) => Object.entries(byName ?? {}));

  expect(durations.map(([name]) => name)).toContain("teardownMs");
  for (const [name, ms] of durations) expect(ms, name).toBeGreaterThanOrEqual(0);
});
