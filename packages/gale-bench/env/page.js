// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The rest of a browser page, on top of the DOM classes: attributes as properties, selectors,
// styles, storage, network. The same file runs in Wind and in V8.
// There is no layout: every box is empty, and observers of size and position never see one.
(function (g) {
  "use strict";
  var host = g.__host,
    hook = g.__hook,
    def = g.__def,
    task = g.__task,
    document = g.__document,
    noop = function () {};
  var Node = g.Node,
    Element = g.Element,
    HTMLElement = g.HTMLElement,
    Document = g.Document,
    EP = Element.prototype,
    NP = Node.prototype,
    HP = HTMLElement.prototype,
    DP = Document.prototype;
  function get(P, name, getter, setter) {
    Object.defineProperty(P, name, {
      configurable: true,
      enumerable: true,
      get: getter,
      set: setter,
    });
  }
  function method(P, name, fn) {
    Object.defineProperty(P, name, {
      configurable: true,
      enumerable: true,
      writable: true,
      value: fn,
    });
  }
  function each(list, fn) {
    list.split(" ").forEach(fn);
  }
  def("window", g);
  def("self", g);
  def("top", g);
  def("parent", g);
  def("frames", g);
  def("document", document);
  def("opener", null);
  def("closed", false);
  def("length", 0);
  def("name", "");
  def("event", undefined);
  def("frameElement", null);

  // ---- nodes ----
  class NodeList extends Array {
    item(i) {
      return i in this ? this[i] : null;
    }
    namedItem(n) {
      return (
        this.find(function (e) {
          return e.id === n || e.getAttribute("name") === n;
        }) || null
      );
    }
    static get [Symbol.species]() {
      return Array;
    }
  }
  function list(a) {
    return Object.setPrototypeOf(a, NodeList.prototype);
  }
  def("NodeList", NodeList);
  def("HTMLCollection", NodeList);
  Object.assign(Node, {
    ELEMENT_NODE: 1,
    ATTRIBUTE_NODE: 2,
    TEXT_NODE: 3,
    CDATA_SECTION_NODE: 4,
    COMMENT_NODE: 8,
    DOCUMENT_NODE: 9,
    DOCUMENT_TYPE_NODE: 10,
    DOCUMENT_FRAGMENT_NODE: 11,
  });
  each("ELEMENT_NODE TEXT_NODE COMMENT_NODE DOCUMENT_NODE DOCUMENT_FRAGMENT_NODE", function (k) {
    NP[k] = Node[k];
  });
  get(NP, "parentElement", function () {
    var p = this.parentNode;
    return p && p.nodeType === 1 ? p : null;
  });
  get(NP, "childNodes", function () {
    var a = [];
    for (var n = this.firstChild; n; n = n.nextSibling) a.push(n);
    return list(a);
  });
  get(NP, "baseURI", function () {
    return document.URL;
  });
  method(NP, "hasChildNodes", function () {
    return this.firstChild !== null;
  });
  method(NP, "contains", function (n) {
    for (; n; n = n.parentNode) if (n === this) return true;
    return false;
  });
  method(NP, "getRootNode", function () {
    var n = this,
      p;
    while ((p = n.parentNode)) n = p;
    return n;
  });
  method(NP, "replaceChild", function (n, old) {
    this.insertBefore(n, old);
    return this.removeChild(old);
  });
  method(NP, "isSameNode", function (n) {
    return n === this;
  });
  method(NP, "isEqualNode", function (n) {
    return (
      n === this ||
      (!!n &&
        n.nodeType === this.nodeType &&
        (this.nodeType === 1 ? this.outerHTML === n.outerHTML : this.textContent === n.textContent))
    );
  });
  method(NP, "normalize", function () {
    for (var n = this.firstChild; n;) {
      var next = n.nextSibling;
      if (n.nodeType === 3) {
        while (next && next.nodeType === 3) {
          n.data += next.data;
          var after = next.nextSibling;
          this.removeChild(next);
          next = after;
        }
        if (n.data === "") this.removeChild(n);
      } else n.normalize();
      n = next;
    }
  });
  method(NP, "compareDocumentPosition", function (o) {
    if (o === this) return 0;
    var a = [],
      b = [],
      n;
    for (n = this; n; n = n.parentNode) a.unshift(n);
    for (n = o; n; n = n.parentNode) b.unshift(n);
    if (a[0] !== b[0]) return 1 | 32 | 4;
    var i = 0;
    while (i < a.length && i < b.length && a[i] === b[i]) i++;
    if (i === a.length) return 16 | 4;
    if (i === b.length) return 8 | 2;
    for (n = a[i]; n; n = n.nextSibling) if (n === b[i]) return 4;
    return 2;
  });
  Object.assign(Node, {
    DOCUMENT_POSITION_DISCONNECTED: 1,
    DOCUMENT_POSITION_PRECEDING: 2,
    DOCUMENT_POSITION_FOLLOWING: 4,
    DOCUMENT_POSITION_CONTAINS: 8,
    DOCUMENT_POSITION_CONTAINED_BY: 16,
  });
  each(
    "DOCUMENT_POSITION_PRECEDING DOCUMENT_POSITION_FOLLOWING DOCUMENT_POSITION_CONTAINS DOCUMENT_POSITION_CONTAINED_BY",
    function (k) {
      NP[k] = Node[k];
    },
  );
  function nodes(args) {
    if (args.length === 1 && args[0] instanceof Node) return args[0];
    var f = document.createDocumentFragment();
    for (var i = 0; i < args.length; i++)
      f.appendChild(args[i] instanceof Node ? args[i] : document.createTextNode(String(args[i])));
    return f;
  }
  [EP, DP, g.DocumentFragment.prototype].forEach(function (P) {
    get(P, "children", function () {
      var a = [];
      for (var n = this.firstChild; n; n = n.nextSibling) if (n.nodeType === 1) a.push(n);
      return list(a);
    });
    get(P, "childElementCount", function () {
      return this.children.length;
    });
    get(P, "firstElementChild", function () {
      for (var n = this.firstChild; n; n = n.nextSibling) if (n.nodeType === 1) return n;
      return null;
    });
    get(P, "lastElementChild", function () {
      for (var n = this.lastChild; n; n = n.previousSibling) if (n.nodeType === 1) return n;
      return null;
    });
    method(P, "querySelectorAll", function (s) {
      return list(this.__all(String(s)));
    });
    method(P, "append", function () {
      this.appendChild(nodes(arguments));
    });
    method(P, "prepend", function () {
      this.insertBefore(nodes(arguments), this.firstChild);
    });
    method(P, "replaceChildren", function () {
      while (this.firstChild) this.removeChild(this.firstChild);
      if (arguments.length) this.appendChild(nodes(arguments));
    });
    method(P, "getElementById", function (id) {
      id = String(id);
      for (var e of this.__all("[id]")) if (e.id === id) return e;
      return null;
    });
  });
  delete EP.getElementById;
  delete DP.getElementById;
  method(
    DP,
    "getElementById",
    g.__byId ||
      function (id) {
        return document.__all('[id="' + String(id).replace(/["\\]/g, "\\$&") + '"]')[0] || null;
      },
  );
  [EP, DP].forEach(function (P) {
    method(P, "getElementsByTagName", function (t) {
      return list(this.__all(String(t)));
    });
    method(P, "getElementsByClassName", function (c) {
      return list(
        this.__all(
          String(c)
            .trim()
            .split(/\s+/)
            .map(function (n) {
              return "." + CSS.escape(n);
            })
            .join(""),
        ),
      );
    });
  });
  [EP, g.Text.prototype, g.Comment.prototype, g.DocumentType.prototype].forEach(function (P) {
    method(P, "remove", function () {
      var p = this.parentNode;
      if (p) p.removeChild(this);
    });
    method(P, "before", function () {
      var p = this.parentNode;
      if (p) p.insertBefore(nodes(arguments), this);
    });
    method(P, "after", function () {
      var p = this.parentNode;
      if (p) p.insertBefore(nodes(arguments), this.nextSibling);
    });
    method(P, "replaceWith", function () {
      var p = this.parentNode,
        next = this.nextSibling;
      if (p) {
        p.removeChild(this);
        if (arguments.length) p.insertBefore(nodes(arguments), next);
      }
    });
    get(P, "nextElementSibling", function () {
      for (var n = this.nextSibling; n; n = n.nextSibling) if (n.nodeType === 1) return n;
      return null;
    });
    get(P, "previousElementSibling", function () {
      for (var n = this.previousSibling; n; n = n.previousSibling) if (n.nodeType === 1) return n;
      return null;
    });
  });
  [g.Text.prototype, g.Comment.prototype].forEach(function (P) {
    get(P, "length", function () {
      return this.data.length;
    });
    method(P, "appendData", function (s) {
      this.data += s;
    });
    method(P, "splitText", function (i) {
      var t = document.createTextNode(this.data.slice(i));
      this.data = this.data.slice(0, i);
      this.parentNode.insertBefore(t, this.nextSibling);
      return t;
    });
    get(P, "wholeText", function () {
      return this.data;
    });
  });
  def("CharacterData", g.Text);

  // ---- elements ----
  var NS = [
    "http://www.w3.org/1999/xhtml",
    "http://www.w3.org/2000/svg",
    "http://www.w3.org/1998/Math/MathML",
  ];
  get(EP, "namespaceURI", function () {
    return NS[this.__ns] || NS[0];
  });
  get(EP, "prefix", function () {
    return null;
  });
  get(EP, "attributes", function () {
    var e = this,
      a = e.getAttributeNames().map(function (n) {
        return {
          name: n,
          localName: n,
          nodeName: n,
          namespaceURI: null,
          specified: true,
          ownerElement: e,
          get value() {
            return e.getAttribute(n);
          },
          set value(v) {
            e.setAttribute(n, v);
          },
          get nodeValue() {
            return e.getAttribute(n);
          },
        };
      });
    a.getNamedItem = function (n) {
      return (
        a.find(function (x) {
          return x.name === n;
        }) || null
      );
    };
    a.item = function (i) {
      return a[i] || null;
    };
    return a;
  });
  method(EP, "hasAttributes", function () {
    return this.getAttributeNames().length > 0;
  });
  method(EP, "getAttributeNode", function (n) {
    return this.attributes.getNamedItem(n);
  });
  method(EP, "toggleAttribute", function (n, on) {
    if (on === undefined) on = !this.hasAttribute(n);
    if (on) {
      if (!this.hasAttribute(n)) this.setAttribute(n, "");
    } else this.removeAttribute(n);
    return on;
  });
  method(EP, "setAttributeNS", function (ns, n, v) {
    this.setAttribute(n, v);
  });
  method(EP, "getAttributeNS", function (ns, n) {
    return this.getAttribute(n);
  });
  method(EP, "removeAttributeNS", function (ns, n) {
    this.removeAttribute(n);
  });
  method(EP, "hasAttributeNS", function (ns, n) {
    return this.hasAttribute(n);
  });
  method(EP, "insertAdjacentElement", function (where, n) {
    if (where === "beforebegin") this.before(n);
    else if (where === "afterbegin") this.prepend(n);
    else if (where === "beforeend") this.append(n);
    else this.after(n);
    return n;
  });
  method(EP, "insertAdjacentText", function (where, s) {
    this.insertAdjacentElement(where, document.createTextNode(s));
  });
  method(EP, "insertAdjacentHTML", function (where, s) {
    var t = document.createElement("template");
    t.innerHTML = s;
    this.insertAdjacentElement(where, t.content);
  });
  var outer = Object.getOwnPropertyDescriptor(EP, "outerHTML").get;
  get(EP, "outerHTML", outer, function (s) {
    var t = document.createElement("template");
    t.innerHTML = s;
    this.replaceWith(t.content);
  });
  get(g.HTMLTemplateElement.prototype, "content", function () {
    return this.__template;
  });
  class DOMTokenList {
    constructor(e, name) {
      this.__e = e;
      this.__n = name;
    }
    get value() {
      return this.__e.getAttribute(this.__n) || "";
    }
    set value(v) {
      this.__e.setAttribute(this.__n, v);
    }
    __list() {
      var v = this.value.trim();
      return v ? Array.from(new Set(v.split(/\s+/))) : [];
    }
    get length() {
      return this.__list().length;
    }
    item(i) {
      return this.__list()[i] || null;
    }
    contains(t) {
      return this.__list().indexOf(String(t)) >= 0;
    }
    add() {
      var l = this.__list(),
        n = l.length;
      for (var i = 0; i < arguments.length; i++)
        if (l.indexOf(String(arguments[i])) < 0) l.push(String(arguments[i]));
      if (l.length !== n) this.value = l.join(" ");
    }
    remove() {
      if (!this.__e.hasAttribute(this.__n)) return;
      var drop = Array.prototype.map.call(arguments, String),
        l = this.__list(),
        k = l.filter(function (t) {
          return drop.indexOf(t) < 0;
        });
      if (k.length !== l.length) this.value = k.join(" ");
    }
    toggle(t, on) {
      var has = this.contains(t);
      if (on === undefined) on = !has;
      if (on && !has) this.add(t);
      else if (!on && has) this.remove(t);
      return !!on;
    }
    replace(a, b) {
      if (!this.contains(a)) return false;
      this.value = this.__list()
        .map(function (t) {
          return t === a ? b : t;
        })
        .join(" ");
      return true;
    }
    supports() {
      return true;
    }
    forEach(f, self) {
      this.__list().forEach(function (t, i) {
        f.call(self, t, i, this);
      }, this);
    }
    toString() {
      return this.value;
    }
    [Symbol.iterator]() {
      return this.__list()[Symbol.iterator]();
    }
  }
  def("DOMTokenList", DOMTokenList);
  function hidden(e, key, make) {
    var v = e[key];
    if (v === undefined)
      Object.defineProperty(e, key, { value: (v = make(e)), configurable: true });
    return v;
  }
  get(
    EP,
    "classList",
    function () {
      return hidden(this, "__cl", function (e) {
        return new DOMTokenList(e, "class");
      });
    },
    function (v) {
      this.setAttribute("class", v);
    },
  );
  get(HP, "relList", function () {
    return hidden(this, "__rl", function (e) {
      return new DOMTokenList(e, "rel");
    });
  });
  function dash(s) {
    return s.replace(/[A-Z]/g, function (c) {
      return "-" + c.toLowerCase();
    });
  }
  get(HP, "dataset", function () {
    return hidden(this, "__ds", function (e) {
      return new Proxy(
        {},
        {
          get: function (_, k) {
            if (typeof k !== "string") return undefined;
            var v = e.getAttribute("data-" + dash(k));
            return v === null ? undefined : v;
          },
          set: function (_, k, v) {
            e.setAttribute("data-" + dash(k), v);
            return true;
          },
          has: function (_, k) {
            return typeof k === "string" && e.hasAttribute("data-" + dash(k));
          },
          deleteProperty: function (_, k) {
            e.removeAttribute("data-" + dash(k));
            return true;
          },
          ownKeys: function () {
            return e
              .getAttributeNames()
              .filter(function (n) {
                return n.indexOf("data-") === 0;
              })
              .map(function (n) {
                return n.slice(5).replace(/-([a-z])/g, function (_, c) {
                  return c.toUpperCase();
                });
              });
          },
          getOwnPropertyDescriptor: function (_, k) {
            var v = e.getAttribute("data-" + dash(k));
            return v === null
              ? undefined
              : { value: v, writable: true, enumerable: true, configurable: true };
          },
        },
      );
    });
  });
  // ---- inline styles: a map of declarations behind the `style` attribute ----
  var UNITLESS = /^--/;
  function cssName(k) {
    if (k === "cssFloat") return "float";
    if (UNITLESS.test(k) || k.indexOf("-") >= 0) return k;
    return dash(k).replace(/^(webkit|moz|ms|o)-/, "-$1-");
  }
  class CSSStyleDeclaration {
    constructor(e) {
      this.__e = e;
    }
    __map() {
      var m = new Map(),
        s = this.__e ? this.__e.getAttribute("style") : null;
      if (s) {
        var depth = 0,
          from = 0,
          q = "";
        for (var i = 0; i <= s.length; i++) {
          var c = s[i];
          if (q) {
            if (c === q) q = "";
            continue;
          }
          if (c === '"' || c === "'") q = c;
          else if (c === "(") depth++;
          else if (c === ")") depth--;
          else if ((c === ";" && depth === 0) || c === undefined) {
            var d = s.slice(from, i),
              at = d.indexOf(":");
            from = i + 1;
            if (at > 0) {
              var n = d.slice(0, at).trim();
              m.set(UNITLESS.test(n) ? n : n.toLowerCase(), d.slice(at + 1).trim());
            }
          }
        }
      }
      return m;
    }
    __save(m) {
      if (this.__e) {
        var s = [];
        m.forEach(function (v, k) {
          s.push(k + ": " + v + ";");
        });
        this.__e.setAttribute("style", s.join(" "));
      }
    }
    get cssText() {
      return (this.__e && this.__e.getAttribute("style")) || "";
    }
    set cssText(v) {
      this.__e.setAttribute("style", v);
    }
    getPropertyValue(n) {
      return (this.__map().get(cssName(n)) || "").replace(/\s*!important$/, "");
    }
    getPropertyPriority(n) {
      return /!important$/.test(this.__map().get(cssName(n)) || "") ? "important" : "";
    }
    setProperty(n, v, p) {
      var m = this.__map();
      n = cssName(n);
      if (v === "" || v == null) {
        if (!m.delete(n)) return;
      } else m.set(n, String(v) + (p ? " !important" : ""));
      this.__save(m);
    }
    removeProperty(n) {
      var old = this.getPropertyValue(n);
      this.setProperty(n, "");
      return old;
    }
    get length() {
      return this.__map().size;
    }
    item(i) {
      return Array.from(this.__map().keys())[i] || "";
    }
  }
  def("CSSStyleDeclaration", CSSStyleDeclaration);
  var styleHandler = {
    get: function (t, k) {
      return typeof k !== "string" || k in t ? t[k] : t.getPropertyValue(k);
    },
    set: function (t, k, v) {
      if (k === "cssText") t.cssText = v;
      else t.setProperty(k, v);
      return true;
    },
    has: function (t, k) {
      return typeof k === "string" && (k in t || /^[a-zA-Z-]+$/.test(k));
    },
  };
  function styleOf(e) {
    return hidden(e, "__st", function () {
      return new Proxy(new CSSStyleDeclaration(e), styleHandler);
    });
  }
  get(
    HP,
    "style",
    function () {
      return styleOf(this);
    },
    function (v) {
      this.setAttribute("style", v);
    },
  );
  get(
    g.SVGElement.prototype,
    "style",
    function () {
      return styleOf(this);
    },
    function (v) {
      this.setAttribute("style", v);
    },
  );

  // ---- attributes as properties ----
  function texts(P, names) {
    each(names, function (n) {
      var p = n.split(":"),
        attr = p[1] || p[0].toLowerCase();
      get(
        P,
        p[0],
        function () {
          return this.getAttribute(attr) || "";
        },
        function (v) {
          this.setAttribute(attr, v);
        },
      );
    });
  }
  function flags(P, names) {
    each(names, function (n) {
      var p = n.split(":"),
        attr = p[1] || p[0].toLowerCase();
      get(
        P,
        p[0],
        function () {
          return this.hasAttribute(attr);
        },
        function (v) {
          if (v) this.setAttribute(attr, "");
          else this.removeAttribute(attr);
        },
      );
    });
  }
  function links(P, names) {
    each(names, function (n) {
      get(
        P,
        n,
        function () {
          var v = this.getAttribute(n);
          if (v === null) return "";
          try {
            return new URL(v, document.baseURI).href;
          } catch {
            return v;
          }
        },
        function (v) {
          this.setAttribute(n, v);
        },
      );
    });
  }
  function counts(P, names, none) {
    each(names, function (n) {
      get(
        P,
        n,
        function () {
          var v = parseInt(this.getAttribute(n.toLowerCase()), 10);
          return isNaN(v) ? none : v;
        },
        function (v) {
          this.setAttribute(n.toLowerCase(), String(v));
        },
      );
    });
  }
  var H = function (n) {
    return g["HTML" + n + "Element"].prototype;
  };
  texts(EP, "id className:class slot role");
  texts(HP, "title lang dir accessKey nonce");
  flags(HP, "hidden inert autofocus");
  get(
    HP,
    "tabIndex",
    function () {
      var v = parseInt(this.getAttribute("tabindex"), 10);
      return isNaN(v) ? (/^(A|BUTTON|INPUT|SELECT|TEXTAREA)$/.test(this.tagName) ? 0 : -1) : v;
    },
    function (v) {
      this.setAttribute("tabindex", v);
    },
  );
  get(
    HP,
    "innerText",
    function () {
      return this.textContent;
    },
    function (v) {
      this.textContent = v;
    },
  );
  get(HP, "isContentEditable", function () {
    return !!this.closest('[contenteditable]:not([contenteditable="false"])');
  });
  texts(HP, "contentEditable");
  each("ariaLabel ariaHidden ariaExpanded ariaSelected ariaDisabled ariaLive", function (n) {
    var a = "aria-" + n.slice(4).toLowerCase();
    get(
      EP,
      n,
      function () {
        return this.getAttribute(a);
      },
      function (v) {
        if (v === null) this.removeAttribute(a);
        else this.setAttribute(a, v);
      },
    );
  });
  links(H("Anchor"), "href");
  texts(H("Anchor"), "target rel download hreflang type");
  each("protocol host hostname port pathname search hash origin", function (n) {
    get(H("Anchor"), n, function () {
      try {
        return new URL(this.href)[n];
      } catch {
        return "";
      }
    });
  });
  method(H("Anchor"), "toString", function () {
    return this.href;
  });
  links(H("Link"), "href");
  texts(H("Link"), "rel as media type crossOrigin integrity hreflang");
  flags(H("Link"), "disabled");
  links(H("Script"), "src");
  texts(H("Script"), "type charset crossOrigin integrity");
  flags(H("Script"), "async defer noModule");
  get(
    H("Script"),
    "text",
    function () {
      return this.textContent;
    },
    function (v) {
      this.textContent = v;
    },
  );
  get(H("Style"), "sheet", function () {
    return hidden(this, "__sheet", sheet);
  });
  get(H("Link"), "sheet", function () {
    return hidden(this, "__sheet", sheet);
  });
  texts(H("Style"), "media type");
  function sheet(e) {
    return {
      cssRules: [],
      rules: [],
      ownerNode: e,
      href: null,
      disabled: false,
      media: { mediaText: "" },
      insertRule: function (r, i) {
        this.cssRules.splice(i || 0, 0, { cssText: r });
        return i || 0;
      },
      deleteRule: function (i) {
        this.cssRules.splice(i, 1);
      },
    };
  }
  links(H("Image"), "src");
  texts(H("Image"), "alt srcset sizes loading decoding crossOrigin fetchPriority");
  counts(H("Image"), "width height", 0);
  get(H("Image"), "complete", function () {
    return !this.getAttribute("src");
  });
  get(H("Image"), "naturalWidth", function () {
    return 0;
  });
  get(H("Image"), "naturalHeight", function () {
    return 0;
  });
  get(H("Image"), "currentSrc", function () {
    return this.src;
  });
  method(H("Image"), "decode", function () {
    return Promise.resolve();
  });
  links(H("IFrame"), "src");
  texts(H("IFrame"), "name allow width height sandbox");
  get(H("IFrame"), "contentWindow", function () {
    return null;
  });
  get(H("IFrame"), "contentDocument", function () {
    return null;
  });
  texts(H("Meta"), "name content httpEquiv:http-equiv");
  texts(H("Label"), "htmlFor:for");
  get(H("Label"), "control", function () {
    return this.htmlFor
      ? document.getElementById(this.htmlFor)
      : this.querySelector("input,select,textarea,button");
  });
  flags(H("Details"), "open");
  flags(H("Dialog"), "open");
  method(H("Dialog"), "showModal", function () {
    this.open = true;
  });
  method(H("Dialog"), "show", function () {
    this.open = true;
  });
  method(H("Dialog"), "close", function () {
    this.open = false;
    this.dispatchEvent(new Event("close"));
  });
  links(H("Form"), "action");
  texts(H("Form"), "method name target");
  get(H("Form"), "elements", function () {
    return this.querySelectorAll("input,select,textarea,button");
  });
  method(H("Form"), "submit", noop);
  method(H("Form"), "reset", noop);
  method(H("Form"), "checkValidity", function () {
    return true;
  });
  method(H("Form"), "requestSubmit", function () {
    this.dispatchEvent(new g.SubmitEvent("submit", { bubbles: true, cancelable: true }));
  });
  ["Input", "Select", "TextArea", "Button"].forEach(function (n) {
    texts(H(n), "name");
    flags(H(n), "disabled required");
    get(H(n), "form", function () {
      return this.closest("form");
    });
    method(H(n), "checkValidity", function () {
      return true;
    });
    method(H(n), "setCustomValidity", noop);
    get(H(n), "labels", function () {
      return this.id
        ? document.querySelectorAll('label[for="' + CSS.escape(this.id) + '"]')
        : list([]);
    });
  });
  texts(H("Input"), "placeholder autocomplete min max step pattern accept");
  flags(H("Input"), "readOnly multiple defaultChecked:checked");
  texts(H("Input"), "defaultValue:value");
  texts(H("TextArea"), "placeholder");
  flags(H("TextArea"), "readOnly");
  flags(H("Select"), "multiple");
  get(
    H("Input"),
    "type",
    function () {
      return (this.getAttribute("type") || "text").toLowerCase();
    },
    function (v) {
      this.setAttribute("type", v);
    },
  );
  get(
    H("Button"),
    "type",
    function () {
      return (this.getAttribute("type") || "submit").toLowerCase();
    },
    function (v) {
      this.setAttribute("type", v);
    },
  );
  texts(H("Button"), "value");
  method(H("Input"), "setSelectionRange", noop);
  method(H("Input"), "select", noop);
  method(H("TextArea"), "setSelectionRange", noop);
  method(H("TextArea"), "select", noop);
  get(
    H("TextArea"),
    "value",
    function () {
      return this.__v === undefined ? this.textContent : this.__v;
    },
    function (v) {
      Object.defineProperty(this, "__v", { value: String(v), configurable: true, writable: true });
    },
  );
  get(
    H("TextArea"),
    "defaultValue",
    function () {
      return this.textContent;
    },
    function (v) {
      this.textContent = v;
    },
  );
  get(
    H("Option"),
    "value",
    function () {
      var v = this.getAttribute("value");
      return v === null ? this.textContent : v;
    },
    function (v) {
      this.setAttribute("value", v);
    },
  );
  flags(H("Option"), "disabled defaultSelected:selected");
  get(
    H("Option"),
    "selected",
    function () {
      var s = this.closest("select");
      return s ? s.selectedOptions.indexOf(this) >= 0 : this.hasAttribute("selected");
    },
    function (v) {
      var s = this.closest("select");
      if (s && v) s.value = this.value;
    },
  );
  get(H("Option"), "text", function () {
    return this.textContent;
  });
  get(H("Select"), "options", function () {
    return this.querySelectorAll("option");
  });
  get(
    H("Select"),
    "selectedIndex",
    function () {
      var o = this.options,
        i;
      if (this.__i !== undefined) return this.__i;
      i = o.findIndex(function (x) {
        return x.hasAttribute("selected");
      });
      return i < 0 && o.length ? 0 : i;
    },
    function (i) {
      Object.defineProperty(this, "__i", { value: i, configurable: true, writable: true });
    },
  );
  get(H("Select"), "selectedOptions", function () {
    var o = this.options[this.selectedIndex];
    return list(o ? [o] : []);
  });
  get(
    H("Select"),
    "value",
    function () {
      var o = this.options[this.selectedIndex];
      return o ? o.value : "";
    },
    function (v) {
      this.selectedIndex = this.options.findIndex(function (o) {
        return o.value === String(v);
      });
    },
  );
  get(H("Select"), "type", function () {
    return this.multiple ? "select-multiple" : "select-one";
  });
  each("Audio Video", function (n) {
    links(H(n), "src");
    flags(H(n), "autoplay loop controls");
    Object.assign(H(n), {
      paused: true,
      muted: false,
      currentTime: 0,
      duration: NaN,
      volume: 1,
      readyState: 0,
      play: function () {
        return Promise.resolve();
      },
      pause: noop,
      load: noop,
      canPlayType: function () {
        return "";
      },
    });
  });
  def("HTMLMediaElement", g.HTMLVideoElement);
  method(H("Canvas"), "getContext", function () {
    return null;
  });
  counts(H("Canvas"), "width height", 300);
  each(
    "Unknown Font Marquee FrameSet Frame TableCaption TableCol Param Track Output Meter DataList Menu",
    function (n) {
      if (!g["HTML" + n + "Element"]) def("HTML" + n + "Element", class extends HTMLElement {});
    },
  );
  each(
    "SVGSVGElement SVGGraphicsElement SVGPathElement SVGGElement SVGCircleElement SVGRectElement",
    function (n) {
      def(n, g.SVGElement);
    },
  );
  def("Attr", class Attr {});
  def("ShadowRoot", class ShadowRoot extends g.DocumentFragment {});
  def(
    "CSSStyleSheet",
    class CSSStyleSheet {
      constructor() {
        return sheet(null);
      }
    },
  );
  def("HTMLDocument", Document);
  def("Window", class Window {});
  def("DataTransfer", class DataTransfer {});
  def("Image", function (w, h) {
    var i = document.createElement("img");
    if (w) i.width = w;
    if (h) i.height = h;
    return i;
  });
  def("Option", function (t, v) {
    var o = document.createElement("option");
    if (t) o.textContent = t;
    if (v !== undefined) o.value = v;
    return o;
  });
  def("Audio", function () {
    return document.createElement("audio");
  });

  // ---- geometry: nothing is laid out ----
  class DOMRect {
    constructor(x, y, w, h) {
      this.x = x || 0;
      this.y = y || 0;
      this.width = w || 0;
      this.height = h || 0;
    }
    get left() {
      return this.x;
    }
    get top() {
      return this.y;
    }
    get right() {
      return this.x + this.width;
    }
    get bottom() {
      return this.y + this.height;
    }
    toJSON() {
      return {
        x: this.x,
        y: this.y,
        width: this.width,
        height: this.height,
        top: this.top,
        left: this.left,
        right: this.right,
        bottom: this.bottom,
      };
    }
  }
  def("DOMRect", DOMRect);
  def("DOMRectReadOnly", DOMRect);
  method(EP, "getBoundingClientRect", function () {
    return new DOMRect();
  });
  method(EP, "getClientRects", function () {
    return [];
  });
  each("clientWidth clientHeight clientTop clientLeft scrollWidth scrollHeight", function (n) {
    get(EP, n, function () {
      return 0;
    });
  });
  each("offsetWidth offsetHeight offsetTop offsetLeft", function (n) {
    get(HP, n, function () {
      return 0;
    });
  });
  get(HP, "offsetParent", function () {
    return null;
  });
  each("scrollTop scrollLeft", function (n) {
    get(
      EP,
      n,
      function () {
        return 0;
      },
      noop,
    );
  });
  each(
    "scroll scrollTo scrollBy scrollIntoView scrollIntoViewIfNeeded setPointerCapture releasePointerCapture requestFullscreen",
    function (n) {
      method(EP, n, noop);
    },
  );
  method(EP, "hasPointerCapture", function () {
    return false;
  });
  method(EP, "animate", function () {
    return {
      finished: Promise.resolve(),
      cancel: noop,
      play: noop,
      pause: noop,
      finish: noop,
      addEventListener: noop,
    };
  });
  method(EP, "getAnimations", function () {
    return [];
  });
  method(EP, "checkVisibility", function () {
    return true;
  });
  get(document.documentElement, "clientWidth", function () {
    return view().w;
  });
  get(document.documentElement, "clientHeight", function () {
    return view().h;
  });
  function view() {
    var v = host("viewport", "").split(" ");
    return { w: +v[0], h: +v[1] };
  }
  get(g, "innerWidth", function () {
    return view().w;
  });
  get(g, "innerHeight", function () {
    return view().h;
  });
  get(g, "outerWidth", function () {
    return view().w;
  });
  get(g, "outerHeight", function () {
    return view().h;
  });
  get(g, "devicePixelRatio", function () {
    host("viewport", "");
    return 1;
  });
  def("screen", {});
  each("width availWidth", function (n) {
    get(g.screen, n, function () {
      return view().w;
    });
  });
  each("height availHeight", function (n) {
    get(g.screen, n, function () {
      return view().h;
    });
  });
  g.screen.colorDepth = 24;
  g.screen.orientation = { type: "landscape-primary", angle: 0, addEventListener: noop };
  each(
    "scrollX scrollY pageXOffset pageYOffset screenX screenY screenLeft screenTop",
    function (n) {
      def(n, 0);
    },
  );
  each("scroll scrollTo scrollBy focus blur print stop close alert moveTo resizeTo", function (n) {
    def(n, noop);
  });
  def("confirm", function () {
    return false;
  });
  def("prompt", function () {
    return null;
  });
  def("open", function () {
    return null;
  });
  class MediaQueryList extends g.EventTarget {
    constructor(q) {
      super();
      this.media = q;
      this.onchange = null;
    }
    get matches() {
      var v = view();
      return this.media.split(",").some(function (q) {
        return /^\s*(not\s+)/.test(q) ? !all(q) : all(q);
      });
      function all(q) {
        var ok = !/\bprint\b/.test(q);
        q.replace(/\(([^)]*)\)/g, function (_, c) {
          var p = c.split(":"),
            n = p[0].trim(),
            x = (p[1] || "").trim(),
            px = parseFloat(x) * (/r?em$/.test(x) ? 16 : 1);
          ok =
            ok &&
            (n === "min-width"
              ? v.w >= px
              : n === "max-width"
                ? v.w <= px
                : n === "min-height"
                  ? v.h >= px
                  : n === "max-height"
                    ? v.h <= px
                    : n === "orientation"
                      ? x === (v.w >= v.h ? "landscape" : "portrait")
                      : n === "prefers-color-scheme"
                        ? x === "light"
                        : n === "prefers-reduced-motion"
                          ? x === "no-preference"
                          : n === "hover" || n === "any-hover"
                            ? x === "hover"
                            : n === "pointer" || n === "any-pointer"
                              ? x === "fine"
                              : n === "forced-colors"
                                ? x === "none"
                                : false);
        });
        return ok;
      }
    }
    addListener(f) {
      this.addEventListener("change", f);
    }
    removeListener(f) {
      this.removeEventListener("change", f);
    }
  }
  def("MediaQueryList", MediaQueryList);
  def("matchMedia", function (q) {
    return new MediaQueryList(String(q));
  });
  // Only inline declarations are known.
  def("getComputedStyle", function (e) {
    return new Proxy(new CSSStyleDeclaration(e), {
      get: function (t, k) {
        if (k === "getPropertyValue")
          return function (n) {
            return t.getPropertyValue(n);
          };
        return typeof k !== "string" || k in t
          ? t[k]
          : t.getPropertyValue(k) ||
              (k === "display"
                ? "block"
                : k === "position"
                  ? "static"
                  : k === "visibility"
                    ? "visible"
                    : "");
      },
      set: function () {
        return true;
      },
    });
  });
  def("CSS", {
    supports: function () {
      return true;
    },
    escape: function (s) {
      return String(s)
        .replace(/^(\d)/, "\\3$1 ")
        .replace(/[^\w\-\u0080-\uffff\\ ]/g, "\\$&")
        .replace(/^(\\3\d) /, "$1 ");
    },
  });
  // An intersection observer reports each target once, as not visible.
  def(
    "IntersectionObserverEntry",
    class IntersectionObserverEntry {
      get isIntersecting() {
        return false;
      }
      get intersectionRatio() {
        return 0;
      }
    },
  );
  def(
    "IntersectionObserver",
    class IntersectionObserver {
      constructor(fn, opt) {
        this.__f = fn;
        this.__n = [];
        this.root = (opt && opt.root) || null;
        this.rootMargin = (opt && opt.rootMargin) || "0px";
        this.thresholds = [].concat((opt && opt.threshold) || 0);
      }
      observe(e) {
        if (this.__n.indexOf(e) >= 0) return;
        this.__n.push(e);
        var o = this;
        (
          o.__q ||
          ((o.__q = []),
          task(function () {
            var q = o.__q;
            o.__q = null;
            q = q.filter(function (t) {
              return o.__n.indexOf(t) >= 0;
            });
            if (q.length)
              o.__f.call(
                o,
                q.map(function (t) {
                  return {
                    target: t,
                    isIntersecting: false,
                    intersectionRatio: 0,
                    boundingClientRect: new DOMRect(),
                    intersectionRect: new DOMRect(),
                    rootBounds: null,
                    time: g.__tick(),
                  };
                }),
                o,
              );
          }),
          o.__q)
        ).push(e);
      }
      unobserve(e) {
        this.__n = this.__n.filter(function (t) {
          return t !== e;
        });
      }
      disconnect() {
        this.__n = [];
      }
      takeRecords() {
        return [];
      }
    },
  );
  each("ResizeObserver MutationObserver PerformanceObserver ReportingObserver", function (n) {
    def(
      n,
      class {
        constructor(fn) {
          this.__f = fn;
        }
        observe() {}
        unobserve() {}
        disconnect() {}
        takeRecords() {
          return [];
        }
      },
    );
  });
  g.PerformanceObserver.supportedEntryTypes = [];

  // ---- focus and clicks ----
  var focused = null;
  method(HP, "focus", function () {
    if (document.activeElement === this) return;
    if (focused) focused.blur();
    focused = this;
    document.__setFocus(this);
    this.dispatchEvent(new FocusEvent("focus"));
    this.dispatchEvent(new FocusEvent("focusin", { bubbles: true }));
  });
  method(HP, "blur", function () {
    if (focused !== this) return;
    focused = null;
    document.__setFocus(null);
    this.dispatchEvent(new FocusEvent("blur"));
    this.dispatchEvent(new FocusEvent("focusout", { bubbles: true }));
  });
  var flip = Object.getOwnPropertyDescriptor(H("Input"), "checked").set;
  method(HP, "click", function () {
    if (this.disabled) return;
    var box = this.tagName === "INPUT" && /^(checkbox|radio)$/.test(this.type),
      before = box && this.checked;
    if (box) flip.call(this, this.type === "radio" || !before);
    var go = this.dispatchEvent(
      new g.PointerEvent("click", {
        bubbles: true,
        cancelable: true,
        composed: true,
        detail: 1,
        view: g,
      }),
    );
    if (box) {
      if (!go) flip.call(this, before);
      else {
        this.dispatchEvent(new Event("input", { bubbles: true }));
        this.dispatchEvent(new Event("change", { bubbles: true }));
      }
      return;
    }
    if (!go) return;
    var s = this.closest("summary"),
      d = s && s.parentNode;
    if (d && d.tagName === "DETAILS") {
      d.open = !d.open;
      task(function () {
        d.dispatchEvent(new Event("toggle"));
      });
    }
    if (this.tagName === "LABEL" && this.control) this.control.click();
    if (this.tagName === "BUTTON" && this.type === "submit" && this.form) this.form.requestSubmit();
  });
  each(
    "click dblclick mousedown mouseup mousemove mouseover mouseout mouseenter mouseleave keydown keyup keypress input change focus blur submit reset scroll wheel touchstart touchend touchmove touchcancel pointerdown pointerup pointermove pointercancel pointerover pointerout pointerenter pointerleave drag dragstart dragend drop load error toggle animationstart animationend transitionend copy cut paste contextmenu select invalid cancel close",
    function (n) {
      HP["on" + n] = null;
      DP["on" + n] = null;
      if (!("on" + n in g)) def("on" + n, null);
    },
  );

  // ---- document ----
  get(DP, "documentElement", function () {
    for (var n = this.firstChild; n; n = n.nextSibling) if (n.nodeType === 1) return n;
    return null;
  });
  get(DP, "head", function () {
    var r = this.documentElement;
    for (var n = r && r.firstChild; n; n = n.nextSibling) if (n.nodeName === "HEAD") return n;
    return null;
  });
  get(DP, "body", function () {
    var r = this.documentElement;
    for (var n = r && r.firstChild; n; n = n.nextSibling) if (n.nodeName === "BODY") return n;
    return null;
  });
  get(DP, "doctype", function () {
    for (var n = this.firstChild; n; n = n.nextSibling) if (n.nodeType === 10) return n;
    return null;
  });
  get(
    DP,
    "title",
    function () {
      var t = this.querySelector("head > title, title");
      return t ? t.textContent.trim().replace(/\s+/g, " ") : "";
    },
    function (v) {
      var t = this.querySelector("title");
      if (!t) this.head.appendChild((t = this.createElement("title")));
      t.textContent = v;
    },
  );
  get(
    DP,
    "cookie",
    function () {
      return host("cookie", "");
    },
    function (v) {
      host("cookie=", String(v));
    },
  );
  get(DP, "referrer", function () {
    return host("referrer", "");
  });
  get(DP, "URL", function () {
    return host("url", "href");
  });
  get(DP, "documentURI", function () {
    return host("url", "href");
  });
  get(DP, "domain", function () {
    return host("url", "hostname");
  });
  get(NP, "baseURI", function () {
    var b = document.querySelector("base[href]");
    return b
      ? new URL(b.getAttribute("href"), host("url", "origin") + host("url", "pathname")).href
      : host("url", "origin") + host("url", "pathname");
  });
  Object.assign(DP, {
    characterSet: "UTF-8",
    charset: "UTF-8",
    contentType: "text/html",
    compatMode: "CSS1Compat",
    dir: "",
    designMode: "off",
    hidden: false,
    visibilityState: "visible",
    fullscreenElement: null,
    fullscreenEnabled: false,
    pointerLockElement: null,
    onreadystatechange: null,
    onselectionchange: null,
    onvisibilitychange: null,
    adoptedStyleSheets: [],
  });
  document.readyState = "loading";
  document.currentScript = null;
  document.defaultView = g;
  each(
    "scripts:script images:img links:a[href] forms:form embeds:embed anchors:a[name]",
    function (p) {
      var i = p.indexOf(":");
      get(DP, p.slice(0, i), function () {
        return this.querySelectorAll(p.slice(i + 1));
      });
    },
  );
  get(DP, "styleSheets", function () {
    return this.querySelectorAll('style,link[rel~="stylesheet"]').map(function (e) {
      return e.sheet;
    });
  });
  get(DP, "scrollingElement", function () {
    return this.documentElement;
  });
  get(DP, "activeElement", function () {
    return focused && focused.isConnected ? focused : this.body;
  });
  method(DP, "hasFocus", function () {
    return true;
  });
  method(DP, "createEvent", function (k) {
    return new (g[k.replace(/s$/, "")] || g[k] || Event)("");
  });
  method(DP, "importNode", function (n, deep) {
    return n.cloneNode(deep);
  });
  method(DP, "adoptNode", function (n) {
    if (n.parentNode) n.parentNode.removeChild(n);
    return n;
  });
  method(DP, "getElementsByName", function (n) {
    return this.querySelectorAll('[name="' + CSS.escape(n) + '"]');
  });
  method(DP, "elementFromPoint", function () {
    return null;
  });
  method(DP, "elementsFromPoint", function () {
    return [];
  });
  method(DP, "execCommand", function () {
    return false;
  });
  method(DP, "queryCommandSupported", function () {
    return false;
  });
  method(DP, "write", noop);
  method(DP, "writeln", noop);
  method(DP, "getAnimations", function () {
    return [];
  });
  method(DP, "exitFullscreen", noop);
  method(DP, "createAttribute", function (n) {
    return { name: n, value: "" };
  });
  method(DP, "open", noop);
  method(DP, "close", noop);
  class Range {
    constructor() {
      this.startContainer = this.endContainer = this.commonAncestorContainer = document;
      this.startOffset = this.endOffset = 0;
      this.collapsed = true;
    }
    setStart(n, o) {
      this.startContainer = n;
      this.startOffset = o;
    }
    setEnd(n, o) {
      this.endContainer = n;
      this.endOffset = o;
    }
    setStartBefore() {}
    setStartAfter() {}
    setEndBefore() {}
    setEndAfter() {}
    collapse() {}
    selectNode(n) {
      this.startContainer = this.endContainer = n;
    }
    selectNodeContents(n) {
      this.startContainer = this.endContainer = this.commonAncestorContainer = n;
    }
    cloneRange() {
      return new Range();
    }
    detach() {}
    getBoundingClientRect() {
      return new DOMRect();
    }
    getClientRects() {
      return [];
    }
    createContextualFragment(s) {
      var t = document.createElement("template");
      t.innerHTML = s;
      return t.content;
    }
    toString() {
      return "";
    }
  }
  def("Range", Range);
  method(DP, "createRange", function () {
    return new Range();
  });
  var selection = {
    anchorNode: null,
    focusNode: null,
    anchorOffset: 0,
    focusOffset: 0,
    isCollapsed: true,
    rangeCount: 0,
    type: "None",
    getRangeAt: function () {
      return new Range();
    },
    removeAllRanges: noop,
    addRange: noop,
    collapse: noop,
    extend: noop,
    empty: noop,
    setBaseAndExtent: noop,
    containsNode: function () {
      return false;
    },
    toString: function () {
      return "";
    },
  };
  def("getSelection", function () {
    return selection;
  });
  method(DP, "getSelection", function () {
    return selection;
  });
  def("Selection", class Selection {});
  var NodeFilter = {
    SHOW_ALL: -1,
    SHOW_ELEMENT: 1,
    SHOW_TEXT: 4,
    SHOW_COMMENT: 128,
    FILTER_ACCEPT: 1,
    FILTER_REJECT: 2,
    FILTER_SKIP: 3,
  };
  def("NodeFilter", NodeFilter);
  class TreeWalker {
    constructor(root, what, filter) {
      this.root = this.currentNode = root;
      this.whatToShow = what === undefined ? -1 : what;
      this.filter = filter || null;
    }
    __ok(n) {
      if (!((this.whatToShow >>> (n.nodeType - 1)) & 1)) return 3;
      return this.filter
        ? typeof this.filter === "function"
          ? this.filter(n)
          : this.filter.acceptNode(n)
        : 1;
    }
    nextNode() {
      var n = this.currentNode,
        r = 1;
      for (;;) {
        var c = r !== 2 && n.firstChild;
        if (!c) {
          while (n && n !== this.root && !n.nextSibling) n = n.parentNode;
          if (!n || n === this.root) return null;
          c = n.nextSibling;
        }
        n = c;
        r = this.__ok(n);
        if (r === 1) return (this.currentNode = n);
      }
    }
    parentNode() {
      var n = this.currentNode;
      while (n && n !== this.root) {
        n = n.parentNode;
        if (n && this.__ok(n) === 1) return (this.currentNode = n);
      }
      return null;
    }
    firstChild() {
      for (var n = this.currentNode.firstChild; n; n = n.nextSibling)
        if (this.__ok(n) === 1) return (this.currentNode = n);
      return null;
    }
    nextSibling() {
      for (var n = this.currentNode.nextSibling; n; n = n.nextSibling)
        if (this.__ok(n) === 1) return (this.currentNode = n);
      return null;
    }
  }
  def("TreeWalker", TreeWalker);
  method(DP, "createTreeWalker", function (r, w, f) {
    return new TreeWalker(r, w, f);
  });
  method(DP, "createNodeIterator", function (r, w, f) {
    return new TreeWalker(r, w, f);
  });
  document.implementation = {
    hasFeature: function () {
      return true;
    },
    createHTMLDocument: function () {
      var root = document.createDocumentFragment(),
        html = document.createElement("html"),
        head = document.createElement("head"),
        body = document.createElement("body");
      html.append(head, body);
      root.appendChild(html);
      root.documentElement = html;
      root.head = head;
      root.body = body;
      each(
        "createElement createElementNS createTextNode createComment createDocumentFragment createRange importNode",
        function (k) {
          root[k] = document[k].bind(document);
        },
      );
      return root;
    },
  };
  document.fonts = Object.assign(new EventTarget(), {
    ready: Promise.resolve(),
    status: "loaded",
    check: function () {
      return true;
    },
    load: function () {
      return Promise.resolve([]);
    },
    forEach: noop,
    add: noop,
  });
  document.timeline = { currentTime: 0 };
  def(
    "DOMParser",
    class DOMParser {
      parseFromString(s) {
        var d = document.implementation.createHTMLDocument("");
        d.body.innerHTML = s;
        return d;
      }
    },
  );
  def(
    "XMLSerializer",
    class XMLSerializer {
      serializeToString(n) {
        return n.outerHTML;
      }
    },
  );

  // ---- what belongs to this visit: the embedder answers ----
  var location = {};
  each("href protocol host hostname port pathname search hash origin", function (n) {
    get(
      location,
      n,
      function () {
        return host("url", n);
      },
      n === "origin"
        ? undefined
        : function (v) {
            if (n === "hash") {
              host("url=", new URL("#" + String(v).replace(/^#/, ""), location.href).href);
              g.dispatchEvent(new g.HashChangeEvent("hashchange"));
            } else host("navigate", n === "href" ? new URL(v, location.href).href : String(v));
          },
    );
  });
  location.assign = location.replace = function (v) {
    host("navigate", new URL(v, location.href).href);
  };
  location.reload = function () {
    host("navigate", location.href);
  };
  location.toString = function () {
    return location.href;
  };
  location.ancestorOrigins = [];
  Object.defineProperty(g, "location", {
    configurable: true,
    enumerable: true,
    get: function () {
      return location;
    },
    set: function (v) {
      location.href = v;
    },
  });
  Object.defineProperty(DP, "location", {
    configurable: true,
    get: function () {
      return location;
    },
    set: function (v) {
      location.href = v;
    },
  });
  def("Location", class Location {});
  get(g, "origin", function () {
    return location.origin;
  });
  var state = null;
  def("history", {
    length: 1,
    scrollRestoration: "auto",
    get state() {
      return state;
    },
    replaceState: function (s, _, u) {
      state = s;
      if (u != null) host("url=", new URL(u, location.href).href);
    },
    pushState: function (s, _, u) {
      this.length++;
      state = s;
      if (u != null) host("url=", new URL(u, location.href).href);
    },
    go: noop,
    back: noop,
    forward: noop,
  });
  def("History", class History {});
  function storage(kind) {
    var api = {
      getItem: function (k) {
        return host(kind + ".get", String(k));
      },
      setItem: function (k, v) {
        host(kind + ".set", String(k) + "\n" + v);
      },
      removeItem: function (k) {
        host(kind + ".remove", String(k));
      },
      clear: function () {
        host(kind + ".clear", "");
      },
      key: function (i) {
        var k = JSON.parse(host(kind + ".keys", ""))[i];
        return k === undefined ? null : k;
      },
    };
    return new Proxy(api, {
      get: function (t, k) {
        if (k === "length") return JSON.parse(host(kind + ".keys", "")).length;
        if (typeof k !== "string" || k in t) return t[k];
        var v = t.getItem(k);
        return v === null ? undefined : v;
      },
      set: function (t, k, v) {
        t.setItem(k, v);
        return true;
      },
      deleteProperty: function (t, k) {
        t.removeItem(k);
        return true;
      },
      has: function (t, k) {
        return k in t || t.getItem(k) !== null;
      },
      ownKeys: function () {
        return JSON.parse(host(kind + ".keys", ""));
      },
      getOwnPropertyDescriptor: function (t, k) {
        var v = t.getItem(k);
        return v === null
          ? undefined
          : { value: v, writable: true, enumerable: true, configurable: true };
      },
    });
  }
  def("localStorage", storage("local"));
  def("sessionStorage", storage("session"));
  def("Storage", class Storage {});
  var nav = {
    appName: "Netscape",
    appCodeName: "Mozilla",
    product: "Gecko",
    productSub: "20030107",
    vendor: "Google Inc.",
    vendorSub: "",
    cookieEnabled: true,
    onLine: true,
    webdriver: false,
    pdfViewerEnabled: false,
    maxTouchPoints: 0,
    doNotTrack: null,
    plugins: [],
    mimeTypes: [],
    sendBeacon: function (u, d) {
      host(
        "fetch",
        JSON.stringify({
          id: 0,
          url: new URL(u, document.baseURI).href,
          method: "POST",
          headers: [],
          body: String(d || ""),
        }),
      );
      return true;
    },
    javaEnabled: function () {
      return false;
    },
    clipboard: {
      writeText: function () {
        return Promise.resolve();
      },
    },
    permissions: {
      query: function () {
        return Promise.resolve({ state: "prompt", addEventListener: noop });
      },
    },
    serviceWorker: undefined,
  };
  delete nav.serviceWorker;
  each(
    "userAgent appVersion platform language languages hardwareConcurrency deviceMemory",
    function (n) {
      get(nav, n, function () {
        var u = host("ua", "");
        return n === "userAgent"
          ? u
          : n === "appVersion"
            ? u.slice(8)
            : n === "platform"
              ? "MacIntel"
              : n === "language"
                ? "en-US"
                : n === "languages"
                  ? ["en-US"]
                  : 8;
      });
    },
  );
  def("navigator", nav);
  def("Navigator", class Navigator {});
  var marks = [],
    perf = {
      now: g.__perf,
      get timeOrigin() {
        return Date.now() - g.__perf();
      },
      mark: function (n, o) {
        var m = {
          name: n,
          entryType: "mark",
          startTime: o && o.startTime !== undefined ? o.startTime : g.__perf(),
          duration: 0,
          detail: (o && o.detail) || null,
        };
        marks.push(m);
        return m;
      },
      measure: function (n, a, b) {
        var find = function (x, or) {
            if (typeof x === "number") return x;
            for (var i = marks.length; i--;) if (marks[i].name === x) return marks[i].startTime;
            return or;
          },
          o = a && typeof a === "object" ? a : { start: a, end: b },
          s = find(o.start, 0),
          m = {
            name: n,
            entryType: "measure",
            startTime: s,
            duration: find(o.end, 0) ? find(o.end, 0) - s : g.__perf() - s,
            detail: o.detail || null,
          };
        marks.push(m);
        return m;
      },
      clearMarks: function (n) {
        marks = marks.filter(function (m) {
          return m.entryType !== "mark" || (n !== undefined && m.name !== n);
        });
      },
      clearMeasures: function (n) {
        marks = marks.filter(function (m) {
          return m.entryType !== "measure" || (n !== undefined && m.name !== n);
        });
      },
      getEntriesByName: function (n, t) {
        return marks.filter(function (m) {
          return m.name === n && (!t || m.entryType === t);
        });
      },
      getEntriesByType: function (t) {
        return marks.filter(function (m) {
          return m.entryType === t;
        });
      },
      getEntries: function () {
        return marks.slice();
      },
      timing: { navigationStart: 0 },
      navigation: { type: 0 },
      setResourceTimingBufferSize: noop,
      clearResourceTimings: noop,
      addEventListener: noop,
      removeEventListener: noop,
    };
  def("performance", perf);
  def("Performance", class Performance {});
  if (!g.crypto || !g.crypto.getRandomValues) {
    var bytes = function (n) {
      return host("random", String(n)).split(" ").map(Number);
    };
    def("crypto", {
      getRandomValues: function (a) {
        var u = new Uint8Array(a.buffer, a.byteOffset, a.byteLength);
        u.set(bytes(u.length));
        return a;
      },
      randomUUID: function () {
        var b = bytes(16);
        b[6] = (b[6] & 15) | 64;
        b[8] = (b[8] & 63) | 128;
        var h = b
          .map(function (x) {
            return (x + 256).toString(16).slice(1);
          })
          .join("");
        return (
          h.slice(0, 8) +
          "-" +
          h.slice(8, 12) +
          "-" +
          h.slice(12, 16) +
          "-" +
          h.slice(16, 20) +
          "-" +
          h.slice(20)
        );
      },
      subtle: undefined,
    });
  }

  // ---- network ----
  class Headers {
    constructor(init) {
      this.__m = new Map();
      if (!init) return;
      if (init instanceof Headers)
        init.forEach(function (v, k) {
          this.set(k, v);
        }, this);
      else if (Array.isArray(init))
        init.forEach(function (p) {
          this.append(p[0], p[1]);
        }, this);
      else
        Object.keys(init).forEach(function (k) {
          this.set(k, init[k]);
        }, this);
    }
    get(n) {
      var v = this.__m.get(String(n).toLowerCase());
      return v === undefined ? null : v;
    }
    set(n, v) {
      this.__m.set(String(n).toLowerCase(), String(v));
    }
    append(n, v) {
      var o = this.get(n);
      this.set(n, o === null ? v : o + ", " + v);
    }
    has(n) {
      return this.__m.has(String(n).toLowerCase());
    }
    delete(n) {
      this.__m.delete(String(n).toLowerCase());
    }
    forEach(f, self) {
      this.__m.forEach(function (v, k) {
        f.call(self, v, k, this);
      }, this);
    }
    entries() {
      return this.__m.entries();
    }
    keys() {
      return this.__m.keys();
    }
    values() {
      return this.__m.values();
    }
    [Symbol.iterator]() {
      return this.__m.entries();
    }
  }
  class Body {
    __init(b) {
      this.__b =
        b == null
          ? ""
          : typeof b === "string"
            ? b
            : b instanceof g.URLSearchParams
              ? b.toString()
              : String(b);
      this.bodyUsed = false;
      this.body = null;
    }
    text() {
      if (this.bodyUsed) return Promise.reject(new TypeError("body stream already read"));
      this.bodyUsed = true;
      return Promise.resolve(this.__b);
    }
    json() {
      return this.text().then(JSON.parse);
    }
    arrayBuffer() {
      return this.text().then(function (t) {
        return new TextEncoder().encode(t).buffer;
      });
    }
    blob() {
      return this.text().then(function (t) {
        return {
          size: t.length,
          type: "",
          text: function () {
            return Promise.resolve(t);
          },
        };
      });
    }
  }
  class Response extends Body {
    constructor(b, o) {
      super();
      o = o || {};
      this.__init(b);
      this.status = o.status === undefined ? 200 : o.status;
      this.statusText = o.statusText || "";
      this.ok = this.status >= 200 && this.status < 300;
      this.headers = new Headers(o.headers);
      this.url = o.url || "";
      this.redirected = false;
      this.type = "basic";
    }
    clone() {
      return new Response(this.__b, this);
    }
    static json(d, o) {
      return new Response(JSON.stringify(d), o);
    }
    static error() {
      return new Response("", { status: 0 });
    }
  }
  class Request extends Body {
    constructor(u, o) {
      super();
      o = o || {};
      var from = u instanceof Request ? u : null;
      this.url = from ? from.url : new URL(String(u), document.baseURI).href;
      this.method = (o.method || (from && from.method) || "GET").toUpperCase();
      this.headers = new Headers(o.headers || (from && from.headers));
      this.signal = o.signal || (from && from.signal) || null;
      this.credentials = o.credentials || "same-origin";
      this.mode = o.mode || "cors";
      this.cache = o.cache || "default";
      this.__init(o.body !== undefined ? o.body : from ? from.__b : null);
    }
    clone() {
      return new Request(this);
    }
  }
  def("Headers", Headers);
  def("Response", Response);
  def("Request", Request);
  var waiting = new Map(),
    requests = 0;
  function send(r, done, fail) {
    var id = ++requests;
    waiting.set(id, { done: done, fail: fail, url: r.url });
    host(
      "fetch",
      JSON.stringify({
        id: id,
        url: r.url,
        method: r.method,
        headers: Array.from(r.headers),
        body: r.__b || null,
      }),
    );
    return id;
  }
  // The embedder's answer: a line of JSON, then the body.
  hook("respond", function (text) {
    var at = text.indexOf("\n"),
      m = JSON.parse(text.slice(0, at)),
      w = waiting.get(m.id);
    if (!w) return;
    waiting.delete(m.id);
    if (m.error) w.fail(new TypeError("Failed to fetch"));
    else
      w.done(
        new Response(text.slice(at + 1), {
          status: m.status,
          headers: m.headers,
          url: m.url || w.url,
        }),
      );
  });
  def("fetch", function (u, o) {
    return new Promise(function (done, fail) {
      var r = new Request(u, o);
      if (r.signal) {
        if (r.signal.aborted) return fail(r.signal.reason);
        r.signal.addEventListener("abort", function () {
          fail(r.signal.reason);
        });
      }
      send(r, done, fail);
    });
  });
  class XMLHttpRequest extends g.EventTarget {
    constructor() {
      super();
      this.readyState = 0;
      this.status = 0;
      this.statusText = "";
      this.responseText = "";
      this.response = "";
      this.responseType = "";
      this.withCredentials = false;
      this.timeout = 0;
      this.onreadystatechange = this.onload = this.onerror = this.onloadend = null;
      this.upload = new g.EventTarget();
      this.__h = {};
    }
    open(m, u) {
      this.__m = m;
      this.__u = new URL(u, document.baseURI).href;
      this.__go(1);
    }
    setRequestHeader(k, v) {
      this.__h[k] = v;
    }
    __go(n) {
      this.readyState = n;
      this.dispatchEvent(new Event("readystatechange"));
    }
    abort() {
      this.__dead = true;
    }
    overrideMimeType() {}
    getResponseHeader(n) {
      return this.__r ? this.__r.headers.get(n) : null;
    }
    getAllResponseHeaders() {
      var s = "";
      if (this.__r)
        this.__r.headers.forEach(function (v, k) {
          s += k + ": " + v + "\r\n";
        });
      return s;
    }
    send(b) {
      var x = this;
      send(
        new Request(this.__u, { method: this.__m, headers: this.__h, body: b }),
        function (r) {
          if (x.__dead) return;
          x.__r = r;
          x.status = r.status;
          x.responseURL = r.url;
          x.responseText = r.__b;
          x.response = x.responseType === "json" ? JSON.parse(r.__b) : r.__b;
          x.__go(4);
          x.dispatchEvent(new g.ProgressEvent("load"));
          x.dispatchEvent(new g.ProgressEvent("loadend"));
        },
        function () {
          x.__go(4);
          x.dispatchEvent(new g.ProgressEvent("error"));
          x.dispatchEvent(new g.ProgressEvent("loadend"));
        },
      );
    }
  }
  def("XMLHttpRequest", XMLHttpRequest);
  def(
    "WebSocket",
    class WebSocket extends g.EventTarget {
      constructor() {
        super();
        this.readyState = 3;
      }
      send() {}
      close() {}
    },
  );
  def("EventSource", g.WebSocket);
  def("Worker", undefined);
  class FormData {
    constructor(f) {
      this.__l = [];
      if (f)
        for (var e of f.elements)
          if (e.name && !e.disabled && (!/^(checkbox|radio)$/.test(e.type) || e.checked))
            this.append(e.name, e.value);
    }
    append(k, v) {
      this.__l.push([k, v]);
    }
    get(k) {
      var p = this.__l.find(function (p) {
        return p[0] === k;
      });
      return p ? p[1] : null;
    }
    entries() {
      return this.__l[Symbol.iterator]();
    }
    [Symbol.iterator]() {
      return this.entries();
    }
  }
  def("FormData", FormData);
  if (!g.Blob)
    def(
      "Blob",
      class Blob {
        constructor(p, o) {
          this.__t = (p || []).join("");
          this.size = this.__t.length;
          this.type = (o && o.type) || "";
        }
        text() {
          return Promise.resolve(this.__t);
        }
      },
    );
  if (!g.File) def("File", class File extends g.Blob {});
  if (!g.FileReader) def("FileReader", class FileReader extends g.EventTarget {});

  // ---- small things ----
  def("postMessage", function (data) {
    task(function () {
      g.dispatchEvent(
        new g.MessageEvent("message", { data: data, source: g, origin: location.origin }),
      );
    });
  });
  var ET = g.EventTarget.prototype;
  each("addEventListener removeEventListener dispatchEvent", function (n) {
    def(n, ET[n].bind(g));
  });
  var registry = new Map();
  def("customElements", {
    define: function (n, C) {
      registry.set(n, C);
    },
    get: function (n) {
      return registry.get(n);
    },
    whenDefined: function (n) {
      return registry.has(n) ? Promise.resolve(registry.get(n)) : new Promise(noop);
    },
    upgrade: noop,
  });
  def("CustomElementRegistry", class CustomElementRegistry {});
  if (!g.structuredClone)
    def("structuredClone", function (v) {
      var seen = new Map();
      return (function copy(v) {
        if (typeof v !== "object" || v === null) {
          if (typeof v === "function" || typeof v === "symbol")
            throw new g.DOMException("could not be cloned", "DataCloneError");
          return v;
        }
        if (seen.has(v)) return seen.get(v);
        var c;
        if (v instanceof Date) return new Date(+v);
        if (v instanceof RegExp) return new RegExp(v.source, v.flags);
        if (v instanceof Map) {
          seen.set(v, (c = new Map()));
          v.forEach(function (x, k) {
            c.set(copy(k), copy(x));
          });
          return c;
        }
        if (v instanceof Set) {
          seen.set(v, (c = new Set()));
          v.forEach(function (x) {
            c.add(copy(x));
          });
          return c;
        }
        if (ArrayBuffer.isView(v) || v instanceof ArrayBuffer) return v.slice();
        seen.set(v, (c = Array.isArray(v) ? new Array(v.length) : {}));
        for (var k of Object.keys(v)) c[k] = copy(v[k]);
        return c;
      })(v);
    });
  var B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  if (!g.btoa)
    def("btoa", function (s) {
      s = String(s);
      var o = "";
      for (var i = 0; i < s.length; i += 3) {
        var a = s.charCodeAt(i),
          b = s.charCodeAt(i + 1),
          c = s.charCodeAt(i + 2);
        if (a > 255 || b > 255 || c > 255)
          throw new g.DOMException(
            "The string contains characters outside of Latin1",
            "InvalidCharacterError",
          );
        o +=
          B64[a >> 2] +
          B64[((a & 3) << 4) | (b >> 4)] +
          (i + 1 < s.length ? B64[((b & 15) << 2) | (c >> 6)] : "=") +
          (i + 2 < s.length ? B64[c & 63] : "=");
      }
      return o;
    });
  if (!g.atob)
    def("atob", function (s) {
      s = String(s)
        .replace(/[\t\n\f\r ]/g, "")
        .replace(/=+$/, "");
      var o = "",
        n = 0,
        bits = 0;
      for (var i = 0; i < s.length; i++) {
        var v = B64.indexOf(s[i]);
        if (v < 0) throw new g.DOMException("not correctly encoded", "InvalidCharacterError");
        n = (n << 6) | v;
        bits += 6;
        if (bits >= 8) {
          bits -= 8;
          o += String.fromCharCode((n >> bits) & 255);
        }
      }
      return o;
    });
  if (!g.TextEncoder) {
    def(
      "TextEncoder",
      class TextEncoder {
        get encoding() {
          return "utf-8";
        }
        encode(s) {
          s = unescape(encodeURIComponent(String(s === undefined ? "" : s)));
          var a = new Uint8Array(s.length);
          for (var i = 0; i < s.length; i++) a[i] = s.charCodeAt(i);
          return a;
        }
      },
    );
    def(
      "TextDecoder",
      class TextDecoder {
        get encoding() {
          return "utf-8";
        }
        decode(b) {
          if (!b) return "";
          var a = new Uint8Array(b.buffer || b),
            s = "";
          for (var i = 0; i < a.length; i++) s += String.fromCharCode(a[i]);
          return decodeURIComponent(escape(s));
        }
      },
    );
  }
  if (!g.Intl) host("missing", "Intl");
  if (!g.WebAssembly) host("missing", "WebAssembly");

  // ---- loading: what the embedder drives ----
  var scripts = [],
    loads = 0,
    loading = new Map();
  function classic(s) {
    var t = (s.getAttribute("type") || "").trim().toLowerCase();
    return t === "" || /^(text|application)\/(x-)?(java|ecma)script$/.test(t)
      ? 1
      : t === "module"
        ? 2
        : 0;
  }
  // Lists the parsed page's scripts: kind, address and when to run.
  hook("scripts", function () {
    scripts = document.__all("script");
    host(
      "answer",
      JSON.stringify(
        scripts.map(function (s, i) {
          return {
            i: i,
            kind: s.noModule ? 0 : classic(s),
            src: s.getAttribute("src") ? s.src : null,
            async: s.async,
            defer: s.defer,
          };
        }),
      ),
    );
  });
  hook("source", function (i) {
    host("answer", scripts[i].textContent);
  });
  hook("begin", function (i) {
    document.currentScript = i === "" ? null : scripts[i];
  });
  hook("end", function (i) {
    document.currentScript = null;
    if (i !== "" && scripts[i].getAttribute("src")) scripts[i].dispatchEvent(new Event("load"));
  });
  hook("state", function (s) {
    document.readyState = s;
    document.dispatchEvent(new Event("readystatechange"));
    if (s === "interactive")
      document.dispatchEvent(new Event("DOMContentLoaded", { bubbles: true }));
    else {
      g.dispatchEvent(new Event("load"));
      g.dispatchEvent(new g.PageTransitionEvent("pageshow"));
    }
  });
  hook("links", function () {
    host(
      "answer",
      JSON.stringify(
        document.__all('link[rel~="stylesheet"][href]').map(function (l) {
          return l.href;
        }),
      ),
    );
  });
  hook("style", function (s) {
    var i = s.indexOf("\n"),
      l = document.__all('link[rel~="stylesheet"][href]')[s.slice(0, i)];
    if (l) l.__stylesheet(s.slice(i + 1));
  });
  // Scripts and styles that scripts added. The embedder loads them and calls `loaded`.
  hook("inserted", function () {
    g.__inserted().forEach(function (e) {
      if (e.__seen || !e.isConnected) return;
      var js = e.tagName === "SCRIPT";
      if (js ? classic(e) !== 1 : !/\bstylesheet\b/.test(e.rel)) return;
      Object.defineProperty(e, "__seen", { value: true });
      var id = ++loads,
        url = js ? e.src : e.href;
      if (js && !e.getAttribute("src")) {
        loading.set(id, e);
        host("inline", id + "\n" + e.textContent);
        return;
      }
      if (!url) return;
      loading.set(id, e);
      host(js ? "script" : "style", id + "\n" + url);
    });
  });
  hook("running", function (id) {
    document.currentScript = loading.get(+id) || null;
  });
  hook("loaded", function (s) {
    var p = s.split("\n"),
      e = loading.get(+p[0]);
    loading.delete(+p[0]);
    document.currentScript = null;
    if (!e) return;
    if (p.length > 2) e.__stylesheet(p.slice(2).join("\n"));
    if (e.getAttribute("src") || e.tagName === "LINK") e.dispatchEvent(new Event(p[1]));
  });
  delete g.__document;
  delete g.__tags;
})(globalThis);
