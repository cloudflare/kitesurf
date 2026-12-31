// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";

test("an error without a stack is described by its class and message", async ({
  cdpSession: cdp,
}) => {
  const describe = async (body: string) => {
    const reply = await cdp.send("Runtime.evaluate", { expression: `(() => { ${body} })()` });
    return reply.exceptionDetails?.exception?.description;
  };
  const thrown = "const e = new TypeError('first\\nsecond'); delete e.stack; throw e;";
  expect(await describe(thrown)).toBe("TypeError: first\nsecond");
  expect(await describe("const e = new Error(); delete e.stack; throw e;")).toBe("Error");
  // An error that keeps its stack still shows it.
  expect(await describe("throw new Error('kept');")).toMatch(/^Error: kept\n\s+at /);
}, 120_000);
