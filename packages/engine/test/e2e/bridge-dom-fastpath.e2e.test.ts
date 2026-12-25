// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";
import type { Page } from "@cloudflare/puppeteer";
import { targetIdForSession } from "./connect";

interface FastpathStats {
  fastHits: number;
  brandChecks: number;
  revalidations: number;
  fallbacks: number;
  deoptMask: number;
  hitsByOp: number[];
  peeks: number;
  shadowChecks: number;
  wrappers: number;
  v8ToWind: number;
}

async function fastpathStats(page: Page): Promise<FastpathStats> {
  const session = await page.createCDPSession();
  const targetId = await targetIdForSession(session);
  const stats = await session.send("Kitesurf.getMemoryStats", { targetId });
  await session.detach().catch(() => {});
  const fp = stats.domFastpath;
  if (!fp) throw new Error(`no domFastpath in ${JSON.stringify(stats).slice(0, 200)}`);
  return fp;
}

const FIXTURE = `
<div id="box" class="a b" data-x="1" title="T"><svg viewBox="0 0 10 10"><rect width="4"></rect></svg></div>
<div id="tree">t1<span id="s1"></span><!--c--><b id="s2"></b>t2</div>
<script>
  // Native-V8 truth snapshot, taken by a baked classic script. The boa
  // side must agree with THESE values, whatever they are — comparing
  // realms pins parity without pinning shim quirks (e.g. the camelCase
  // foreign-attr lookup miss) as spec.
  const box = document.getElementById("box");
  const svg = box.firstElementChild;
  window.__truth = JSON.stringify([
    box.tagName, box.nodeName, box.nodeType, box.id, box.className,
    box.getAttribute("data-x"), box.getAttribute("DATA-X"),
    box.getAttribute("nope"), box.hasAttribute("title"),
    box.hasAttribute("nope"),
    svg.tagName, svg.getAttribute("viewBox"), svg.getAttribute("viewbox"),
  ]);
  window.__patchByAssignment = () => {
    Element.prototype.getAttribute = function (n) { return "patched:" + n; };
  };
  window.__patchChildNodes = () => {
    Object.defineProperty(Element.prototype, "childNodes", {
      get() { return []; }, configurable: true,
    });
  };
  // Tree-shape truth: node-returning ops + contains, same probe the
  // boa side runs. Values don't matter — realm AGREEMENT does.
  window.__treeProbe = () => {
    const tree = document.getElementById("tree");
    const s1 = document.getElementById("s1");
    const s2 = document.getElementById("s2");
    const nn = (n) => (n ? n.nodeName : null);
    return JSON.stringify([
      nn(tree.firstChild), nn(tree.lastChild),
      nn(s1.nextSibling), nn(s1.previousSibling),
      nn(s1.nextElementSibling), nn(s2.previousElementSibling),
      nn(tree.parentNode), nn(s1.parentElement),
      tree.parentNode === document.body,
      s1.parentElement === tree,
      document.documentElement.parentNode === document,
      document.body.contains(s1),
      tree.contains(document.body),
      tree.contains(tree),
      tree.contains(tree.firstChild),
      tree.contains(null),
    ]);
  };
  window.__treeTruth = window.__treeProbe();
</script>`;

test("boa fast-path reads match native-V8 truth, and actually engage", async ({ page }) => {
  await setContent(page, FIXTURE);
  const boaSide = (await page.evaluate(`(() => {
		const box = document.getElementById("box");
		const svg = box.firstElementChild;
		return JSON.stringify([
			box.tagName, box.nodeName, box.nodeType, box.id, box.className,
			box.getAttribute("data-x"), box.getAttribute("DATA-X"),
			box.getAttribute("nope"), box.hasAttribute("title"),
			box.hasAttribute("nope"),
			svg.tagName, svg.getAttribute("viewBox"), svg.getAttribute("viewbox"),
		]);
	})()`)) as string;
  const truth = (await page.evaluate(`window.__truth`)) as string;
  expect(boaSide).toBe(truth);

  expect(
    await page.evaluate(
      `(() => { const b = document.getElementById("box"); return b.getAttribute === b.getAttribute; })()`,
    ),
  ).toBe(true);

  const stats = await fastpathStats(page);
  expect(stats.fastHits).toBeGreaterThan(0);
  expect(stats.deoptMask).toBe(0);
  expect(stats.revalidations).toBeGreaterThan(0);
});

test("node-returning ops + contains match native-V8 truth, with cross-path identity", async ({
  page,
}) => {
  await setContent(page, FIXTURE);
  const boaSide = (await page.evaluate(`(() => {
		const tree = document.getElementById("tree");
		const s1 = document.getElementById("s1");
		const s2 = document.getElementById("s2");
		const nn = (n) => (n ? n.nodeName : null);
		return JSON.stringify([
			nn(tree.firstChild), nn(tree.lastChild),
			nn(s1.nextSibling), nn(s1.previousSibling),
			nn(s1.nextElementSibling), nn(s2.previousElementSibling),
			nn(tree.parentNode), nn(s1.parentElement),
			tree.parentNode === document.body,
			s1.parentElement === tree,
			document.documentElement.parentNode === document,
			document.body.contains(s1),
			tree.contains(document.body),
			tree.contains(tree),
			tree.contains(tree.firstChild),
			tree.contains(null),
		]);
	})()`)) as string;
  const truth = (await page.evaluate(`window.__treeTruth`)) as string;
  expect(boaSide).toBe(truth);
  const stats = await fastpathStats(page);
  expect(stats.fastHits).toBeGreaterThan(0);
  expect(stats.deoptMask).toBe(0);
});

test("a patched dependency deopts its composite dependents", async ({ page }) => {
  await setContent(page, FIXTURE);
  const out = (await page.evaluate(`(() => {
		const tree = document.getElementById("tree");
		const before = tree.firstChild ? tree.firstChild.nodeName : null;
		// Patch childNodes (dep-only surface) from a V8 excursion. The fast
		// path still hands firstChild back to the slow path, which (as in
		// browsers) ignores the page's childNodes getter.
		window.__patchChildNodes();
		const after = tree.firstChild ? tree.firstChild.nodeName : null;
		// And getAttribute → id: the composite id getter must reflect a
		// getAttribute patch even though "id" itself was never touched.
		window.__patchByAssignment();
		const id = tree.id;
		return JSON.stringify([before, after, id]);
	})()`)) as string;
  expect(out).toBe(JSON.stringify(["#text", "#text", "patched:id"]));
  const stats = await fastpathStats(page);
  expect(stats.deoptMask & (1 << 10)).toBeTruthy();
  expect(stats.deoptMask & (1 << 5)).toBeTruthy();
});

test("defineProperty patch from a native-V8 script deopts before any boa read", async ({
  page,
}) => {
  await setContent(
    page,
    `<div id="d" data-k="v"></div>
		 <script>
		   Object.defineProperty(Element.prototype, "getAttribute", {
		     value: function (n) { return "patched:" + n; },
		     writable: true, configurable: true,
		   });
		 </script>`,
  );
  expect(await page.evaluate(`document.getElementById("d").getAttribute("k")`)).toBe("patched:k");
  const stats = await fastpathStats(page);
  expect(stats.deoptMask & 1).toBe(1);
});

test("plain-assignment patch from a mid-eval V8 excursion deopts within the same activation", async ({
  page,
}) => {
  await setContent(page, FIXTURE);
  const out = (await page.evaluate(`(() => {
		const box = document.getElementById("box");
		const before = box.getAttribute("data-x");
		window.__patchByAssignment();
		const after = box.getAttribute("data-x");
		return JSON.stringify([before, after]);
	})()`)) as string;
  expect(out).toBe(JSON.stringify(["1", "patched:data-x"]));
  const stats = await fastpathStats(page);
  expect(stats.deoptMask & 1).toBe(1);
});

test("boa-side prototype patch deopts and sticks across evaluates", async ({ page }) => {
  await setContent(page, `<div id="d" data-k="v"></div>`);
  const first = (await page.evaluate(`(() => {
		Element.prototype.getAttribute = function (n) { return "boa:" + n; };
		return document.getElementById("d").getAttribute("k");
	})()`)) as string;
  expect(first).toBe("boa:k");
  expect(await page.evaluate(`document.getElementById("d").getAttribute("k")`)).toBe("boa:k");
});

test("createElementNS nodes bail to the slow path with correct semantics", async ({ page }) => {
  await setContent(page, `<p>x</p>`);
  const out = (await page.evaluate(`(() => {
		const el = document.createElementNS("http://www.w3.org/2000/svg", "rect");
		el.setAttribute("width", "5");
		const nullNs = document.createElementNS("", "Mixed");
		return JSON.stringify([el.tagName, el.getAttribute("width"), nullNs.tagName]);
	})()`)) as string;
  expect(out).toBe(JSON.stringify(["rect", "5", "Mixed"]));
});

test("the fast path looks up parsed attributes by qualified name", async ({ page }) => {
  await setContent(
    page,
    `<svg><g id="u" xlink:href="#legacy" href="#modern"></g></svg>
		 <script>
		   window.__v8QualifiedAttrs = () => {
		     const el = document.getElementById("u");
		     return JSON.stringify([
		       el.getAttribute("xlink:href"), el.hasAttribute("xlink:href"),
		       el.getAttribute("href"), el.hasAttribute("href"),
		     ]);
		   };
		 </script>`,
  );
  const expected = JSON.stringify(["#legacy", true, "#modern", true]);
  const boaSide = (await page.evaluate(`(() => {
		const el = document.getElementById("u");
		return JSON.stringify([
			el.getAttribute("xlink:href"), el.hasAttribute("xlink:href"),
			el.getAttribute("href"), el.hasAttribute("href"),
		]);
	})()`)) as string;
  expect(boaSide).toBe(expected);

  const stats = await fastpathStats(page);
  expect(stats.hitsByOp[0]).toBeGreaterThan(0);
  expect(stats.hitsByOp[1]).toBeGreaterThan(0);

  const v8Side = (await page.evaluate("window.__v8QualifiedAttrs()")) as string;
  expect(v8Side).toBe(expected);
});

// One probe, run twice: as a V8 script (truth) and on boa through the fast
// path. Node results compare by id, and === pins identity with slow-path reads.
const SELECTOR_PROBE = `(() => {
	const tree = document.getElementById("tree");
	const s1 = document.getElementById("s1");
	const nn = (n) => (n ? n.id || n.nodeName : null);
	const ids = (l) => Array.prototype.map.call(l, nn).join(",");
	const err = (f) => { try { f(); return "none"; } catch (e) { return e.name + ":" + (e instanceof DOMException); } };
	// Another document as the receiver, as DOMPurify calls captured methods.
	const other = document.implementation.createHTMLDocument("o");
	other.body.innerHTML = '<p id="o" class="k"><i></i></p>';
	const op = other.getElementById("o");
	return JSON.stringify([
		nn(document.body), nn(document.head),
		document.body === document.querySelector("body"),
		nn(document.getElementById("s2")), document.getElementById("") === null,
		document.getElementById("nope") === null, nn(document.getElementById(42)),
		nn(document.querySelector("#tree b")), nn(tree.querySelector("b")),
		tree.querySelector("div") === null, nn(tree.querySelector(":scope > b")),
		ids(document.querySelectorAll("#tree > *")), ids(tree.querySelectorAll("span, b")),
		document.querySelectorAll("#tree > *").length,
		s1.matches("#tree > span"), s1.matches("b"), nn(s1.closest("div")), s1.closest("p") === null,
		nn(document.querySelector("svg rect")),
		document.querySelector("span::before"), document.querySelectorAll("span::before").length,
		nn(document.querySelector({ toString() { return "#box"; } })),
		err(() => document.querySelector("[")), err(() => s1.matches("[")), err(() => s1.closest("[")),
		document.getElementById("s1") === tree.firstElementChild,
		tree.querySelector("b") === document.getElementById("s2"),
		nn(document.querySelector.call(other, "#o")), nn(document.getElementById.call(other, "o")),
		ids(document.querySelectorAll.call(other, "p, i")), nn(tree.querySelector.call(op, "i")),
		s1.matches.call(op, ".k"), nn(s1.closest.call(op, "body")), s1.getAttribute.call(op, "class"),
		s1.hasAttribute.call(op, "class"), tree.contains.call(op, op.firstChild),
	]);
})()`;

test("selector and document ops match native-V8 truth, with cross-path identity", async ({
  page,
}) => {
  await setContent(
    page,
    `<div id="box" class="a b"><svg viewBox="0 0 10 10"><rect id="r" width="4"></rect></svg></div>
		 <div id="tree">t1<span id="s1"></span><!--c--><b id="s2"></b>t2</div>
		 <script>window.__selTruth = ${SELECTOR_PROBE};</script>`,
  );
  const boaSide = await page.evaluate(SELECTOR_PROBE);
  expect(boaSide).toBe(await page.evaluate(`window.__selTruth`));
  const stats = await fastpathStats(page);
  // getElementById, body and head. V8 always runs the selector methods.
  for (const bit of [21, 24, 25]) {
    expect(stats.hitsByOp[bit], `op ${bit}`).toBeGreaterThan(0);
  }
  expect(stats.deoptMask).toBe(0);
});

test("a document method shadowed from V8 deopts the document ops", async ({ page }) => {
  await setContent(
    page,
    `<div id="d"></div>
		 <script>window.__shadowDoc = () => { document.getElementById = () => "patched"; };</script>`,
  );
  const out = await page.evaluate(`(() => {
		const before = document.getElementById("d").id;
		window.__shadowDoc();
		return JSON.stringify([before, document.getElementById("d")]);
	})()`);
  expect(out).toBe(JSON.stringify(["d", "patched"]));
  const stats = await fastpathStats(page);
  expect(stats.deoptMask & (1 << 21)).toBeTruthy();
});

test("an Element.prototype.matches patch from V8 reaches boa", async ({ page }) => {
  await setContent(
    page,
    `<p id="p"></p>
		 <script>window.__patchMatches = () => { Element.prototype.matches = () => "patched"; };</script>`,
  );
  const out = await page.evaluate(`(() => {
		const p = document.getElementById("p");
		const before = p.matches("p");
		window.__patchMatches();
		return JSON.stringify([before, p.matches("p")]);
	})()`);
  expect(out).toBe(JSON.stringify([true, "patched"]));
});

test("selector methods replaced from evaluated code run once with their receiver", async ({
  page,
}) => {
  await setContent(page, `<p id="p"></p>`);
  const out = await page.evaluate(`(() => {
		const p = document.getElementById("p");
		const calls = [];
		for (const name of ["querySelector", "querySelectorAll", "matches", "closest"]) {
			const original = Element.prototype[name];
			Element.prototype[name] = function (selector) {
				calls.push([name, this === p, selector]);
				return original.call(this, selector);
			};
		}
		document.querySelector = function (selector) {
			calls.push(["document", this === document, selector]);
			throw new TypeError("host property is not callable");
		};
		const caught = (() => { try { document.querySelector("#p"); } catch (e) { return e.message; } })();
		return JSON.stringify([
			p.querySelector("a"), p.querySelectorAll("a").length, p.matches("p"),
			p.closest("body") === document.body, caught, calls,
		]);
	})()`);
  expect(out).toBe(
    JSON.stringify([
      null,
      0,
      true,
      true,
      "host property is not callable",
      [
        ["document", true, "#p"],
        ["querySelector", true, "a"],
        ["querySelectorAll", true, "a"],
        ["matches", true, "p"],
        ["closest", true, "body"],
      ],
    ]),
  );
});

// A cached fast method kept the pin handle of the proxy it was first read from. After a
// GC released that pin, every fallback resolved it to undefined.
test("fast-path fallbacks still reach the real method after a GC releases the first proxy", async ({
  page,
}) => {
  await setContent(page, `<div id="a" class="c"><p id="42">x</p></div>`);
  await page.evaluate(() => {
    const a = document.getElementById("a");
    if (!a) throw new Error("missing #a");
    document.querySelector("#a");
    document.querySelectorAll("p");
    a.matches("div");
    a.closest("div");
    a.getAttribute("class");
  });
  const collect = async () => {
    const session = await page.createCDPSession();
    await session.send("Kitesurf.boaForceCollect");
    await session.detach().catch(() => {});
  };
  await collect();
  await page.evaluate(() => 0); // drains the released pins
  await collect();
  const after = await page.evaluate(() => {
    const name = (f: () => unknown) => {
      try {
        return ["value", String(f())];
      } catch (e) {
        // The DOM's errors are V8's: in boa they are bridged objects that fail
        // instanceof Error, so read the name off the object.
        return [
          "threw",
          typeof e === "object" && e !== null ? String(Reflect.get(e, "name")) : String(e),
        ];
      }
    };
    const a = () => {
      const el = document.getElementById("a");
      if (!el) throw new Error("missing #a");
      return el;
    };
    const byId = (id: unknown) => Reflect.apply(document.getElementById, document, [id]);
    return {
      invalidSelector: name(() => document.querySelector("[")),
      pseudoElement: name(() => document.querySelectorAll("div::before").length),
      numericId: name(() => byId(42)?.id),
      invalidMatches: name(() => a().matches("[")),
      objectClosest: name(() => Reflect.apply(a().closest, a(), [{ toString: () => "div" }])?.id),
    };
  });
  expect(after).toEqual({
    invalidSelector: ["threw", "SyntaxError"],
    pseudoElement: ["value", "0"],
    numericId: ["value", "42"],
    invalidMatches: ["threw", "SyntaxError"],
    objectClosest: ["value", "a"],
  });
}, 60_000);

test("one element read twice per iteration stays inside the crossing budget", async ({ page }) => {
  await setContent(page, `<div id="box" class="a b" data-x="1"></div>`);
  await page.evaluate(`window.__box = document.getElementById("box");`);
  const before = await fastpathStats(page);
  const out = (await page.evaluate(`(() => {
    const el = window.__box;
    let out = "";
    for (let i = 0; i < 1000; i++) out = el.tagName + ":" + el.id;
    return out;
  })()`)) as string;
  expect(out).toBe("DIV:box");
  const after = await fastpathStats(page);
  expect(after.revalidations - before.revalidations).toBeLessThanOrEqual(2);
  expect(after.brandChecks - before.brandChecks).toBeLessThanOrEqual(1);
  expect(after.shadowChecks - before.shadowChecks).toBeLessThanOrEqual(2);
});

test("a warmed sibling walk pays no brand or shadow crossings per minted wrapper", async ({
  page,
}) => {
  const items = Array.from({ length: 1000 }, (_, i) => `<div id="i${i}"></div>`).join("");
  await setContent(page, `<body>${items}</body>`);
  await page.evaluate(`(() => {
    const all = document.querySelectorAll("div");
    for (let i = 0; i < all.length; i++) all[i];
    window.__body = document.body;
    window.__body.tagName;
  })()`);
  const before = await fastpathStats(page);
  const out = (await page.evaluate(`(() => {
    const body = window.__body;
    let el = body.firstChild;
    let count = 0;
    while (el) {
      if (el.tagName === "DIV" && el.id.length > 0) count++;
      el = el.nextElementSibling;
    }
    return count;
  })()`)) as number;
  expect(out).toBe(1000);
  const after = await fastpathStats(page);
  expect(after.peeks - before.peeks).toBeGreaterThanOrEqual(999);
  expect(after.wrappers - before.wrappers).toBe(0);
  expect(after.brandChecks - before.brandChecks).toBeLessThanOrEqual(1);
  expect(after.shadowChecks - before.shadowChecks).toBeLessThanOrEqual(2);
});

test("patched nodeType, _id and ownerDocument getters keep slow-path semantics", async ({
  page,
}) => {
  await setContent(
    page,
    `<div id="box"></div>
     <script>
       window.__patchGetters = (a, b) => {
         Object.defineProperty(a, "nodeType", { get() { return 3; }, configurable: true });
         Object.defineProperty(a, "ownerDocument", {
           get() { return { contentType: "text/xml" }; }, configurable: true,
         });
         Object.defineProperty(a, "_id", { get() { return b._id; }, configurable: true });
       };
     </script>`,
  );
  const out = (await page.evaluate(`(() => {
    const box = document.getElementById("box");
    const a = document.createElement("div");
    a.setAttribute("id", "a");
    const b = document.createElement("div");
    b.setAttribute("id", "b");
    box.appendChild(a);
    box.appendChild(b);
    window.__patchGetters(a, b);
    const minted = box.firstChild;
    const nodeType = a.nodeType;
    const tagName = a.tagName;
    const id = a.getAttribute("id");
    return JSON.stringify([nodeType, tagName, id, minted === a]);
  })()`)) as string;
  expect(out).toBe(JSON.stringify([3, "div", "b", true]));
});

test("a patched V8 array iterator never runs in revalidate or peek", async ({ page }) => {
  await setContent(
    page,
    `<div id="box" class="a"></div>
     <script>
       window.__patchIter = () => {
         window.__iterRan = 0;
         window.__origIter = Array.prototype[Symbol.iterator];
         Array.prototype[Symbol.iterator] = function () {
           window.__iterRan++;
           return window.__origIter.call(this);
         };
       };
       window.__iterStop = () => {
         Array.prototype[Symbol.iterator] = window.__origIter;
         return window.__iterRan;
       };
     </script>`,
  );
  const out = (await page.evaluate(`(() => {
    const box = document.getElementById("box");
    box.tagName;
    window.__patchIter();
    const values = [
      box.tagName, box.id, box.className, box.getAttribute("id"),
      box.contains(box), document.getElementById("box") === box,
    ];
    const ran = window.__iterStop();
    return values.join(",") + "|" + ran;
  })()`)) as string;
  expect(out).toBe("DIV,box,a,box,true,true|0");
});

test("mid-loop prototype and own-property patches take effect", async ({ page }) => {
  await setContent(
    page,
    `<div id="box" class="a"></div>
     <script>
       window.__patchOwnId = (el) => {
         Object.defineProperty(el, "id", { get() { return "own"; }, configurable: true });
       };
       window.__patchTagName = () => {
         Object.defineProperty(Element.prototype, "tagName", {
           get() { return "PATCHED"; }, configurable: true,
         });
       };
     </script>`,
  );
  const out = (await page.evaluate(`(() => {
    const box = document.getElementById("box");
    const seen = [];
    for (let i = 0; i < 4; i++) {
      if (i === 1) window.__patchOwnId(box);
      if (i === 3) window.__patchTagName();
      seen.push(box.id + "/" + box.tagName);
    }
    return seen.join(",");
  })()`)) as string;
  expect(out).toBe("box/DIV,own/DIV,own/DIV,own/PATCHED");
});

test("CDATA, PI and DocumentFragment wrappers never take the element brand", async ({ page }) => {
  await setContent(page, `<p id="p">x</p>`);
  const out = (await page.evaluate(`(() => {
    const frag = document.createDocumentFragment();
    const xml = document.implementation.createDocument(null, "root", null);
    const cdata = xml.createCDATASection("hi");
    const pi = xml.createProcessingInstruction("pi", "data");
    return JSON.stringify([
      frag.nodeType, String(frag.tagName),
      cdata.nodeType, cdata.data,
      pi.nodeType, pi.target, pi.data,
    ]);
  })()`)) as string;
  expect(out).toBe(JSON.stringify([11, "undefined", 4, "hi", 7, "pi", "data"]));
});

test("cross-document adoption evicts the cached brand of a moved node", async ({ page }) => {
  await setContent(page, `<p id="keep">keep</p>`);
  await page.evaluate(`(() => {
    const parsed = new DOMParser().parseFromString('<body><div id="p">x</div></body>', "text/html");
    const node = parsed.body.firstElementChild;
    document.body.appendChild(node);
    window.__parsedNode = node;
    window.__liveNode = document.getElementById("p");
    window.__liveNode.tagName;
  })()`);
  await page.evaluate(`(() => {
    const parsed2 = new DOMParser().parseFromString("<body></body>", "text/html");
    parsed2.body.appendChild(window.__parsedNode);
  })()`);
  const before = await fastpathStats(page);
  const out = (await page.evaluate(`window.__liveNode.tagName`)) as string;
  expect(out).toBe("DIV");
  const after = await fastpathStats(page);
  expect(after.brandChecks - before.brandChecks).toBeGreaterThanOrEqual(1);
});
