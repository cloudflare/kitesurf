// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Site scripts are untrusted: they run only while the system stops every connection to outside.

import { spawnSync } from "node:child_process";
import dns from "node:dns/promises";
import net from "node:net";

import { root } from "./files.mjs";

const MARK = "GALE_BENCH_OFFLINE";
const PROBE = { host: "1.1.1.1", port: 443, timeout: 1500 };

/** Restarts this program where only connections to this machine work. @returns {void} */
export function goOffline() {
  if (process.env[MARK]) return;
  if (process.platform !== "darwin") return;
  const run = spawnSync(
    "sandbox-exec",
    [
      "-f",
      `${root}lib/offline.sb`,
      process.execPath,
      ...process.execArgv,
      ...process.argv.slice(1),
    ],
    { stdio: "inherit", env: { ...process.env, [MARK]: "1" } },
  );
  process.exit(run.status ?? 1);
}

const connects = () =>
  new Promise((resolve) => {
    const socket = net.connect(PROBE);
    const end = (answer) => {
      socket.destroy();
      resolve(answer);
    };
    socket.setTimeout(PROBE.timeout, () => end(false));
    socket.on("connect", () => end(true));
    socket.on("error", () => end(false));
  });

let checked = null;
/**
 * Throws unless a connection to outside really fails. Every visit to a site asks this first.
 * @returns {Promise<void>}
 */
export function mustBeOffline() {
  checked ??= (async () => {
    const reached =
      (await connects()) ||
      (await dns.lookup("example.com").then(
        () => connects(),
        () => false,
      ));
    if (reached) throw new Error("the network is reachable: site scripts must not run");
  })();
  return checked;
}
