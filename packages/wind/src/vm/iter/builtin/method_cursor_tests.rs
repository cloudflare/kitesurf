// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{CURSOR_MASK, decode_tagged_cursor, encode_tagged_cursor};
use crate::eval_fresh;

#[test]
fn cursors_keep_their_tag_beyond_28_bits() {
    let edge = u64::from(CURSOR_MASK);
    for tag in 0..=3 {
        for cursor in [
            0,
            1,
            edge - 1,
            edge,
            edge + 1,
            1 << 31,
            1 << 32,
            (1 << 40) - 2,
        ] {
            let value = encode_tagged_cursor(tag, cursor);
            assert_eq!(decode_tagged_cursor(value), Some((tag, cursor)));
        }
    }
}

#[test]
fn for_of_collection_method_cursors_and_guards() {
    let script = r#"
(() => {
  const out = [];
  const list = ["a", "b", "c"];
  const map = new Map([["x", 1], ["y", 2], ["z", 3]]);
  const set = new Set(["p", "q", "r"]);
  let r = [];
  for (const k of list.keys()) r.push(k);
  out.push(r.join(","));
  r = [];
  for (const v of list.values()) r.push(v);
  out.push(r.join(","));
  r = [];
  for (const e of list.entries()) r.push(e.join(":"));
  out.push(r.join(","));
  r = [];
  for (const k of map.keys()) r.push(k);
  out.push(r.join(","));
  r = [];
  for (const v of map.values()) r.push(v);
  out.push(r.join(","));
  r = [];
  for (const e of map.entries()) r.push(e.join("="));
  out.push(r.join(","));
  r = [];
  for (const v of set.values()) r.push(v);
  out.push(r.join(","));
  r = [];
  for (const k of set.keys()) r.push(k);
  out.push(r.join(","));
  r = [];
  for (const e of set.entries()) r.push(e.join(":"));
  out.push(r.join(","));
  const first = out.join(";");
  out.length = 0;
  const holed = [1, , 3];
  Array.prototype[1] = "P";
  r = [];
  for (const k of holed.keys()) r.push(k);
  out.push(r.join(","));
  r = [];
  for (const v of holed.values()) r.push(v);
  out.push(r.join(","));
  r = [];
  for (const e of holed.entries()) r.push(e.join(":"));
  out.push(r.join(","));
  delete Array.prototype[1];
  const grow = [10, 20, 30];
  r = [];
  for (const k of grow.keys()) {
    r.push(k);
    if (k === 1) grow.push(40);
  }
  out.push(r.join(","));
  const mut = new Map([["a", 1], ["b", 2], ["c", 3]]);
  r = [];
  for (const k of mut.keys()) {
    r.push(k);
    if (k === "a") { mut.delete("b"); mut.set("d", 4); }
  }
  out.push(r.join(","));
  const second = out.join(";");
  out.length = 0;
  let gets = 0;
  const getM = () => { gets++; return map; };
  r = [];
  for (const k of getM().keys()) r.push(k);
  const custom = { keys() { return ["c0", "c1"]; } };
  const customKeys = [];
  for (const k of custom.keys()) customKeys.push(k);
  const ownMap = new Map([["orig", 1]]);
  ownMap.keys = function () { return ["own"]; };
  const ownKeys = [];
  for (const k of ownMap.keys()) ownKeys.push(k);
  let nullErr = "";
  try { for (const k of null.keys()) {} } catch (e) { nullErr = e.name; }
  out.push([gets, r.join(","), customKeys.join(","), ownKeys.join(","), nullErr].join(";"));
  const third = out.join(";");
  out.length = 0;
  const closeMap = new Map([["x", 1], ["y", 2]]);
  const mapProto = Object.getPrototypeOf(closeMap.keys());
  let mapClosed = 0;
  r = [];
  try {
    for (const k of closeMap.keys()) {
      r.push(k);
      mapProto.return = function () { mapClosed++; return {}; };
      break;
    }
  } finally { delete mapProto.return; }
  const closeSet = new Set(["p", "q"]);
  const setProto = Object.getPrototypeOf(closeSet.values());
  let setClosed = 0;
  const setKeys = [];
  try {
    for (const v of closeSet.values()) {
      setKeys.push(v);
      setProto.return = function () { setClosed++; return {}; };
      break;
    }
  } finally { delete setProto.return; }
  const closeList = [0, 1];
  const listProto = Object.getPrototypeOf(closeList.keys());
  let listClosed = 0;
  const listKeys = [];
  try {
    for (const k of closeList.keys()) {
      listKeys.push(k);
      listProto.return = function () { listClosed++; return {}; };
      if (listKeys.length === 2) break;
    }
  } finally { delete listProto.return; }
  out.push(r.join(",") + ":" + mapClosed);
  out.push(setKeys.join(",") + ":" + setClosed);
  out.push(listKeys.join(",") + ":" + listClosed);
  const fourth = out.join(";");
  out.length = 0;
  const savedMapKeys = Map.prototype.keys;
  Map.prototype.keys = function () { return ["pm"]; };
  let pm = "";
  try {
    for (const k of map.keys()) pm = k;
  } finally { Map.prototype.keys = savedMapKeys; }
  const savedArrayKeys = Array.prototype.keys;
  Array.prototype.keys = function () { return ["pa"]; };
  let pa = "";
  try {
    for (const k of list.keys()) pa = k;
  } finally { Array.prototype.keys = savedArrayKeys; }
  const savedSetValues = Set.prototype.values;
  Set.prototype.values = function () { return ["ps"]; };
  let ps = "";
  try {
    for (const v of set.values()) ps = v;
  } finally { Set.prototype.values = savedSetValues; }
  const fifth = [pm, pa, ps].join(";");
  return [first, second, third, fourth, fifth].join(" | ");
})()
"#;
    assert_eq!(
        eval_fresh(script).expect("collection method cursors"),
        concat!(
            "0,1,2;a,b,c;0:a,1:b,2:c;x,y,z;1,2,3;x=1,y=2,z=3;p,q,r;p,q,r;p:p,q:q,r:r | ",
            "0,1,2;1,P,3;0:1,1:P,2:3;0,1,2,3;a,c,d | 1;x,y,z;c0,c1;own;TypeError | ",
            "x:1;p:1;0,1:1 | pm;pa;ps"
        )
    );
    assert_eq!(
        eval_fresh(
            "(() => { const out = [];
               for (const [a, b] of new Map([[[1, 2], 9]]).keys()) out.push(a + ':' + b);
               return out.join(','); })()"
        )
        .expect("keys destructuring"),
        "1:2"
    );
    assert_eq!(
        eval_fresh("(() => { try { for (let m of m.keys()) {} } catch (e) { return e.name; } })()")
            .expect("keys tdz"),
        "ReferenceError"
    );
}
