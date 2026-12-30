// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Wind reads properties of a Proxy that a V8 script made. Each read must run the trap.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("each read of a V8 Proxy from Wind runs its get trap", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.reads = [];
      window.counter = new Proxy({ n: 0 }, { get: (target) => ++target.n });
      window.tracked = new Proxy({ a: 1, b: "x" }, {
        get(target, key, receiver) {
          window.reads.push(String(key));
          return Reflect.get(target, key, receiver);
        },
      });
      window.plain = { n: 1 };
      window.writer = new Proxy({ go: 0 }, { get: () => { window.plain.n++; return 0; } });
    </script>`,
  );
  // One evaluation is one Wind script, so no V8 call separates the reads.
  expect(await page.evaluate("var c = counter; [c.n, c.n, c.n].join()")).toBe("1,2,3");
  expect(await page.evaluate("var t = tracked; [t.a, t.a, t.b, t.b].join()")).toBe("1,1,x,x");
  expect(await page.evaluate("reads.join()")).toBe("a,a,b,b");
  expect(await page.evaluate("var p = plain, w = writer; [p.n, w.go, p.n, w.go, p.n].join()")).toBe(
    "1,0,2,0,3",
  );
}, 60_000);

test("a plain V8 object keeps its value between reads from Wind", async ({ page }) => {
  await setContent(page, `<!doctype html><script>window.plain = { n: 1 };</script>`);
  expect(await page.evaluate("var p = plain; [p.n, p.n, p.n].join()")).toBe("1,1,1");
}, 60_000);

test("a plain V8 object with an ordinary prototype keeps its value between reads", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.proto = { n: 1 };
      window.child = Object.create(proto);
    </script>`,
  );
  expect(await page.evaluate("var c = child; [c.n, c.n, c.n].join()")).toBe("1,1,1");
  expect(await page.evaluate('var c = child; ["n" in c, "n" in c].join()')).toBe("true,true");
}, 60_000);

test("each write to a V8 Proxy from Wind runs its set trap", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.log = [];
      window.writer = new Proxy({ a: 1 }, {
        get(target, key) {
          log.push("get " + String(key));
          return target[key];
        },
        set(target, key, value) {
          log.push("set " + String(key) + " " + value);
          target[key] = value;
          return true;
        },
      });
      window.readLog = () => log.join();
    </script>`,
  );
  expect(await page.evaluate("var t = writer; var x = t.a; t.a = 2; t.a = 3; readLog()")).toBe(
    "get a,set a 2,set a 3",
  );
}, 60_000);

test("each in on a V8 Proxy runs its has trap, directly and through a prototype", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.hasLog = [];
      window.hasProxy = new Proxy({ a: 1 }, {
        has(target, key) {
          hasLog.push("has " + String(key));
          return key in target;
        },
      });
      window.inheritsHas = Object.create(hasProxy);
      window.readHasLog = () => hasLog.join();
      window.resetHasLog = () => { hasLog.length = 0; };
    </script>`,
  );
  expect(
    await page.evaluate(
      'resetHasLog(); var p = hasProxy; ["a" in p, "a" in p, readHasLog()].join()',
    ),
  ).toBe("true,true,has a,has a");
  expect(
    await page.evaluate(
      'resetHasLog(); var o = inheritsHas; ["a" in o, "a" in o, readHasLog()].join()',
    ),
  ).toBe("true,true,has a,has a");
}, 60_000);

test("each reflection call on a V8 Proxy runs its trap", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.counts = { ownKeys: 0, desc: 0, del: 0 };
      window.keysProxy = new Proxy({ a: 1 }, {
        ownKeys(target) {
          counts.ownKeys++;
          return Reflect.ownKeys(target);
        },
      });
      window.descProxy = new Proxy({ a: 1 }, {
        getOwnPropertyDescriptor(target, key) {
          counts.desc++;
          return Reflect.getOwnPropertyDescriptor(target, key);
        },
      });
      window.delProxy = new Proxy({ a: 1 }, {
        deleteProperty(target, key) {
          counts.del++;
          return Reflect.deleteProperty(target, key);
        },
      });
      window.readCounts = () => [counts.ownKeys, counts.desc, counts.del].join();
    </script>`,
  );
  const out = await page.evaluate(`var kp = keysProxy, dp = descProxy, xp = delProxy;
    var k1 = Object.keys(kp);
    var k2 = Object.keys(kp);
    var d1 = Object.getOwnPropertyDescriptor(dp, "a");
    var d2 = Object.getOwnPropertyDescriptor(dp, "a");
    var x1 = delete xp.a;
    var x2 = delete xp.a;
    [k1.join("+"), k2.join("+"), d1.value, d2.value, x1, x2, readCounts()].join("|")`);
  expect(out).toBe("a|a|1|1|true|true|2,2,2");
}, 60_000);

test("a V8 Proxy from Proxy.revocable runs its trap until it is revoked", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.rev = Proxy.revocable({ n: 0 }, { get(target) { return ++target.n; } });
      window.revProxy = rev.proxy;
    </script>`,
  );
  const out = await page.evaluate(`var p = revProxy;
    var reads = [p.n, p.n, p.n].join();
    rev.revoke();
    var after = "none";
    try {
      p.n;
    } catch (e) {
      after = e.name;
    }
    reads + "|" + after`);
  expect(out).toBe("1,2,3|TypeError");
}, 60_000);

test("a reactive component in Wind sees each Proxy read and write run its trap", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.makeReactive = function (raw) {
        const deps = new Map();
        let active = null;
        const track = (key) => {
          if (active === null) return;
          let set = deps.get(key);
          if (!set) {
            set = new Set();
            deps.set(key, set);
          }
          set.add(active);
        };
        const trigger = (key) => {
          const set = deps.get(key);
          if (!set) return;
          for (const fn of Array.from(set)) fn();
        };
        window.runEffect = function (fn) {
          active = fn;
          try {
            fn();
          } finally {
            active = null;
          }
        };
        return new Proxy(raw, {
          get(target, key, receiver) {
            track(key);
            return Reflect.get(target, key, receiver);
          },
          has(target, key) {
            track(key);
            return Reflect.has(target, key);
          },
          ownKeys(target) {
            track(Symbol.for("iterate"));
            return Reflect.ownKeys(target);
          },
          set(target, key, value, receiver) {
            const old = target[key];
            const ok = Reflect.set(target, key, value, receiver);
            if (old !== value) trigger(key);
            return ok;
          },
        });
      };
      window.state = makeReactive({ count: 0 });
    </script>`,
  );
  const out = await page.evaluate(`(() => {
    let renders = 0;
    let last = -1;
    runEffect(() => {
      renders++;
      const a = state.count;
      const b = state.count;
      last = a + b;
      const extra = "extra" in state;
    });
    state.count = 1;
    state.count = 2;
    return renders + "," + last;
  })()`);
  expect(out).toBe("3,4");
}, 60_000);

test("a Proxy made in a same-origin iframe's own isolate runs its trap there", async ({ page }) => {
  const childBody =
    "<script>window.counter = new Proxy({ n: 0 }, { get: (target) => ++target.n });</script>";
  const childUrl =
    "https://ks.invalid/__fixtures/policy-doc.html?body=" + encodeURIComponent(childBody);
  await page.goto(
    "https://ks.invalid/__fixtures/sandbox-host.html?src=" + encodeURIComponent(childUrl),
    { waitUntil: "load", timeout: 30_000 },
  );
  const child = page.frames().find((frame) => frame !== page.mainFrame());
  if (!child) throw new Error("child frame missing from page.frames()");
  await expect.poll(() => child.evaluate("typeof counter")).toBe("object");
  expect(await child.evaluate("var c = counter; [c.n, c.n, c.n].join()")).toBe("1,2,3");
}, 60_000);

test("the Proxy wrapper is invisible to the page", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      const descriptor = Object.getOwnPropertyDescriptor(globalThis, "Proxy");
      let callError = "none";
      try {
        Proxy({}, {});
      } catch (e) {
        callError = e.name + ": " + e.message;
      }
      let targetError = "none";
      try {
        new Proxy(1, {});
      } catch (e) {
        targetError = e.name + ": " + e.message;
      }
      window.probe = JSON.stringify({
        name: Proxy.name,
        length: Proxy.length,
        hasPrototype: "prototype" in Proxy,
        toString: String(Proxy),
        revocableToString: String(Proxy.revocable),
        revocableLength: Proxy.revocable.length,
        revocableName: Proxy.revocable.name,
        writable: descriptor.writable,
        enumerable: descriptor.enumerable,
        configurable: descriptor.configurable,
        callError: callError,
        targetError: targetError,
      });
    </script>`,
  );
  expect(await page.evaluate("probe")).toBe(
    JSON.stringify({
      name: "Proxy",
      length: 2,
      hasPrototype: false,
      toString: "function Proxy() { [native code] }",
      revocableToString: "function revocable() { [native code] }",
      revocableLength: 2,
      revocableName: "revocable",
      writable: true,
      enumerable: false,
      configurable: true,
      callError: "TypeError: Constructor Proxy requires 'new'",
      targetError: "TypeError: Cannot create proxy with a non-object as target or handler",
    }),
  );
}, 60_000);

test("a page that replaces WeakSet.prototype.has and add still records its Proxies", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><script>
      const { has, add } = WeakSet.prototype;
      WeakSet.prototype.has = function () { throw new Error("has"); };
      WeakSet.prototype.add = function () { throw new Error("add"); };
      window.counter = new Proxy({ n: 0 }, { get: (target) => ++target.n });
      Object.assign(WeakSet.prototype, { has, add });
    </script>`,
  );
  expect(await page.evaluate("var c = counter; [c.n, c.n, c.n].join()")).toBe("1,2,3");
}, 60_000);
