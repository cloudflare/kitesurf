// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The DOM classes in V8, over the engine's module. Names cross as numbers, and JS keeps one copy of
// each string.
(function (g) {
  "use strict";
  var W = g.__wasm,
    def = g.__def,
    memory = W.memory,
    EventTarget = g.EventTarget,
    __tags = g.__tags;
  var bytes = new Uint8Array(memory.buffer),
    enc = new TextEncoder(),
    dec = new TextDecoder();
  function mem() {
    if (bytes.length === 0 || bytes.buffer !== memory.buffer) bytes = new Uint8Array(memory.buffer);
    return bytes;
  }
  var CAP = 1 << 16,
    scratch = W.alloc(CAP),
    at = 0;
  // Copies a string into the module; `at` is where it landed.
  function put(s) {
    s = "" + s;
    var n = s.length;
    if (n < 64) {
      // Short ASCII is cheaper by hand than through the encoder.
      var m = mem(),
        i = 0,
        c;
      for (; i < n && (c = s.charCodeAt(i)) < 128; i++) m[scratch + i] = c;
      if (i === n) {
        at = scratch;
        return n;
      }
    }
    if (n * 3 > CAP) {
      CAP = n * 3;
      scratch = W.alloc(CAP);
    }
    at = scratch;
    return enc.encodeInto(s, mem().subarray(scratch, scratch + CAP)).written;
  }
  function out() {
    var n = W.out_len(),
      p = W.out_ptr(),
      m = mem();
    if (n > 32) return dec.decode(m.subarray(p, p + n));
    var s = "";
    for (var i = 0; i < n; i++) {
      var c = m[p + i];
      if (c > 127) return dec.decode(m.subarray(p, p + n));
      s += String.fromCharCode(c);
    }
    return s;
  }
  var nameIds = new Map(),
    localNames = [],
    nodeNames = [],
    valueIds = new Map(),
    values = [];
  function nameId(s) {
    var id = nameIds.get(s);
    return id === undefined ? newName(s) : id;
  }
  function newName(s) {
    s = "" + s;
    var n = put(s.toLowerCase()),
      id = W.d_name_number(at, n);
    nameIds.set(s, id);
    return id;
  }
  // Names on SVG and MathML elements keep their case.
  var exactIds = new Map();
  function exactId(s) {
    var id = exactIds.get(s);
    if (id === undefined) {
      var n = put(s);
      id = W.d_name_number(at, n);
      exactIds.set(s, id);
    }
    return id;
  }
  function bad() {
    return new g.DOMException(out(), "SyntaxError");
  }
  function localName(id) {
    var s = localNames[id];
    if (s === undefined) {
      W.d_name_text(id);
      s = localNames[id] = out();
      nodeNames[id] = s.toUpperCase();
    }
    return s;
  }
  var wrappers = [],
    protos = [];
  // One object per node, found by its number. Creating it is the only place that asks for its kind.
  function wrap(id) {
    if (id === 0) return null;
    var w = wrappers[id & 0xffffff];
    return w !== undefined ? w : make(id, W.d_type(id), W.d_name(id) - 1);
  }
  function make(id, type, name) {
    var C =
      type === 1
        ? (localName(name), W.d_ns(id) !== 0 ? SVGElement : protos[name] || HTMLElement)
        : type === 3
          ? Text
          : type === 9
            ? Document
            : type === 11
              ? DocumentFragment
              : type === 10
                ? DocumentType
                : Comment;
    return (wrappers[id & 0xffffff] = new C(id, name));
  }
  class Node extends EventTarget {
    constructor(id, name) {
      super();
      this._id = id;
      this._name = name;
    }
    get parentNode() {
      return wrap(W.d_parent(this._id));
    }
    get firstChild() {
      return wrap(W.d_first(this._id));
    }
    get lastChild() {
      return wrap(W.d_last(this._id));
    }
    get nextSibling() {
      return wrap(W.d_next(this._id));
    }
    get previousSibling() {
      return wrap(W.d_prev(this._id));
    }
    get ownerDocument() {
      return g.document;
    }
    get textContent() {
      W.d_get_text_content(this._id);
      return out();
    }
    set textContent(v) {
      var n = put(v == null ? "" : v);
      W.d_set_text_content(this._id, at, n);
    }
    get nodeValue() {
      return null;
    }
    set nodeValue(v) {}
    appendChild(n) {
      if (!W.d_insert(this._id, n._id, 0)) throw new TypeError("HierarchyRequestError");
      return n;
    }
    insertBefore(n, ref) {
      if (!W.d_insert(this._id, n._id, ref == null ? 0 : ref._id))
        throw new TypeError("NotFoundError");
      return n;
    }
    removeChild(n) {
      if (!W.d_remove(this._id, n._id)) throw new TypeError("NotFoundError");
      return n;
    }
    get isConnected() {
      return W.d_connected(this._id) !== 0;
    }
    cloneNode(deep) {
      return wrap(W.d_clone(this._id, deep ? 1 : 0));
    }
  }
  class Text extends Node {
    get nodeType() {
      return 3;
    }
    get nodeName() {
      return "#text";
    }
    get data() {
      W.d_get_data(this._id);
      return out();
    }
    set data(v) {
      var n = put(v);
      W.d_set_data(this._id, at, n);
    }
    get nodeValue() {
      return this.data;
    }
    set nodeValue(v) {
      this.data = v;
    }
  }
  class Comment extends Node {
    get nodeType() {
      return 8;
    }
    get nodeName() {
      return "#comment";
    }
    get data() {
      W.d_get_data(this._id);
      return out();
    }
    set data(v) {
      var n = put(v);
      W.d_set_data(this._id, at, n);
    }
    get nodeValue() {
      return this.data;
    }
    set nodeValue(v) {
      this.data = v;
    }
  }
  class DocumentType extends Node {
    get nodeType() {
      return 10;
    }
    get nodeName() {
      return this.name;
    }
    get name() {
      W.d_get_data(this._id);
      return out();
    }
  }
  class DocumentFragment extends Node {
    get nodeType() {
      return 11;
    }
    get nodeName() {
      return "#document-fragment";
    }
  }
  // Queries, for documents, fragments and elements.
  function queries(C) {
    Object.defineProperties(
      C.prototype,
      Object.getOwnPropertyDescriptors({
        querySelector(s) {
          var n = put(s),
            c = W.d_query_all(this._id, at, n);
          if (c < 0) throw bad();
          return wrap(W.d_found(0));
        },
        __all(s) {
          var n = put(s),
            c = W.d_query_all(this._id, at, n),
            ids = [],
            list = [];
          if (c < 0) throw bad();
          for (var i = 0; i < c; i++) ids.push(W.d_found(i));
          for (i = 0; i < c; i++) list.push(wrap(ids[i]));
          return list;
        },
      }),
    );
  }
  class Element extends Node {
    get nodeType() {
      return 1;
    }
    get nodeName() {
      return nodeNames[this._name];
    }
    get tagName() {
      return nodeNames[this._name];
    }
    get localName() {
      return localNames[this._name];
    }
    get __ns() {
      return 0;
    }
    matches(s) {
      var n = put(s),
        r = W.d_matches(this._id, at, n);
      if (r < 0) throw bad();
      return r === 1;
    }
    closest(s) {
      var n = put(s),
        r = W.d_closest(this._id, at, n);
      if (r < 0) throw bad();
      return wrap(r);
    }
    get innerHTML() {
      W.d_get_inner(this._id);
      return out();
    }
    set innerHTML(v) {
      var n = put(v === null ? "" : v);
      W.d_set_inner(this._id, at, n);
    }
    get outerHTML() {
      W.d_get_outer(this._id);
      return out();
    }
    __stylesheet(css) {
      var n = put(css);
      W.d_stylesheet(this._id, at, n);
    }
    get __template() {
      return wrap(W.d_template(this._id));
    }
    setAttribute(name, value) {
      var id = nameId(name),
        v = valueIds.get(value);
      if (v !== undefined) {
        W.d_set_attr(this._id, id, v);
        return;
      }
      value = "" + value;
      var n = put(value);
      // Short values repeat (classes, types, roles), so they get a number too.
      if (value.length <= 32 && valueIds.size < 4096) {
        v = W.d_value_number(at, n);
        valueIds.set(value, v);
        W.d_set_attr(this._id, id, v);
        return;
      }
      W.d_set_attr_text(this._id, id, at, n);
    }
    getAttribute(name) {
      var id = nameId(name),
        v = W.d_attr(this._id, id);
      if (v === 0) return null;
      var s = values[v];
      if (s === undefined) {
        W.d_attr_text(this._id, id);
        s = values[v] = out();
      }
      return s;
    }
    removeAttribute(name) {
      W.d_remove_attr(this._id, nameId(name));
    }
    hasAttribute(name) {
      return W.d_attr(this._id, nameId(name)) !== 0;
    }
    getAttributeNames() {
      W.d_attr_names(this._id);
      var s = out();
      return s ? s.split(" ") : [];
    }
  }
  class HTMLElement extends Element {}
  class SVGElement extends Element {
    get __ns() {
      return W.d_ns(this._id);
    }
    get nodeName() {
      return localNames[this._name];
    }
    get tagName() {
      return localNames[this._name];
    }
    setAttribute(name, value) {
      var id = exactId(name),
        n = put(value);
      W.d_set_attr_text(this._id, id, at, n);
    }
    getAttribute(name) {
      var id = exactId(name);
      if (W.d_attr(this._id, id) === 0) return null;
      W.d_attr_text(this._id, id);
      return out();
    }
    removeAttribute(name) {
      W.d_remove_attr(this._id, exactId(name));
    }
    hasAttribute(name) {
      return W.d_attr(this._id, exactId(name)) !== 0;
    }
  }
  queries(Element);
  queries(DocumentFragment);
  class Document extends Node {
    get nodeType() {
      return 9;
    }
    get nodeName() {
      return "#document";
    }
    get ownerDocument() {
      return null;
    }
    createElement(name) {
      var id = nameId(name);
      if (localNames[id] === undefined) localName(id);
      return make(W.d_create(id), 1, id);
    }
    createElementNS(ns, name) {
      var k =
        ns === "http://www.w3.org/2000/svg"
          ? 1
          : ns === "http://www.w3.org/1998/Math/MathML"
            ? 2
            : 0;
      if (k === 0) return this.createElement(name);
      var n = put(name);
      return wrap(W.d_create_ns(k, at, n));
    }
    createComment(s) {
      var n = put(s);
      return wrap(W.d_comment(at, n));
    }
    createDocumentFragment() {
      return wrap(W.d_fragment());
    }
    createTextNode(s) {
      var n = put(s),
        id = W.d_text(at, n);
      return (wrappers[id & 0xffffff] = new Text(id, -1));
    }
    getElementById(s) {
      var n = put(s);
      return wrap(W.d_by_id(at, n));
    }
    __setFocus(n) {
      W.d_set_focus(n ? n._id : 0);
    }
    get activeElement() {
      return wrap(W.d_focus()) || this.body;
    }
    get documentElement() {
      return this.querySelector("html");
    }
    get body() {
      return this.querySelector("body");
    }
    get head() {
      return this.querySelector("head");
    }
  }
  queries(Document);
  // Elements added since the last call that load something: scripts and links.
  g.__inserted = function () {
    var list = [],
      n = W.d_inserted();
    for (var i = 0; i < n; i++) list.push(wrap(W.d_inserted_at(i)));
    W.d_inserted_clear();
    return list;
  };
  var classes = {};
  Object.keys(__tags).forEach(function (tag) {
    var name = __tags[tag],
      C = classes[name];
    if (C) {
    } else if (tag === "input")
      C = class extends HTMLElement {
        get value() {
          W.d_get_value(this._id);
          return out();
        }
        set value(v) {
          if (this.type === "checkbox" || this.type === "radio") {
            this.setAttribute("value", v);
            return;
          }
          var n = put(v);
          W.d_set_value(this._id, at, n);
        }
        get checked() {
          return W.d_checked(this._id) !== 0;
        }
        set checked(v) {
          W.d_set_checked(this._id, v ? 1 : 0);
        }
        get selectionStart() {
          return this.type === "checkbox" ? null : W.d_selection_start(this._id);
        }
        get selectionEnd() {
          return this.type === "checkbox" ? null : W.d_selection_end(this._id);
        }
      };
    else C = class extends HTMLElement {};
    Object.defineProperty(C, "name", { value: name, configurable: true });
    classes[name] = C;
    def(name, C);
    var id = nameId(tag);
    localName(id);
    protos[id] = C;
  });
  def("Node", Node);
  def("Text", Text);
  def("Comment", Comment);
  def("Element", Element);
  def("HTMLElement", HTMLElement);
  def("Document", Document);
  def("SVGElement", SVGElement);
  def("DocumentFragment", DocumentFragment);
  def("DocumentType", DocumentType);
  g.__document = wrap(W.d_root());
})(globalThis);
