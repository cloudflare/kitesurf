// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { openCdpWireSession } from "./cdp-wire";
import { engine, expect, test } from "./harness";

const PAGE = "https://ks.invalid/__fixtures/events.html";

interface Reply {
  result?: { targetId: string; sessionId: string; targetInfos: Array<{ url: string }> };
  error?: { message: string };
}

test("a command for a detached session fails and leaves the other tab alone", async () => {
  const { ws, next } = await openCdpWireSession(engine);
  let id = 0;
  const send = async (method: string, params: object = {}, sessionId?: string) => {
    ws.send(JSON.stringify({ id: ++id, method, params, sessionId }));
    return (await next()) as Reply;
  };
  const { targetId } = (await send("Target.createTarget", { url: "about:blank" })).result!;
  const attached = await send("Target.attachToTarget", { targetId, flatten: true });
  const { sessionId } = attached.result!;
  await send("Page.navigate", { url: PAGE }, sessionId);
  await send("Target.detachFromTarget", { sessionId });

  const failure = { message: "Session with given id not found." };
  for (const [method, params] of [
    ["Page.navigate", { url: `${PAGE}?taken` }],
    ["Runtime.evaluate", { expression: "location.href" }],
    ["DOM.getDocument", {}],
  ] as const) {
    expect(await send(method, params, sessionId)).toMatchObject({ error: failure });
  }
  const { targetInfos } = (await send("Target.getTargets")).result!;
  expect(targetInfos.filter(({ url }) => url.includes("taken"))).toEqual([]);
  expect(targetInfos.map(({ url }) => url)).toContain(PAGE);
  ws.close();
});
