// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Older-style JavaScript as Babel, TypeScript and bundlers write it.

setup(
  '\nvar __extends = function (d, b) { for (var p in b) if (Object.prototype.hasOwnProperty.call(b, p)) d[p] = b[p]; function T() { this.constructor = d; } T.prototype = b.prototype; d.prototype = new T(); };\nvar _assign = function (t) { for (var i = 1, n = arguments.length; i < n; i++) { var s = arguments[i]; for (var p in s) if (Object.prototype.hasOwnProperty.call(s, p)) t[p] = s[p]; } return t; };\nfunction _defineProperties(t, props) { for (var i = 0; i < props.length; i++) { var d = props[i]; d.enumerable = d.enumerable || false; d.configurable = true; if ("value" in d) d.writable = true; Object.defineProperty(t, d.key, d); } }\nfunction _createClass(C, protoProps) { _defineProperties(C.prototype, protoProps); return C; }\nfunction _classCallCheck(o, C) { if (!(o instanceof C)) throw new TypeError("Cannot call a class as a function"); }\nfunction _rest(s, e) { var t = {}; for (var p in s) if (Object.prototype.hasOwnProperty.call(s, p) && e.indexOf(p) < 0) t[p] = s[p]; return t; }\nfunction _toArray(a) { if (Array.isArray(a)) { for (var i = 0, b = new Array(a.length); i < a.length; i++) b[i] = a[i]; return b; } return Array.from(a); }\nvar Point = (function () { function Point(x) { _classCallCheck(this, Point); this.x = x; } return _createClass(Point, [{ key: "get", value: function () { return this.x; } }]); })();\nvar list = [1, 2, 3, 4, 5, 6], user = { id: 1, name: "Ann", email: "a@b.c", age: 4 };\nfunction gen(body) { var s = { label: 0, sent: undefined }; return { next: function (v) { s.sent = v; var op = body(s); return { value: op[1], done: op[0] === 2 }; } }; }\nvar modules = { 1: function (m, e, req) { req.d(e, { a: function () { return x; } }); var x = req(2).b + 1; }, 2: function (m, e, req) { req.r(e); e.b = 41; } };',
);

op("assign helper", "r = _assign({}, user, { age: i });");
op("rest helper", "r = _rest(user, ['id']);");
op("to array helper", "r = _toArray(list).concat([i]);");
op("new checked class", "r = new Point(i);");
op("checked class method", "r = p.get();", "var p = new Point(3)");
op(
  "create class",
  "r = _createClass(function X() {}, [{ key: 'a', value: function () {} }, { key: 'b', get: function () { return 1; } }]);",
);
op("extends helper", "function D() {} __extends(D, Point); r = D;");
op(
  "void 0 default",
  "r = f(i);",
  "function f(a, b) { if (b === void 0) { b = 2; } return a + b; }",
);
op(
  "optional chain",
  "var _a, _b; r = (_b = (_a = user) === null || _a === void 0 ? void 0 : _a.name) !== null && _b !== void 0 ? _b : 'x';",
);
op(
  "apply arguments",
  "r = f(1, i);",
  "function g(a, b) { return a + b; } function f() { return g.apply(this, arguments); }",
);
op("comma and short circuit", "var m = i & 3, t; m && (t = 1, t += m), r = !m ? 0 : t;");
op(
  "indexed for loop",
  "for (var k = 0, l = list.length, s = 0; k < l; k++) { var x = list[k]; s += x; } r = s;",
);
op(
  "for of helper",
  "for (var _i = 0, _l = list, s = 0; _i < _l.length; _i++) { var x = _l[_i]; s += x; } r = s;",
);
op(
  "generator state machine",
  "var it = gen(function (s) { switch (s.label) { case 0: s.label = 1; return [4, i]; case 1: s.label = 2; return [4, 2]; default: return [2, 3]; } }); while (!(r = it.next()).done);",
);
op(
  "enum",
  "var E; (function (E) { E[E['A'] = 0] = 'A'; E[E['B'] = 1] = 'B'; })(E || (E = {})); r = E;",
);
op(
  "module runtime",
  "var cache = {}; function req(id) { if (cache[id]) return cache[id].exports; var m = cache[id] = { exports: {} }; modules[id](m, m.exports, req); return m.exports; } req.d = function (e, d) { for (var k in d) Object.defineProperty(e, k, { enumerable: true, get: d[k] }); }; req.r = function (e) { Object.defineProperty(e, '__esModule', { value: true }); }; r = req(1).a;",
);
op(
  "indirect import call",
  "r = (0, lib.add)(i, 1);",
  "var lib = { add: function (a, b) { return a + b; } }",
);
op("concat class string", "r = 'btn ' + (i & 1 ? 'on ' : '') + 'btn-' + (i & 7);");
