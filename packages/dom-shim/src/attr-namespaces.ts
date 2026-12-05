// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Namespaces of attributes the XML parser or setAttributeNS created, keyed by the element
// wrapper and then by the stored qualified name. Kept out of parser.ts so element.ts can write it
// without importing the parser module.
export interface ParsedAttributeNamespace {
  ns: string | null;
  prefix: string | null;
  localName: string;
}

export const parsedAttrNamespaces = new WeakMap<object, Map<string, ParsedAttributeNamespace>>();
