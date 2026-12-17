// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Verifies that every page in a merged Khronos WebGL CTS report passed.

import { readFileSync } from "node:fs";
import { resolve } from "node:path";

const reportIdx = process.argv.indexOf("--report");
const summaryIdx = process.argv.indexOf("--summary");
if (reportIdx === -1 || !process.argv[reportIdx + 1]) {
  throw new Error("usage: webgl-cts-gate.mjs --report <report.json> [--summary <summary.txt>]");
}

const report = JSON.parse(readFileSync(resolve(process.argv[reportIdx + 1]), "utf8"));
if (summaryIdx !== -1 && process.argv[summaryIdx + 1]) {
  process.stdout.write(readFileSync(resolve(process.argv[summaryIdx + 1]), "utf8"));
}

if (report.failed > 0 || report.timeout > 0 || report.error > 0) {
  console.error(
    `WebGL CTS gate failed: ${report.passed}/${report.total} passed (${report.failed} failed, ${report.timeout} timeout, ${report.error} error)`,
  );
  process.exit(1);
}
