// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Records grouped, sorted, joined and copied with lodash.

import _ from "lodash";

import { checksum, randomFrom, words } from "./shared.js";

function records(seed) {
  const random = randomFrom(seed);
  return _.times(1500, (id) => ({
    id,
    owner: words(random, 1),
    title: words(random, 4),
    price: Math.round(random() * 1e4) / 100,
    tags: words(random, 3).split(" "),
    place: { row: Math.floor(random() * 40), shelf: { level: Math.floor(random() * 6) } },
  }));
}

globalThis.__bench = {
  run(seed) {
    const items = records(seed);
    const byOwner = _.groupBy(items, "owner");
    const totals = _.mapValues(byOwner, (list) => _.round(_.sumBy(list, "price"), 2));
    const top = _.orderBy(items, ["place.shelf.level", "price"], ["asc", "desc"]).slice(0, 300);
    const copies = _.map(top, (item) => _.merge(_.cloneDeep(item), { place: { row: 0 }, seen: 1 }));
    const tags = _(items).flatMap("tags").countBy().toPairs().sortBy([1, 0]).reverse().value();
    const same = _.filter(items, _.matches({ place: { row: 7 } }));
    const names = _.uniqBy(items, (item) => _.camelCase(item.title)).map((i) =>
      _.kebabCase(i.title),
    );
    const line = _.template("<%= title %>: <% tags.forEach((t) => { %>[<%- t %>]<% }) %>");
    const text = _.map(copies.slice(0, 50), line).join("\n");
    const equal = _.isEqual(top, _.cloneDeep(top));
    return checksum(JSON.stringify([totals, tags, same.length, names.slice(0, 40), text, equal]));
  },
};
