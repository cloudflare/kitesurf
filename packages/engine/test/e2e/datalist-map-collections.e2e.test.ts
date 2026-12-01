// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTMLDataListElement.options and HTMLMapElement.areas are live
// HTMLCollections of their descendant option and area elements.
// https://html.spec.whatwg.org/#the-datalist-element
// https://html.spec.whatwg.org/#the-map-element
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<script>
  (function () {
    var datalist = document.createElement("datalist");
    datalist.innerHTML = '<option value="a"></option><option value="b"></option>';
    var map = document.createElement("map");
    map.innerHTML = "<area><area>";
    var options = datalist.options;
    var areas = map.areas;
    datalist.appendChild(document.createElement("option"));
    map.appendChild(document.createElement("area"));
    globalThis.__collectionReport = JSON.stringify({
      optionsIsCollection: options instanceof HTMLCollection,
      areasIsCollection: areas instanceof HTMLCollection,
      optionsLive: options.length,
      areasLive: areas.length,
      optionsKinds: Array.from(options).map(function (o) { return o.localName; }),
      areasKinds: Array.from(areas).map(function (a) { return a.localName; }),
    });
  })();
</script>`;

test("datalist.options and map.areas are live HTMLCollections", async ({ page, cdpSession }) => {
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__collectionReport")).toEqual({
    optionsIsCollection: true,
    areasIsCollection: true,
    optionsLive: 3,
    areasLive: 3,
    optionsKinds: ["option", "option", "option"],
    areasKinds: ["area", "area", "area"],
  });
}, 60_000);
