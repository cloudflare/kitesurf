// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// input.list resolves the list attribute's ID in the input's own tree, in tree order, so a shadow
// root or detached tree never reaches the document's datalist, and a non-datalist that holds the
// ID first never falls through to a later datalist.
// https://html.spec.whatwg.org/multipage/input.html#concept-input-list
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("input.list resolves a datalist inside the input's shadow tree", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><title>t</title>
    <datalist id="datalist"></datalist>
    <div id="host"></div>`,
    { waitUntil: "domcontentloaded" },
  );
  const result = await page.evaluate(() => {
    const host = document.getElementById("host");
    if (!host) throw new Error("missing #host");
    const root = host.attachShadow({ mode: "open" });
    const input = document.createElement("input");
    input.setAttribute("list", "datalist");
    root.appendChild(input);

    const beforeIsNull = input.list === null;
    const datalist = document.createElement("datalist");
    datalist.id = "datalist";
    root.appendChild(datalist);
    const resolvesShadowDatalist = input.list === datalist;
    datalist.remove();
    const afterRemovalIsNull = input.list === null;

    return {
      beforeIsNull,
      resolvesShadowDatalist,
      afterRemovalIsNull,
      lightDatalistIsDatalist: document.getElementById("datalist") instanceof HTMLDataListElement,
    };
  });
  expect(result).toEqual({
    beforeIsNull: true,
    resolvesShadowDatalist: true,
    afterRemovalIsNull: true,
    lightDatalistIsDatalist: true,
  });
}, 60_000);

test("a standalone detached input never resolves the document's datalist", async ({ page }) => {
  await setContent(page, `<!doctype html><title>t</title><datalist id="datalist"></datalist>`, {
    waitUntil: "domcontentloaded",
  });
  const result = await page.evaluate(() => {
    const input = document.createElement("input");
    input.setAttribute("list", "datalist");
    return {
      connected: input.isConnected,
      hasList: input.list !== null,
      documentHasDatalist: document.getElementById("datalist") instanceof HTMLDataListElement,
    };
  });
  expect(result).toEqual({
    connected: false,
    hasList: false,
    documentHasDatalist: true,
  });
}, 60_000);

test("a detached container resolves the datalist in its own tree", async ({ page }) => {
  await setContent(page, `<!doctype html><title>t</title><datalist id="det"></datalist>`, {
    waitUntil: "domcontentloaded",
  });
  const result = await page.evaluate(() => {
    const container = document.createElement("div");
    const input = document.createElement("input");
    input.setAttribute("list", "det");
    const datalist = document.createElement("datalist");
    datalist.id = "det";
    container.append(input, datalist);
    return {
      connected: container.isConnected,
      resolvesContainerDatalist: input.list === datalist,
    };
  });
  expect(result).toEqual({
    connected: false,
    resolvesContainerDatalist: true,
  });
}, 60_000);

test("a non-datalist holding the ID first does not fall through to a datalist", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><title>t</title>
    <span id="dup"></span><datalist id="dup"></datalist><input id="light-input" list="dup">`,
    { waitUntil: "domcontentloaded" },
  );
  const result = await page.evaluate(() => {
    const lightInput = document.getElementById("light-input");
    if (!(lightInput instanceof HTMLInputElement)) throw new Error("missing #light-input");

    const container = document.createElement("div");
    const span = document.createElement("span");
    span.id = "detached-dup";
    const datalist = document.createElement("datalist");
    datalist.id = "detached-dup";
    const detachedInput = document.createElement("input");
    detachedInput.setAttribute("list", "detached-dup");
    container.append(span, datalist, detachedInput);

    return {
      lightHasList: lightInput.list !== null,
      detachedHasList: detachedInput.list !== null,
    };
  });
  expect(result).toEqual({
    lightHasList: false,
    detachedHasList: false,
  });
}, 60_000);

// Negative control: a light-DOM input still resolves a light-DOM datalist, and an empty or
// absent list attribute names nothing.
test("a light-DOM input keeps resolving its document datalist", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><title>t</title>
    <div id="light-container"><input id="light-input" list="datalist"></div>
    <input id="empty-list" list=""><input id="no-list">`,
    { waitUntil: "domcontentloaded" },
  );
  const result = await page.evaluate(() => {
    const container = document.getElementById("light-container");
    const input = document.getElementById("light-input");
    const emptyList = document.getElementById("empty-list");
    const noList = document.getElementById("no-list");
    if (!container) throw new Error("missing #light-container");
    if (!(input instanceof HTMLInputElement)) throw new Error("missing #light-input");
    if (!(emptyList instanceof HTMLInputElement)) throw new Error("missing #empty-list");
    if (!(noList instanceof HTMLInputElement)) throw new Error("missing #no-list");

    const beforeIsNull = input.list === null;
    const datalist = document.createElement("datalist");
    datalist.id = "datalist";
    container.appendChild(datalist);
    const resolvesLightDatalist = input.list === datalist;
    datalist.remove();

    return {
      beforeIsNull,
      resolvesLightDatalist,
      afterRemovalIsNull: input.list === null,
      emptyListIsNull: emptyList.list === null,
      noListIsNull: noList.list === null,
    };
  });
  expect(result).toEqual({
    beforeIsNull: true,
    resolvesLightDatalist: true,
    afterRemovalIsNull: true,
    emptyListIsNull: true,
    noListIsNull: true,
  });
}, 60_000);
