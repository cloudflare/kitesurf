// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Minifies the bundles that each page isolate loads. V8 keeps nothing of them between pages, so
// every byte is parsed and every top-level call runs again on each navigation.

import { minifySync, parseSync } from "vite";
import { CAPTURED_STATICS } from "../../../scripts/captured-builtins.mjs";

const HELPER = "__name";
const STATIC_METHODS = new Map(
  Object.entries(CAPTURED_STATICS).map(([owner, methods]) => [
    owner,
    new Set(Object.keys(methods)),
  ]),
);

const isAnonymousFunction = (node) =>
  node.type === "ArrowFunctionExpression" ||
  ((node.type === "FunctionExpression" || node.type === "ClassExpression") && !node.id);

/** The name that JavaScript gives an anonymous function in this place. */
function inferredName(parent, node) {
  const named = {
    VariableDeclarator: parent.init === node && parent.id,
    AssignmentExpression: parent.operator === "=" && parent.right === node && parent.left,
    AssignmentPattern: parent.right === node && parent.left,
    Property: parent.value === node && !parent.computed && parent.key,
    PropertyDefinition: parent.value === node && !parent.computed && parent.key,
  }[parent.type];
  if (!named) return undefined;
  if (named.type === "Identifier") return named.name;
  return named.type === "Literal" ? String(named.value) : undefined;
}

function helperCall(node) {
  if (node?.type !== "CallExpression" || node.callee.name !== HELPER) return undefined;
  const [target, name] = node.arguments;
  return { target, name: name.value };
}

/** Drops the calls of esbuild's `keepNames` helper that set the name a function already has.
 * @param {string} code
 * @returns {string} */
export function dropRedundantNames(code) {
  const edits = [];
  function visit(node, parent, name) {
    if (node.type === "ExpressionStatement") {
      const call = helperCall(node.expression);
      if (call?.target.type === "Identifier" && call.target.name === call.name) {
        edits.push([node.start, node.end, ""]);
        return;
      }
    }
    if (node.type === "StaticBlock") {
      const call = node.body.length === 1 && helperCall(node.body[0].expression);
      if (call && call.target.type === "ThisExpression" && call.name === name) {
        edits.push([node.start, node.end, ""]);
        return;
      }
    }
    const call = helperCall(node);
    if (call && call.target.type !== "Identifier" && call.target.type !== "ThisExpression") {
      const { target } = call;
      const own = isAnonymousFunction(target) ? inferredName(parent, node) : target.id?.name;
      if (own === call.name) {
        edits.push([node.start, target.start, ""], [target.end, node.end, ""]);
      }
    }
    const isClass = node.type === "ClassDeclaration" || node.type === "ClassExpression";
    const className = isClass ? (node.id?.name ?? inferredName(parent, node)) : undefined;
    for (const [key, value] of Object.entries(node)) {
      if (key === "type" || !value || typeof value !== "object") continue;
      for (const child of Array.isArray(value) ? value : [value]) {
        if (child?.type) visit(child, node, node.type === "ClassBody" ? name : className);
      }
    }
  }
  const { program, errors } = parseSync("bundle.js", code);
  if (errors.length) throw new Error(errors[0].message);
  visit(program, program);
  let out = "";
  let at = 0;
  for (const [start, end, text] of edits.sort((a, b) => a[0] - b[0])) {
    out += code.slice(at, start) + text;
    at = end;
  }
  return out + code.slice(at);
}

/** Minifies a module and keeps the `name` of its functions and classes, which pages can read.
 * @param {string} code
 * @returns {string} */
export function minifyBundle(code) {
  const keepNames = { function: true, class: true };
  const { code: minified, errors } = minifySync("bundle.js", code, {
    module: true,
    compress: { target: "esnext", keepNames },
    mangle: { toplevel: true, keepNames },
    codegen: { removeWhitespace: true },
  });
  if (errors.length) throw new Error(errors[0].message);
  return minified;
}

/** Fails when a bundle still calls a captured static through its page-owned global name.
 * @param {string} code
 * @param {string} label
 * @returns {void} */
export function assertNoUncapturedBuiltins(code, label = "bundle") {
  const { program, errors } = parseSync("bundle.js", code);
  if (errors.length) throw new Error(`${label}: ${errors[0].message}`);
  let found;
  function visit(node) {
    if (found || !node || typeof node !== "object") return;
    if (node.type === "CallExpression") {
      const callee = node.callee;
      if (
        callee?.type === "MemberExpression" &&
        !callee.computed &&
        callee.object?.type === "Identifier" &&
        callee.property?.type === "Identifier" &&
        STATIC_METHODS.get(callee.object.name)?.has(callee.property.name)
      ) {
        found = `${callee.object.name}.${callee.property.name}`;
        return;
      }
    }
    for (const [key, value] of Object.entries(node)) {
      if (key === "type" || !value || typeof value !== "object") continue;
      for (const child of Array.isArray(value) ? value : [value]) {
        if (child?.type) visit(child);
      }
    }
  }
  visit(program);
  if (found) {
    throw new Error(`${label}: uncaptured ${found}( call; apply the captured built-ins define`);
  }
}
