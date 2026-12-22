// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The microbenchmarks that load a page. Each page is about one kind of content.

import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { css, html, library, png } from "./micro-site.mjs";

const asset = (path) => readFileSync(resolve(import.meta.dirname, "../engine", path));
const page = (head, body, files = {}, options = {}) => ({
  html: `<!doctype html><html lang="en"><head><meta charset="utf-8"><title>micro</title>
<meta name="viewport" content="width=device-width,initial-scale=1">${head}</head><body>${body}</body></html>`,
  files,
  ...options,
});
const style = (...sheets) => `<style>${sheets.join("\n")}</style>`;
const each = (count, make) => Array.from({ length: count }, (_, i) => make(i));
const inserted = (urls) => `<script>for (const src of ${JSON.stringify(urls)}) {
  const s = document.createElement("script"); s.src = src; s.async = false; document.head.append(s); }</script>`;

const libraries = Object.fromEntries(each(6, (i) => [`/lib${i}.js`, library(120, 20 + i)]));
const small = Object.fromEntries(
  each(60, (i) => [
    `/s${i}.js`,
    `(self.q=self.q||[]).push(${i});window.w${i}=function(){return ${i}};`,
  ]),
);
const modules = Object.fromEntries(
  each(60, (i) => {
    const imports = [2 * i + 1, 2 * i + 2].filter((n) => n < 60);
    return [
      `/m${i}.js`,
      `${imports.map((n) => `import d${n}, { v as v${n} } from "./m${n}.js";`).join("\n")}
export const v = ${i}; export default function f() { return v + ${imports.map((n) => `v${n} + d${n}()`).join(" + ") || 0}; }
export class K${i} { static name2 = "k"; run() { return import.meta.url; } }\n`,
    ];
  }),
);
const tags = (urls, attributes = "") =>
  urls.map((url) => `<script src="${url}" ${attributes}></script>`).join("\n");
const json = JSON.stringify(
  each(3000, (id) => ({
    id,
    name: "item " + id,
    tags: ["a", "b"],
    price: id / 7,
    ok: id % 2 === 0,
    sub: { x: null },
  })),
);

/** Pages by name. `screenshot` also paints the page. */
export const LOADS = {
  "load-blank": page("", ""),
  "load-article": page(style(css.base), html.article(250)),
  "load-cards": page(style(css.base), html.cards(400)),
  "load-table": page(
    style(css.base, "table{border-collapse:collapse}td{border:1px solid #ccc}"),
    html.table(250),
  ),
  "load-form": page(style(css.base), html.form(90)),
  "load-menu": page(
    style(css.base, "li{display:inline-block}ul ul{position:absolute;left:-9999px}"),
    html.menu(3, 6),
  ),
  "load-messy-html": page("", html.messy(300)),
  "load-languages": page(style(css.base), html.scripts(180)),
  "load-floats": page(style(css.base, css.columns), html.article(200)),
  "load-css-inline": page(style(css.base, css.utilities(6000)), html.article(20)),
  "load-css-linked": page(
    each(6, (i) => `<link rel="stylesheet" href="/c${i}.css">`).join(""),
    html.cards(40),
    Object.fromEntries(
      each(6, (i) => [`/c${i}.css`, `@charset "utf-8";${css.base}${css.utilities(1200)}`]),
    ),
  ),
  "load-css-matching": page(style(css.base, css.matching), html.cards(250) + html.article(120)),
  "load-css-motion": page(style(css.base, css.motion), html.cards(200)),
  "load-paint": page(style(css.base, css.visual), html.cards(80), {}, { screenshot: true }),
  "load-paint-text": page(
    style(css.base),
    html.article(60) + html.scripts(40),
    {},
    { screenshot: true },
  ),
  "load-svg": page(style(css.base), html.icons(150), {}, { screenshot: true }),
  "load-images": page(
    style(
      css.base,
      "img{width:200px;height:auto;object-fit:cover}.bg{height:90px;background:url(/i0.png) 50%/cover}",
    ),
    each(
      12,
      (i) =>
        `<img src="/i${i % 6}.png?${i}" alt="x" loading="${i % 2 ? "lazy" : "eager"}" srcset="/i${i % 6}.png?${i} 1x"><div class="bg"></div>`,
    ).join("") +
      `<img src="/logo.svg"><picture><source srcset="/i1.png" media="(min-width:1px)"><img src="/i2.png"></picture>`,
    {
      ...Object.fromEntries(each(6, (i) => [`/i${i}.png`, png(500 + 20 * i, 320)])),
      "/logo.svg": `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">${html.icons(3)}</svg>`,
    },
    { screenshot: true },
  ),
  "load-fonts": page(
    style(
      css.base,
      `@font-face{font-family:A;src:url(/a.woff2) format("woff2");font-weight:100 900;font-display:swap}
@font-face{font-family:B;src:url(/b.woff2)}@font-face{font-family:C;src:url(/c.woff2);unicode-range:U+400-4FF}
body{font-family:A,C,sans-serif}h2{font-family:B,serif;font-weight:700}`,
    ),
    html.article(50) + html.scripts(20),
    {
      "/a.woff2": asset("public/fonts/inter-latin-variable.woff2"),
      "/b.woff2": asset("test/fixtures-worker/assets/bungee.woff2"),
      "/c.woff2": asset("test/fixtures-worker/assets/noto-cyrillic-subset.woff2"),
    },
  ),
  "load-scripts-markup": page(tags(Object.keys(libraries)), html.article(10), libraries),
  "load-scripts-inserted": page(inserted(Object.keys(libraries)), html.article(10), libraries),
  "load-scripts-defer": page(tags(Object.keys(libraries), "defer"), html.article(10), libraries),
  "load-scripts-small": page(tags(Object.keys(small)), html.article(10), small),
  "load-scripts-small-inserted": page(inserted(Object.keys(small)), html.article(10), small),
  "load-scripts-inline": page(
    "",
    each(
      120,
      (i) =>
        `<div id="d${i}"></div><script>var v${i}=document.getElementById("d${i}");v${i}.textContent="n${i}";window.dataLayer=window.dataLayer||[];dataLayer.push({event:"e${i}"});</script>`,
    ).join("\n"),
  ),
  "load-modules": page(
    `<script type="importmap">{"imports":{"app":"/m0.js"}}</script><script type="module">import f from "app"; document.title = f();</script>`,
    html.article(10),
    modules,
  ),
  "load-modules-dynamic": page(
    `<script type="module">const m = await import("/m0.js"); document.title = m.default();</script>`,
    "",
    modules,
  ),
  "load-json": page(
    `<script id="data" type="application/json">${json}</script>`,
    `<p id="o"></p><script>o.textContent = JSON.parse(data.textContent).length</script>`,
  ),
  "load-fetch": page(
    `<script>addEventListener("DOMContentLoaded", async () => {
      const got = await Promise.all(Array.from({ length: 12 }, (_, i) => fetch("/data.json?" + i, { headers: { "x-a": "b" } }).then((r) => r.json())));
      for (const type of ["text", "json", "arraybuffer"]) { const x = new XMLHttpRequest(); x.open("GET", "/data.json?x" + type); x.responseType = type; x.onload = () => { document.title += type; }; x.send(); }
      const text = await (await fetch("/data.json", { method: "POST", body: new URLSearchParams({ a: 1 }) })).text();
      navigator.sendBeacon("/b", "x"); document.title = got.length + text.length; });</script>`,
    "",
    { "/data.json": json.slice(0, 60_000).replace(/,\{[^{]*(\{[^}]*)?$/, "]") },
  ),
  "load-frames": page(
    "",
    each(
      6,
      (i) =>
        `<iframe src="/f${i}.html" width="300" height="200"></iframe><iframe srcdoc="&lt;p>hi ${i}&lt;/p>"></iframe>`,
    ).join(""),
    Object.fromEntries(
      each(6, (i) => [
        `/f${i}.html`,
        page(
          style(css.base),
          html.article(5, i + 1) + `<script>parent.postMessage({ i: ${i} }, "*")</script>`,
        ).html,
      ]),
    ),
  ),
  "load-policies": page(
    tags(Object.keys(small).slice(0, 20), `crossorigin="anonymous"`),
    html.article(20),
    small,
    {
      headers: {
        "content-security-policy":
          "default-src 'self' https: data:; script-src 'self' 'unsafe-inline' 'unsafe-eval' https://*.example.com; style-src 'self' 'unsafe-inline'",
        "set-cookie": "session=abc; Path=/; Secure; HttpOnly; SameSite=Lax",
        "referrer-policy": "strict-origin-when-cross-origin",
      },
    },
  ),
};
