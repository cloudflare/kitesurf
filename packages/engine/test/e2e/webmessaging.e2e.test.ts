// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// BroadcastChannel name isolation, and the registry a same-origin child shares with its
// embedder.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const EMPTY_PAGE = "<!doctype html><html><body></body></html>";

test("BroadcastChannel only reaches channels with the same name", async ({ page }) => {
  await setContent(page, EMPTY_PAGE);
  const seen = await page.evaluate(async () => {
    const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
    const sameName = new BroadcastChannel("same-name");
    const otherName = new BroadcastChannel("other-name");
    const sender = new BroadcastChannel("same-name");
    const events: string[] = [];
    sameName.onmessage = (event: MessageEvent) => events.push(`same:${event.data}`);
    otherName.onmessage = (event: MessageEvent) => events.push(`other:${event.data}`);

    sender.postMessage("ping");
    await wait(150);

    sender.close();
    sameName.close();
    otherName.close();
    return events;
  });

  // Negative control: the same origin alone must not share a bucket, and the sender never
  // receives its own post.
  expect(seen).toEqual(["same:ping"]);
});

test("a same-origin frame shares BroadcastChannel and an opaque frame stays isolated", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><body>
      <iframe id="same" srcdoc="<body></body>"></iframe>
      <iframe id="opaque" sandbox srcdoc="<body></body>"></iframe>
    </body>`,
  );

  const result = await page.evaluate(async () => {
    const frameOf = (iframe: HTMLIFrameElement): Window => {
      if (!iframe.contentWindow) throw new Error("frame window missing");
      return iframe.contentWindow;
    };
    const same = frameOf(document.getElementById("same") as HTMLIFrameElement);
    const opaque = frameOf(document.getElementById("opaque") as HTMLIFrameElement);
    const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
    const seen: unknown[] = [];
    const top = new BroadcastChannel("frame-origin");
    top.onmessage = (event) => {
      seen.push(event.data);
    };
    // The facade stamps the owning iframe on each channel so a detached frame's channel stops
    // delivering, so it exposes a subclass rather than the realm's constructor itself.
    const FrameBroadcastChannel = Reflect.get(same, "BroadcastChannel") as typeof BroadcastChannel;
    const frameChannel = new FrameBroadcastChannel("frame-origin");
    frameChannel.postMessage({ from: "frame" });
    await wait(200);
    frameChannel.close();
    top.close();
    return {
      sharesPrototype: FrameBroadcastChannel.prototype instanceof BroadcastChannel,
      seen,
      opaqueChannelType: typeof Reflect.get(opaque, "BroadcastChannel"),
    };
  });

  expect(result.sharesPrototype).toBe(true);
  expect(result.seen).toEqual([{ from: "frame" }]);
  // Negative control: an opaque child gets its own origin, so it exposes no channel
  // that could reach the embedder's registry.
  expect(result.opaqueChannelType).toBe("undefined");
}, 60_000);
