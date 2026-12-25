// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Code that runs a single time, as most code does while a page loads. Every round is new source, because
// V8 keeps the result of compiling a text that it has seen before.

setup(
  '\nconst run = (0, eval); const next = () => (globalThis.made = (globalThis.made || 0) + 1); const pad = () => "/*" + next() + "*/";\nconst small = "(function () { var a = 1; function f(x) { return x + a; } return f(2); })()";\nconst config = "({ name: \'app\', version: \'1.2.3\', routes: [{ path: \'/\', view: \'home\' }, { path: \'/about\', view: \'about\', exact: true }], flags: { a: true, b: false, c: null }, sizes: [1, 2, 3, 4, 5] })";\nconst lib = "(function () { \'use strict\'; var cache = {}; function noop() {} " + Array.from({ length: 30 }, (_, k) => "function helper" + k + "(a, b) { if (!a) { return b; } var out = []; for (var i = 0; i < a.length; i++) { if (a[i] !== b && typeof a[i] === \'string\') { out.push(a[i].trim() + " + k + "); } else { out.push(noop); } } cache[\'k" + k + "\'] = out; return out.length > 2 ? out.slice(1) : out; }").join(" ") + " return { helper0: helper0, helper7: helper7 }; })()";\nconst classes = "(function () { class Base { constructor(o) { this.o = o; this.init(); } init() {} render() { return this.o.a; } } class View extends Base { init() { this.n = this.o.b; } render() { return super.render() + this.n; } get size() { return this.n; } static of(o) { return new View(o); } } return View.of({ a: 1, b: 2 }).render(); })()";',
);

op("small function", "r = run(small + pad(i));");
op("config object", "r = run(config + pad(i));");
op("library 30 unused", "r = run(lib + pad(i));");
op(
  "library 2 used",
  "const l = run(lib + pad(i)); r = l.helper0(['a', 'b'], 1).length + l.helper7(['c'], 2).length;",
);
op("classes", "r = run(classes + pad(i));");
op("new Function", "r = new Function('a', 'b', 'return a + b + ' + next())(1, 2);");
op(
  "arrow chain",
  "r = run('[1, 2, 3].map((x) => x * ' + next() + ').filter((x) => x > 1).reduce((a, b) => a + b, 0)');",
);
op(
  "template and destructure",
  "r = run('(({ a, b: [c] = [1] }) => `${a}-${c}-' + next() + '`)({ a: 1 })');",
);
