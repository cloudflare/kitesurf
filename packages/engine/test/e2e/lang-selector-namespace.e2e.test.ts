// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const HTML = `<!doctype html><div id="parent" lang="en-CA"></div>`;

test("lang sets the language of HTML and SVG elements only", async ({ page }) => {
  await setContent(page, HTML);

  const matched = await page.evaluate(() => {
    const parent = document.getElementById("parent");
    if (!parent) throw new Error("#parent missing from the fixture page");

    const foreign = document.createElementNS("urn:kitesurf:lang-test", "test");
    foreign.setAttribute("lang", "en-NZ");
    parent.append(foreign);

    const html = document.createElement("span");
    html.setAttribute("lang", "en-NZ");
    parent.append(html);

    const svg = document.createElementNS("http://www.w3.org/2000/svg", "g");
    svg.setAttribute("lang", "fr");
    parent.append(svg);

    return {
      foreignCa: foreign.matches(":lang(en-CA)"),
      foreignNz: foreign.matches(":lang(en-NZ)"),
      htmlNz: html.matches(":lang(en-NZ)"),
      htmlCa: html.matches(":lang(en-CA)"),
      svgFr: svg.matches(":lang(fr)"),
      svgCa: svg.matches(":lang(en-CA)"),
    };
  });

  expect(matched).toEqual({
    foreignCa: true,
    foreignNz: false,
    htmlNz: true,
    htmlCa: false,
    svgFr: true,
    svgCa: false,
  });
});

test("an empty lang stops inheritance on HTML elements", async ({ page }) => {
  await setContent(page, HTML);

  const matched = await page.evaluate(() => {
    const parent = document.getElementById("parent");
    if (!parent) throw new Error("#parent missing from the fixture page");

    const span = document.createElement("span");
    span.setAttribute("lang", "");
    parent.append(span);

    return {
      ca: span.matches(":lang(en-CA)"),
      en: span.matches(":lang(en)"),
    };
  });

  expect(matched).toEqual({ ca: false, en: false });
});

test("xml:lang on an SVG element wins over lang", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><div lang="en-CA"><svg id="svg" xml:lang="fr" lang="de"></svg></div>`,
  );

  const matched = await page.evaluate(() => {
    const svg = document.getElementById("svg");
    if (!svg) throw new Error("#svg missing from the fixture page");

    return {
      fr: svg.matches(":lang(fr)"),
      de: svg.matches(":lang(de)"),
      ca: svg.matches(":lang(en-CA)"),
    };
  });

  expect(matched).toEqual({ fr: true, de: false, ca: false });
});
