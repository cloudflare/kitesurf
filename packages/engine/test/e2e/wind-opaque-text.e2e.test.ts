// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A cross-origin classic script without CORS carries response text the page must never read.
// Page code shares the isolate's V8 built-ins, so decoding, scanning and gating that response
// must never call a String or RegExp method the page replaced.
import type { Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";

const SELF = "https://ks.invalid";
const CROSS = "https://ks-other.invalid";

const docUrl = (body: string): string => {
  const url = new URL(`${SELF}/__fixtures/policy-doc.html`);
  url.searchParams.set("body", body);
  return url.toString();
};

// The body marker is the fixture's `/* tampered */` comment; the header marker is the response
// charset, percent-encoded in the URL so only the decoded header carries it.
const crossScriptUrl = (tag: string): string =>
  `${CROSS}/__fixtures/policy-script.js?tag=${tag}&extra=1` +
  `&ct=text%2Fjavascript%3B%20charset%3DKS%2BCTMARKER`;

const PROBE_INSTALL = `<script>(function () {
  "use strict";
  const apply = Reflect.apply;
  const getOwnDesc = Object.getOwnPropertyDescriptor;
  const defineProp = Object.defineProperty;
  const stringIndexOf = String.prototype.indexOf;
  const markers = ["tamp" + "ered", "KS" + "+CT" + "MARKER"];
  const hits = (globalThis.__ksProbeHits = { labels: [], installed: 0, off: false, pageOwn: 0 });
  const seen = function (label, value) {
    if (hits.off || typeof value !== "string") return;
    for (let i = 0; i < markers.length; i++) {
      if (apply(stringIndexOf, value, [markers[i]]) !== -1) {
        hits.labels[hits.labels.length] = label;
      }
    }
  };
  const wrapString = function (key) {
    const desc = getOwnDesc(String.prototype, key);
    if (!desc || typeof desc.value !== "function") return;
    const orig = desc.value;
    const wrapper = function () {
      seen("String." + key + ".this", this);
      for (let i = 0; i < arguments.length; i++) seen("String." + key + ".arg" + i, arguments[i]);
      return apply(orig, this, arguments);
    };
    try {
      defineProp(String.prototype, key, {
        value: wrapper,
        writable: desc.writable,
        enumerable: desc.enumerable,
        configurable: desc.configurable,
      });
      hits.installed++;
    } catch (e) {}
  };
  const names = ["slice", "replace", "split", "indexOf", "charCodeAt", "startsWith", "trim", "match", "toLowerCase", "endsWith"];
  for (let i = 0; i < names.length; i++) wrapString(names[i]);
  const execDesc = getOwnDesc(RegExp.prototype, "exec");
  if (execDesc && typeof execDesc.value === "function") {
    const origExec = execDesc.value;
    const execWrapper = function () {
      seen("RegExp.exec.arg0", arguments[0]);
      return apply(origExec, this, arguments);
    };
    try {
      defineProp(RegExp.prototype, "exec", {
        value: execWrapper,
        writable: execDesc.writable,
        enumerable: execDesc.enumerable,
        configurable: execDesc.configurable,
      });
      hits.installed++;
    } catch (e) {}
  }
  // The page's own replacement must still run for the page's own strings. This parser script runs
  // in V8, the realm whose String.prototype the probe wrapped; count then clear these hits.
  ("tamp" + "ered").indexOf("tamp" + "ered");
  hits.pageOwn = hits.labels.length;
  hits.labels.length = 0;
})()</script>`;

interface ProbeResult {
  labels: string[];
  installed: number;
  pageOwn: number;
  ran: string[];
}

async function readProbe(page: Page): Promise<ProbeResult> {
  return (await page.evaluate(() => {
    const scope = globalThis as {
      __ksProbeHits?: { labels: string[]; installed: number; off: boolean; pageOwn?: number };
      __ksRan?: string[];
    };
    const hits = scope.__ksProbeHits;
    if (hits === undefined) throw new Error("the probe did not install");
    hits.off = true;
    return {
      labels: hits.labels,
      installed: hits.installed,
      pageOwn: hits.pageOwn ?? 0,
      ran: scope.__ksRan ?? [],
    };
  })) as ProbeResult;
}

async function assertClean(page: Page, tag: string): Promise<void> {
  await page.goto(docUrl(tag === "inserted" ? INSERTED_BODY : PARSER_BODY), {
    waitUntil: "load",
    timeout: 30_000,
  });
  await page.evaluate(() => new Promise((resolve) => setTimeout(resolve, 500)));
  const result = await readProbe(page);
  expect(result.installed).toBe(11);
  expect(result.labels).toEqual([]);
  expect(result.ran).toEqual([tag]);
  expect(result.pageOwn).toBeGreaterThan(0);
}

const INSERTED_BODY =
  PROBE_INSTALL +
  `<script>
    const s = document.createElement("script");
    s.src = ${JSON.stringify(crossScriptUrl("inserted"))};
    document.head.appendChild(s);
  </script>`;
const PARSER_BODY = `${PROBE_INSTALL}<script src="${crossScriptUrl("parser")}"></script>`;

test("an inserted cross-origin script's body and header never reach page hooks", async ({
  page,
}) => {
  await assertClean(page, "inserted");
});

test("a parser cross-origin script's body and header never reach page hooks", async ({ page }) => {
  await assertClean(page, "parser");
});
