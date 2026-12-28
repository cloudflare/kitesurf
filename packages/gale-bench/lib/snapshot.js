// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The document as text: names, attributes in order, form state and text.
(function () {
  const out = [];
  const walk = (node, indent) => {
    if (node.nodeType === 3) {
      if (node.data !== "") out.push(indent + JSON.stringify(node.data));
      return;
    }
    if (node.nodeType !== 1) return;
    const names = Array.from(node.getAttributeNames()).sort();
    const attributes = names.map((name) => ` ${name}=${JSON.stringify(node.getAttribute(name))}`);
    if (node.localName === "input") {
      attributes.push(
        node.type === "checkbox" ? ` :checked=${node.checked}` : ` :value=${node.value}`,
      );
    }
    out.push(indent + node.localName + attributes.join(""));
    for (let child = node.firstChild; child; child = child.nextSibling) walk(child, `${indent} `);
  };
  walk(document.documentElement, "");
  return out.join("\n");
})();
