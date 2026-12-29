// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { getInternals, updateClockFloor } from "../../page-script/src/internal-state.ts";

describe("updateClockFloor", () => {
  let previous: number | undefined;

  beforeEach(() => {
    const internals = getInternals();
    previous = internals.clockFloorMs;
    delete internals.clockFloorMs;
  });

  afterEach(() => {
    const internals = getInternals();
    if (previous === undefined) delete internals.clockFloorMs;
    else internals.clockFloorMs = previous;
  });

  it("stamps the first finite timestamp", () => {
    updateClockFloor(1_700_000_000_000);
    expect(getInternals().clockFloorMs).toBe(1_700_000_000_000);
  });

  it("keeps the highest sample and ignores smaller or invalid ones", () => {
    updateClockFloor(1000);
    updateClockFloor(2000);
    expect(getInternals().clockFloorMs).toBe(2000);

    for (const bad of [NaN, Infinity, -Infinity, 1500, "3000", null, undefined, {}]) {
      updateClockFloor(bad);
    }
    expect(getInternals().clockFloorMs).toBe(2000);
  });
});
