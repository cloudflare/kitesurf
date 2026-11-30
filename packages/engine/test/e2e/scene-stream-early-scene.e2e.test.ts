// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A navigation returns only once the document's scripts have run, so a scene stream gets the
// document's first frame from before them: here, before a parser script repaints the page.

import { expect, test } from "./harness";
import { env } from "cloudflare:test";

const WIDTH = 320;
const HEIGHT = 240;
const OP_RETAIN_FRAME = 15;

async function centerPixel(frame: Uint8Array): Promise<number[]> {
  const view = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
  const scene = frame.subarray(11);
  const input = new Uint8Array(8 + scene.length);
  new DataView(input.buffer).setUint32(0, view.getUint32(3, true), true);
  new DataView(input.buffer).setUint32(4, 1, true);
  input.set(scene, 8);
  const response = await env.SCENE_HOST_WASM.fetch(
    `https://scene-host.invalid/${OP_RETAIN_FRAME}`,
    {
      method: "POST",
      body: input.buffer,
    },
  );
  const pixels = new Uint8Array(await response.arrayBuffer()).subarray(8);
  const offset = ((HEIGHT / 2) * WIDTH + WIDTH / 2) * 4;
  return [...pixels.subarray(offset, offset + 3)];
}

test("a scene stream's first frame of a document shows it before its scripts ran", async ({
  page,
  cdpSession,
}) => {
  const frames: Uint8Array[] = [];
  cdpSession.on("Kitesurf.sceneFrame", (event) => {
    const bytes = Uint8Array.from(atob(event.data), (char) => char.charCodeAt(0));
    if (bytes[0] === 2 && new TextDecoder().decode(bytes.subarray(11)).includes("sceneReset")) {
      frames.length = 0;
    }
    if (bytes[0] === 3) {
      frames.push(bytes);
      void cdpSession.send("Kitesurf.sceneFrameAck", {
        seq: new DataView(bytes.buffer, bytes.byteOffset).getUint32(3, true),
        painted: true,
      });
    }
  });
  await page.setViewport({ width: WIDTH, height: HEIGHT });
  await cdpSession.send("Kitesurf.startSceneStream", {
    width: WIDTH,
    height: HEIGHT,
    fps: 30,
    allowPartial: false,
  });
  try {
    const html = `<body style="margin:0;background:rgb(0,0,255)">
      <script>document.body.style.background = "rgb(255,0,0)";</script>`;
    await cdpSession.send("Page.navigate", {
      url: `data:text/html;charset=utf-8,${encodeURIComponent(html)}`,
    });
    await expect.poll(() => frames.length).toBeGreaterThan(0);
    expect(await centerPixel(frames[0]!)).toEqual([0, 0, 255]);
    await expect
      .poll(async () => {
        const last = frames.at(-1);
        return last ? centerPixel(last) : null;
      })
      .toEqual([255, 0, 0]);
  } finally {
    await cdpSession.send("Kitesurf.stopSceneStream");
  }
});
