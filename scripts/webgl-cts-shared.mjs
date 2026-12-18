// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Shared Khronos WebGL Conformance Test Suite list expansion and filtering helpers.

import { existsSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

// Expands a Khronos CTS test list (`00_test_list.txt`) for WebGL `version` (1 or 2).
export function expandTestList(ctsRoot, relFile, version) {
  const full = resolve(ctsRoot, relFile);
  if (!existsSync(full)) return [];
  const dir = dirname(relFile);
  const out = [];
  for (const raw of readFileSync(full, "utf8").split(/\r?\n/)) {
    const entry = parseListLine(raw, version);
    if (!entry) continue;
    const joined = dir === "." ? entry : join(dir, entry).replaceAll("\\", "/");
    if (joined.endsWith(".txt")) out.push(...expandTestList(ctsRoot, joined, version));
    else if (joined.includes(".html")) out.push(joined);
  }
  return out;
}

function parseListLine(raw, version) {
  const trimmed = raw.trim();
  if (!trimmed || trimmed.startsWith("#") || trimmed.startsWith(";") || trimmed.startsWith("//")) {
    return null;
  }
  const line = trimmed.replace(/\/\/.*$/, "").trim();
  if (!line) return null;
  const toks = line.split(/\s+/);
  let minVer = 1;
  let maxVer = 99;
  let pathTok = "";
  for (let i = 0; i < toks.length; i++) {
    if (toks[i] === "--min-version" && i + 1 < toks.length) minVer = Number.parseFloat(toks[++i]);
    else if (toks[i] === "--max-version" && i + 1 < toks.length) {
      maxVer = Number.parseFloat(toks[++i]);
    } else if (!toks[i].startsWith("--")) pathTok = toks[i];
  }
  if (!pathTok || version < minVer || version > maxVer) return null;
  return pathTok;
}

// Selects tests matching any prefix in `prefixes` and applies deterministic modulo sharding.
export function selectBucketTests(allTests, prefixes, shardIdx, shardCount) {
  const filtered =
    prefixes.length === 0
      ? allTests
      : allTests.filter((test) => prefixes.some((prefix) => test.startsWith(prefix)));
  if (shardCount <= 1) return filtered;
  return filtered.filter((_, idx) => idx % shardCount === shardIdx);
}

// Appends `webglVersion=1|2` unless the test path already specifies it.
export function withWebglVersion(testPath, version) {
  if (testPath.includes("webglVersion=")) return testPath;
  const sep = testPath.includes("?") ? "&" : "?";
  return `${testPath}${sep}webglVersion=${version}`;
}
