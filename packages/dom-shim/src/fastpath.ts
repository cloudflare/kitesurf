// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Rust shares these fast-path bits; only canonical wrappers are branded.
// revalidate runs under with_v8_quiet and must use captured intrinsics only.
import type { NodeBase } from "./node-base.js";
import {
  dom,
  nodeFor,
  nodePeek,
  DOCUMENT_ID,
  fastpathMarkSpecial,
  type FastpathHost,
} from "./state.js";
import { ELEMENT_NODE } from "./constants.js";
import { Element } from "./element/index.js";
import { DocumentFragmentImpl, makeStaticNodeList } from "./collections.js";
import { fragmentIds, nodeOwnerDoc } from "./registries.js";
import { isPageProxy } from "./page-proxy-hooks.js";

const gopd = Object.getOwnPropertyDescriptor;
const getProto = Object.getPrototypeOf;
const getOwnNames = Object.getOwnPropertyNames;
const nativeCall = Function.prototype.call;
const nativeBind = Function.prototype.bind;
const uncurriedBinder = Reflect.apply(nativeBind, nativeBind, [nativeCall]) as (
  fn: unknown,
) => unknown;
function bindCall<T>(fn: unknown): T {
  return uncurriedBinder(fn) as T;
}
const mapGet = bindCall<<K, V>(map: Map<K, V>, key: K) => V | undefined>(Map.prototype.get);
const mapSet = bindCall<<K, V>(map: Map<K, V>, key: K, value: V) => void>(Map.prototype.set);
const mapClear = bindCall<<K, V>(map: Map<K, V>) => void>(Map.prototype.clear);
const weakMapGet = bindCall<<K extends object, V>(map: WeakMap<K, V>, key: K) => V | undefined>(
  WeakMap.prototype.get,
);
const setHas = bindCall<<T>(set: Set<T>, value: T) => boolean>(Set.prototype.has);
const hasOwn = bindCall<(obj: object, key: PropertyKey) => boolean>(
  Object.prototype.hasOwnProperty,
);
const MAX_DEPENDENCY_CLOSURE_PASSES = 4;
const MAX_PROTOTYPE_CHAIN_HOPS = 16;
const NODE_SHADOW_ALL = 0xffffffff;
const TAMPER_BIT = 1 << 27;

const WATCHED: Array<[number, string]> = [
  [0, "getAttribute"],
  [1, "hasAttribute"],
  [2, "tagName"],
  [3, "nodeName"],
  [4, "nodeType"],
  [5, "id"],
  [6, "className"],
  [7, "contains"],
  [8, "parentNode"],
  [9, "parentElement"],
  [10, "firstChild"],
  [11, "lastChild"],
  [12, "nextSibling"],
  [13, "previousSibling"],
  [14, "nextElementSibling"],
  [15, "previousElementSibling"],
  [16, "childNodes"],
  [17, "querySelector"],
  [18, "querySelectorAll"],
  [19, "matches"],
  [20, "closest"],
  [26, "textContent"],
];

// Document ops, walked from the document object itself: a page that assigns
// document.getElementById = ... shadows it on the instance, not a prototype.
const WATCHED_DOC: Array<[number, string]> = [
  [21, "getElementById"],
  [22, "querySelector"],
  [23, "querySelectorAll"],
  [24, "body"],
  [25, "head"],
];

const DEPS: Array<[number, number[]]> = [
  [0, [1, 5, 6]],
  [2, [3]],
  [4, [9, 14, 15]],
  [8, [9, 12, 13, 14, 15]],
  [16, [10, 11, 12, 13, 14, 15]],
];

// Node keys only: document ops are never asked about on a node wrapper.
const WATCHED_BITS = new Map<string, number>();
for (let i = 0; i < WATCHED.length; i++) WATCHED_BITS.set(WATCHED[i][1], WATCHED[i][0]);

function closeOverDeps(mask: number): number {
  let out = mask;
  for (let pass = 0; pass < MAX_DEPENDENCY_CLOSURE_PASSES; pass++) {
    let next = out;
    for (let i = 0; i < DEPS.length; i++) {
      const dep = DEPS[i][0];
      const dependents = DEPS[i][1];
      if (next & (1 << dep)) {
        for (let j = 0; j < dependents.length; j++) next |= 1 << dependents[j];
      }
    }
    if (next === out) break;
    out = next;
  }
  return out >>> 0;
}

let protoEpoch = -1;
let protoCount = 0;
const protoMasks = new Map<object, number>();
const peekOut: [unknown, number, number] = [null, -1, 0];

function ownShadowBits(obj: object, isWrapper: boolean): number {
  let mask = 0;
  const names = getOwnNames(obj);
  for (let i = 0; i < names.length; i++) {
    const name = names[i];
    if (name === "ownerDocument" || name === "nodeType" || (!isWrapper && name === "_id")) {
      mask |= TAMPER_BIT;
    }
    const bit = mapGet(WATCHED_BITS, name);
    if (bit !== undefined) mask |= 1 << bit;
  }
  return mask;
}

function protoShadowBits(obj: object): number {
  const found = mapGet(protoMasks, obj);
  if (found !== undefined) return found;
  const mask = ownShadowBits(obj, false);
  if (protoCount < 256) {
    mapSet(protoMasks, obj, mask);
    protoCount++;
  }
  return mask;
}

function pureElementBrand(cached: object, nid: number): boolean {
  if (isPageProxy(cached)) return false;
  if (weakMapGet(nodeOwnerDoc, cached) !== undefined) return false;
  if (setHas(fragmentIds, nid)) return false;
  const idDesc = gopd(cached, "_id");
  if (!idDesc || !hasOwn(idDesc, "value")) return false;
  const idValue: unknown = idDesc.value;
  if (idValue !== nid) return false;
  if (gopd(cached, "nodeType") !== undefined) return false;
  if (gopd(cached, "ownerDocument") !== undefined) return false;
  const infoDesc = gopd(cached, "_info");
  if (!infoDesc || !hasOwn(infoDesc, "value")) return false;
  const info: unknown = infoDesc.value;
  if (info === null || typeof info !== "object") return false;
  const typeDesc = gopd(info, "nodeType");
  if (!typeDesc || !hasOwn(typeDesc, "value")) return false;
  const typeValue: unknown = typeDesc.value;
  return typeValue === ELEMENT_NODE;
}

// Pure peek info for `cached`: [wrapper, element nid or -1, shadowed node-key mask].
export function fastpathPeek(cached: object, nid: number, epoch: number): unknown {
  if (epoch !== protoEpoch) {
    protoEpoch = epoch;
    protoCount = 0;
    mapClear(protoMasks);
  }
  let mask = 0;
  let reached = false;
  let fragment = false;
  let current: object | null = cached;
  for (let hops = 0; hops <= MAX_PROTOTYPE_CHAIN_HOPS; hops++) {
    if (current === null) break;
    if (current === Element.prototype) {
      reached = true;
      break;
    }
    if (isPageProxy(current)) {
      mask = NODE_SHADOW_ALL;
      break;
    }
    mask |= hops === 0 ? ownShadowBits(current, true) : protoShadowBits(current);
    if (current === DocumentFragmentImpl.prototype) fragment = true;
    let next: object | null = null;
    try {
      next = getProto(current);
    } catch {
      break;
    }
    current = next;
  }
  const tampered = (mask & TAMPER_BIT) !== 0;
  if (!reached || tampered) mask = NODE_SHADOW_ALL;
  const verdict = reached && !fragment && !tampered && pureElementBrand(cached, nid) ? nid : -1;
  peekOut[0] = cached;
  peekOut[1] = verdict;
  peekOut[2] = mask;
  return peekOut;
}

interface Baseline {
  holder: object;
  kind: "data" | "accessor";
  fn: unknown;
}

// Own descriptor fields only: a page Object.prototype.get getter must not run.
function descGetter(desc: PropertyDescriptor): unknown {
  const found = gopd(desc, "get");
  return found ? found.value : undefined;
}

function descValue(desc: PropertyDescriptor): unknown {
  const found = gopd(desc, "value");
  return found ? found.value : undefined;
}

function findHolder(
  prop: string,
  root: object = Element.prototype,
): { holder: object; desc: PropertyDescriptor } | null {
  let o: object | null = root;
  let guard = 0;
  while (o && guard++ < MAX_PROTOTYPE_CHAIN_HOPS) {
    if (isPageProxy(o)) return null;
    const desc = gopd(o, prop);
    if (desc) return { holder: o, desc };
    o = getProto(o);
  }
  return null;
}

export function installFastpath(document: object): void {
  const d = dom as FastpathHost | null;
  if (!d || typeof d.fastpathBind !== "function") return;

  const base = new Map<number, Baseline>();
  let installMask = 0;
  const watched: Array<[number, string, object]> = [];
  for (let i = 0; i < WATCHED.length; i++) {
    watched.push([WATCHED[i][0], WATCHED[i][1], Element.prototype]);
  }
  for (let i = 0; i < WATCHED_DOC.length; i++) {
    watched.push([WATCHED_DOC[i][0], WATCHED_DOC[i][1], document]);
  }
  for (let i = 0; i < watched.length; i++) {
    const bit = watched[i][0];
    const found = findHolder(watched[i][1], watched[i][2]);
    if (!found) {
      installMask |= 1 << bit;
      continue;
    }
    const getter = descGetter(found.desc);
    const kind = getter !== undefined ? "accessor" : "data";
    mapSet(base, bit, {
      holder: found.holder,
      kind,
      fn: getter !== undefined ? getter : descValue(found.desc),
    });
  }

  const brand = (obj: unknown): number => {
    // The document brands as its own id; wasm offers it only the document
    // ops, since every node op bails on it (it is marked special below).
    if (obj === document) return DOCUMENT_ID;
    try {
      const el = obj as { _id?: unknown; nodeType?: unknown; ownerDocument?: unknown } | null;
      const id = el?._id;
      if (typeof id !== "number" || !Number.isInteger(id) || id < 0) return -1;
      if (nodeFor(id) !== obj) return -1;
      if (el!.nodeType !== ELEMENT_NODE) return -1;
      if (el!.ownerDocument !== document) return -1;
      return id;
    } catch {
      return -1;
    }
  };

  // Per op, the watched props its answer depends on: its own and every prop whose
  // dependency closure reaches it (firstChild needs childNodes). Built at install.
  const needs: Array<Array<[number, string, object]>> = [];
  for (let op = 0; op < 32; op++) {
    const list: Array<[number, string, object]> = [];
    for (let i = 0; i < watched.length; i++) {
      const entry = watched[i];
      if ((closeOverDeps(1 << entry[0]) & (1 << op)) !== 0) list.push(entry);
    }
    needs.push(list);
  }

  // Pure: captured intrinsics and indexed loops only, so no page code runs.
  const revalidate = (op?: number): number => {
    let mask = installMask;
    try {
      const list = op === undefined ? watched : (needs[op] ?? watched);
      for (let i = 0; i < list.length; i++) {
        const bit = list[i][0];
        const b = mapGet(base, bit);
        if (!b) continue; // already in installMask
        const found = findHolder(list[i][1], list[i][2]);
        if (!found) {
          mask |= 1 << bit;
          continue;
        }
        const getter = descGetter(found.desc);
        const kind = getter !== undefined ? "accessor" : "data";
        const fn = getter !== undefined ? getter : descValue(found.desc);
        if (found.holder !== b.holder || kind !== b.kind || fn !== b.fn) {
          mask |= 1 << bit;
        }
      }
    } catch {
      return 0xffffffff;
    }
    return closeOverDeps(mask);
  };

  const wrapperForNodeId = (nid: number): unknown => {
    try {
      return nodeFor(nid) ?? null;
    } catch {
      return null;
    }
  };

  // Pure (see nodePeek), so wasm calls it without re-arming revalidation; a
  // miss falls back to wrapperForNodeId, which can run page code.
  const peek = (nid: number, epoch: number): unknown => {
    try {
      return nodePeek(nid, epoch) ?? null;
    } catch {
      return null;
    }
  };
  // querySelectorAll's own construction, so the NodeList class and the
  // wrappers in it are the ones the slow path returns.
  const nodeList = (ids: number[]): unknown =>
    makeStaticNodeList(ids.map((id) => nodeFor(id)).filter((n): n is NodeBase => n !== null));

  try {
    d.fastpathBind(
      brand,
      revalidate,
      wrapperForNodeId,
      peek,
      nodeList,
      Element.prototype,
      document,
    );
  } catch {
    return;
  }
  fastpathMarkSpecial(DOCUMENT_ID);
}
