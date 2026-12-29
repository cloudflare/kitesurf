// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// One language feature or built-in per operation. The time of the loop is part of each.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = {
  loop(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s += i & 1;
    return s;
  },
  call(n) {
    const f = (a) => a;
    let s = 0;
    for (let i = 0; i < n; i++) s += f(i);
    return s;
  },
  method(n) {
    class A {
      get(a) {
        return a;
      }
    }
    const o = new A();
    let s = 0;
    for (let i = 0; i < n; i++) s += o.get(i);
    return s;
  },
  construct(n) {
    class A {
      constructor(a) {
        this.a = a;
      }
    }
    let s = 0;
    for (let i = 0; i < n; i++) s += new A(i).a;
    return s;
  },
  classFields(n) {
    class A {
      x = 1;
      y = 2;
      z = 3;
    }
    let s = 0;
    for (let i = 0; i < n; i++) s += new A().y;
    return s;
  },
  classFieldsSub(n) {
    class A {
      x = 1;
    }
    class B extends A {
      y = 2;
    }
    let s = 0;
    for (let i = 0; i < n; i++) s += new B().y;
    return s;
  },
  emptyObject(n) {
    let s = 0;
    for (let i = 0; i < n; i++) {
      const o = {};
      o.a = i;
      o.b = i;
      o.c = i;
      s += o.b;
    }
    return s;
  },
  constructSub(n) {
    class A {
      constructor(a) {
        this.a = a;
      }
    }
    class B extends A {
      constructor(a) {
        super(a);
        this.b = 1;
      }
    }
    let s = 0;
    for (let i = 0; i < n; i++) s += new B(i).b;
    return s;
  },
  closure(n) {
    let s = 0;
    for (let i = 0; i < n; i++) {
      const f = () => i;
      s += f();
    }
    return s;
  },
  fnCall(n) {
    function f(a) {
      return a;
    }
    let s = 0;
    for (let i = 0; i < n; i++) s += f.call(null, i);
    return s;
  },
  fnApply(n) {
    function f(a) {
      return a;
    }
    const l = [1];
    let s = 0;
    for (let i = 0; i < n; i++) s += f.apply(null, l);
    return s;
  },
  applyArguments(n) {
    function f(a) {
      return a;
    }
    function g() {
      return f.apply(this, arguments);
    }
    let s = 0;
    for (let i = 0; i < n; i++) s += g(i);
    return s;
  },
  argumentsLoop(n) {
    function f() {
      let t = 0;
      for (let i = 0; i < arguments.length; i++) t += arguments[i];
      return t;
    }
    let s = 0;
    for (let i = 0; i < n; i++) s += f(1, 2, 3);
    return s;
  },
  restSpread(n) {
    const f = (...a) => a.length,
      g = (...a) => f(...a);
    let s = 0;
    for (let i = 0; i < n; i++) s += g(1, 2);
    return s;
  },
  boundCall(n) {
    const f = function (a) {
      return a;
    }.bind({});
    let s = 0;
    for (let i = 0; i < n; i++) s += f(i);
    return s;
  },
  bind(n) {
    const f = function (a) {
      return a;
    };
    let s = 0;
    for (let i = 0; i < n; i++) s += f.bind(null, i).length;
    return s;
  },
  hasOwnCall(n) {
    const o = { a: 1, b: 2 },
      h = Object.prototype.hasOwnProperty;
    let s = 0;
    for (let i = 0; i < n; i++) if (h.call(o, "a")) s++;
    return s;
  },
  hasOwn(n) {
    const o = { a: 1, b: 2 };
    let s = 0;
    for (let i = 0; i < n; i++) if (o.hasOwnProperty("b")) s++;
    return s;
  },
  keys(n) {
    const o = { a: 1, b: 2, c: 3 };
    let s = 0;
    for (let i = 0; i < n; i++) s += Object.keys(o).length;
    return s;
  },
  entries(n) {
    const o = { a: 1, b: 2, c: 3 };
    let s = 0;
    for (let i = 0; i < n; i++) s += Object.entries(o).length;
    return s;
  },
  assign(n) {
    const o = { a: 1, b: 2, c: 3 };
    let s = 0;
    for (let i = 0; i < n; i++) s += Object.assign({}, o).c;
    return s;
  },
  objectSpread(n) {
    const o = { a: 1, b: 2, c: 3 };
    let s = 0;
    for (let i = 0; i < n; i++) s += { ...o, d: 4 }.d;
    return s;
  },
  destructure(n) {
    const o = { a: 1, b: 2, c: 3 };
    let s = 0;
    for (let i = 0; i < n; i++) {
      const { a, b, c } = o;
      s += a + b + c;
    }
    return s;
  },
  destructureArray(n) {
    const l = [1, 2];
    let s = 0;
    for (let i = 0; i < n; i++) {
      const [a, b] = l;
      s += a + b;
    }
    return s;
  },
  keyedGet(n) {
    const o = { a: 1, b: 2, c: 3 },
      k = ["a", "b", "c"];
    let s = 0;
    for (let i = 0; i < n; i++) s += o[k[i % 3]];
    return s;
  },
  keyedSet(n) {
    const o = { a: 1, b: 2, c: 3 },
      k = ["a", "b", "c"];
    for (let i = 0; i < n; i++) o[k[i % 3]] = i;
    return o.a;
  },
  dictionary(n) {
    const o = {};
    for (let i = 0; i < 200; i++) o["k" + i] = i;
    let s = 0;
    for (let i = 0; i < n; i++) s += o["k" + (i % 200)];
    return s;
  },
  forIn(n) {
    const o = { a: 1, b: 2, c: 3 };
    let s = 0;
    for (let i = 0; i < n; i++) for (const k in o) s += o[k];
    return s;
  },
  forOf(n) {
    const l = Array(1000).fill(1);
    let s = 0;
    for (let i = 0; i < n; i += 1000) for (const v of l) s += v;
    return s;
  },
  forEach(n) {
    const l = Array(1000).fill(1);
    let s = 0;
    for (let i = 0; i < n; i += 1000)
      l.forEach((v) => {
        s += v;
      });
    return s;
  },
  map(n) {
    const l = Array(1000).fill(1);
    let s = 0;
    for (let i = 0; i < n; i += 1000) s += l.map((v) => v + 1).length;
    return s;
  },
  filter(n) {
    const l = Array(1000).fill(1);
    let s = 0;
    for (let i = 0; i < n; i += 1000) s += l.filter((v) => v > 0).length;
    return s;
  },
  reduce(n) {
    const l = Array(1000).fill(1);
    let s = 0;
    for (let i = 0; i < n; i += 1000) s += l.reduce((a, v) => a + v, 0);
    return s;
  },
  sort(n) {
    let s = 0;
    for (let i = 0; i < n; i += 1000) {
      const l = [];
      for (let j = 0; j < 1000; j++) l.push((j * 7919) % 1000);
      s += l.sort((a, b) => a - b)[1];
    }
    return s;
  },
  push(n) {
    let s = 0;
    for (let i = 0; i < n; i += 1000) {
      const l = [];
      for (let j = 0; j < 1000; j++) l.push(j);
      s += l.length;
    }
    return s;
  },
  slice(n) {
    const l = [1, 2, 3, 4];
    let s = 0;
    for (let i = 0; i < n; i++) s += l.slice(1).length;
    return s;
  },
  indexOf(n) {
    const l = [1, 2, 3, 4];
    let s = 0;
    for (let i = 0; i < n; i++) s += l.indexOf(3);
    return s;
  },
  concatArray(n) {
    const l = [1, 2, 3, 4];
    let s = 0;
    for (let i = 0; i < n; i++) s += l.concat(l).length;
    return s;
  },
  generator(n) {
    function* g() {
      for (let i = 0; i < n; i++) yield i;
    }
    let s = 0;
    for (const v of g()) s += v;
    return s;
  },
  iteratorNext(n) {
    const it = {
      [Symbol.iterator]() {
        let i = 0;
        return { next: () => ({ value: i, done: i++ >= n }) };
      },
    };
    let s = 0;
    for (const v of it) s += v;
    return s;
  },
  mapGetSet(n) {
    const m = new Map();
    let s = 0;
    for (let i = 0; i < n; i++) {
      m.set(i % 100, i);
      s += m.get(i % 100);
    }
    return s;
  },
  mapForEach(n) {
    const m = new Map();
    for (let i = 0; i < 1000; i++) m.set(i, 1);
    let s = 0;
    for (let i = 0; i < n; i += 1000) for (const [k, v] of m) s += v;
    return s;
  },
  weakMap(n) {
    const m = new WeakMap(),
      k = {};
    m.set(k, 1);
    let s = 0;
    for (let i = 0; i < n; i++) s += m.get(k);
    return s;
  },
  instanceOf(n) {
    class A {}
    class B extends A {}
    const o = new B();
    let s = 0;
    for (let i = 0; i < n; i++) if (o instanceof A) s++;
    return s;
  },
  typeOf(n) {
    const l = [1, "a", {}];
    let s = 0;
    for (let i = 0; i < n; i++) if (typeof l[i % 3] === "object") s++;
    return s;
  },
  tryCatch(n) {
    let s = 0;
    for (let i = 0; i < n; i++)
      try {
        s++;
      } catch (e) {
        s--;
      }
    return s;
  },
  throwCatch(n) {
    let s = 0;
    for (let i = 0; i < n; i++)
      try {
        throw i;
      } catch (e) {
        s += 1;
      }
    return s;
  },
  throwError(n) {
    let s = 0;
    for (let i = 0; i < n; i++)
      try {
        throw new Error("x");
      } catch (e) {
        s += 1;
      }
    return s;
  },
  getter(n) {
    const o = {
      get a() {
        return 1;
      },
    };
    let s = 0;
    for (let i = 0; i < n; i++) s += o.a;
    return s;
  },
  classGetter(n) {
    class A {
      constructor() {
        this.v = 1;
      }
      get a() {
        return this.v;
      }
    }
    const o = new A();
    let s = 0;
    for (let i = 0; i < n; i++) s += o.a;
    return s;
  },
  classSetter(n) {
    class A {
      constructor() {
        this.v = 1;
      }
      set a(x) {
        this.v = x;
      }
    }
    const o = new A();
    for (let i = 0; i < n; i++) o.a = i;
    return o.v;
  },
  functionExpr(n) {
    let s = 0;
    for (let i = 0; i < n; i++) {
      const f = function (a) {
        return a;
      };
      s += f(i);
    }
    return s;
  },
  globalVar(n) {
    globalThis.zooCounter = 0;
    for (let i = 0; i < n; i++) zooCounter = zooCounter + 1;
    return zooCounter;
  },
  sortNumbers(n) {
    let s = 0;
    for (let i = 0; i < n; i += 1000) {
      const l = [];
      for (let j = 0; j < 1000; j++) l.push((j * 7919) % 1000);
      s += l.sort()[1];
    }
    return s;
  },
  find(n) {
    const l = Array(1000).fill(1);
    let s = 0;
    for (let i = 0; i < n; i += 1000) s += l.findIndex((a) => a === 2);
    return s;
  },
  proxyGet(n) {
    const o = new Proxy({ a: 1 }, { get: (t, k) => t[k] });
    let s = 0;
    for (let i = 0; i < n; i++) s += o.a;
    return s;
  },
  template(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s += `<${i}>`.length;
    return s;
  },
  charCodeAt(n) {
    const t = "hello world";
    let s = 0;
    for (let i = 0; i < n; i++) s += t.charCodeAt(i % 11);
    return s;
  },
  stringIndex(n) {
    const t = "hello world";
    let s = 0;
    for (let i = 0; i < n; i++) if (t[i % 11] === "o") s++;
    return s;
  },
  split(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s += "a,b,c,d".split(",").length;
    return s;
  },
  join(n) {
    const l = ["a", "b", "c", "d"];
    let s = 0;
    for (let i = 0; i < n; i++) s += l.join(",").length;
    return s;
  },
  replace(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s += "a-b-c".replace("-", "+").length;
    return s;
  },
  regexTest(n) {
    const r = /^[a-z]+\d$/;
    let s = 0;
    for (let i = 0; i < n; i++) if (r.test("hello5")) s++;
    return s;
  },
  regexReplace(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s += "a-b-c".replace(/-/g, "+").length;
    return s;
  },
  toLowerCase(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s += "Hello World".toLowerCase().length;
    return s;
  },
  parseInt(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s += parseInt("42", 10);
    return s;
  },
  toFixed(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s += (i / 7).toFixed(2).length;
    return s;
  },
  mathFloor(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s += Math.floor(i / 2);
    return s;
  },
  jsonParse(n) {
    const t = '{"a":1,"b":[1,2,3],"c":"text"}';
    let s = 0;
    for (let i = 0; i < n; i++) s += JSON.parse(t).a;
    return s;
  },
  jsonStringify(n) {
    const o = { a: 1, b: [1, 2, 3], c: "text" };
    let s = 0;
    for (let i = 0; i < n; i++) s += JSON.stringify(o).length;
    return s;
  },
  dateNow(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s += Date.now() > 0 ? 1 : 0;
    return s;
  },
  arrayLiteral(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s += [i, i, i].length;
    return s;
  },
  objectLiteral(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s += { a: i, b: i, c: i }.a;
    return s;
  },
  deleteProp(n) {
    let s = 0;
    for (let i = 0; i < n; i++) {
      const o = { a: 1, b: 2 };
      delete o.a;
      s += o.b;
    }
    return s;
  },
  defineProperty(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s += Object.defineProperty({}, "a", { value: 1 }).a;
    return s;
  },
  async awaitValue(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s += await i;
    return s;
  },
  async asyncCall(n) {
    const f = async (a) => a;
    let s = 0;
    for (let i = 0; i < n; i++) s += await f(i);
    return s;
  },
  async promiseThen(n) {
    let p = Promise.resolve(0);
    for (let i = 0; i < n; i++) p = p.then((v) => v + 1);
    return p;
  },
  async forAwait(n) {
    async function* g() {
      for (let i = 0; i < n; i++) yield i;
    }
    let s = 0;
    for await (const v of g()) s += v;
    return s;
  },
};
var counts = {
  loop: 1024000,
  call: 1024000,
  method: 1024000,
  construct: 256000,
  classFields: 256000,
  classFieldsSub: 64000,
  emptyObject: 256000,
  constructSub: 256000,
  closure: 64000,
  fnCall: 256000,
  fnApply: 256000,
  applyArguments: 256000,
  argumentsLoop: 64000,
  restSpread: 64000,
  boundCall: 256000,
  bind: 256000,
  hasOwnCall: 256000,
  hasOwn: 256000,
  keys: 64000,
  entries: 64000,
  assign: 256000,
  objectSpread: 256000,
  destructure: 256000,
  destructureArray: 256000,
  keyedGet: 1024000,
  keyedSet: 1024000,
  dictionary: 256000,
  forIn: 64000,
  forOf: 1024000,
  forEach: 256000,
  map: 256000,
  filter: 1024000,
  reduce: 1024000,
  sort: 64000,
  push: 256000,
  slice: 256000,
  indexOf: 1024000,
  concatArray: 256000,
  generator: 256000,
  iteratorNext: 256000,
  mapGetSet: 256000,
  mapForEach: 1024000,
  weakMap: 256000,
  instanceOf: 256000,
  typeOf: 1024000,
  tryCatch: 1024000,
  throwCatch: 256000,
  throwError: 64000,
  getter: 256000,
  classGetter: 256000,
  classSetter: 256000,
  functionExpr: 256000,
  globalVar: 1024000,
  sortNumbers: 256000,
  find: 256000,
  proxyGet: 256000,
  template: 256000,
  charCodeAt: 256000,
  stringIndex: 256000,
  split: 256000,
  join: 256000,
  replace: 256000,
  regexTest: 64000,
  regexReplace: 256000,
  toLowerCase: 256000,
  parseInt: 256000,
  toFixed: 256000,
  mathFloor: 1024000,
  jsonParse: 64000,
  jsonStringify: 64000,
  dateNow: 64000,
  arrayLiteral: 1024000,
  objectLiteral: 1024000,
  deleteProp: 256000,
  defineProperty: 256000,
  awaitValue: 64000,
  asyncCall: 64000,
  promiseThen: 64000,
  forAwait: 16000,
};
