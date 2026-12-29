// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  const products = Array.from({ length: 40 }, (_, i) => ({
    id: i,
    name: "Product " + i,
    price: (i * 37) % 100,
    group: "g" + (i % 5),
    tags: ["t" + (i % 3), "new"],
  }));
  const h = (type, props, ...children) => ({ type, props: props || {}, children: children.flat() });
  const view = (n) =>
    h(
      "ul",
      { class: "list" },
      products
        .slice(0, 10)
        .map((p) => h("li", { key: p.id, class: p.id === n ? "on" : "off" }, p.name)),
    );
  function diff(a, b, out) {
    if (typeof a !== typeof b || a.type !== b.type) {
      out.push(["replace", b]);
      return out;
    }
    if (typeof a === "string") {
      if (a !== b) out.push(["text", b]);
      return out;
    }
    for (const k in b.props) if (a.props[k] !== b.props[k]) out.push(["set", k, b.props[k]]);
    for (let k = 0; k < b.children.length; k++) diff(a.children[k], b.children[k], out);
    return out;
  }
  const render = (node) =>
    typeof node === "string"
      ? escapeHtml(node)
      : "<" +
        node.type +
        Object.keys(node.props)
          .map((k) => " " + k + '="' + escapeHtml(String(node.props[k])) + '"')
          .join("") +
        ">" +
        node.children.map(render).join("") +
        "</" +
        node.type +
        ">";
  const MAP = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
  const escapeHtml = (s) => s.replace(/[&<>"']/g, (c) => MAP[c]);
  function classNames(...args) {
    const out = [];
    for (const a of args) {
      if (!a) continue;
      if (typeof a === "string") out.push(a);
      else if (Array.isArray(a)) out.push(classNames(...a));
      else for (const k in a) if (a[k]) out.push(k);
    }
    return out.join(" ");
  }
  class Emitter {
    constructor() {
      this.map = {};
    }
    on(n, f) {
      (this.map[n] = this.map[n] || []).push(f);
      return () => this.off(n, f);
    }
    off(n, f) {
      this.map[n] = this.map[n].filter((x) => x !== f);
    }
    emit(n, ...a) {
      (this.map[n] || []).forEach((f) => f(...a));
    }
  }
  const parseQuery = (s) =>
    s
      .replace(/^\?/, "")
      .split("&")
      .reduce((o, p) => {
        const [k, v = ""] = p.split("=");
        o[decodeURIComponent(k)] = decodeURIComponent(v);
        return o;
      }, {});
  const reducer = (state, action) => {
    switch (action.type) {
      case "add":
        return { ...state, items: [...state.items, action.item] };
      case "remove":
        return { ...state, items: state.items.filter((x) => x.id !== action.id) };
      default:
        return state;
    }
  };
  const shallowEqual = (a, b) => {
    const k = Object.keys(a);
    return k.length === Object.keys(b).length && k.every((n) => Object.is(a[n], b[n]));
  };
  return {
    page__vdom_build: (() => {
      let r;
      return function (n) {
        const __c = n / 16;
        for (let i = 0; i < __c; i++) {
          r = view(i % 10);
        }
        return r;
      };
    })(),
    page__vdom_diff: (() => {
      let r;
      const one = view(1),
        two = view(2);
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = diff(one, two, []);
        }
        return r;
      };
    })(),
    page__render_html: (() => {
      let r;
      const tree = view(1);
      return function (n) {
        const __c = n / 64;
        for (let i = 0; i < __c; i++) {
          r = render(tree);
        }
        return r;
      };
    })(),
    page__escape_html: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = escapeHtml('<a href="x">Tom & Ann</a>');
        }
        return r;
      };
    })(),
    page__class_names: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = classNames("btn", { active: i & 1, wide: true }, ["a", null]);
        }
        return r;
      };
    })(),
    page__event_emit: (() => {
      let r;
      const e = new Emitter();
      let seen = 0;
      for (let k = 0; k < 4; k++)
        e.on("change", (v) => {
          seen += v;
        });
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          e.emit("change", i);
        }
        return r;
      };
    })(),
    page__event_on_off: (() => {
      let r;
      const e = new Emitter();
      const f = () => {};
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          e.on("x", f)();
        }
        return r;
      };
    })(),
    page__parse_query: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = parseQuery("?utm_source=mail&id=42&q=red%20shoes");
        }
        return r;
      };
    })(),
    page__build_query: (() => {
      let r;
      const q = { a: 1, b: "x y", c: "z" };
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = Object.entries(q)
            .map(([k, v]) => k + "=" + encodeURIComponent(v))
            .join("&");
        }
        return r;
      };
    })(),
    page__parse_cookies: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Object.fromEntries(
            "a=1; session=xyz; theme=dark".split("; ").map((c) => c.split("=")),
          );
        }
        return r;
      };
    })(),
    page__reducer_add_remove: (() => {
      let r;
      const state = { items: products.slice(0, 10), open: false };
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = reducer(reducer(state, { type: "add", item: { id: 99 } }), { type: "remove", id: 3 });
        }
        return r;
      };
    })(),
    page__shallow_equal: (() => {
      let r;
      const copy = { ...products[0] };
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = shallowEqual(products[0], copy);
        }
        return r;
      };
    })(),
    page__filter_sort_page: (() => {
      let r;
      return function (n) {
        const __c = n / 16;
        for (let i = 0; i < __c; i++) {
          r = products
            .filter((p) => p.price > 20)
            .sort((a, b) => a.price - b.price)
            .slice(0, 10);
        }
        return r;
      };
    })(),
    page__group_by: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = products.reduce((g, p) => {
            (g[p.group] ||= []).push(p);
            return g;
          }, {});
        }
        return r;
      };
    })(),
    page__cart_total: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = products.reduce((s, p) => s + p.price * 2, 0).toFixed(2);
        }
        return r;
      };
    })(),
    page__search_list: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          const q = "DUCT 3".toLowerCase();
          r = products.filter((p) => p.name.toLowerCase().includes(q));
        }
        return r;
      };
    })(),
    page__memoize: (() => {
      let r;
      const memo = (f) => {
        const c = new Map();
        return (x) => {
          const k = JSON.stringify([x]);
          if (!c.has(k)) c.set(k, f(x));
          return c.get(k);
        };
      };
      const m = memo((x) => x * 2);
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = m(i & 15);
        }
        return r;
      };
    })(),
    page__translate: (() => {
      let r;
      const data = { name: "Ann", n: 3 };
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = "Hello {name}, you have {n} messages".replace(/\{(\w+)\}/g, (_, k) => data[k]);
        }
        return r;
      };
    })(),
    page__deep_clone: (() => {
      let r;
      const clone = (o) =>
        o === null || typeof o !== "object"
          ? o
          : Array.isArray(o)
            ? o.map(clone)
            : Object.fromEntries(Object.entries(o).map(([k, v]) => [k, clone(v)]));
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = clone(products[1]);
        }
        return r;
      };
    })(),
    page__uuid: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = "xxxxxxxx-xxxx-4xxx".replace(/x/g, () => ((Math.random() * 16) | 0).toString(16));
        }
        return r;
      };
    })(),
    page__proxy_state: (() => {
      let r;
      const state = new Proxy(
        { count: 0 },
        { get: (t, k, p) => Reflect.get(t, k, p), set: (t, k, v, p) => Reflect.set(t, k, v, p) },
      );
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          state.count = i;
          r = state.count;
        }
        return r;
      };
    })(),
    page__module_exports: (() => {
      let r;
      const mods = [
        (m, e) => {
          e.a = 1;
        },
        (m, e) => {
          Object.defineProperty(e, "b", { enumerable: true, get: () => 2 });
        },
      ];
      const load = (id) => {
        const m = { exports: {} };
        mods[id](m, m.exports);
        return m.exports;
      };
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = load(i & 1);
        }
        return r;
      };
    })(),
  };
})();
