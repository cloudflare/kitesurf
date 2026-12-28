// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

/** @returns {string} */
export const ms = (value) => (value >= 100 ? value.toFixed(0) : value.toFixed(1));
/** @returns {string} */
export const mb = (bytes) => (bytes / 1e6).toFixed(bytes < 1e6 ? 2 : 1);

/** @returns {string} */
export const table = (head, rows) =>
  [head, head.map(() => "---"), ...rows].map((row) => `| ${row.join(" | ")} |`).join("\n");
