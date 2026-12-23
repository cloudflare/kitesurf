// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Regression coverage for WPT /console/ namespace conformance and /cors/remote-origin.htm
// cross-origin iframe startup postMessage bursts.

import type { CDPSession } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const CHILD_ORIGIN = "https://oopif.invalid";
const CHILD_URL = `${CHILD_ORIGIN}/__fixtures/oopif-child-postmessage.html`;

const CONSOLE_OPERATIONS = [
  "assert",
  "clear",
  "debug",
  "error",
  "info",
  "log",
  "table",
  "trace",
  "warn",
  "dir",
  "dirxml",
  "count",
  "countReset",
  "group",
  "groupCollapsed",
  "groupEnd",
  "time",
  "timeLog",
  "timeEnd",
];

interface ConsoleMethodCheck {
  isFunction: boolean;
  name: string;
  length: number;
  writable: boolean;
  enumerable: boolean;
  configurable: boolean;
  constructible: boolean;
}

interface ConsoleNamespaceCheck {
  hasOwnConsole: boolean;
  hasConsoleInterface: boolean;
  globalDesc: { writable?: boolean; enumerable?: boolean; configurable?: boolean } | null;
  proto1OwnKeyCount: number;
  proto2IsObjectPrototype: boolean;
  tagDesc: {
    value?: unknown;
    writable?: boolean;
    enumerable?: boolean;
    configurable?: boolean;
  } | null;
  initialToString: string;
  redefinedToString: string;
  deletedTag: boolean;
  deletedToString: string;
  methods: Record<string, ConsoleMethodCheck>;
}

function childContexts(cdp: CDPSession): number[] {
  const ids: number[] = [];
  cdp.on("Runtime.executionContextCreated", (e) => {
    if (e.context.origin === CHILD_ORIGIN) ids.push(e.context.id);
  });
  return ids;
}

async function childMessages(
  cdp: CDPSession,
  contextId: number,
): Promise<Array<{ data: { index?: number }; origin: string; sourceIsParent: boolean }>> {
  const r = await cdp.send("Runtime.evaluate", {
    expression: "JSON.stringify(window.__msgs)",
    contextId,
    returnByValue: true,
  });
  return JSON.parse(String(r.result.value));
}

test("console satisfies WebIDL namespace prototype, class string, and operation shape", async ({
  page,
}) => {
  // Run the descriptor checks in a classic <script> so they observe V8 descriptors directly,
  // not the Boa eval bridge's synthetic descriptor wrapper.
  await setContent(
    page,
    `<!doctype html><body><script>
      (() => {
        const ops = ${JSON.stringify(CONSOLE_OPERATIONS)};
        const globalDesc = Object.getOwnPropertyDescriptor(self, "console");
        const proto1 = Object.getPrototypeOf(console);
        const proto2 = proto1 ? Object.getPrototypeOf(proto1) : null;
        const tagDesc = Object.getOwnPropertyDescriptor(console, Symbol.toStringTag);
        const initialToString = Object.prototype.toString.call(console);

        const methods = {};
        for (const op of ops) {
          const desc = Object.getOwnPropertyDescriptor(console, op);
          const fn = desc && desc.value;
          let constructible = false;
          if (typeof fn === "function") {
            try {
              Reflect.construct(fn, []);
              constructible = true;
            } catch {
              constructible = false;
            }
          }
          methods[op] = {
            isFunction: typeof fn === "function",
            name: typeof fn === "function" ? fn.name : "",
            length: typeof fn === "function" ? fn.length : -1,
            writable: Boolean(desc && desc.writable),
            enumerable: Boolean(desc && desc.enumerable),
            configurable: Boolean(desc && desc.configurable),
            constructible,
          };
        }

        Object.defineProperty(console, Symbol.toStringTag, { value: "Test" });
        const redefinedToString = Object.prototype.toString.call(console);
        const deletedTag = Reflect.deleteProperty(console, Symbol.toStringTag);
        const deletedToString = Object.prototype.toString.call(console);

        window.__consoleCheck = JSON.stringify({
          hasOwnConsole: Object.prototype.hasOwnProperty.call(self, "console"),
          hasConsoleInterface: "Console" in self,
          globalDesc: globalDesc
            ? {
                writable: globalDesc.writable,
                enumerable: globalDesc.enumerable,
                configurable: globalDesc.configurable,
              }
            : null,
          proto1OwnKeyCount: proto1 ? Reflect.ownKeys(proto1).length : -1,
          proto2IsObjectPrototype: proto2 === Object.prototype,
          tagDesc: tagDesc
            ? {
                value: tagDesc.value,
                writable: tagDesc.writable,
                enumerable: tagDesc.enumerable,
                configurable: tagDesc.configurable,
              }
            : null,
          initialToString,
          redefinedToString,
          deletedTag,
          deletedToString,
          methods,
        });
        window.__logDetached = () => {
          const { log, warn } = console;
          log("detached-log-ok");
          warn("detached-warn-ok");
        };
      })();
    </script></body>`,
  );

  const session = await page.target().createCDPSession();
  await session.send("Runtime.enable");

  const logged: string[] = [];
  session.on("Runtime.consoleAPICalled", (event: { args: Array<{ value?: unknown }> }) => {
    logged.push(String(event.args[0]?.value));
  });

  const evalReply = await session.send("Runtime.evaluate", {
    expression: "window.__logDetached()",
    returnByValue: true,
  });
  expect(evalReply.exceptionDetails).toBeUndefined();

  const raw = await page.evaluate(() => String(Reflect.get(window, "__consoleCheck")));
  const result: ConsoleNamespaceCheck = JSON.parse(raw);

  expect(result.hasOwnConsole).toBe(true);
  expect(result.hasConsoleInterface).toBe(false);
  expect(result.globalDesc).toEqual({
    writable: true,
    enumerable: false,
    configurable: true,
  });
  expect(result.proto1OwnKeyCount).toBe(0);
  expect(result.proto2IsObjectPrototype).toBe(true);
  expect(result.tagDesc).toEqual({
    value: "console",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  expect(result.initialToString).toBe("[object console]");
  expect(result.redefinedToString).toBe("[object Test]");
  expect(result.deletedTag).toBe(true);
  expect(result.deletedToString).toBe("[object Object]");

  for (const op of CONSOLE_OPERATIONS) {
    expect(result.methods[op], op).toEqual({
      isFunction: true,
      name: op,
      length: 0,
      writable: true,
      enumerable: true,
      configurable: true,
      constructible: false,
    });
  }

  expect(logged).toContain("detached-log-ok");
  expect(logged).toContain("detached-warn-ok");
});

test("dynamic cross-origin iframe receives all 50 postMessages sent in iframe.onload", async ({
  page,
  cdpSession,
}) => {
  const contexts = childContexts(cdpSession);
  await cdpSession.send("Runtime.enable");

  const burstCount = 50;
  await setContent(
    page,
    `<!doctype html><body><script>
      const iframe = document.createElement("iframe");
      iframe.src = ${JSON.stringify(CHILD_URL)};
      iframe.onload = () => {
        for (let i = 0; i < ${burstCount}; i++) {
          iframe.contentWindow.postMessage({ index: i }, "*");
        }
      };
      document.body.appendChild(iframe);
    </script></body>`,
  );

  await expect.poll(() => contexts.length, { timeout: 15_000 }).toBeGreaterThan(0);
  await expect
    .poll(async () => (await childMessages(cdpSession, contexts[0]!)).length, { timeout: 15_000 })
    .toBe(burstCount);

  const received = await childMessages(cdpSession, contexts[0]!);
  expect(received.map((m) => m.data.index)).toEqual(
    Array.from({ length: burstCount }, (_, i) => i),
  );
  expect(received.every((m) => m.sourceIsParent)).toBe(true);
}, 60_000);
