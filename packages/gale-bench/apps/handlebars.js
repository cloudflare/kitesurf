// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Templates compiled in the page, so the hot functions come from `new Function`.

import Handlebars from "handlebars/dist/handlebars.js";

import { checksum, randomFrom, words } from "./shared.js";

const PAGE = `<h1>{{title}}</h1>{{#each sections}}<section id="s{{@index}}"><h2>{{upper name}}</h2>
{{#if rows.length}}<table>{{#each rows}}<tr class="{{#if hot}}hot{{else}}cold{{/if}}"><td>{{id}}</td>
<td>{{label}}</td><td>{{money price}}</td>{{> tags list=tags}}</tr>{{/each}}</table>
{{else}}<p>Nothing in {{../title}}</p>{{/if}}</section>{{/each}}`;

globalThis.__bench = {
  run(seed) {
    const random = randomFrom(seed);
    const engine = Handlebars.create();
    engine.registerHelper("upper", (text) => text.toUpperCase());
    engine.registerHelper("money", (value) => `$${value.toFixed(2)}`);
    engine.registerPartial("tags", "<td>{{#each list}}<b>{{this}}</b>{{/each}}</td>");
    const render = engine.compile(PAGE);
    let html = "";
    for (let page = 0; page < 6; page++) {
      const sections = Array.from({ length: 14 }, (_, s) => ({
        name: words(random, 2),
        rows: Array.from({ length: s % 5 ? 30 : 0 }, (_, id) => ({
          id,
          label: `<${words(random, 3)}>`,
          price: random() * 500,
          hot: random() > 0.5,
          tags: words(random, 3).split(" "),
        })),
      }));
      html = render({ title: `Page ${seed}.${page}`, sections });
    }
    return checksum(html);
  },
};
