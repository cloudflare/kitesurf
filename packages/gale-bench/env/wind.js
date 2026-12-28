// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The DOM classes in Wind: the engine's native functions on ordinary prototypes.
(function (g) {
  "use strict";
  var D = g.__dom,
    def = g.__def,
    EventTarget = g.EventTarget,
    __tags = g.__tags;
  function get(C, name, getter, setter) {
    Object.defineProperty(C.prototype, name, {
      configurable: true,
      enumerable: true,
      get: getter,
      set: setter,
    });
  }
  function method(C, name, fn) {
    Object.defineProperty(C.prototype, name, {
      configurable: true,
      enumerable: true,
      writable: true,
      value: fn,
    });
  }
  class Node extends EventTarget {}
  get(Node, "nodeType", D.dom_node_type);
  get(Node, "nodeName", D.dom_node_name);
  get(Node, "ownerDocument", D.dom_owner);
  get(Node, "parentNode", D.dom_parent);
  get(Node, "firstChild", D.dom_first);
  get(Node, "lastChild", D.dom_last);
  get(Node, "nextSibling", D.dom_next);
  get(Node, "previousSibling", D.dom_prev);
  get(Node, "textContent", D.dom_get_text_content, D.dom_set_text_content);
  get(Node, "nodeValue", D.dom_get_data, D.dom_set_data);
  method(Node, "appendChild", D.dom_append);
  method(Node, "insertBefore", D.dom_insert_before);
  method(Node, "removeChild", D.dom_remove_child);
  get(Node, "isConnected", D.dom_connected);
  method(Node, "cloneNode", D.dom_clone);
  class Text extends Node {}
  get(Text, "data", D.dom_get_data, D.dom_set_data);
  class Comment extends Node {}
  get(Comment, "data", D.dom_get_data, D.dom_set_data);
  class DocumentType extends Node {}
  get(DocumentType, "name", D.dom_get_data);
  class DocumentFragment extends Node {}
  function queries(C) {
    method(C, "querySelector", D.dom_query_selector);
    method(C, "__all", function (s) {
      var n = D.dom_query_all.call(this, s),
        list = [];
      for (var i = 0; i < n; i++) list.push(D.dom_found(i));
      return list;
    });
  }
  queries(DocumentFragment);
  class Element extends Node {}
  get(Element, "localName", D.dom_local_name);
  get(Element, "tagName", D.dom_node_name);
  get(Element, "__ns", D.dom_ns);
  get(Element, "__template", D.dom_template);
  method(Element, "__stylesheet", D.dom_stylesheet);
  method(Element, "matches", D.dom_matches);
  method(Element, "closest", D.dom_closest);
  get(Element, "innerHTML", D.dom_get_inner, D.dom_set_inner);
  get(Element, "outerHTML", D.dom_get_outer);
  method(Element, "setAttribute", D.dom_set_attribute);
  method(Element, "getAttribute", D.dom_get_attribute);
  method(Element, "removeAttribute", D.dom_remove_attribute);
  method(Element, "hasAttribute", D.dom_has_attribute);
  method(Element, "getAttributeNames", function () {
    var s = D.dom_attribute_names.call(this);
    return s ? s.split(" ") : [];
  });
  queries(Element);
  class HTMLElement extends Element {}
  class SVGElement extends Element {}
  class Document extends Node {}
  method(Document, "createElement", D.dom_create_element);
  method(Document, "createTextNode", D.dom_create_text);
  method(Document, "createElementNS", function (ns, name) {
    return ns === "http://www.w3.org/2000/svg"
      ? D.dom_create_ns(1, name)
      : ns === "http://www.w3.org/1998/Math/MathML"
        ? D.dom_create_ns(2, name)
        : D.dom_create_element.call(this, name);
  });
  method(Document, "createComment", D.dom_create_comment);
  method(Document, "createDocumentFragment", D.dom_create_fragment);
  method(Document, "getElementById", D.dom_get_element_by_id);
  queries(Document);
  method(Document, "__setFocus", D.dom_set_focus);
  get(Document, "activeElement", function () {
    return D.dom_get_focus.call(this) || this.body;
  });
  get(Document, "documentElement", function () {
    return this.querySelector("html");
  });
  get(Document, "body", function () {
    return this.querySelector("body");
  });
  get(Document, "head", function () {
    return this.querySelector("head");
  });
  D.dom_set_proto("#element", HTMLElement.prototype);
  D.dom_set_proto("#text", Text.prototype);
  D.dom_set_proto("#comment", Comment.prototype);
  D.dom_set_proto("#document", Document.prototype);
  D.dom_set_proto("#fragment", DocumentFragment.prototype);
  D.dom_set_proto("#doctype", DocumentType.prototype);
  D.dom_set_proto("#svg", SVGElement.prototype);
  g.__inserted = function () {
    var list = [],
      n;
    while ((n = D.dom_inserted())) list.push(n);
    return list;
  };
  var classes = {};
  Object.keys(__tags).forEach(function (tag) {
    var C = classes[__tags[tag]] || (classes[__tags[tag]] = class extends HTMLElement {});
    Object.defineProperty(C, "name", { value: __tags[tag], configurable: true });
    def(__tags[tag], C);
    D.dom_set_proto(tag, C.prototype);
  });
  var I = classes.HTMLInputElement;
  get(I, "value", D.dom_get_value, D.dom_set_value);
  get(I, "checked", D.dom_get_checked, D.dom_set_checked);
  get(I, "selectionStart", D.dom_selection_start);
  get(I, "selectionEnd", D.dom_selection_end);
  def("Node", Node);
  def("Text", Text);
  def("Comment", Comment);
  def("Element", Element);
  def("HTMLElement", HTMLElement);
  def("Document", Document);
  def("SVGElement", SVGElement);
  def("DocumentFragment", DocumentFragment);
  def("DocumentType", DocumentType);
  g.__document = D.dom_document();
})(globalThis);
