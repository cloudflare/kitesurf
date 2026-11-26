// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { test } from "node:test";

import { createTestdriverBridge } from "./wpt-testdriver.mjs";

const MOD_CTRL = 2;
const MOD_META = 4;
const MOD_SHIFT = 8;

/** @param {string} keys */
function createHarness(keys) {
  const events = [];
  let queued = [{ id: 1, action: "send_keys", args: { keys } }];
  const page = {
    async evaluate(source) {
      if (!source.includes("queue.splice")) return undefined;
      if (queued.length === 0) return null;
      const batch = queued;
      queued = [];
      return JSON.stringify(batch);
    },
  };
  const session = {
    async send(method, params) {
      if (method !== "Input.dispatchKeyEvent") return;
      events.push(`${params.type} ${params.key} mods=${params.modifiers}`);
    },
  };
  return { bridge: createTestdriverBridge({ page, session }), events };
}

test("send_keys releases a held modifier before the final keyup", async () => {
  const { bridge, events } = createHarness("\uE03Dv");
  await bridge.drain();
  assert.deepEqual(events, [
    `keyDown Meta mods=${MOD_META}`,
    `keyDown v mods=${MOD_META}`,
    `keyUp Meta mods=0`,
    `keyUp v mods=${MOD_META}`,
  ]);
});

test("send_keys releases Control before the final keyup", async () => {
  const { bridge, events } = createHarness("\uE009v");
  await bridge.drain();
  assert.deepEqual(events, [
    `keyDown Control mods=${MOD_CTRL}`,
    `keyDown v mods=${MOD_CTRL}`,
    `keyUp Control mods=0`,
    `keyUp v mods=${MOD_CTRL}`,
  ]);
});

test("send_keys leaves a plain keyup last so the next subtest starts clean", async () => {
  const { bridge, events } = createHarness("a");
  await bridge.drain();
  assert.deepEqual(events, ["keyDown a mods=0", "char a mods=0", "keyUp a mods=0"]);
});

test("send_keys still releases a lone modifier after its keydown", async () => {
  const { bridge, events } = createHarness("\uE008");
  await bridge.drain();
  assert.deepEqual(events, [`keyDown Shift mods=${MOD_SHIFT}`, "keyUp Shift mods=0"]);
});
