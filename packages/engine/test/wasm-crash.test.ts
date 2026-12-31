// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { UpstreamMessage } from "@kitesurf/jsrpc-types/page-script";
import { afterEach, describe, expect, it, vi } from "vitest";

const mock = vi.hoisted(() => ({
  onTerminated: null as ((err: unknown) => void) | null,
  send: vi.fn(),
}));

vi.mock("../../page-script/src/wasm-glue.ts", () => ({
  __setOnTerminated: (fn: (err: unknown) => void) => {
    mock.onTerminated = fn;
  },
}));
vi.mock("../../page-script/src/engine-error.ts", () => ({
  noteWasmTerminated: vi.fn(),
  reportEngineError: vi.fn(),
}));

afterEach(() => {
  mock.onTerminated = null;
  mock.send.mockReset();
  vi.resetModules();
});

describe("wasm crash handler", () => {
  it("retries the crash event once when the first send overflows", async () => {
    mock.send.mockImplementationOnce(() => {
      throw new RangeError("Maximum call stack size exceeded");
    });
    const { registerUpstreamSender } = (await vi.importActual(
      "../../page-script/src/internal-state.ts",
    )) as {
      registerUpstreamSender: (sender: (message: UpstreamMessage) => void) => void;
    };
    registerUpstreamSender(mock.send);
    const { installWasmTerminatedHandler } = (await vi.importActual(
      "../../page-script/src/wasm-crash.ts",
    )) as {
      installWasmTerminatedHandler: () => void;
    };
    installWasmTerminatedHandler();
    mock.onTerminated?.(new Error("unreachable"));
    expect(mock.send).toHaveBeenCalledTimes(1);
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(mock.send).toHaveBeenCalledTimes(2);
    expect(mock.send.mock.calls[1]?.[0]).toMatchObject({ event: "kitesurf.wasmTerminated" });
  });

  it("sends an empty message when formatting the trap message throws", async () => {
    const { registerUpstreamSender } = await import("../../page-script/src/internal-state.ts");
    registerUpstreamSender(mock.send);
    const { installWasmTerminatedHandler } = (await vi.importActual(
      "../../page-script/src/wasm-crash.ts",
    )) as {
      installWasmTerminatedHandler: () => void;
    };
    installWasmTerminatedHandler();
    mock.onTerminated?.({
      toString() {
        throw new Error("formatting failed");
      },
    });
    expect(mock.send).toHaveBeenCalledTimes(1);
    expect(mock.send.mock.calls[0]?.[0]).toEqual({
      event: "kitesurf.wasmTerminated",
      params: { message: "" },
    });
  });
});
