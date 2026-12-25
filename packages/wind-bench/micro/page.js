// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Whole small jobs from everyday page code: frameworks, forms, lists and analytics.

setup(`
  const products = Array.from({ length: 40 }, (_, i) => ({ id: i, name: "Product " + i, price: (i * 37) % 100, group: "g" + (i % 5), tags: ["t" + (i % 3), "new"] }));
  const h = (type, props, ...children) => ({ type, props: props || {}, children: children.flat() });
  const view = (n) => h("ul", { class: "list" }, products.slice(0, 10).map((p) => h("li", { key: p.id, class: p.id === n ? "on" : "off" }, p.name)));
  function diff(a, b, out) {
    if (typeof a !== typeof b || a.type !== b.type) { out.push(["replace", b]); return out; }
    if (typeof a === "string") { if (a !== b) out.push(["text", b]); return out; }
    for (const k in b.props) if (a.props[k] !== b.props[k]) out.push(["set", k, b.props[k]]);
    for (let k = 0; k < b.children.length; k++) diff(a.children[k], b.children[k], out);
    return out;
  }
  const render = (node) => typeof node === "string" ? escapeHtml(node) : "<" + node.type + Object.keys(node.props).map((k) => " " + k + '="' + escapeHtml(String(node.props[k])) + '"').join("") + ">" + node.children.map(render).join("") + "</" + node.type + ">";
  const MAP = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
  const escapeHtml = (s) => s.replace(/[&<>"']/g, (c) => MAP[c]);
  function classNames(...args) { const out = []; for (const a of args) { if (!a) continue; if (typeof a === "string") out.push(a); else if (Array.isArray(a)) out.push(classNames(...a)); else for (const k in a) if (a[k]) out.push(k); } return out.join(" "); }
  class Emitter { constructor() { this.map = {}; } on(n, f) { (this.map[n] = this.map[n] || []).push(f); return () => this.off(n, f); } off(n, f) { this.map[n] = this.map[n].filter((x) => x !== f); } emit(n, ...a) { (this.map[n] || []).forEach((f) => f(...a)); } }
  const parseQuery = (s) => s.replace(/^\\?/, "").split("&").reduce((o, p) => { const [k, v = ""] = p.split("="); o[decodeURIComponent(k)] = decodeURIComponent(v); return o; }, {});
  const reducer = (state, action) => { switch (action.type) { case "add": return { ...state, items: [...state.items, action.item] }; case "remove": return { ...state, items: state.items.filter((x) => x.id !== action.id) }; default: return state; } };
  const shallowEqual = (a, b) => { const k = Object.keys(a); return k.length === Object.keys(b).length && k.every((n) => Object.is(a[n], b[n])); };`);

op("vdom build", `r = view(i % 10);`);
op("vdom diff", `r = diff(one, two, []);`, `const one = view(1), two = view(2)`);
op("render html", `r = render(tree);`, `const tree = view(1)`);
op("escape html", `r = escapeHtml('<a href=\"x\">Tom & Ann</a>');`);
op("class names", `r = classNames('btn', { active: i & 1, wide: true }, ['a', null]);`);
op(
  "event emit",
  `e.emit('change', i);`,
  `const e = new Emitter(); let seen = 0; for (let k = 0; k < 4; k++) e.on('change', (v) => { seen += v; })`,
);
op("event on off", `e.on('x', f)();`, `const e = new Emitter(); const f = () => {}`);
op("parse query", `r = parseQuery('?utm_source=mail&id=42&q=red%20shoes');`);
op(
  "build query",
  `r = Object.entries(q).map(([k, v]) => k + '=' + encodeURIComponent(v)).join('&');`,
  `const q = { a: 1, b: 'x y', c: 'z' }`,
);
op(
  "parse cookies",
  `r = Object.fromEntries('a=1; session=xyz; theme=dark'.split('; ').map((c) => c.split('=')));`,
);
op(
  "reducer add remove",
  `r = reducer(reducer(state, { type: 'add', item: { id: 99 } }), { type: 'remove', id: 3 });`,
  `const state = { items: products.slice(0, 10), open: false }`,
);
op("shallow equal", `r = shallowEqual(products[0], copy);`, `const copy = { ...products[0] }`);
op(
  "filter sort page",
  `r = products.filter((p) => p.price > 20).sort((a, b) => a.price - b.price).slice(0, 10);`,
);
op("group by", `r = products.reduce((g, p) => { (g[p.group] ||= []).push(p); return g; }, {});`);
op("cart total", `r = products.reduce((s, p) => s + p.price * 2, 0).toFixed(2);`);
op(
  "search list",
  `const q = 'DUCT 3'.toLowerCase(); r = products.filter((p) => p.name.toLowerCase().includes(q));`,
);
op(
  "memoize",
  `r = m(i & 15);`,
  `const memo = (f) => { const c = new Map(); return (x) => { const k = JSON.stringify([x]); if (!c.has(k)) c.set(k, f(x)); return c.get(k); }; }; const m = memo((x) => x * 2)`,
);
op(
  "translate",
  `r = 'Hello {name}, you have {n} messages'.replace(/\\{(\\w+)\\}/g, (_, k) => data[k]);`,
  `const data = { name: 'Ann', n: 3 }`,
);
op(
  "deep clone",
  `r = clone(products[1]);`,
  `const clone = (o) => o === null || typeof o !== 'object' ? o : Array.isArray(o) ? o.map(clone) : Object.fromEntries(Object.entries(o).map(([k, v]) => [k, clone(v)]))`,
);
op(
  "uuid",
  `r = 'xxxxxxxx-xxxx-4xxx'.replace(/x/g, () => ((Math.random() * 16) | 0).toString(16));`,
);
op(
  "proxy state",
  `state.count = i; r = state.count;`,
  `const state = new Proxy({ count: 0 }, { get: (t, k, p) => Reflect.get(t, k, p), set: (t, k, v, p) => Reflect.set(t, k, v, p) })`,
);
op(
  "module exports",
  `r = load(i & 1);`,
  `const mods = [(m, e) => { e.a = 1; }, (m, e) => { Object.defineProperty(e, 'b', { enumerable: true, get: () => 2 }); }]; const load = (id) => { const m = { exports: {} }; mods[id](m, m.exports); return m.exports; }`,
);
