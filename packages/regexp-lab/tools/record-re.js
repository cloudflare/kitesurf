// Logs every regular expression operation of the page. Runs in V8 before the page.
(function (g) {
  "use strict";
  var RP = RegExp.prototype, SP = String.prototype, FP = Function.prototype, Native = RegExp;
  var native = { exec: RP.exec, test: RP.test, replace: SP.replace, replaceAll: SP.replaceAll, match: SP.match, split: SP.split, search: SP.search, matchAll: SP.matchAll };
  var toString = FP.toString, call = FP.call.bind(FP.call), sourceOf = Object.getOwnPropertyDescriptor(RP, "source").get, flagsOf = Object.getOwnPropertyDescriptor(RP, "flags").get;
  var ids = new WeakMap(), known = new Map(), ops = [], strings = [], stringIds = new Map(), last = [], next = 0, depth = 0;
  var names = new WeakMap(), get = WeakMap.prototype.get, set = WeakMap.prototype.set;
  function str(s) { var n = stringIds.get(s); if (n === undefined) { n = strings.length; strings.push(s); stringIds.set(s, n); } return n; }
  function isRe(r) { if (typeof r !== "object" || r === null) return false; try { call(sourceOf, r); return r !== RP; } catch (e) { return false; } }
  // The number of the object. A first use of an object that no constructor made is a literal.
  function idOf(r, made) {
    var id = call(get, ids, r);
    if (id === undefined) { id = next++; call(set, ids, r, id); ops.push([made ? "new" : "lit", id, str(call(sourceOf, r)), call(flagsOf, r)]); last[id] = 0; }
    else if (made) ops.push(["new", id, str(call(sourceOf, r)), call(flagsOf, r)]);
    return id;
  }
  function before(r) { var id = idOf(r), li = r.lastIndex; if (li !== last[id]) { ops.push(["li", id, +li || 0]); } return id; }
  function after(r, id) { last[id] = r.lastIndex; }
  function wrap(P, name, fn) {
    var d = Object.getOwnPropertyDescriptor(P, name); d.value = fn; Object.defineProperty(P, name, d);
    Object.defineProperty(fn, "name", { value: name, configurable: true });
    Object.defineProperty(fn, "length", { value: native[name].length, configurable: true });
    names.set(fn, "function " + name + "() { [native code] }");
  }
  function run(kind, r, s, extra, go) {
    if (depth) return go();
    var id = before(r), op = [kind, id, str(s)]; if (extra !== undefined) op.push(extra);
    ops.push(op); depth++;
    try { return go(); } finally { depth--; after(r, id); }
  }
  // Methods, so that they are no constructors, as the built-in ones.
  var m = {
    exec(s) { var self = this, a = arguments; if (depth || !isRe(self)) return Reflect.apply(native.exec, self, a); s = "" + s; return run("exec", self, s, undefined, function () { return call(native.exec, self, s); }); },
    test(s) { var self = this, a = arguments; if (depth || !isRe(self)) return Reflect.apply(native.test, self, a); s = "" + s; return run("test", self, s, undefined, function () { return call(native.test, self, s); }); },
    replace(r, by) { return replace("replace", this, r, by, arguments); },
    replaceAll(r, by) { return replace("replaceAll", this, r, by, arguments); },
    match(r) { return simple("match", this, r, arguments); },
    search(r) { return simple("search", this, r, arguments); },
    split(r, limit) { return simple("split", this, r, arguments, limit); },
  };
  function simple(kind, self, r, a, limit) {
    if (depth || self == null || !isRe(r)) {
      if (!depth && self != null && (kind === "match" || kind === "search") && typeof r === "string") ops.push([kind + "S", str("" + self), str(r)]);
      return Reflect.apply(native[kind], self, a);
    }
    var s = "" + self;
    return run(kind, r, s, limit, function () { return limit === undefined ? call(native[kind], s, r) : call(native[kind], s, r, limit); });
  }
  function replace(kind, self, r, by, a) {
    if (depth || self == null || !isRe(r)) return Reflect.apply(native[kind], self, a);
    var s = "" + self;
    if (typeof by !== "function") { by = "" + by; return run("replace", r, s, str(by), function () { return call(native[kind], s, r, by); }); }
    var results = [];
    return run("replaceF", r, s, results, function () {
      return call(native[kind], s, r, function () { var d = depth; depth = 0; try { var v = "" + Reflect.apply(by, undefined, arguments); results.push(str(v)); return v; } finally { depth = d; } });
    });
  }
  for (var k of Object.keys(m)) wrap(k === "exec" || k === "test" ? RP : SP, k, m[k]);
  FP.toString = { toString() { var n = call(get, names, this); return n !== undefined ? n : call(toString, this); } }.toString;
  var P = new Proxy(Native, {
    construct(T, a, N) { var r = Reflect.construct(T, a, N === P ? T : N); if (!depth) idOf(r, true); return r; },
    apply(T, t, a) { var r = Reflect.apply(T, t === P ? T : t, a); if (!depth && a[0] !== r) idOf(r, true); return r; },
  });
  Object.defineProperty(RP, "constructor", { value: P, writable: true, configurable: true });
  g.RegExp = P;
  g.__reops = function () { return { ops: ops, strings: strings }; };
})(globalThis);
