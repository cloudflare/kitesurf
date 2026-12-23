// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const UTF8_PAGE = "https://ks.invalid/__fixtures/form-echo";

const PERCENT_ENCODING_CASES: ReadonlyArray<{
  input: string;
  output: Readonly<Record<string, string>>;
}> = [
  {
    input: "\u2020",
    output: {
      big5: "%26%238224%3B",
      "euc-kr": "%A2%D3",
      "utf-8": "%E2%80%A0",
      "windows-1252": "%86",
    },
  },
  {
    input: "\u000EA",
    output: {
      big5: "%0EA",
      "iso-2022-jp": "%26%2365533%3BA",
      "utf-8": "%0EA",
    },
  },
  {
    input: "\u203E\u005C",
    output: {
      "iso-2022-jp": "%1B(J~%1B(B\\",
      "utf-8": "%E2%80%BE\\",
    },
  },
  {
    input: "\uE5E5",
    output: {
      gb18030: "%26%2358853%3B",
      "utf-8": "%EE%97%A5",
    },
  },
  {
    input: "\u2212",
    output: {
      shift_jis: "%81|",
      "utf-8": "%E2%88%92",
    },
  },
  {
    input: "\u00A2",
    output: {
      "iso-8859-2": "%26%23162%3B",
      "utf-8": "%C2%A2",
    },
  },
  {
    input: "\u00E1|",
    output: {
      "utf-8": "%C3%A1|",
    },
  },
];

test("same-origin iframe anchors percent-encode queries using document characterSet", async ({
  page,
}) => {
  await page.goto(UTF8_PAGE, { waitUntil: "load", timeout: 30000 });

  const results = await page.evaluate(async (cases) => {
    const toNumericRefs = (value: string): string => {
      let out = "";
      for (const ch of value) {
        const cp = ch.codePointAt(0);
        if (cp !== undefined) out += `&#x${cp.toString(16).toUpperCase()};`;
      }
      return out;
    };

    const checked: Array<{
      encoding: string;
      input: string;
      hash: string;
      expectedHash: string;
      search: string;
      expectedSearch: string;
    }> = [];

    for (const unit of cases) {
      const refs = toNumericRefs(unit.input);
      for (const [encoding, expectedQuery] of Object.entries(unit.output)) {
        const html = `<!doctype html><a href="https://doesnotmatter.invalid/?${refs}#${refs}">t</a>`;
        const blobUrl = URL.createObjectURL(
          new Blob([html], { type: `text/html;charset=${encoding}` }),
        );
        const got = await new Promise<{ hash: string; search: string }>((resolve, reject) => {
          const frame = document.body.appendChild(document.createElement("iframe"));
          const timer = setTimeout(() => {
            frame.remove();
            reject(new Error(`iframe load timed out for ${encoding}`));
          }, 10000);
          frame.onload = () => {
            clearTimeout(timer);
            const anchor = frame.contentDocument?.querySelector("a");
            resolve({
              hash: anchor ? anchor.hash : "",
              search: anchor ? anchor.search : "",
            });
            frame.remove();
          };
          frame.src = blobUrl;
        });
        URL.revokeObjectURL(blobUrl);
        checked.push({
          encoding,
          input: unit.input,
          hash: got.hash,
          expectedHash: `#${unit.output["utf-8"]}`,
          search: got.search,
          expectedSearch: `?${expectedQuery}`,
        });
      }
    }

    const parsedDoc = new DOMParser().parseFromString(
      `<a href="https://user:pass@example.test:8080/dir/page?k=1#frag">x</a>` +
        `<area href="http://example.com:80:">`,
      "text/html",
    );
    const parsedA = parsedDoc.querySelector("a")!;
    const parsedArea = parsedDoc.querySelector("area")!;
    parsedA.pathname = "/updated";
    const parsedSnapshot = {
      href: parsedA.href,
      origin: parsedA.origin,
      protocol: parsedA.protocol,
      username: parsedA.username,
      password: parsedA.password,
      host: parsedA.host,
      hostname: parsedA.hostname,
      port: parsedA.port,
      pathname: parsedA.pathname,
      search: parsedA.search,
      hash: parsedA.hash,
      stringified: parsedA.toString(),
      invalidAreaProtocol: parsedArea.protocol,
    };

    return { checked, parsedSnapshot };
  }, PERCENT_ENCODING_CASES);

  for (const row of results.checked) {
    expect(row.hash, `${row.encoding} fragment`).toBe(row.expectedHash);
    expect(row.search, `${row.encoding} query`).toBe(row.expectedSearch);
  }
  expect(results.parsedSnapshot).toEqual({
    href: "https://user:pass@example.test:8080/updated?k=1#frag",
    origin: "https://example.test:8080",
    protocol: "https:",
    username: "user",
    password: "pass",
    host: "example.test:8080",
    hostname: "example.test",
    port: "8080",
    pathname: "/updated",
    search: "?k=1",
    hash: "#frag",
    stringified: "https://user:pass@example.test:8080/updated?k=1#frag",
    invalidAreaProtocol: ":",
  });
}, 60_000);

test("dedicated worker URLSearchParams handles DOMException and WebIDL tags", async ({ page }) => {
  await setContent(page, "<p>worker url tests</p>");

  const report = await page.evaluate(async () => {
    const workerSource = `
      var fromCtor = new URLSearchParams(DOMException).toString();
      var protoThrewTypeError = false;
      try {
        new URLSearchParams(DOMException.prototype);
      } catch (err) {
        protoThrewTypeError = err instanceof TypeError;
      }
      var fd = new FormData();
      fd.append("a", "b");
      fd.append("c", "d");
      var fromFormData = new URLSearchParams(fd).toString();
      var urlTag = Object.getOwnPropertyDescriptor(URL.prototype, Symbol.toStringTag);
      var spTag = Object.getOwnPropertyDescriptor(URLSearchParams.prototype, Symbol.toStringTag);
      postMessage({
        fromCtor: fromCtor,
        protoThrewTypeError: protoThrewTypeError,
        fromFormData: fromFormData,
        hasWebkitURL: "webkitURL" in self,
        urlTag: urlTag ? { value: urlTag.value, writable: urlTag.writable, enumerable: urlTag.enumerable, configurable: urlTag.configurable } : null,
        spTag: spTag ? { value: spTag.value, writable: spTag.writable, enumerable: spTag.enumerable, configurable: spTag.configurable } : null,
      });
    `;
    const url = URL.createObjectURL(new Blob([workerSource], { type: "text/javascript" }));
    const worker = new Worker(url);
    return await new Promise<unknown>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("worker timed out")), 10000);
      worker.onmessage = (e) => {
        clearTimeout(timer);
        worker.terminate();
        URL.revokeObjectURL(url);
        resolve(e.data);
      };
      worker.onerror = (err) => {
        clearTimeout(timer);
        worker.terminate();
        URL.revokeObjectURL(url);
        reject(new Error(err.message || "worker error"));
      };
    });
  });

  expect(report).toEqual({
    fromCtor:
      "INDEX_SIZE_ERR=1&DOMSTRING_SIZE_ERR=2&HIERARCHY_REQUEST_ERR=3&" +
      "WRONG_DOCUMENT_ERR=4&INVALID_CHARACTER_ERR=5&NO_DATA_ALLOWED_ERR=6&" +
      "NO_MODIFICATION_ALLOWED_ERR=7&NOT_FOUND_ERR=8&NOT_SUPPORTED_ERR=9&" +
      "INUSE_ATTRIBUTE_ERR=10&INVALID_STATE_ERR=11&SYNTAX_ERR=12&" +
      "INVALID_MODIFICATION_ERR=13&NAMESPACE_ERR=14&INVALID_ACCESS_ERR=15&" +
      "VALIDATION_ERR=16&TYPE_MISMATCH_ERR=17&SECURITY_ERR=18&" +
      "NETWORK_ERR=19&ABORT_ERR=20&URL_MISMATCH_ERR=21&QUOTA_EXCEEDED_ERR=22&" +
      "TIMEOUT_ERR=23&INVALID_NODE_TYPE_ERR=24&DATA_CLONE_ERR=25",
    protoThrewTypeError: true,
    fromFormData: "a=b&c=d",
    hasWebkitURL: false,
    urlTag: { value: "URL", writable: false, enumerable: false, configurable: true },
    spTag: { value: "URLSearchParams", writable: false, enumerable: false, configurable: true },
  });
}, 60_000);

test("Window exposes LegacyWindowAlias webkitURL and non-writable URL toStringTag", async ({
  page,
}) => {
  await setContent(page, "<p>idl url tests</p>");

  const report = await page.evaluate(() => {
    const winDesc = Object.getOwnPropertyDescriptor(window, "webkitURL");
    const urlProtoDesc = Object.getOwnPropertyDescriptor(URL, "prototype");
    const urlLenDesc = Object.getOwnPropertyDescriptor(URL, "length");
    const urlNameDesc = Object.getOwnPropertyDescriptor(URL, "name");
    const urlTag = Object.getOwnPropertyDescriptor(URL.prototype, Symbol.toStringTag);
    const spTag = Object.getOwnPropertyDescriptor(URLSearchParams.prototype, Symbol.toStringTag);
    const spIterDesc = Object.getOwnPropertyDescriptor(URLSearchParams.prototype, Symbol.iterator);
    const frame = document.body.appendChild(document.createElement("iframe"));
    const childHasAlias =
      frame.contentWindow !== null && Reflect.get(frame.contentWindow, "webkitURL") === URL;
    frame.remove();
    return {
      windowSame: Reflect.get(window, "webkitURL") === URL,
      globalSame: Reflect.get(globalThis, "webkitURL") === URL,
      winDescValueSame: winDesc?.value === URL,
      ctorSame: URL.prototype.constructor === URL,
      spIterSame: spIterDesc?.value === URLSearchParams.prototype.entries,
      winDesc: winDesc
        ? {
            writable: winDesc.writable,
            enumerable: winDesc.enumerable,
            configurable: winDesc.configurable,
            hasGet: "get" in winDesc,
            hasSet: "set" in winDesc,
          }
        : null,
      urlProtoDesc: urlProtoDesc
        ? {
            writable: urlProtoDesc.writable,
            enumerable: urlProtoDesc.enumerable,
            configurable: urlProtoDesc.configurable,
          }
        : null,
      urlLenDesc: urlLenDesc
        ? {
            value: urlLenDesc.value,
            writable: urlLenDesc.writable,
            enumerable: urlLenDesc.enumerable,
            configurable: urlLenDesc.configurable,
          }
        : null,
      urlNameDesc: urlNameDesc
        ? {
            value: urlNameDesc.value,
            writable: urlNameDesc.writable,
            enumerable: urlNameDesc.enumerable,
            configurable: urlNameDesc.configurable,
          }
        : null,
      urlTag: urlTag
        ? {
            value: urlTag.value,
            writable: urlTag.writable,
            enumerable: urlTag.enumerable,
            configurable: urlTag.configurable,
          }
        : null,
      spTag: spTag
        ? {
            value: spTag.value,
            writable: spTag.writable,
            enumerable: spTag.enumerable,
            configurable: spTag.configurable,
          }
        : null,
      childHasAlias,
    };
  });

  expect(report).toEqual({
    windowSame: true,
    globalSame: true,
    winDescValueSame: true,
    ctorSame: true,
    spIterSame: true,
    winDesc: {
      writable: true,
      enumerable: false,
      configurable: true,
      hasGet: false,
      hasSet: false,
    },
    urlProtoDesc: { writable: false, enumerable: false, configurable: false },
    urlLenDesc: { value: 1, writable: false, enumerable: false, configurable: true },
    urlNameDesc: { value: "URL", writable: false, enumerable: false, configurable: true },
    urlTag: { value: "URL", writable: false, enumerable: false, configurable: true },
    spTag: { value: "URLSearchParams", writable: false, enumerable: false, configurable: true },
    childHasAlias: true,
  });
});

test("javascript: URL anchor clicks parse per URL Standard and execute asynchronously", async ({
  page,
}) => {
  await setContent(page, "<p>javascript url tests</p>");

  const cases = [
    {
      input: "javascript://test:test/%0aglobalThis.shouldNotExistA=1",
      property: "shouldNotExistA",
      expected: null,
    },
    {
      input: "java\x09script://test:test/%0aglobalThis.shouldNotExistB=1",
      property: "shouldNotExistB",
      expected: null,
    },
    {
      input: "javascript:///globalThis.shouldNotExistC=1",
      property: "shouldNotExistC",
      expected: null,
    },
    {
      input:
        "javascript://host/1%0a//../0/;globalThis.shouldBeOne=1;/%0aglobalThis.shouldBeOne=2;/..///",
      property: "shouldBeOne",
      expected: 1,
    },
    {
      input:
        'javascript:globalThis.shouldBeAStringA = "https://whatsoever.com/?a=b&c=5&x=y";undefined',
      property: "shouldBeAStringA",
      expected: "https://whatsoever.com/?a=b&c=5&x=y",
    },
    {
      input:
        'java\x0Ascript:globalThis.shouldBeAStringB = "https://whatsoever.com/?a=b&c=5&x=y";undefined',
      property: "shouldBeAStringB",
      expected: "https://whatsoever.com/?a=b&c=5&x=y",
    },
  ];

  const report = await page.evaluate(async (testCases) => {
    const startHref = location.href;
    const outcomes: Array<{
      property: string;
      beforeClick: unknown;
      afterClickSync: unknown;
      afterAsync: unknown;
      hrefUnchanged: boolean;
    }> = [];

    for (const tc of testCases) {
      const anchor = document.body.appendChild(document.createElement("a"));
      anchor.href = tc.input;
      const beforeClick = Reflect.get(globalThis, tc.property) ?? null;
      anchor.click();
      const afterClickSync = Reflect.get(globalThis, tc.property) ?? null;

      const afterAsync = await new Promise<unknown>((resolve, reject) => {
        const timer = setTimeout(
          () => reject(new Error(`verify timed out for ${tc.property}`)),
          5000,
        );
        Reflect.set(globalThis, "verify", () => {
          clearTimeout(timer);
          resolve(Reflect.get(globalThis, tc.property) ?? null);
        });
        anchor.href = "javascript:globalThis.verify()";
        anchor.click();
      });

      anchor.remove();
      outcomes.push({
        property: tc.property,
        beforeClick,
        afterClickSync,
        afterAsync,
        hrefUnchanged: location.href === startHref,
      });
    }
    return outcomes;
  }, cases);

  expect(report).toEqual(
    cases.map((tc) => ({
      property: tc.property,
      beforeClick: null,
      afterClickSync: null,
      afterAsync: tc.expected,
      hrefUnchanged: true,
    })),
  );
}, 60_000);

test("parser-inserted iframe navigated by inline script to data: URL with fragment", async ({
  page,
  cdpSession,
}) => {
  await setContent(
    page,
    `<!doctype html><body>
<iframe id="iframe"></iframe>
<script>
window.__got = null;
const IFRAME_DATA_SRC = \`data:text/html,
    <style>:target { color: green; }<\\/style>
    <script>window.addEventListener('load', function() {
      const data = {
        foo_matches_target_selector: document.getElementById('foo').matches(':target'),
        body_html: document.body.innerHTML,
      };
      parent.postMessage(data, '*');
    });<\\/script>
    <p id="foo">This should be the only visible text.</p>#foo\`.replace('\\n', '');
window.addEventListener("message", function(event) {
  window.__got = event.data;
});
document.getElementById("iframe").src = IFRAME_DATA_SRC;
</script></body>`,
  );

  let got: unknown = null;
  for (let i = 0; i < 60 && got === null; i++) {
    await new Promise((resolve) => setTimeout(resolve, 100));
    const reply = await cdpSession.send("Runtime.evaluate", {
      expression: "window.__got",
      returnByValue: true,
    });
    got = reply.result.value ?? null;
  }

  expect(got).toEqual({
    foo_matches_target_selector: true,
    body_html: '<p id="foo">This should be the only visible text.</p>',
  });
}, 60_000);

test("parser-inserted iframe navigation survives dynamic iframes prepended during startup", async ({
  page,
  cdpSession,
}) => {
  await setContent(
    page,
    `<!doctype html><body>
<iframe id="static-target" name="static-target"></iframe>
<script>
window.__got = null;
window.addEventListener("message", function(event) {
  window.__got = event.data;
});
document.getElementById("static-target").src =
  "data:text/html,<script>parent.postMessage('from-static', '*');<\\/script>";
document.body.insertAdjacentHTML("afterbegin", "<iframe></iframe><iframe></iframe>");
</script></body>`,
  );

  let got: unknown = null;
  for (let i = 0; i < 60 && got === null; i++) {
    await new Promise((resolve) => setTimeout(resolve, 100));
    const reply = await cdpSession.send("Runtime.evaluate", {
      expression: "window.__got",
      returnByValue: true,
    });
    got = reply.result.value ?? null;
  }

  expect(got).toBe("from-static");
}, 60_000);
