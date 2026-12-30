// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// MIME essence, charset and DOMParser type helpers shared by the engine and page isolate.

import { test } from "node:test";
import assert from "node:assert/strict";

import {
  extractMimeType,
  mediaTypeEssence,
  mimeCharset,
  mimeEssence,
  mimeMediaType,
  normalizeBlobType,
  parseMimeTypeEssence,
  pickDomParserMime,
  serializeMimeType,
} from "../src/mime.ts";

test("parseMimeTypeEssence parses one value and rejects lists", () => {
  assert.equal(parseMimeTypeEssence(" Text/HTML ; charset=utf-8"), "text/html");
  assert.equal(parseMimeTypeEssence("text/plain;garbage"), "text/plain");
  assert.equal(parseMimeTypeEssence("text/plain,"), null);
  assert.equal(parseMimeTypeEssence("text /plain"), null);
  assert.equal(parseMimeTypeEssence("*/*"), null);
  assert.equal(parseMimeTypeEssence(""), null);
});

test("mimeEssence takes the last valid list value", () => {
  assert.equal(mimeEssence("text/plain, application/json; charset=utf-8"), "application/json");
  assert.equal(mimeEssence("*/*"), "");
  assert.equal(mimeEssence(null), "");
});

test("media type helpers strip parameters and normalise case", () => {
  assert.equal(mimeMediaType(" Text/HTML ; charset=utf-8"), "Text/HTML");
  assert.equal(mimeMediaType(null), "");
  assert.equal(mediaTypeEssence(" Text/HTML ; charset=utf-8"), "text/html");
  assert.equal(mediaTypeEssence("   "), null);
  assert.equal(mediaTypeEssence(" ; x"), null);
});

test("pickDomParserMime maps supported types and falls back to text/html", () => {
  assert.equal(pickDomParserMime("text/html"), "text/html");
  assert.equal(pickDomParserMime("application/xhtml+xml; charset=utf-8"), "application/xhtml+xml");
  assert.equal(pickDomParserMime("image/svg+xml"), "image/svg+xml");
  assert.equal(pickDomParserMime("application/xml"), "application/xml");
  assert.equal(pickDomParserMime("text/xml"), "application/xml");
  assert.equal(pickDomParserMime("application/json"), "text/html");
  assert.equal(pickDomParserMime(null), "text/html");
});

test("mimeCharset extracts quoted and bare charset parameters", () => {
  assert.equal(mimeCharset('text/html; charset="UTF-8"'), "UTF-8");
  assert.equal(mimeCharset("text/html;charset=utf-8"), "utf-8");
  assert.equal(mimeCharset("text/html"), null);
  assert.equal(mimeCharset(null), null);
});

test("extractMimeType keeps the last valid value and carries same-essence charset", () => {
  assert.equal(
    extractMimeType('text/plain; charset="utf-8", text/plain'),
    "text/plain;charset=utf-8",
  );
  assert.equal(extractMimeType("*/*, text/html"), "text/html");
  assert.equal(extractMimeType(""), "");
  assert.equal(serializeMimeType(' Text/HTML ; Charset="UTF-8"'), "text/html;charset=UTF-8");
  assert.equal(serializeMimeType('text/html; charset="utf 8"'), 'text/html;charset="utf 8"');
});

test("normalizeBlobType rejects controls and non-ASCII", () => {
  assert.equal(normalizeBlobType("Text/HTML"), "text/html");
  assert.equal(normalizeBlobType("text/\u0001html"), "");
  assert.equal(normalizeBlobType("text/\u00e9"), "");
});
