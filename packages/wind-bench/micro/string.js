// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Text work: names, paths, class lists and markup.

setup(`
  const text = "The quick brown fox jumps over the lazy dog, then rests.";
  const path = "/products/shoes/running/index.html?color=red&size=42";
  const names = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta"];
  const accented = "Crème brûlée à la carte — déjà vu";`);

op("concat two", `r = names[i & 7] + '-suffix';`);
op("concat number", `r = 'row-' + (i & 1023);`);
op("template", `r = \`<li class=\"\${names[i & 7]}\">\${i & 255}</li>\`;`);
op("build 32", `let s = ''; for (let k = 0; k < 32; k++) s += names[k & 7]; r = s.length;`);
op("charAt", `r = text.charAt(i & 31);`);
op("index", `r = text[i & 31];`);
op("charCodeAt", `r = text.charCodeAt(i & 31);`);
op(
  "walk chars",
  `let s = 0; for (let k = 0; k < text.length; k++) s += text.charCodeAt(k); r = s;`,
);
op("for of chars", `let s = 0; for (const c of text) if (c === 'o') s++; r = s;`);
op("equal", `r = names[i & 7] === 'gamma';`);
op("compare", `r = names[i & 7] < names[(i + 1) & 7];`);
op("localeCompare", `r = names[i & 7].localeCompare(names[(i + 1) & 7]);`);
op("indexOf", `r = text.indexOf('lazy');`);
op("includes", `r = text.includes('rests');`);
op("startsWith endsWith", `r = path.startsWith('/prod') && path.endsWith('42');`);
op("slice", `r = text.slice(4, 20);`);
op("substring", `r = text.substring(i & 15, 24);`);
op("substr", `r = text.substr(4, 8);`);
op("split space", `r = text.split(' ');`);
op("split chars", `r = text.split('');`);
op("split join", `r = path.split('/').join('.');`);
op("trim", `r = padded.trim();`, `const padded = '   some value \\n'`);
op("lower", `r = text.toLowerCase();`);
op("upper", `r = text.toUpperCase();`);
op("lower not ascii", `r = accented.toLowerCase();`);
op("replace text", `r = text.replace('fox', 'cat');`);
op("replaceAll text", `r = path.replaceAll('/', ':');`);
op("padStart", `r = String(i & 63).padStart(4, '0');`);
op("repeat", `r = 'ab'.repeat(16);`);
op("fromCharCode", `r = String.fromCharCode(65 + (i & 15));`);
op("capitalize", `const w = names[i & 7]; r = w.charAt(0).toUpperCase() + w.slice(1);`);
op("encodeURIComponent", `r = encodeURIComponent(text);`);
op("decodeURIComponent", `r = decodeURIComponent('a%20b%26c%3Dd');`);
op(
  "btoa like loop",
  `let h = 0; for (let k = 0; k < path.length; k++) h = (h * 31 + path.charCodeAt(k)) | 0; r = h;`,
);
