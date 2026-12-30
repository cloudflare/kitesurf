// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it } from "vitest";
import { parseWebVtt } from "../src/webvtt.js";

it("parses cue ids, timestamps, settings, and payload lines", () => {
  const cues = parseWebVtt(
    [
      "WEBVTT",
      "",
      "00:00:00.000 --> 00:00:01.000 align:start",
      "first",
      "",
      "foobar",
      "01:00:00.000 --> 01:00:00.001",
      "second",
      "line",
    ].join("\n"),
  );
  expect(cues).not.toBeNull();
  if (cues === null) return;
  expect(cues).toHaveLength(2);
  expect(cues[0]).toEqual({ id: "", startTime: 0, endTime: 1, text: "first" });
  expect(cues[1].id).toBe("foobar");
  expect(cues[1].startTime).toBe(3600);
  expect(cues[1].endTime).toBeCloseTo(3600.001, 6);
  expect(cues[1].text).toBe("second\nline");
});

it("accepts a BOM and CRLF line endings, and an unterminated final block", () => {
  const cues = parseWebVtt("\uFEFFWEBVTT\r\n\r\n00:00:00.000 --> 00:00:01.000\r\nlast");
  expect(cues).toEqual([{ id: "", startTime: 0, endTime: 1, text: "last" }]);
});

it("rejects a file without the WEBVTT header", () => {
  expect(parseWebVtt("00:00:00.000 --> 00:00:01.000\ntext")).toBeNull();
});

it("skips non-cue blocks and malformed timing lines", () => {
  const cues = parseWebVtt(
    [
      "WEBVTT",
      "",
      "NOTE a comment",
      "that is not a cue",
      "",
      "broken",
      "00:00:00.000 -> 00:00:01.000",
      "ignored",
      "",
      "00:00:02.000 --> 00:00:03.000",
      "kept",
    ].join("\n"),
  );
  expect(cues).toEqual([{ id: "", startTime: 2, endTime: 3, text: "kept" }]);
});

it("keeps every parsed cue", () => {
  const blocks: string[] = ["WEBVTT", ""];
  for (let i = 0; i < 10_001; i++) {
    blocks.push("00:00:00.000 --> 00:00:01.000", "text", "");
  }
  const cues = parseWebVtt(blocks.join("\n"));
  expect(cues).not.toBeNull();
  expect(cues).toHaveLength(10_001);
});

it("accepts a large source", () => {
  const oversized = `WEBVTT\n\n00:00:00.000 --> 00:00:01.000\n${"x".repeat(2 * 1024 * 1024)}`;
  expect(oversized.length).toBeGreaterThan(2 * 1024 * 1024);
  expect(parseWebVtt(oversized)).toEqual([
    { id: "", startTime: 0, endTime: 1, text: "x".repeat(2 * 1024 * 1024) },
  ]);
});

it("rejects a cue whose hour field overflows the timestamp sum", () => {
  // The hour field alone is finite, but multiplying it by 3600 is not.
  const hours = "9".repeat(306);
  const cues = parseWebVtt(
    ["WEBVTT", "", `${hours}:00:00.000 --> 00:00:01.000`, "overflow"].join("\n"),
  );
  expect(cues).toEqual([]);
});

it("keeps whitespace-only lines as cue payload text", () => {
  const cues = parseWebVtt(
    ["WEBVTT", "", "00:00:00.000 --> 00:00:01.000", "first", "   ", "second"].join("\n"),
  );
  expect(cues).toEqual([{ id: "", startTime: 0, endTime: 1, text: "first\n   \nsecond" }]);
});

it("starts the next cue when a blank line between cues is missing", () => {
  const cues = parseWebVtt(
    [
      "WEBVTT",
      "",
      "00:00:00.000 --> 00:00:01.000",
      "first",
      "00:00:02.000 --> 00:00:03.000",
      "second",
    ].join("\n"),
  );
  expect(cues).toEqual([
    { id: "", startTime: 0, endTime: 1, text: "first" },
    { id: "", startTime: 2, endTime: 3, text: "second" },
  ]);
});
