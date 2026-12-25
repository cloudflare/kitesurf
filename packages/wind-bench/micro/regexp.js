// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Regular expressions that pages use for checking and rewriting text.

setup(`
  const text = "Contact ann@example.com or +1 (555) 010-9999 before 2024-03-15.";
  const html = "<div class='a'>Hello <b>world</b> &amp; friends</div>";
  const slugs = ["Hello World", "Top 10 Shoes!", "a--b", "Crème brûlée"];`);

op("test simple", `r = /world/.test(html);`);
op(
  "test email",
  `r = re.test('ann.lee@example.co.uk');`,
  `const re = /^[^\\s@]+@[^\\s@]+\\.[^\\s@]+$/`,
);
op("test digits", `r = /^\\d+$/.test('1234567');`);
op("test ignore case", `r = /WORLD/i.test(html);`);
op("exec groups", `r = re.exec(text);`, `const re = /(\\d{4})-(\\d{2})-(\\d{2})/`);
op(
  "named groups",
  `r = text.match(re).groups.year;`,
  `const re = /(?<year>\\d{4})-(?<month>\\d{2})/`,
);
op("match all words", `r = text.match(/\\w+/g);`);
op("matchAll", `r = [...text.matchAll(/[a-z]+/g)].length;`);
op("replace spaces", `r = text.replace(/\\s+/g, ' ');`);
op("replace function", `r = text.replace(/[a-z]+/g, (w) => w[0]);`);
op("replace groups", `r = text.replace(/(\\d+)-(\\d+)/g, '$2-$1');`);
op("trim regexp", `r = '  value  '.replace(/^\\s+|\\s+$/g, '');`);
op("split regexp", `r = text.split(/[ ,.]+/);`);
op("slugify", `r = slugs[i & 3].toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '');`);
op("camel case", `r = 'background-color-top'.replace(/-([a-z])/g, (_, c) => c.toUpperCase());`);
op("strip tags", `r = html.replace(/<[^>]*>/g, '');`);
op(
  "user agent",
  `r = /chrome|safari|firefox/i.test(ua);`,
  `const ua = 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Safari/537.36'`,
);
op("new RegExp", `r = new RegExp('(^|\\\\s)' + slugs[i & 1] + '(\\\\s|$)');`);
