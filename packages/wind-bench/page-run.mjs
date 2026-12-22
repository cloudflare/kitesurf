// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// node page-run.mjs <speedometer> <engine dist> <page> <load | insert> [rounds] [--profile]
// Loads one page in the engine on workerd. Prints one line of JSON with the wall time and the CPU
// time of workerd for each round, for the load and for the work on the page.

import { readFileSync, readdirSync } from "node:fs";
import { startEngine } from "../engine-server/server.mjs";
import { startProfile } from "./page-profile.mjs";
import { PAGES, servePages } from "./pages.mjs";

const [root, dist, name, mode, rounds = "5", profiled] = process.argv.slice(2);
const page = PAGES[name];
if (!page) throw new Error("unknown page: " + name);
const TIMEOUT_MS = 60_000;

/** The CPU time of all workerd processes that this one started, in milliseconds. Linux only. */
function cpuMs() {
  if (process.platform !== "linux") return performance.now();
  let ticks = 0;
  for (const pid of readdirSync("/proc").filter((entry) => /^\d+$/.test(entry))) {
    let stat;
    try {
      stat = readFileSync(`/proc/${pid}/stat`, "utf8");
    } catch {
      continue;
    }
    const fields = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
    if (stat.includes("(workerd)") && Number(fields[1]) === process.pid) {
      ticks += Number(fields[11]) + Number(fields[12]);
    }
  }
  if (!ticks) throw new Error("no workerd process found");
  return ticks * 10;
}

const wasmBytes = (stats) => stats.bridge?.swapAlloc?.peakLiveBytes ?? 0;

async function connect(url) {
  const socket = new WebSocket(url);
  await new Promise((done, fail) => {
    socket.onopen = done;
    socket.onerror = () => fail(new Error("cannot connect to " + url));
  });
  const pending = new Map();
  const events = [];
  let id = 0;
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    if (!message.id) return void events.push(message);
    const { done, fail } = pending.get(message.id);
    pending.delete(message.id);
    if (message.error) fail(new Error(message.error.message));
    else done(message.result);
  };
  const call = (method, params = {}) =>
    new Promise((done, fail) => {
      pending.set(++id, { done, fail });
      socket.send(JSON.stringify({ id, method, params }));
    });
  return { call, events, close: () => socket.close() };
}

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
