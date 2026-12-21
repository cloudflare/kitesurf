// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Sanitizes PageScript DOM snapshots before they cross the CDP boundary.

function isCdpNode(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

export function sanitizeCdpNodeTree<T>(node: T): T {
  sanitizeNode(node);
  return node;
}

function sanitizeNode(value: unknown): void {
  if (!isCdpNode(value)) return;

  delete value.attributeNamespaces;

  const childNodes = value.children;
  if (Array.isArray(childNodes)) {
    const children: unknown[] = childNodes;
    for (const child of children) sanitizeNode(child);
  }
  const shadowRoots = value.shadowRoots;
  if (Array.isArray(shadowRoots)) {
    const roots: unknown[] = shadowRoots;
    for (const root of roots) sanitizeNode(root);
  }
}
