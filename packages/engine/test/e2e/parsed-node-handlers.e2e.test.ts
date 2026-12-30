// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("a handler property set on a parsed node stays with it in the page", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body><script>
      const log = [];
      const doc = new DOMParser().parseFromString("<button>go</button>", "text/html");
      const button = doc.querySelector("button");
      const handler = () => log.push(button.isConnected && button.ownerDocument === document);
      button.onclick = handler;
      button.click?.();
      button.dispatchEvent(new Event("click"));
      doc.body.onresize = () => log.push("window");
      document.body.append(button);
      button.dispatchEvent(new Event("click"));
      const isKept = button.onclick === handler;
      button.onclick = null;
      button.dispatchEvent(new Event("click"));
      globalThis.__result = { log, isKept, isForwarded: window.onresize != null };
    </script></body>`,
  );
  expect(await page.evaluate("globalThis.__result")).toEqual({
    log: [false, true],
    isKept: true,
    isForwarded: false,
  });
}, 60_000);
