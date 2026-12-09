// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Type tests for what a command extension may pass to ctx.dispatch. Nothing runs them:
// //packages/engine:types fails on any type error here, and `vitest --typecheck.only` names them.

import { describe, expectTypeOf, test } from "vitest";
import type {
  DispatchCtx,
  EngineCdpCommandExtension,
  EngineCdpCommandRequest,
} from "../src/cdp/dispatch.ts";
import type { CdpResponse } from "../src/cdp/types.ts";

describe("ctx.dispatch", () => {
  test("takes the request an extension is handed and methods it computes", () => {
    const extension: EngineCdpCommandExtension = async (ctx, req) => {
      const forwarded = await ctx.dispatch(req);
      const method: string = req.method.replace("Kitesurf.", "Target.");
      const computed = await ctx.dispatch({ id: -1, method, params: req.params });
      const literal = await ctx.dispatch({ id: -2, method: "Target.getTargets" });
      return { handled: true, result: [forwarded, computed, literal] };
    };
    expectTypeOf(extension).toEqualTypeOf<EngineCdpCommandExtension>();
    expectTypeOf<DispatchCtx["dispatch"]>().parameter(0).toEqualTypeOf<EngineCdpCommandRequest>();
    expectTypeOf<DispatchCtx["dispatch"]>().returns.toEqualTypeOf<Promise<CdpResponse>>();
  });
});
