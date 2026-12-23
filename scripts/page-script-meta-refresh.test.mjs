// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { createContext, runInContext } from "node:vm";
import ts from "typescript";

const source = readFileSync(
  new URL("../packages/page-script/src/meta-refresh.ts", import.meta.url),
  "utf8",
);
const code = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
}).outputText;
const metaRefreshModule = {};
runInContext(code, createContext({ exports: metaRefreshModule, URL }));

const { parseMetaRefreshContent, refreshDelayMs, createMetaRefreshController } = metaRefreshModule;

const BASE = "https://example.test/dir/page.html";
const CURRENT = "https://example.test/dir/page.html";

test("parseMetaRefreshContent handles standard, fractional, and quoted values", () => {
  assert.deepEqual(parseMetaRefreshContent("0; url=/next", BASE, CURRENT), {
    delaySeconds: 0,
    url: "https://example.test/next",
  });
  assert.deepEqual(parseMetaRefreshContent("  5 ; URL = 'sub/page.html' ", BASE, CURRENT), {
    delaySeconds: 5,
    url: "https://example.test/dir/sub/page.html",
  });
  assert.deepEqual(
    parseMetaRefreshContent('3, url="https://other.test/a" ; extra', BASE, CURRENT),
    {
      delaySeconds: 3,
      url: "https://other.test/a",
    },
  );
  assert.deepEqual(parseMetaRefreshContent("2.9; url=/after-fraction", BASE, CURRENT), {
    delaySeconds: 2,
    url: "https://example.test/after-fraction",
  });
  assert.deepEqual(parseMetaRefreshContent(".5; url=/leading-dot", BASE, CURRENT), {
    delaySeconds: 0,
    url: "https://example.test/leading-dot",
  });
  assert.deepEqual(parseMetaRefreshContent("0 /space-delimited", BASE, CURRENT), {
    delaySeconds: 0,
    url: "https://example.test/space-delimited",
  });
  assert.deepEqual(parseMetaRefreshContent("0; 'quoted-no-keyword.html'", BASE, CURRENT), {
    delaySeconds: 0,
    url: "https://example.test/dir/quoted-no-keyword.html",
  });
  assert.deepEqual(parseMetaRefreshContent("0; updates.html", BASE, CURRENT), {
    delaySeconds: 0,
    url: "https://example.test/dir/updates.html",
  });
  assert.deepEqual(parseMetaRefreshContent("0; url_page.html", BASE, CURRENT), {
    delaySeconds: 0,
    url: "https://example.test/dir/url_page.html",
  });
  assert.deepEqual(parseMetaRefreshContent("0; url='unclosed.html", BASE, CURRENT), {
    delaySeconds: 0,
    url: "https://example.test/dir/unclosed.html",
  });
});

test("parseMetaRefreshContent uses baseURI for URLs and current URL for self-refresh", () => {
  const customBase = "https://cdn.example.test/app/";
  assert.deepEqual(parseMetaRefreshContent("0; url=home.html", customBase, CURRENT), {
    delaySeconds: 0,
    url: "https://cdn.example.test/app/home.html",
  });
  assert.deepEqual(parseMetaRefreshContent("0", customBase, CURRENT), {
    delaySeconds: 0,
    url: CURRENT,
  });
  assert.deepEqual(parseMetaRefreshContent("4;   ", customBase, CURRENT), {
    delaySeconds: 4,
    url: CURRENT,
  });
  assert.deepEqual(parseMetaRefreshContent("0; url=", customBase, CURRENT), {
    delaySeconds: 0,
    url: customBase,
  });
});

test("parseMetaRefreshContent rejects empty, malformed, and unsafe-scheme inputs", () => {
  for (const bad of [
    "",
    "   ",
    "abc",
    "-1; url=/next",
    "; url=/next",
    "0abc; url=/next",
    "5; url=javascript:alert(1)",
    "0; URL='JaVaScRiPt:alert(1)'",
    "0; url=java\tscript:alert(1)",
    "0; url=vbscript:msgbox(1)",
    "0; url=data:text/html,<p>x</p>",
    "0; url=file:///etc/passwd",
    "0; url=blob:https://example.test/id",
    "0; url=http://[::1",
  ]) {
    assert.equal(parseMetaRefreshContent(bad, BASE, CURRENT), null, `expected null for ${bad}`);
  }
});

test("refreshDelayMs clamps large and negative delays to safe 32-bit timer bounds", () => {
  assert.equal(refreshDelayMs(0), 0);
  assert.equal(refreshDelayMs(-5), 0);
  assert.equal(refreshDelayMs(3), 3000);
  assert.equal(refreshDelayMs(99_999_999), 2_147_483_647);
  assert.equal(refreshDelayMs(Number.POSITIVE_INFINITY), 0);
});

test("createMetaRefreshController picks the first valid meta and cancels on navigate", () => {
  const timers = new Map();
  let nextId = 1;
  const cleared = [];
  const navigated = [];
  const controller = createMetaRefreshController({
    scheduleTimer(cb, delayMs) {
      const id = nextId++;
      timers.set(id, { cb, delayMs });
      return id;
    },
    clearTimer(id) {
      cleared.push(id);
      timers.delete(id);
    },
    onNavigate(url) {
      navigated.push(url);
    },
  });

  const makeMeta = (httpEquiv, content, extra = {}) => ({
    tagName: "META",
    isConnected: true,
    getAttribute(name) {
      if (name === "http-equiv") return httpEquiv;
      if (name === "content") return content;
      return null;
    },
    ...extra,
  });

  const doc = {
    baseURI: BASE,
    querySelectorAll() {
      return [
        makeMeta("content-type", "text/html"),
        makeMeta("refresh", "invalid"),
        makeMeta("REFRESH", "0; url=/first"),
        makeMeta("refresh", "0; url=/second"),
      ];
    },
  };

  assert.equal(controller.processDocument(doc, CURRENT), true);
  assert.equal(controller.willRefresh, true);
  assert.equal(timers.size, 1);

  // A subsequent dynamic refresh meta must be ignored once one is already scheduled.
  assert.equal(
    controller.processElement(makeMeta("refresh", "0; url=/third"), doc, CURRENT),
    false,
  );
  assert.equal(timers.size, 1);

  // Fire the scheduled timer.
  const firstTimer = timers.get(1);
  assert.equal(firstTimer.delayMs, 0);
  firstTimer.cb();
  assert.deepEqual(navigated, ["https://example.test/first"]);

  // Reset and verify cancellation prevents navigation.
  controller.reset();
  const delayedDoc = {
    baseURI: BASE,
    querySelectorAll() {
      return [makeMeta("refresh", "10; url=/delayed")];
    },
  };
  assert.equal(controller.processDocument(delayedDoc, CURRENT), true);
  const delayedTimer = timers.get(2);
  assert.equal(delayedTimer.delayMs, 10_000);
  controller.cancel(true);
  assert.deepEqual(cleared, [2]);
  delayedTimer.cb();
  assert.deepEqual(navigated, ["https://example.test/first"]);

  // Disconnected or shadow-tree meta elements are ignored.
  controller.reset();
  assert.equal(
    controller.processElement(
      makeMeta("refresh", "0; url=/detached", { isConnected: false }),
      doc,
      CURRENT,
    ),
    false,
  );
  assert.equal(
    controller.processElement(
      makeMeta("refresh", "0; url=/shadow", { getRootNode: () => ({}) }),
      doc,
      CURRENT,
    ),
    false,
  );
});
