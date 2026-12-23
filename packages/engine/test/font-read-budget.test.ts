// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it } from "vitest";
import {
  SandboxOutbound,
  type OutboundProps,
  type SandboxOutboundEnv,
} from "../src/eval/outbound.ts";
import {
  dropConnectionImages,
  dropTargetImages,
  getFontBytes,
  getFontBytesForPage,
  imageStoreStats,
} from "../src/eval/resource-store.ts";
import { inFlightReadBytes, readCappedBudgeted } from "../src/read-capped.ts";

const FONT_BYTES = new Uint8Array([1, 2, 3, 4]);
const FONT_URL = "https://page.test/font.woff2";
const FONT_KEY_HEADER = "x-kitesurf-font-key";
const KEEP_FONT_KEY_HEADER = "x-kitesurf-font-store";
const STORED_FONT_PREFIX = "http://kitesurf-fonts/__stored/";

function fontRequest(headers: Record<string, string> = {}): Request {
  return new Request(FONT_URL, {
    headers: { "x-kitesurf-resource-type": "Font", ...headers },
  });
}

function fontProps(connectionId: string, mainFrameId: string, pageOrigin: string): OutboundProps {
  return {
    connectionId,
    mainFrameId,
    pageOrigin,
    externalOutbound: {
      fetch: async (): Promise<Response> =>
        new Response(FONT_BYTES, {
          headers: { "access-control-allow-origin": "*" },
        }),
    },
  };
}

function storedRequest(key: string, headers: Record<string, string> = {}): Request {
  return new Request(STORED_FONT_PREFIX + key, { headers });
}

async function storeFont(
  connectionId: string,
  mainFrameId: string,
  pageOrigin: string,
): Promise<string> {
  const response = await SandboxOutbound.handle(
    {} as SandboxOutboundEnv,
    fontProps(connectionId, mainFrameId, pageOrigin),
    fontRequest({ [KEEP_FONT_KEY_HEADER]: "1" }),
  );
  const key = response.headers.get(FONT_KEY_HEADER) ?? "";
  expect(key).toMatch(/^[0-9]+$/);
  await response.arrayBuffer();
  return key;
}

async function readStored(
  props: OutboundProps | undefined,
  key: string,
  headers: Record<string, string> = {},
): Promise<Response> {
  return SandboxOutbound.handle({} as SandboxOutboundEnv, props, storedRequest(key, headers));
}

it("releases the charge of a capped read whose replay is never read", async () => {
  const body = new ReadableStream<Uint8Array>({
    pull: (c) => c.enqueue(new Uint8Array(1024)),
  });
  const got = await readCappedBudgeted(body, 2048, "font-read-abandoned");
  expect([got.failure, inFlightReadBytes()]).toEqual(["cap", 0]);
  await got.rest?.cancel();
});

it("charges the shared budget while a font body is in flight", async () => {
  let release: (() => void) | null = null;
  const body = new ReadableStream<Uint8Array>({
    start(c) {
      c.enqueue(new Uint8Array(256).fill(7));
    },
    async pull(c) {
      await new Promise<void>((r) => (release = r));
      c.close();
    },
  });
  const pending = SandboxOutbound.handle(
    {} as SandboxOutboundEnv,
    {
      connectionId: "font-read-budget",
      pageOrigin: "https://page.test",
      externalOutbound: { fetch: async () => new Response(body) },
    },
    new Request("https://page.test/f.woff2", {
      headers: { "x-kitesurf-resource-type": "Font" },
    }),
  );
  await expect.poll(() => inFlightReadBytes()).toBe(256);
  release!();
  await pending;
  expect(inFlightReadBytes()).toBe(0);
});

it("stores an author font only when the request asks for a key", async () => {
  const connectionId = "font-store-gate";
  const mainFrameId = "frame-a";
  const pageOrigin = "https://page.test";
  const before = imageStoreStats();
  try {
    const response = await SandboxOutbound.handle(
      {} as SandboxOutboundEnv,
      fontProps(connectionId, mainFrameId, pageOrigin),
      fontRequest(),
    );
    expect(response.status).toBe(200);
    expect(response.headers.get(FONT_KEY_HEADER)).toBeNull();
    expect(new Uint8Array(await response.arrayBuffer())).toEqual(FONT_BYTES);
    expect(imageStoreStats()).toEqual(before);
  } finally {
    dropTargetImages(connectionId, mainFrameId);
  }
});

it("stores a requested author font for the renderer and its page", async () => {
  const connectionId = "font-store-key";
  const mainFrameId = "frame-b";
  const pageOrigin = "https://page.test";
  try {
    const key = await storeFont(connectionId, mainFrameId, pageOrigin);
    expect(getFontBytes(BigInt(key), connectionId)).toEqual(FONT_BYTES);
    expect(getFontBytesForPage(BigInt(key), connectionId, mainFrameId, pageOrigin)).toEqual(
      FONT_BYTES,
    );
  } finally {
    dropTargetImages(connectionId, mainFrameId);
  }
});

it("serves a stored font to the sealed target and origin that stored it", async () => {
  const connectionId = "font-readback-ok";
  const mainFrameId = "frame-readback-ok";
  const pageOrigin = "https://page.test";
  try {
    const key = await storeFont(connectionId, mainFrameId, pageOrigin);
    const response = await readStored({ connectionId, mainFrameId, pageOrigin }, key);
    expect(response.status).toBe(200);
    expect(new Uint8Array(await response.arrayBuffer())).toEqual(FONT_BYTES);
  } finally {
    dropTargetImages(connectionId, mainFrameId);
  }
});

it("refuses a stored font to another origin on the same connection and target", async () => {
  const connectionId = "font-readback-origin";
  const mainFrameId = "frame-readback-origin";
  const pageOrigin = "https://page.test";
  try {
    const key = await storeFont(connectionId, mainFrameId, pageOrigin);
    const response = await readStored(
      { connectionId, mainFrameId, pageOrigin: "https://other.test" },
      key,
    );
    expect(response.status).toBe(404);
  } finally {
    dropTargetImages(connectionId, mainFrameId);
  }
});

it("refuses a stored font to another target on the same connection and origin", async () => {
  const connectionId = "font-readback-target";
  const mainFrameId = "frame-readback-target";
  const pageOrigin = "https://page.test";
  try {
    const key = await storeFont(connectionId, mainFrameId, pageOrigin);
    const response = await readStored(
      { connectionId, mainFrameId: "frame-other", pageOrigin },
      key,
    );
    expect(response.status).toBe(404);
  } finally {
    dropTargetImages(connectionId, mainFrameId);
  }
});

it("refuses an unsealed readback even with forged identity headers", async () => {
  const connectionId = "font-readback-unsealed";
  const mainFrameId = "frame-readback-unsealed";
  const pageOrigin = "https://page.test";
  try {
    const key = await storeFont(connectionId, mainFrameId, pageOrigin);
    const response = await readStored(undefined, key, {
      "x-kitesurf-connection-id": connectionId,
      "x-kitesurf-frame-id": mainFrameId,
      "x-kitesurf-page-origin": pageOrigin,
    });
    expect(response.status).toBe(404);
  } finally {
    dropTargetImages(connectionId, mainFrameId);
  }
});

it("refuses a sealed readback narrowed to an opaque origin", async () => {
  const connectionId = "font-readback-null-header";
  const mainFrameId = "frame-readback-null-header";
  const pageOrigin = "https://page.test";
  try {
    const key = await storeFont(connectionId, mainFrameId, pageOrigin);
    const response = await readStored({ connectionId, mainFrameId, pageOrigin }, key, {
      "x-kitesurf-page-origin": "null",
    });
    expect(response.status).toBe(404);
  } finally {
    dropTargetImages(connectionId, mainFrameId);
  }
});

it("refuses a sealed readback with an empty connection or origin", async () => {
  const connectionId = "font-readback-empty";
  const mainFrameId = "frame-readback-empty";
  const pageOrigin = "https://page.test";
  try {
    const key = await storeFont(connectionId, mainFrameId, pageOrigin);
    expect((await readStored({ connectionId: "", mainFrameId, pageOrigin }, key)).status).toBe(404);
    expect((await readStored({ connectionId, mainFrameId, pageOrigin: "" }, key)).status).toBe(404);
  } finally {
    dropTargetImages(connectionId, mainFrameId);
  }
});

it("keeps an opaque-origin font for the renderer but refuses readback", async () => {
  const connectionId = "font-readback-opaque";
  const mainFrameId = "frame-readback-opaque";
  try {
    const key = await storeFont(connectionId, mainFrameId, "");
    expect(getFontBytes(BigInt(key), connectionId)).toEqual(FONT_BYTES);
    const response = await readStored({ connectionId, mainFrameId, pageOrigin: "" }, key);
    expect(response.status).toBe(404);
  } finally {
    dropTargetImages(connectionId, mainFrameId);
  }
});

it("refuses a malformed stored font key", async () => {
  const connectionId = "font-readback-malformed";
  const mainFrameId = "frame-readback-malformed";
  const pageOrigin = "https://page.test";
  const response = await readStored({ connectionId, mainFrameId, pageOrigin }, "abc");
  expect(response.status).toBe(404);
});

it("refuses readback after the target is dropped", async () => {
  const connectionId = "font-readback-dropped-target";
  const mainFrameId = "frame-readback-dropped-target";
  const pageOrigin = "https://page.test";
  try {
    const key = await storeFont(connectionId, mainFrameId, pageOrigin);
    dropTargetImages(connectionId, mainFrameId);
    const response = await readStored({ connectionId, mainFrameId, pageOrigin }, key);
    expect(response.status).toBe(404);
  } finally {
    dropTargetImages(connectionId, mainFrameId);
  }
});

it("refuses readback after the connection is dropped", async () => {
  const connectionId = "font-readback-dropped-connection";
  const mainFrameId = "frame-readback-dropped-connection";
  const pageOrigin = "https://page.test";
  try {
    const key = await storeFont(connectionId, mainFrameId, pageOrigin);
    dropConnectionImages(connectionId);
    const response = await readStored({ connectionId, mainFrameId, pageOrigin }, key);
    expect(response.status).toBe(404);
  } finally {
    dropConnectionImages(connectionId);
  }
});
