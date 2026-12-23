// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import {
  assertScreenshotRasterLimits,
  MAX_SCREENSHOT_HEIGHT,
  MAX_SCREENSHOT_WIDTH,
} from "../src/cdp/page.ts";

describe("assertScreenshotRasterLimits", () => {
  it("accepts the exact safe rasterizer width and height limits", () => {
    expect(MAX_SCREENSHOT_WIDTH).toBe(65_408);
    expect(MAX_SCREENSHOT_HEIGHT).toBe(65_532);
    for (const format of ["png", "jpeg"] as const) {
      expect(() => assertScreenshotRasterLimits(MAX_SCREENSHOT_WIDTH, 1, format)).not.toThrow();
      expect(() => assertScreenshotRasterLimits(1, MAX_SCREENSHOT_HEIGHT, format)).not.toThrow();
    }
  });

  it("rejects widths past 65408 and heights past 65532", () => {
    for (const format of ["png", "jpeg", "webp"] as const) {
      expect(() => assertScreenshotRasterLimits(MAX_SCREENSHOT_WIDTH + 1, 1, format)).toThrow(
        "exceeds the 65408x65532 px raster limit",
      );
      expect(() => assertScreenshotRasterLimits(1, MAX_SCREENSHOT_HEIGHT + 1, format)).toThrow(
        "exceeds the 65408x65532 px raster limit",
      );
      expect(() => assertScreenshotRasterLimits(Number.NaN, 1, format)).toThrow(
        "exceeds the 65408x65532 px raster limit",
      );
      expect(() => assertScreenshotRasterLimits(1, Number.POSITIVE_INFINITY, format)).toThrow(
        "exceeds the 65408x65532 px raster limit",
      );
    }
  });

  it("still enforces the total pixel cap and WebP caps", () => {
    expect(() => assertScreenshotRasterLimits(65_408, 1_026, "png")).not.toThrow();
    expect(() => assertScreenshotRasterLimits(65_408, 1_027, "png")).toThrow("total raster limit");
    expect(() => assertScreenshotRasterLimits(4_097, 1, "webp")).toThrow(
      "WebP limits of 4096 px per side",
    );
  });
});
