// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A long Markdown document to HTML: string scanning and regular expressions.

import { marked } from "marked";

import { checksum, randomFrom, words } from "./shared.js";

function section(random, number) {
  const some = (low, high) => low + Math.floor(random() * (high - low));
  const list = (make) => Array.from({ length: some(3, 8) }, (_, i) => make(i)).join("\n");
  const text = () =>
    `${words(random, some(8, 20))}, **${words(random, 2)}** and *${words(random, 1)}* in ` +
    `[${words(random, 2)}](https://example.com/${words(random, 1)}?a=1&b=2 "${words(random, 2)}"). ` +
    `Then \`${words(random, 1)}()\` <b>${words(random, 1)}</b> &amp; ~~${words(random, 1)}~~ ${words(random, some(4, 30))}.`;
  const blocks = [
    () => `${text()}\n${text()}`,
    () => list((i) => `${i + 1}. ${text()}`),
    () => list((i) => `- [${i % 2 ? "x" : " "}] ${words(random, 6)}\n  - ${text()}`),
    () => `\`\`\`js\nfor (let i = 0; i < ${some(2, 90)}; i++) ${words(random, 1)}(i);\n\`\`\``,
    () => `> ${text()}\n>\n> - ${words(random, 5)}`,
    () => `| ${words(random, 1)} | n |\n| --- | ---: |\n${list((i) => `| ${text()} | ${i} |`)}`,
    () => `![${words(random, 2)}](/${words(random, 1)}.png)\n\n---`,
  ];
  const body = Array.from({ length: 6 }, () => blocks[some(0, blocks.length)]());
  return `${"#".repeat(some(1, 4))} ${number}. ${words(random, 3)}\n\n${body.join("\n\n")}`;
}

globalThis.__bench = {
  run(seed) {
    const random = randomFrom(seed);
    const document = Array.from({ length: 15 }, (_, i) => section(random, i)).join("\n\n");
    return checksum(marked.parse(document));
  },
};
