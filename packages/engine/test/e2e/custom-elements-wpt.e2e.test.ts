// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// Hermetic coverage for WPT custom-elements registry, name validation, upgrade, and Range cases.

test("CustomElementRegistry prototype, define() validation, and whenDefined() semantics", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><body>
      <script>
        (async () => {
          const out = {};
          const proto = CustomElementRegistry.prototype;
          out.instanceOf = customElements instanceof CustomElementRegistry;
          out.hasOwnDefine = Object.prototype.hasOwnProperty.call(customElements, "define");
          out.toStringTag = Object.prototype.toString.call(proto);
          out.methods = ["define", "get", "getName", "whenDefined", "upgrade"].map((name) => {
            const desc = Object.getOwnPropertyDescriptor(proto, name);
            return {
              name,
              type: typeof desc?.value,
              enumerable: desc?.enumerable === true,
              length: desc?.value?.length,
            };
          });

          const catchName = (fn) => {
            try {
              fn();
              return null;
            } catch (err) {
              return err?.name ?? String(err);
            }
          };

          // Non-constructor throws TypeError before name validation.
          out.nonCtor = [
            catchName(() => customElements.define("badname", 1)),
            catchName(() => customElements.define("badname", () => {})),
            catchName(() => customElements.define("badname", {})),
          ];

          class ValidEl extends HTMLElement {}
          out.invalidNames = [
            catchName(() => customElements.define("", ValidEl)),
            catchName(() => customElements.define("abc", ValidEl)),
            catchName(() => customElements.define("a-Bc", ValidEl)),
            catchName(() => customElements.define("font-face", ValidEl)),
            catchName(() => customElements.define("annotation-xml", ValidEl)),
          ];

          // Duplicate name check happens before getting constructor.prototype.
          customElements.define("dup-name", ValidEl);
          const dupCalls = [];
          const dupProxy = new Proxy(class extends HTMLElement {}, {
            get(target, prop) {
              dupCalls.push(prop);
              return target[prop];
            },
          });
          out.dupNameErr = catchName(() => customElements.define("dup-name", dupProxy));
          out.dupNameCalls = dupCalls;
          out.dupCtorErr = catchName(() => customElements.define("dup-other", ValidEl));

          // Re-entrant define() during prototype lookup throws NotSupportedError.
          const outerCalls = [];
          const innerCalls = [];
          const InnerEl = new Proxy(class extends HTMLElement {}, {
            get(target, prop) {
              innerCalls.push(prop);
              return target[prop];
            },
          });
          const OuterEl = new Proxy(class extends HTMLElement {}, {
            get(target, prop) {
              outerCalls.push(prop);
              customElements.define("reentrant-inner", InnerEl);
              return target[prop];
            },
          });
          out.reentrantErr = catchName(() => customElements.define("reentrant-outer", OuterEl));
          out.reentrantCalls = { outer: outerCalls, inner: innerCalls };

          // Exact property access order on constructor and prototype.
          const order = [];
          function FormAssocEl() {}
          FormAssocEl.prototype.attributeChangedCallback = function () {};
          FormAssocEl.observedAttributes = ["data-a"];
          FormAssocEl.disabledFeatures = ["shadow"];
          FormAssocEl.formAssociated = true;
          FormAssocEl.prototype = new Proxy(FormAssocEl.prototype, {
            get(target, prop) {
              order.push("proto:" + String(prop));
              return target[prop];
            },
          });
          const formProxy = new Proxy(FormAssocEl, {
            get(target, prop) {
              order.push("ctor:" + String(prop));
              return target[prop];
            },
          });
          customElements.define("order-probe", formProxy);
          out.accessOrder = order;

          // disabledFeatures: ["shadow"] blocks attachShadow on the custom element.
          class NoShadow extends HTMLElement {
            static disabledFeatures = ["shadow"];
          }
          customElements.define("no-shadow-el", NoShadow);
          const nsEl = document.createElement("no-shadow-el");
          out.shadowDisabledErr = catchName(() => nsEl.attachShadow({ mode: "open" }));

          // define() inside an upgrade constructor succeeds because running flag is cleared.
          const aEl = document.body.appendChild(document.createElement("outer-upgrade"));
          const bEl = document.body.appendChild(document.createElement("inner-upgrade"));
          class InnerUp extends HTMLElement {}
          const upgradeChecks = [];
          class OuterUp extends HTMLElement {
            constructor() {
              customElements.define("inner-upgrade", InnerUp);
              upgradeChecks.push(aEl instanceof OuterUp, bEl instanceof InnerUp);
              super();
              upgradeChecks.push(aEl instanceof OuterUp, bEl instanceof InnerUp);
            }
          }
          customElements.define("outer-upgrade", OuterUp);
          out.upgradeDuringDefine = upgradeChecks;

          // get(), getName(), and whenDefined() semantics.
          out.getHit = customElements.get("dup-name") === ValidEl;
          out.getMiss = customElements.get("div") === undefined;
          out.getNameHit = customElements.getName(ValidEl);
          out.getNameMiss = customElements.getName(class extends HTMLElement {});

          const p1 = customElements.whenDefined("pending-el");
          const p2 = customElements.whenDefined("pending-el");
          out.samePending = p1 === p2;
          class PendingEl extends HTMLElement {}
          customElements.define("pending-el", PendingEl);
          const p3 = customElements.whenDefined("pending-el");
          const p4 = customElements.whenDefined("pending-el");
          out.distinctResolved = p3 !== p1 && p3 !== p4;
          out.resolvedCtor = (await p1) === PendingEl && (await p3) === PendingEl;
          out.invalidWhenDefined = await customElements
            .whenDefined("badname")
            .then(() => null, (err) => err?.name ?? String(err));

          window.__result = JSON.stringify(out);
        })();
      </script>
    </body>`,
  );

  await page.waitForFunction("typeof window.__result === 'string'");
  expect(await page.evaluate("JSON.parse(window.__result)")).toEqual({
    instanceOf: true,
    hasOwnDefine: false,
    toStringTag: "[object CustomElementRegistry]",
    methods: [
      { name: "define", type: "function", enumerable: true, length: 2 },
      { name: "get", type: "function", enumerable: true, length: 1 },
      { name: "getName", type: "function", enumerable: true, length: 1 },
      { name: "whenDefined", type: "function", enumerable: true, length: 1 },
      { name: "upgrade", type: "function", enumerable: true, length: 1 },
    ],
    nonCtor: ["TypeError", "TypeError", "TypeError"],
    invalidNames: ["SyntaxError", "SyntaxError", "SyntaxError", "SyntaxError", "SyntaxError"],
    dupNameErr: "NotSupportedError",
    dupNameCalls: [],
    dupCtorErr: "NotSupportedError",
    reentrantErr: "NotSupportedError",
    reentrantCalls: { outer: ["prototype"], inner: [] },
    accessOrder: [
      "ctor:prototype",
      "proto:connectedCallback",
      "proto:disconnectedCallback",
      "proto:adoptedCallback",
      "proto:attributeChangedCallback",
      "ctor:observedAttributes",
      "ctor:disabledFeatures",
      "ctor:formAssociated",
      "proto:formAssociatedCallback",
      "proto:formResetCallback",
      "proto:formDisabledCallback",
      "proto:formStateRestoreCallback",
    ],
    shadowDisabledErr: "NotSupportedError",
    upgradeDuringDefine: [false, true, true, true],
    getHit: true,
    getMiss: true,
    getNameHit: "dup-name",
    getNameMiss: null,
    samePending: true,
    distinctResolved: true,
    resolvedCtor: true,
    invalidWhenDefined: "SyntaxError",
  });
});

test("valid and forbidden custom element names match HTML 4.13.3", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body>
      <script>
        (async () => {
          const valid = [
            "annotation-xml-custom",
            "a-!",
            "a-:",
            "a-\\u{1F171}",
            "a\\u{1F171}-element",
          ];
          const forbidden = [
            "annotation-xml",
            "color-profile",
            "font-face",
            "font-face-src",
            "font-face-uri",
            "font-face-format",
            "font-face-name",
            "missing-glyph",
          ];

          const plainProto = Object.getPrototypeOf(document.createElement("section"));
          const validResults = [];
          for (const name of valid) {
            const created = document.createElement(name);
            const host = document.createElement("div");
            host.innerHTML = "<" + name + ">";
            const parsed = host.firstChild;
            const shadowOk = created.attachShadow({ mode: "open" }) instanceof ShadowRoot;
            const ctor = function () {};
            ctor.prototype = HTMLElement;
            customElements.define(name, ctor);
            const resolved = (await customElements.whenDefined(name)) === ctor;
            validResults.push({
              name,
              createdProto:
                Object.getPrototypeOf(created) === plainProto &&
                created instanceof HTMLElement &&
                !(created instanceof HTMLUnknownElement),
              parsedLocalName: parsed?.localName === name,
              parsedProto:
                Object.getPrototypeOf(parsed) === plainProto &&
                parsed instanceof HTMLElement &&
                !(parsed instanceof HTMLUnknownElement),
              shadowOk,
              resolved,
            });
          }

          const forbiddenResults = [];
          for (const name of forbidden) {
            const el = document.createElement(name);
            let defineErr = null;
            try {
              customElements.define(name, class extends HTMLElement {});
            } catch (err) {
              defineErr = err?.name ?? String(err);
            }
            const whenErr = await customElements
              .whenDefined(name)
              .then(() => null, (err) => err?.name ?? String(err));
            forbiddenResults.push({
              name,
              unknownProto: Object.getPrototypeOf(el) === HTMLUnknownElement.prototype,
              defineErr,
              whenErr,
            });
          }

          window.__names = JSON.stringify({
            validAllPass: validResults.every(
              (r) =>
                r.createdProto && r.parsedLocalName && r.parsedProto && r.shadowOk && r.resolved,
            ),
            validCount: validResults.length,
            forbiddenAllPass: forbiddenResults.every(
              (r) => r.unknownProto && r.defineErr === "SyntaxError" && r.whenErr === "SyntaxError",
            ),
            forbiddenCount: forbiddenResults.length,
          });
        })();
      </script>
    </body>`,
  );

  await page.waitForFunction("typeof window.__names === 'string'");
  expect(await page.evaluate("JSON.parse(window.__names)")).toEqual({
    validAllPass: true,
    validCount: 5,
    forbiddenAllPass: true,
    forbiddenCount: 8,
  });
});

test("upgrade enforces AlreadyConstructed and SameValue checks", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body>
      <self-after></self-after>
      <self-before></self-before>
      <wrong-el id="first"></wrong-el>
      <wrong-el id="second"></wrong-el>
      <returns-text></returns-text>
      <returns-non-html></returns-non-html>
      <script>
        const errors = {};
        let currentKey = "";
        window.onerror = (_msg, _url, _line, _col, err) => {
          errors[currentKey] = err?.name ?? String(err);
          return true;
        };

        currentKey = "selfAfter";
        class SelfAfter extends HTMLElement {
          constructor(stop) {
            super();
            if (!stop) new SelfAfter(true);
          }
        }
        customElements.define("self-after", SelfAfter);

        currentKey = "selfBefore";
        class SelfBefore extends HTMLElement {
          constructor(stop) {
            if (!stop) new SelfBefore(true);
            super();
          }
        }
        customElements.define("self-before", SelfBefore);

        currentKey = "wrongEl";
        const first = document.getElementById("first");
        const second = document.getElementById("second");
        class WrongEl extends HTMLElement {
          constructor() {
            super();
            if (this === first) return second;
          }
        }
        customElements.define("wrong-el", WrongEl);

        currentKey = "returnsText";
        class ReturnsText extends HTMLElement {
          constructor() {
            return new Text();
          }
        }
        customElements.define("returns-text", ReturnsText);

        currentKey = "returnsNonHtml";
        class ReturnsNonHtml extends HTMLElement {
          constructor() {
            return document.createElementNS("", "test");
          }
        }
        customElements.define("returns-non-html", ReturnsNonHtml);

        let directHtmlErr = null;
        try {
          new HTMLElement();
        } catch (err) {
          directHtmlErr = err?.name ?? String(err);
        }
        customElements.define("custom-html-element", HTMLElement);

        // Re-entrant document.createElement() still yields distinct instances.
        let nested;
        let reentry = true;
        class ReentrantCreate extends HTMLElement {
          constructor() {
            if (reentry) {
              reentry = false;
              nested = document.createElement("reentrant-create");
            }
            super();
          }
        }
        customElements.define("reentrant-create", ReentrantCreate);
        const outer = document.createElement("reentrant-create");

        window.__upgrade = JSON.stringify({
          errors,
          directHtmlErr,
          createAfterWrongEl: document.createElement("wrong-el") instanceof WrongEl,
          reentrantDistinct:
            outer instanceof ReentrantCreate &&
            nested instanceof ReentrantCreate &&
            outer !== nested,
        });
      </script>
    </body>`,
  );

  expect(await page.evaluate("JSON.parse(window.__upgrade)")).toEqual({
    errors: {
      selfAfter: "TypeError",
      selfBefore: "TypeError",
      wrongEl: "TypeError",
      returnsText: "TypeError",
      returnsNonHtml: "TypeError",
    },
    directHtmlErr: "TypeError",
    createAfterWrongEl: true,
    reentrantDistinct: true,
  });
});

test("cloneNode, importNode, and Range clone/extract upgrade in tree order", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body>
      <c-e id="root">
        <c-e id="root-0">
          <c-e id="root-0-0">
            <c-e id="root-0-0-0"></c-e>
            <span id="start"></span>
          </c-e>
        </c-e>
        <c-e id="root-1"></c-e>
        <span id="end"></span>
      </c-e>
      <script>
        let logs = [];
        class CE extends HTMLElement {
          static observedAttributes = ["data-x"];
          constructor() {
            super();
            logs.push("ctor:" + this.id);
          }
          attributeChangedCallback(name, oldVal, newVal) {
            logs.push("attr:" + this.id + ":" + name + "=" + newVal);
          }
        }
        customElements.define("c-e", CE);

        // Shallow clone copies attributes before upgrading.
        const single = document.createElement("c-e");
        single.id = "solo";
        single.setAttribute("data-x", "42");
        logs = [];
        const shallow = single.cloneNode(false);
        const shallowLogs = logs.slice();

        // Deep clone upgrades cloned custom elements in tree order.
        const box = document.createElement("div");
        const a = document.createElement("c-e");
        a.id = "a";
        const b = document.createElement("c-e");
        b.id = "b";
        a.appendChild(b);
        box.appendChild(a);
        logs = [];
        const deepBox = box.cloneNode(true);
        const deepLogs = logs.slice();

        // Template content cloneNode stays inert; importNode upgrades with attributes.
        const tpl = document.createElement("template");
        tpl.innerHTML = '<c-e id="t1" data-x="7"><c-e id="t2"></c-e></c-e>';
        logs = [];
        const inertFrag = tpl.content.cloneNode(true);
        const inertLogs = logs.slice();
        logs = [];
        const importedFrag = document.importNode(tpl.content, true);
        const importLogs = logs.slice();

        // Range.cloneContents and Range.extractContents invoke constructors in tree order.
        const makeRange = () => {
          const r = new Range();
          r.setStart(document.getElementById("start"), 0);
          r.setEnd(document.getElementById("end"), 0);
          return r;
        };
        logs = [];
        makeRange().cloneContents();
        const rangeCloneLogs = logs.slice();
        logs = [];
        makeRange().extractContents();
        const rangeExtractLogs = logs.slice();

        window.__cloneRange = JSON.stringify({
          shallowInstance: shallow instanceof CE,
          shallowLogs,
          deepInstances: [
            deepBox.querySelector("#a") instanceof CE,
            deepBox.querySelector("#b") instanceof CE,
          ],
          deepLogs,
          inertInstance: inertFrag.querySelector("#t1") instanceof CE,
          inertLogs,
          importInstance: importedFrag.querySelector("#t1") instanceof CE,
          importLogs,
          rangeCloneLogs,
          rangeExtractLogs,
        });
      </script>
    </body>`,
  );

  expect(await page.evaluate("JSON.parse(window.__cloneRange)")).toEqual({
    shallowInstance: true,
    shallowLogs: ["ctor:solo", "attr:solo:data-x=42"],
    deepInstances: [true, true],
    deepLogs: ["ctor:a", "ctor:b"],
    inertInstance: false,
    inertLogs: [],
    importInstance: true,
    importLogs: ["ctor:t1", "attr:t1:data-x=7", "ctor:t2"],
    rangeCloneLogs: ["ctor:root-0", "ctor:root-0-0", "ctor:root-1"],
    rangeExtractLogs: ["ctor:root-0", "ctor:root-0-0"],
  });
});
