// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { readFileSync, readdirSync } from "node:fs";

/** The fields of /proc/<pid>/stat after the name, for each workerd that this process started. */
function* workerdStats() {
  for (const pid of readdirSync("/proc").filter((entry) => /^\d+$/.test(entry))) {
    let stat;
    try {
      stat = readFileSync(`/proc/${pid}/stat`, "utf8");
    } catch {
      continue;
    }
    const fields = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
    if (stat.includes("(workerd)") && Number(fields[1]) === process.pid) yield { pid, fields };
  }
}

/** The workerd processes that this process started. Linux only. @returns {string[]} */
export function workerdPids() {
  return process.platform === "linux" ? [...workerdStats()].map(({ pid }) => pid) : [];
}

/** The CPU time of workerd in milliseconds: of the given processes, or of all that this process
 * started. Linux only. @param {string[]} [pids] @returns {number} */
export function cpuMs(pids) {
  if (process.platform !== "linux") return performance.now();
  const stats = [...workerdStats()].filter(({ pid }) => !pids || pids.includes(pid));
  if (!stats.length) throw new Error("no workerd process found");
  const ticks = stats.reduce((sum, { fields }) => sum + Number(fields[11]) + Number(fields[12]), 0);
  return ticks * 10;
}
