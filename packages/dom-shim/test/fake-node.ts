// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The wasm DOM node the dom-shim unit tests fake, told by shape so no cast is needed.
export interface FakeNode {
  nodeType: number;
  nodeName: string;
  localName: string;
  nodeValue: string;
  namespaceURI?: string;
  parent: number;
  childIds: number[];
  attributes: string[];
}
