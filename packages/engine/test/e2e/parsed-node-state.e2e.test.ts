// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const ICON = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
  <path d="M0 0h1v1z"/></svg>`;

// Icon loaders prepare the parsed root before they insert it, in a page's own script. Each document
// type runs the same preparation.
const PAGE = `<!doctype html><body><script>
  const prepare = (type) => {
    const doc = new DOMParser().parseFromString(${JSON.stringify(ICON)}, type);
    const svg = doc.querySelector("svg");
    const path = svg.querySelector("path");
    const log = [];
    const { classList, dataset, style } = svg;
    classList.add("icon", "old");
    classList.toggle("old");
    dataset.iconName = "x";
    style.setProperty("color", "red");
    svg.addEventListener("click", ({ target, currentTarget }) => {
      log.push(target.localName + " in " + currentTarget.localName);
    });
    doc.addEventListener("click", () => log.push("document"));
    path.dispatchEvent(new Event("click", { bubbles: true }));

    document.body.append(svg);
    classList.replace("icon", "ready");
    dataset.iconName += "y";
    style.width = "20px";
    path.dispatchEvent(new Event("click", { bubbles: true }));
    svg.removeAttribute("viewBox");
    return {
      log,
      attributes: Array.from(svg.attributes, ({ name, value }) => name + "=" + value),
      isSame: svg.classList === classList && svg.style === style,
      color: getComputedStyle(svg).color,
      width: svg.getBoundingClientRect().width,
      isTarget: doc instanceof EventTarget && svg instanceof EventTarget,
    };
  };
  globalThis.__result = [prepare("image/svg+xml"), prepare("text/html")];
</script></body>`;

test("what a page sets on a parsed node stays when the node moves in", async ({ page }) => {
  await setContent(page, PAGE);
  const prepared = {
    log: ["path in svg", "document", "path in svg"],
    attributes: [
      "xmlns=http://www.w3.org/2000/svg",
      "class=ready",
      "data-icon-name=xy",
      "style=color: red; width: 20px;",
    ],
    isSame: true,
    color: "rgb(255, 0, 0)",
    width: 20,
    isTarget: true,
  };
  expect(await page.evaluate("globalThis.__result")).toEqual([prepared, prepared]);
}, 60_000);

// A parsed document has no scripts, so an attribute of its markup is no listener there.
// The listener that the page adds to the same node is.
test("a parsed document runs no handler attribute", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body><script>
      globalThis.__log = [];
      const markup = '<button onclick="__log.push(1)">go</button>';
      const doc = new DOMParser().parseFromString(markup, "text/html");
      const button = doc.querySelector("button");
      button.addEventListener("click", () => __log.push("listener"));
      button.dispatchEvent(new Event("click", { bubbles: true }));
    </script></body>`,
  );
  expect(await page.evaluate("globalThis.__log")).toEqual(["listener"]);
}, 60_000);
