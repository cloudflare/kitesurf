// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The microbenchmarks that repeat one operation on a page. `setup` runs once and `op` many times.
// Both run in Wind, as scripts that a page inserts do.

const dom = (op, setup = "") => ({ setup, op });
const js = (op, setup = "") => ({ setup, op, bare: true });

export const OPS = {
  "dom-create": dom(`const box = document.createElement("div");
    for (let j = 0; j < 20; j++) { const e = document.createElement("span"); e.className = "x y" + j; e.id = "n" + j; e.textContent = "text " + j; box.appendChild(e); }
    root.append(box); box.remove();`),
  "dom-fragment": dom(`const f = document.createDocumentFragment();
    for (let j = 0; j < 10; j++) { const li = document.createElement("li"); li.append("a", document.createTextNode("b"), document.createComment("c")); f.insertBefore(li, f.firstChild); }
    root.replaceChildren(f);`),
  "dom-inner-html": dom(
    `root.innerHTML = markup; root.insertAdjacentHTML("beforeend", "<b>x</b>"); sink = root.outerHTML.length + root.innerText.length;`,
    `const markup = document.querySelector("#post-1").outerHTML + document.querySelector("#post-2").outerHTML;`,
  ),
  "dom-set-html": dom(
    `root.innerHTML = markup;`,
    `const markup = document.querySelector("#post-1").outerHTML;`,
  ),
  "dom-insert-html": dom(
    `root.insertAdjacentHTML("beforeend", "<b>x</b>"); root.lastChild.remove();`,
  ),
  "dom-outer-html": dom(
    `sink += post.outerHTML.length;`,
    `const post = document.querySelector("#post-1");`,
  ),
  "dom-inner-text": dom(
    `sink += post.innerText.length;`,
    `const post = document.querySelector("#post-1");`,
  ),
  "dom-clone": dom(
    `const c = card.cloneNode(true); root.appendChild(c); sink = document.importNode(tpl.content, true).childNodes.length; root.removeChild(c);`,
    `const card = document.querySelector(".card"); const tpl = document.createElement("template"); tpl.innerHTML = "<p>a<b>b</b></p><p>c</p>";`,
  ),
  "dom-attributes": dom(
    `for (const e of list) { e.setAttribute("data-n", i); e.dataset.state = "s" + (i & 3); e.classList.toggle("on", i & 1); e.classList.add("p", "q"); e.classList.remove("q"); sink += e.getAttribute("class").length + (e.hasAttribute("title") ? 1 : 0); e.removeAttribute("data-n"); }`,
    `const list = [...document.querySelectorAll(".btn")].slice(0, 20);`,
  ),
  "dom-query": dom(
    `sink = document.querySelectorAll(".card .btn:not(.btn-1)").length + document.querySelectorAll("article > p a[href]").length + document.getElementsByClassName("tags").length; document.querySelector("#post-9 li:last-child"); document.getElementById("post-5").querySelectorAll("li");`,
  ),
  "dom-closest": dom(
    `for (const e of list) { if (e.closest("article")?.matches(".c3, .post:nth-child(2n)")) sink++; if (document.body.contains(e)) sink++; }`,
    `const list = [...document.querySelectorAll("li")].slice(0, 60);`,
  ),
  "dom-walk": dom(
    `let n = 0; (function walk(e) { n++; for (let c = e.firstChild; c; c = c.nextSibling) walk(c); })(root2);
    for (const e of root2.children) { n += e.childNodes.length + e.nodeType + (e.parentNode === root2) + (e.nextElementSibling ? 1 : 0) + e.tagName.length; }
    const w = document.createTreeWalker(root2, NodeFilter.SHOW_TEXT); while (w.nextNode()) n += w.currentNode.data.length; sink = n;`,
    `const root2 = document.querySelector(".grid");`,
  ),
  "dom-events": dom(
    `target.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, clientX: 5 })); target.dispatchEvent(new CustomEvent("app:x", { bubbles: true, detail: { i } })); target.click();
    const off = () => {}; target.addEventListener("focus", off, { passive: true, once: true }); target.removeEventListener("focus", off);`,
    `const target = document.querySelector(".btn"); document.addEventListener("click", (e) => { if (e.target.closest(".card")) sink++; }); document.querySelector(".grid").addEventListener("click", (e) => { e.preventDefault(); sink += e.composedPath().length; }); document.body.addEventListener("app:x", (e) => { sink += e.detail.i; });`,
  ),
  "dom-mutation-observer": {
    setup: `new MutationObserver((l) => { for (const m of l) sink += m.addedNodes.length + m.target.nodeType; }).observe(root, { childList: true, subtree: true, attributes: true, characterData: true, attributeOldValue: true });`,
    op: `root.append("x"); root.setAttribute("data-a", i); if (i % 20 === 0) root.textContent = ""; if (i % 5 === 0) await null;`,
  },
  "dom-properties": dom(
    `for (const e of list) { e.k = i; e.title = "t"; e.hidden = false; sink += e.k + e.offsetParent?.nodeType + e.tabIndex; e.href && (sink += e.pathname.length + e.href.length); }`,
    `const list = [...document.querySelectorAll("a")].slice(0, 30);`,
  ),
  "dom-forms": dom(
    `input.value = "v" + i; input.checked = i & 1; select.selectedIndex = i % 3; sink += input.value.length + select.value.length + (form.checkValidity() ? 1 : 0) + [...new FormData(form)].length + form.elements.length;`,
    `root.innerHTML = "<form><input name=a required><input type=checkbox name=c><select name=s><option value=1>1<option value=2>2<option value=3>3</select><textarea name=t>x</textarea></form>"; const form = root.firstChild, input = form.a, select = form.s;`,
  ),
  "dom-custom-elements": dom(
    `root.innerHTML = "<x-item name=a><b>slot</b></x-item><x-item name=b></x-item>"; const e = document.createElement("x-item"); e.setAttribute("name", i); root.append(e); sink += e.shadowRoot.querySelector("p").textContent.length;`,
    `customElements.define("x-item", class extends HTMLElement { static observedAttributes = ["name"]; constructor() { super(); this.attachShadow({ mode: "open" }).innerHTML = "<style>p{color:red}</style><p><slot></slot></p>"; } connectedCallback() { this.c = 1; } disconnectedCallback() { this.c = 0; } attributeChangedCallback(n, o, v) { this.shadowRoot.querySelector("p").title = v; } });`,
  ),
  "dom-parser": dom(
    `const d = new DOMParser().parseFromString(text, "text/html"); sink += d.querySelectorAll("p").length; sink += new XMLSerializer().serializeToString(d.body).length;`,
    `const text = document.querySelector("#post-3").outerHTML;`,
  ),
  "dom-range": dom(
    `const r = document.createRange(); r.selectNodeContents(p); sink += r.toString().length + r.cloneContents().childNodes.length; const s = getSelection(); s.removeAllRanges(); s.addRange(r); sink += r.getBoundingClientRect().width;`,
    `const p = document.querySelector("#post-2 p");`,
  ),
  "style-computed": dom(
    `for (const e of list) { const s = getComputedStyle(e); sink += s.display.length + s.color.length + parseFloat(s.width) + s.getPropertyValue("margin-top").length + s.fontSize.length; }`,
    `const list = [...document.querySelectorAll(".card")].slice(0, 20);`,
  ),
  "style-computed-all": dom(
    `const s = getComputedStyle(e); for (let j = 0; j < s.length; j++) sink += s.getPropertyValue(s[j]).length;`,
    `const e = document.querySelector(".btn");`,
  ),
  "style-inline": dom(
    `for (const e of list) { e.style.width = 40 + (i & 31) + "px"; e.style.setProperty("--n", i); e.style.transform = "translate(" + (i & 7) + "px,0)"; e.style.cssText += ";color:red"; e.style.removeProperty("color"); sink += e.style.width.length; } void document.body.offsetHeight;`,
    `const list = [...document.querySelectorAll(".media")].slice(0, 12);`,
  ),
  "style-class-reflow": dom(
    `document.body.classList.toggle("on"); card.classList.toggle("wide"); sink += card.offsetWidth + document.documentElement.scrollHeight;`,
    `const card = document.querySelector(".card"); const s = document.createElement("style"); s.textContent = ".on .btn{padding:9px;color:red}.wide{width:99%}.on article{margin:3px}"; document.head.append(s);`,
  ),
  "style-sheets": dom(
    `const s = document.createElement("style"); s.textContent = ".z" + i + "{color:red;margin:1px 2px}@media print{a{color:#000}}"; document.head.append(s); s.sheet.insertRule(".y{top:0}", 0); sink += s.sheet.cssRules.length + s.sheet.cssRules[1].cssText.length; void document.body.offsetWidth; s.remove();`,
  ),
  "style-match-media": dom(
    `sink += matchMedia("(min-width: " + (i % 900) + "px) and (orientation: landscape)").matches ? 1 : 0; sink += CSS.supports("display", "grid") ? 1 : 0;`,
  ),
  "layout-rects": dom(
    `for (const e of list) { const r = e.getBoundingClientRect(); sink += r.top + r.width + e.offsetTop + e.clientHeight + e.scrollWidth; }`,
    `const list = [...document.querySelectorAll("article, .card")].slice(0, 60);`,
  ),
  "layout-text": dom(
    `p.textContent = "word ".repeat(40) + i; sink += p.offsetHeight;`,
    `const p = document.querySelector("#post-1 p");`,
  ),
  "layout-insert": dom(
    `const c = card.cloneNode(true); grid.prepend(c); sink += grid.offsetHeight; c.remove(); sink += grid.scrollHeight;`,
    `const grid = document.querySelector(".grid"), card = grid.firstElementChild;`,
  ),
  "layout-scroll": dom(
    `scrollTo(0, (i * 90) % 4000); sink += scrollY + document.elementFromPoint(50, 50)?.nodeType; card.scrollIntoView();`,
    `const card = document.querySelector("#post-20");`,
  ),
  observers: {
    setup: `const list = [...document.querySelectorAll(".card")].slice(0, 30);`,
    op: `await new Promise((done) => { const o = new IntersectionObserver((l) => { sink += l.length; o.disconnect(); done(); }, { rootMargin: "50px", threshold: [0, 1] }); for (const e of list) o.observe(e); }); await new Promise((done) => { const o = new ResizeObserver((l) => { sink += l.length; o.disconnect(); done(); }); o.observe(list[0]); });`,
  },
  timers: {
    setup: "",
    op: `await new Promise((done) => { let n = 0; for (let j = 0; j < 20; j++) setTimeout(() => { if (++n === 20) done(); }, 0); clearTimeout(setTimeout(done, 9999)); });`,
  },
  "animation-frames": {
    setup: `const e = document.querySelector(".media");`,
    op: `await new Promise((done) => requestAnimationFrame((t) => { e.style.opacity = (t % 10) / 10; done(); }));`,
  },
  messages: {
    setup: "",
    op: `await new Promise((done) => { addEventListener("message", (e) => { sink += e.data.length; done(); }, { once: true }); postMessage("hello", "*"); }); await new Promise((done) => { const c = new MessageChannel(); c.port1.onmessage = done; c.port2.postMessage(1); });`,
  },
  "messages-objects": {
    setup: "",
    op: `await new Promise((done) => { addEventListener("message", (e) => { sink += e.data.a.length; done(); }, { once: true }); postMessage({ a: [1, 2, 3], b: { c: "x" } }, "*"); });`,
  },
  "structured-clone": dom(`sink += structuredClone({ d: [1, 2, 3], e: { f: "x" } }).d.length;`),
  "structured-clone-map": dom(`sink += structuredClone({ m: new Map([[1, 2]]) }).m.size;`),
  storage: dom(
    `localStorage.setItem("k" + (i % 50), "value " + i); sink += (localStorage.getItem("k" + (i % 50)) ?? "").length; sessionStorage.s = i; document.cookie = "a" + (i % 9) + "=" + i + "; path=/"; sink += document.cookie.length;`,
  ),
  urls: dom(
    `const u = new URL("../a/b.html?x=1&y=" + i + "#h", "https://www.example.com/p/q/r"); u.searchParams.set("z", "ä b"); u.hash = ""; sink += u.href.length + new URLSearchParams("a=1&b=2&b=3").getAll("b").length + encodeURIComponent("a b&c/ü").length + decodeURIComponent("%C3%BC%20x").length + btoa("hello" + i).length;`,
  ),
  history: dom(
    `history.pushState({ i }, "", "?p=" + (i % 9)); history.replaceState(null, "", "#h" + (i % 9)); sink += location.href.length + location.search.length;`,
  ),
  canvas: dom(
    `c.clearRect(0, 0, 200, 100); c.fillStyle = "rgba(" + (i & 255) + ",10,20,.5)"; c.fillRect(5, 5, 90, 50); c.beginPath(); c.moveTo(5, 5); c.bezierCurveTo(20, 90, 60, 10, 99, 80); c.arc(50, 50, 20, 0, 6); c.stroke(); c.font = "14px Arial"; c.fillText("Hello " + i, 10, 60); sink += c.measureText("Hello").width + c.getImageData(0, 0, 20, 20).data[3];`,
    `const canvas = document.createElement("canvas"); canvas.width = 200; canvas.height = 100; root.append(canvas); const c = canvas.getContext("2d");`,
  ),
  "canvas-pixels": dom(
    `c.fillRect(i % 200, 0, 1, 1); const { data } = c.getImageData(0, 0, 200, 100); sink += data[i % data.length];`,
    `const canvas = document.createElement("canvas"); canvas.width = 200; canvas.height = 100; root.append(canvas); const c = canvas.getContext("2d"); const fade = c.createLinearGradient(0, 0, 200, 100); fade.addColorStop(0, "rgba(200,90,20,.1)"); fade.addColorStop(1, "rgba(20,90,200,.9)"); c.fillStyle = fade; c.fillRect(0, 0, 200, 100);`,
  ),
  globals: dom(
    `for (let j = 0; j < 40; j++) { window["g" + (j % 9)] = j; sink += self.g1 + window.innerWidth + document.body.nodeType + navigator.userAgent.length + (typeof window.missing === "undefined" ? 1 : 0) + performance.now(); }`,
  ),
  "framework-render": dom(
    `state = i; const next = view(); patch(root, root.firstChild, tree, next, 0); tree = next; if (i % 10 === 0) void root.offsetHeight;`,
    `let state = 0; const h = (tag, props, ...kids) => ({ tag, props: props ?? {}, kids: kids.flat() });
     const view = () => h("ul", { class: "list n" + (state % 3) }, Array.from({ length: 25 }, (_, n) => h("li", { "data-n": (n + state) % 7, title: "t" }, h("b", null, "item " + n), " ", String((n * state) % 11))));
     const make = (v) => { if (typeof v === "string") return document.createTextNode(v); const e = document.createElement(v.tag); for (const k in v.props) e.setAttribute(k, v.props[k]); v.kids.forEach((k) => e.appendChild(make(k))); return e; };
     const patch = (parent, node, a, b) => { if (typeof b === "string") { if (a !== b) node.nodeValue = b; return; } for (const k of Object.keys({ ...a.props, ...b.props })) if (a.props[k] !== b.props[k]) node.setAttribute(k, b.props[k]); b.kids.forEach((k, n) => patch(node, node.childNodes[n], a.kids[n], k)); };
     let tree = view(); root.replaceChildren(make(tree));`,
  ),

  "js-numbers": js(
    `let a = 1, b = 0.5; for (let j = 0; j < 300; j++) { a = (a * 1103515245 + 12345) & 0x7fffffff; b += Math.sqrt(a) / (1 + Math.floor(b % 9)); b = Math.max(1, Math.min(b, 1e6)); a ^= a >>> 3; } sink += a + b + parseInt("42px", 10) + Number("1.5") + (255).toString(16).length + (1.234).toFixed(2).length;`,
  ),
  "js-calls": js(
    `sink += fib(12) + add(1)(2) + sum(1, 2, 3, 4) + o.m(3) + sum.apply(null, [1, 2]) + sum.call(o, 5) + bound(4);`,
    `const fib = (n) => (n < 2 ? n : fib(n - 1) + fib(n - 2)); const add = (a) => (b) => a + b; function sum(...n) { let t = 0; for (const x of n) t += x; return t; } const o = { k: 2, m(x) { return this.k * x; } }; const bound = o.m.bind(o);`,
  ),
  "js-classes": js(
    `const a = new B(i), b = B.of(2); sink += a.area + b.name2.length + (a instanceof A) + a.get() + a.toString().length; b.area = 3;`,
    `class A { #n; kind = "a"; static of(n) { return new this(n); } constructor(n) { this.#n = n; } get() { return this.#n; } toString() { return "A" + this.#n; } } class B extends A { list = []; get area() { return super.get() * 2; } set area(v) { this.v = v; } get name2() { return this.kind; } toString() { return "B" + super.toString(); } }`,
  ),
  "js-old-classes": js(
    `const x = new Dog("rex" + (i & 7)); sink += x.speak().length + (x instanceof Animal) + Object.keys(x).length; for (const k in x) if (Object.prototype.hasOwnProperty.call(x, k)) sink++;`,
    `function Animal(n) { this.name = n; this.legs = 4; } Animal.prototype.speak = function () { return this.name + "!"; }; function Dog(n) { Animal.call(this, n); this.tail = true; } Dog.prototype = Object.create(Animal.prototype); Dog.prototype.constructor = Dog;`,
  ),
  "js-objects": js(
    `const { a, ...rest } = { ...base, a: i, ["k" + (i & 7)]: 1 }; const m = Object.assign({}, rest, { z: 1 }); delete m.b; sink += a + Object.keys(m).length + Object.entries(rest).length + ("z" in m) + Object.values(m).length; Object.defineProperty(m, "q", { get() { return 1; }, configurable: true, enumerable: false }); sink += m.q + Object.getOwnPropertyNames(m).length + Object.getOwnPropertyDescriptor(m, "q").enumerable; Object.freeze(m); sink += Object.fromEntries([["a", 1]]).a;`,
    `const base = { a: 1, b: 2, c: { d: [1, 2] }, e: "x", f: null };`,
  ),
  "js-dictionary": js(
    `const d = {}; for (let j = 0; j < 60; j++) d["key" + ((i + j) % 90)] = j; for (const k in d) sink += d[k]; for (let j = 0; j < 60; j++) if (d["key" + j] !== undefined) sink++;`,
  ),
  "js-arrays": js(
    `const a = []; for (let j = 0; j < 60; j++) a.push(j * 3 % 17); sink += a.map((x) => x * 2).filter((x) => x % 3).reduce((s, x) => s + x, 0) + a.indexOf(5) + a.slice(3, 20).concat(a).length + (a.includes(4) ? 1 : 0) + a.find((x) => x > 9) + a.some((x) => x === 99) + a.every((x) => x < 99); a.splice(5, 3, 1, 2); a.unshift(1); a.shift(); a.pop(); a.reverse(); sink += a.join().length + [a, [1]].flat().length + Array.from({ length: 5 }, (_, n) => n).length + a.fill(0, 0, 3).at(-1);`,
  ),
  "js-sort": js(
    `sink += list.slice().sort((a, b) => a.n - b.n)[0].n + list.map((x) => x.s).sort()[3].length;`,
    `const list = Array.from({ length: 80 }, (_, n) => ({ n: (n * 7919) % 101, s: "s" + ((n * 31) % 97) }));`,
  ),
  "js-strings": js(
    `let s = ""; for (let j = 0; j < 30; j++) s += "part" + j + ","; const p = s.split(","); sink += p.length + s.indexOf("part29") + s.toUpperCase().length + s.slice(5, 40).trim().length + s.replace("part1", "x").length + s.charCodeAt(9) + s.substring(4, 9).length + s.lastIndexOf(",") + ("ab".padStart(9, "x") + "z".repeat(5)).length + (s.startsWith("part0") ? 1 : 0) + s.localeCompare("b") + "é".normalize("NFD").length; for (const c of s.slice(0, 40)) sink += c === "a"; for (let j = 0; j < 60; j++) sink += s[j] === "t";`,
  ),
  "js-regexp": js(
    `sink += text.replace(/(\\w+)-(\\d+)/g, (m, a, b) => b + a).length + text.match(/\\b[a-z]{4,}\\b/gi).length + (/^\\s*(?:https?:)?\\/\\/([^/?#]+)(\\?.*)?$/i.exec("https://www.example.com?a=1") ?? []).length + text.split(/[\\s,]+/).length + text.search(/item-19/) + [...text.matchAll(/item-(?<n>\\d)/g)].length + (/(a|b)*c$/.test(text) ? 1 : 0) + "fooBarBaz".replace(/([A-Z])/g, "-$1").length;`,
    `const text = Array.from({ length: 20 }, (_, n) => "Item-" + n + " and item-" + n + ", more words").join(" ");`,
  ),
  "js-json": js(
    `const o = JSON.parse(text); o.n = i; sink += JSON.stringify(o).length + JSON.stringify(o.list[0], null, 2).length;`,
    `const text = JSON.stringify({ n: 1, list: Array.from({ length: 40 }, (_, n) => ({ id: n, name: "name " + n, price: n / 3, tags: ["a", "b\\n"], ok: true, none: null })) });`,
  ),
  "js-collections": js(
    `const m = new Map(), s = new Set(), w = new WeakMap(); for (let j = 0; j < 40; j++) { const k = { j }; m.set("k" + j, j); m.set(j, k); s.add(j % 9); w.set(k, j); sink += w.get(k); } for (const [k, v] of m) sink += typeof v === "number" ? v : 0; m.forEach((v) => { sink++; }); m.delete(3); sink += m.size + s.size + [...s].length + m.get("k7") + (s.has(3) ? 1 : 0);`,
  ),
  "js-closures": js(
    `const fs = []; for (let j = 0; j < 30; j++) { let n = j; fs.push(() => ++n + j); } for (const f of fs) sink += f() + f(); sink += counter().next();`,
    `const counter = () => { let c = 0; const next = () => ++c; return { next, reset() { c = 0; } }; };`,
  ),
  "js-generators": js(
    `function* g(n) { for (let j = 0; j < n; j++) { const x = yield j; if (x) return x; } } for (const v of g(30)) sink += v; const [a, , b = 5, ...c] = g(8); sink += a + b + c.length; const it = g(3); it.next(); it.return(1);`,
  ),
  "js-async": {
    bare: true,
    setup: `const f = async (n) => { await null; return n; }; const bad = async () => { throw new Error("x"); };`,
    op: `const l = await Promise.all([f(1), f(2), new Promise((r) => queueMicrotask(() => r(3)))]); sink += l.length; try { await bad(); } catch (e) { sink += e.message.length; } await Promise.allSettled([bad(), f(1)]); await Promise.race([f(1), f(2)]).then((x) => x + 1).finally(() => {}); for await (const x of (async function* () { yield 1; yield 2; })()) sink += x;`,
  },
  "js-exceptions": js(
    `for (let j = 0; j < 10; j++) { try { if (j & 1) throw new TypeError("bad " + j); null.x; } catch (e) { sink += e.name.length + (e.stack ? 1 : 0); } finally { sink++; } }`,
  ),
  "js-switch": js(
    `for (let j = 0; j < 60; j++) { switch (words[j % words.length]) { case "a": sink++; break; case "b": case "c": sink += 2; break; case "long": sink += 3; default: sink += typeof words[j] === "string" ? 1 : 0; } sink += j > 3 && j < 9 ? 1 : j || 0; }`,
    `const words = ["a", "b", "x", "long", "c"];`,
  ),
  "js-dates": js(
    `const d = new Date(2024, i % 12, 5, 10, 20); d.setDate(d.getDate() + 3); sink += d.getTime() + d.toISOString().length + d.getDay() + Date.parse("2024-02-03T04:05:06Z") + String(d).length + d.toLocaleDateString("en-US").length;`,
  ),
  "js-intl": js(
    `sink += nf.format(i * 1234.5).length + df.format(i * 1e9).length + (1234.5).toLocaleString().length + pr.select(i % 5).length;`,
    `const nf = new Intl.NumberFormat("de-DE", { style: "currency", currency: "EUR" }), df = new Intl.DateTimeFormat("en-GB", { dateStyle: "medium" }), pr = new Intl.PluralRules("pl");`,
  ),
  "js-typed-arrays": js(
    `const a = new Uint8Array(400); for (let j = 0; j < 400; j++) a[j] = j ^ i; const v = new DataView(a.buffer); sink += v.getUint32(8) + a.subarray(4, 90).reduce((s, x) => s + x, 0) + new Float32Array([1, 2.5])[1] + new TextDecoder().decode(new TextEncoder().encode("héllo " + i)).length; a.set([1, 2], 3); a.slice(3, 40).fill(1);`,
  ),
  "js-proxies": js(
    `p.a = i; sink += p.a + p.missing + ("a" in p) + Reflect.ownKeys(p).length + Reflect.get(p, "b"); const s = Symbol("x"); sink += { [s]: 1 }[s] + String(s).length;`,
    `const p = new Proxy({ a: 1, b: 2 }, { get: (t, k, r) => (k in t ? Reflect.get(t, k, r) : 7), set: (t, k, v) => Reflect.set(t, k, v), has: (t, k) => k in t });`,
  ),
  "js-compile": js(
    `sink += new Function("a", "b", "const c" + (i % 1000) + " = a + b; class Q { x = 1 } return c" + (i % 1000) + " * [1,2].map((x) => x + a).length")(1, 2) + (0, eval)("(" + (i % 1000) + " + 1)");`,
  ),
  "js-garbage": js(
    `let head = null; for (let j = 0; j < 400; j++) head = { next: j % 50 ? head : null, data: [j, "s" + j], f: () => j }; keep[i & 255] = head;`,
    `const keep = [];`,
  ),
};
