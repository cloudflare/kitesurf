// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Samples the CPU of the engine's isolates while a page works, and sorts the samples by part of
// the engine. page-run.mjs records, bench.mjs prints.

const SAMPLE_US = 500;
const JOIN_MS = 5;

// The innermost frame that matches decides, so library code counts for the part that called it.
const AREAS = [
  ["bridge", /js::wind_(bridge|v8_host|eval|cc)|wasm-glue\.js|^(js_sys|wasm_bindgen)::/],
  ["wind", /^<?&?(mut )?(wind|regress)::/],
  ["paint", /^<?(vello|blitz_paint|anyrender|kitesurf_core::paint)/],
  ["text", /^<?(parley|harfrust|skrifa|fontique|read_fonts|swash)/],
  ["layout", /^<?(taffy|stylo_taffy|blitz_dom::layout|kitesurf_core::layout)/],
  ["style", /^<?(style|stylo|selectors|cssparser|blitz_dom::stylo|kitesurf_core::style)\b/],
  ["dom", /^<?(blitz_dom|blitz_html|html5ever|kitesurf_core)/],
  ["dom-shim", /dom-shim\.js/],
  ["page-script", /page\.js/],
];
const IDLE = /^\((idle|program|root)\)$/;

/** Starts a CPU profile of every isolate. @param {URL} inspector @param {Function} connect
 * @param {{follow?: boolean}} [options] `follow` also joins isolates that start later; the first
 * milliseconds of those are missing
 * @returns {Promise<() => Promise<object>>} stops the profiles and returns their summary */
export async function startProfile(inspector, connect, { follow = false } = {}) {
  const clients = new Map();
  async function join() {
    const list = await (await fetch(`http://${inspector.host}/json`)).json();
    for (const { webSocketDebuggerUrl: url } of list) {
      if (clients.has(url)) continue;
      const client = await connect(url);
      clients.set(url, client);
      await client.call("Profiler.enable");
      await client.call("Profiler.setSamplingInterval", { interval: SAMPLE_US });
      await client.call("Profiler.start");
    }
  }
  await join();
  let following = follow;
  const joined = (async () => {
    while (following) {
      // An isolate can end while its profile starts.
      await join().catch(() => {});
      await new Promise((done) => setTimeout(done, JOIN_MS));
    }
  })();
  return async () => {
    following = false;
    await joined;
    // Without a prototype, because functions can have names such as `toString`.
    const table = () => Object.create(null);
    const summary = { total: 0, isolates: 0, areas: table(), self: table(), inclusive: table() };
    for (const client of clients.values()) {
      const stopped = client.call("Profiler.stop");
      const { profile } = follow ? await stopped.catch(() => ({})) : await stopped;
      if (!profile) continue;
      summary.isolates++;
      addProfile(summary, profile);
      client.close();
    }
    return summary;
  };
}

function frameName({ functionName, url }) {
  const name = (functionName || "(anonymous)").replace(/\[[0-9a-f]+\]|::h[0-9a-f]{16}$/g, "");
  return url.startsWith("wasm:") || !url ? name : `${name} @${url.split("/").pop()}`;
}

function addProfile(summary, { nodes }) {
  const byId = new Map(nodes.map((node) => [node.id, node]));
  const parents = new Map(
    nodes.flatMap(({ id, children }) => (children ?? []).map((c) => [c, id])),
  );
  const add = (table, key, count) => (table[key] = (table[key] ?? 0) + count);
  for (const { id, hitCount, callFrame } of nodes) {
    if (!hitCount || IDLE.test(callFrame.functionName)) continue;
    const stack = [];
    for (let at = id; at !== undefined; at = parents.get(at)) {
      stack.push(frameName(byId.get(at).callFrame));
    }
    summary.total += hitCount;
    add(summary.self, stack[0], hitCount);
    for (const name of new Set(stack)) add(summary.inclusive, name, hitCount);
    const areas = stack.map((name) => AREAS.find(([, pattern]) => pattern.test(name))?.[0]);
    add(summary.areas, areas.find(Boolean) ?? "other", hitCount);
  }
}
