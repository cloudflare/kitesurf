// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// node page-run.mjs <speedometer> <engine dist> <page> <load | insert> [rounds] [--profile]
// Loads one page in the engine on workerd. Prints one line of JSON with the wall time and the CPU
// time of workerd for each round, for the load and for the work on the page.

import { startEngine } from "../engine-server/server.mjs";
import { connect } from "./cdp.mjs";
import { cpuMs } from "./cpu.mjs";
import { startProfile } from "./page-profile.mjs";
import { PAGES, servePages } from "./pages.mjs";

const [root, dist, name, mode, rounds = "5", profiled] = process.argv.slice(2);
const page = PAGES[name];
if (!page) throw new Error("unknown page: " + name);
const TIMEOUT_MS = 60_000;

const wasmBytes = (stats) => stats.bridge?.swapAlloc?.peakLiveBytes ?? 0;

async function evaluate(client, expression) {
  const reply = await client.call("Runtime.evaluate", { expression, returnByValue: true });
  if (reply.exceptionDetails) {
    throw new Error(reply.exceptionDetails.exception?.description ?? reply.exceptionDetails.text);
  }
  return reply.result.value;
}

async function until(client, condition, what) {
  const deadline = performance.now() + TIMEOUT_MS;
  while (!(await evaluate(client, condition))) {
    if (performance.now() > deadline) {
      const problems = client.events
        .filter(({ params }) => !JSON.stringify(params).includes("kitesurf-fonts"))
        .filter(({ method }) => /exceptionThrown|consoleAPICalled/.test(method))
        .map(({ params }) =>
          JSON.stringify(
            params.exceptionDetails?.exception?.description ??
              params.args?.map((a) => a.value ?? a.description),
          ).slice(0, 400),
        );
      throw new Error(`${name} (${mode}) was not ${what}: ${problems.slice(0, 4).join("\n")}`);
    }
    await new Promise((done) => setTimeout(done, 5));
  }
}

const server = await servePages(root);
const { miniflare, url } = await startEngine({
  dist,
  port: 0,
  inspectorPort: profiled ? 0 : undefined,
  handleStructuredLogs({ level, message }) {
    if (process.env.DEBUG_ENGINE) console.error(level, message.slice(0, 600));
  },
});
const profiles = [];
const phases = { load: { wall: [], cpu: [] }, work: { wall: [], cpu: [] } };
function record(phase, [wall, cpu]) {
  const now = [performance.now(), cpuMs()];
  phases[phase].wall.push(now[0] - wall);
  phases[phase].cpu.push(now[1] - cpu);
  return now;
}
try {
  const client = await connect(`ws://127.0.0.1:${url.port}/devtools/page/bench`);
  await client.call("Runtime.enable");
  await client.call("Page.enable");
  const target = new URL(page.path, `http://127.0.0.1:${server.address().port}`);
  if (mode === "insert") target.searchParams.set("insert", "1");
  // Some apps have their controls in the markup, so those do not show that the scripts ran.
  const loaded = mode === "insert" ? "globalThis.__inserted" : `document.readyState === "complete"`;
  for (let i = 0; i < Number(rounds); i++) {
    client.events.length = 0;
    const start = [performance.now(), cpuMs()];
    const { errorText } = await client.call("Page.navigate", { url: target.href });
    if (errorText) throw new Error(errorText);
    await until(client, `(${loaded}) && ${page.ready}`, "ready");
    const ready = record("load", start);
    const stop = profiled && (await startProfile(await miniflare.getInspectorURL(), connect));
    await evaluate(client, page.work);
    await until(client, page.done, "done");
    record("work", ready);
    if (stop) profiles.push(await stop());
  }
  const { byTarget } = await client.call("Kitesurf.getMemoryStats", {});
  const memoryBytes = Math.max(...Object.values(byTarget).map(wasmBytes));
  console.log(JSON.stringify({ name, mode, phases, memoryBytes, profiles }));
  client.close();
} finally {
  await miniflare.dispose();
  server.closeAllConnections();
  server.close();
}
