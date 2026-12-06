// Phase 3: Pure React & ReactDOM compatibility shim (zero WebView).
(function (global) {
  const R = global.Ract;

  function createContext(defaultValue) {
    const ctx = {
      $$typeof: "ract.context",
      _current: defaultValue,
      Provider: null,
    };
    const Provider = function (props) {
      return R.createElement(R.Fragment, null, props && props.children);
    };
    Provider._ractContext = ctx;
    ctx.Provider = Provider;
    ctx.Consumer = function (props) {
      return typeof (props && props.children) === "function" ? props.children(ctx._current) : null;
    };
    return ctx;
  }

  function useContext(ctx) {
    return ctx._current;
  }

  global.React = {
    version: "18.3.1",
    createElement: R.createElement,
    Fragment: R.Fragment,
    Suspense: R.Suspense,
    lazy: R.lazy,
    use: R.use,
    Component: R.Component,
    PureComponent: R.PureComponent,
    createRef: R.createRef,
    StrictMode: function (props) { return R.createElement(R.Fragment, null, props && props.children); },
    memo: function (Comp) { return Comp; },
    forwardRef: function (render) { return function (props) { return render(props, props && props.ref !== undefined ? props.ref : null); }; },
    cloneElement: function (el, props) {
      if (!el || typeof el !== "object") return el;
      const mergedProps = Object.assign({}, el.props || {}, props || {});
      let children = el.children || [];
      if (arguments.length > 2) {
        const extra = [];
        for (let i = 2; i < arguments.length; i++) extra.push(arguments[i]);
        return R.createElement.apply(null, [el.type, mergedProps].concat(extra));
      }
      if (props && props.children !== undefined) {
        return R.createElement(el.type, mergedProps, props.children);
      }
      return { type: el.type, props: mergedProps, children: children };
    },
    isValidElement: function (el) { return Boolean(el && typeof el === "object" && el.type); },
    Children: {
      toArray: function (c) { return Array.isArray(c) ? c.flat(Infinity).filter(function (x) { return x != null && typeof x !== "boolean"; }) : (c != null && typeof c !== "boolean" ? [c] : []); },
      map: function (c, fn) { return global.React.Children.toArray(c).map(fn); },
      forEach: function (c, fn) { global.React.Children.toArray(c).forEach(fn); },
      count: function (c) { return global.React.Children.toArray(c).length; },
      only: function (c) {
        const arr = global.React.Children.toArray(c);
        if (arr.length !== 1) throw new Error("React.Children.only expected to receive a single React element child.");
        return arr[0];
      },
    },
    useState: R.useState,
    useReducer: R.useReducer,
    useEffect: R.useEffect,
    useLayoutEffect: R.useLayoutEffect,
    useInsertionEffect: R.useInsertionEffect,
    useMemo: R.useMemo,
    useCallback: R.useCallback,
    useRef: R.useRef,
    useId: R.useId,
    useSyncExternalStore: R.useSyncExternalStore,
    useEffectEvent: R.useEffectEvent,
    useOptimistic: R.useOptimistic,
    useImperativeHandle: R.useImperativeHandle,
    startTransition: function (fn) { return fn(); },
    useTransition: function () { return [false, function (fn) { return fn(); }]; },
    useDeferredValue: function (v) { return v; },
    useDebugValue: function () {},
    useTransition: function () { return [false, function (fn) { fn(); }]; },
    useDeferredValue: function (v) { return v; },
    __CLIENT_INTERNALS_DO_NOT_USE_OR_WARN_USERS_THEY_CANNOT_UPGRADE: {
      H: {
        useMemoCache: R.useMemoCache,
      },
    },
    createContext,
    useContext,
  };

  global.jsx = function (type, props) {
    if (props && props.children !== undefined) {
      return R.createElement(type, props, props.children);
    }
    return R.createElement(type, props);
  };
  global.jsxs = global.jsx;
  global.jsxDEV = global.jsx;

  global.ReactDOM = {
    createPortal: function (children, container) {
      if (container && container._connected === false) return null;
      return children;
    },
    createRoot: function (container) {
      return {
        render: function (elementOrComponent) {
          if (global.__ract_document_tree) {
            global.__ract_set_root(function () {
              const root = typeof elementOrComponent === "function"
                ? R.createElement(elementOrComponent)
                : elementOrComponent;
              return R.createElement(R.Fragment, { __ract_document_mount: true },
                global.__ract_document_tree(container, root));
            });
            return;
          }
          if (container?.tagName || container?.className) {
            global.__ract_set_root(function () {
              const root = typeof elementOrComponent === "function"
                ? R.createElement(elementOrComponent)
                : elementOrComponent;
              return R.createElement(String(container.tagName || "div").toLowerCase(), {
                id: container.id,
                className: container.className,
                style: container.style,
                __ract_document_mount: true,
              }, root);
            });
            return;
          }
          global.__ract_set_root(function () {
            const root = typeof elementOrComponent === "function"
              ? R.createElement(elementOrComponent)
              : elementOrComponent;
            const bodyCls = global.document && global.document.body && global.document.body.className;
            if (bodyCls) {
              return R.createElement("body", {
                className: bodyCls,
                style: { width: "100%", height: "100%" },
              }, R.createElement("div", {
                id: container && container.id ? container.id : "root",
                style: { width: "100%", height: "100%" },
              }, root));
            }
            return root;
          });
        },
      };
    },
  };

  const domClasses = [
    "Node", "Element", "HTMLElement", "SVGElement",
    "HTMLAnchorElement", "HTMLButtonElement", "HTMLDivElement",
    "HTMLInputElement", "HTMLTextAreaElement", "HTMLSelectElement",
    "HTMLImageElement", "HTMLSpanElement", "HTMLFormElement",
    "HTMLLabelElement", "HTMLTableElement", "HTMLCanvasElement",
    "HTMLVideoElement", "HTMLAudioElement", "HTMLIFrameElement",
  ];
  for (let i = 0; i < domClasses.length; i++) {
    const name = domClasses[i];
    if (typeof global[name] !== "function") {
      global[name] = function () {};
    }
  }
  if (!global.navigator) {
    global.navigator = {
      userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Ract/1.0",
      language: "en-US",
      languages: ["en-US", "en"],
      platform: "Win32",
      clipboard: {
        writeText: function () { return Promise.resolve(); },
        readText: function () { return Promise.resolve(""); },
      },
    };
  }
  function makeClassList(el) {
    el._classes = [];
    Object.defineProperty(el, "className", {
      get: function () { return el._classes.join(" "); },
      set: function (v) {
        el._classes = String(v || "").split(/\s+/).filter(Boolean);
        global.__ract_dirty = true;
      },
      configurable: true,
    });
    return {
      add: function () {
        for (let i = 0; i < arguments.length; i++) {
          const parts = String(arguments[i] || "").split(/\s+/).filter(Boolean);
          for (let j = 0; j < parts.length; j++) {
            if (el._classes.indexOf(parts[j]) === -1) el._classes.push(parts[j]);
          }
        }
        global.__ract_dirty = true;
      },
      remove: function () {
        for (let i = 0; i < arguments.length; i++) {
          const c = String(arguments[i] || "");
          el._classes = el._classes.filter(function (x) { return x !== c; });
        }
        global.__ract_dirty = true;
      },
      toggle: function (c, force) {
        const has = el._classes.indexOf(c) !== -1;
        const shouldAdd = force !== undefined ? Boolean(force) : !has;
        if (shouldAdd && !has) el._classes.push(c);
        else if (!shouldAdd && has) el._classes = el._classes.filter(function (x) { return x !== c; });
        global.__ract_dirty = true;
        return shouldAdd;
      },
      contains: function (c) { return el._classes.indexOf(c) !== -1; },
    };
  }
  if (!global.document) {
    const mountPoints = new Map();
    class Document {
      constructor() { throw new TypeError("Illegal constructor"); }
    }
    global.Document = Document;
    global.document = {
      __proto__: Document.prototype,
      nodeType: 9,
      defaultView: global,
      baseURI: "http://localhost/",
      cookie: "",
      title: "",
      readyState: "complete",
      visibilityState: "visible",
      head: {
        childNodes: [],
        appendChild: function (el) {
          if (el) {
            el.parentNode = this;
            this.childNodes.push(el);
            if (el.tagName === "LINK" && el.rel === "stylesheet" && el.href) {
              Promise.resolve().then(function () {
                if (typeof global.__ract_eval_local_css === "function") global.__ract_eval_local_css(el.href);
                if (typeof el.onload === "function") el.onload({ type: "load", target: el });
              });
            }
            if (el.tagName === "SCRIPT" && el.src) {
              if (global.__ract_debug && typeof console !== "undefined") console.log("[RACT_DEBUG][SCRIPT_LOAD]", el.src);
              Promise.resolve().then(function () {
                if (typeof global.__ract_eval_local_script === "function" && global.__ract_eval_local_script(el.src)) {
                  if (global.__ract_debug && typeof console !== "undefined") console.log("[RACT_DEBUG][SCRIPT_DONE]", el.src);
                  if (typeof el.onload === "function") el.onload({ type: "load", target: el });
                } else if (typeof global.fetch === "function") {
                  global.fetch(el.src).then(function (r) {
                    if (!r.ok) throw new Error("HTTP " + r.status);
                    return r.text();
                  }).then(function (code) {
                    (0, eval)(code);
                    if (global.__ract_debug && typeof console !== "undefined") console.log("[RACT_DEBUG][SCRIPT_DONE]", el.src);
                    if (typeof el.onload === "function") el.onload({ type: "load", target: el });
                  }).catch(function (err) {
                    if (global.__ract_debug && typeof console !== "undefined") console.log("[RACT_DEBUG][SCRIPT_LOAD_ERR]", el.src, String(err));
                    if (typeof el.onerror === "function") el.onerror(err);
                  });
                }
              });
            }
          }
          return el;
        },
        removeChild: function (el) {
          this.childNodes = this.childNodes.filter(function (c) { return c !== el; });
          return el;
        },
        insertBefore: function (el) {
          if (el) this.childNodes.unshift(el);
          return el;
        },
        querySelector: function (sel) {
          if (typeof sel === "string" && sel.charAt(0) === "#") {
            const targetId = sel.slice(1);
            for (let i = 0; i < this.childNodes.length; i++) {
              if (this.childNodes[i] && this.childNodes[i].id === targetId) return this.childNodes[i];
            }
          }
          return null;
        },
      },
      getElementById: function (id) {
        const key = String(id);
        if (mountPoints.has(key)) return mountPoints.get(key);
        const element = {
          _connected: true,
          id: key,
          style: {},
          dataset: {},
          appendChild: function (c) { if (c) c._connected = true; return c; },
          removeChild: function (c) { if (c) c._connected = false; return c; },
        };
        element.classList = makeClassList(element);
        mountPoints.set(key, element);
        return element;
      },
      documentElement: {
        _connected: true,
        tagName: "HTML",
        nodeName: "HTML",
        nodeType: 1,
        parentNode: null,
        get clientWidth() { return global.innerWidth; },
        get clientHeight() { return global.innerHeight; },
        get offsetWidth() { return this.clientWidth; },
        get offsetHeight() { return this.clientHeight; },
        style: {
          _vars: {},
          setProperty: function (k, v) { this._vars[String(k)] = String(v); },
          getPropertyValue: function (k) { return this._vars[String(k)] || ""; },
        },
        dataset: {},
        classList: null,
        _attrs: {},
        setAttribute: function (k, v) { this._attrs[String(k)] = String(v); },
        getAttribute: function (k) { return Object.prototype.hasOwnProperty.call(this._attrs, String(k)) ? this._attrs[String(k)] : null; },
        hasAttribute: function (k) { return Object.prototype.hasOwnProperty.call(this._attrs, String(k)); },
        removeAttribute: function (k) { delete this._attrs[String(k)]; },
        appendChild: function (c) { if (c) { c._connected = true; c.parentNode = this; } return c; },
        removeChild: function (c) { if (c) { c._connected = false; c.parentNode = null; } return c; },
      },
      body: {
        _connected: true,
        tagName: "BODY",
        nodeName: "BODY",
        nodeType: 1,
        parentNode: null,
        style: {},
        dataset: {},
        classList: null,
        _attrs: {},
        setAttribute: function (k, v) { this._attrs[String(k)] = String(v); },
        getAttribute: function (k) { return Object.prototype.hasOwnProperty.call(this._attrs, String(k)) ? this._attrs[String(k)] : null; },
        hasAttribute: function (k) { return Object.prototype.hasOwnProperty.call(this._attrs, String(k)); },
        removeAttribute: function (k) { delete this._attrs[String(k)]; },
        appendChild: function (c) { if (c) { c._connected = true; c.parentNode = this; } return c; },
        removeChild: function (c) { if (c) { c._connected = false; c.parentNode = null; } return c; },
      },
      addEventListener: function () {},
      removeEventListener: function () {},
      styleSheets: [],
      implementation: {
        hasFeature: function () { return true; },
        createHTMLDocument: function () { return global.document; },
      },
      createElement: function (tag) {
        if (String(tag).toLowerCase() === "canvas") {
          let w = 300, h = 150;
          const cid = typeof global.__ract_canvas_create === "function" ? global.__ract_canvas_create(w, h) : 0;
          let drawnSrc = "";
          const ctx2d = {
            fillStyle: "#000000",
            strokeStyle: "#000000",
            lineWidth: 1,
            _alpha: 1,
            get globalAlpha() { return this._alpha; },
            set globalAlpha(v) {
              this._alpha = Number(v);
              if (cid) global.__ract_canvas_path(cid, "alpha", this._alpha);
            },
            clearRect(x, y, rw, rh) { if (cid) global.__ract_canvas_clear_rect(cid, x, y, rw, rh); },
            fillRect(x, y, rw, rh) { if (cid) global.__ract_canvas_fill_rect(cid, x, y, rw, rh, String(this.fillStyle)); },
            strokeRect(x, y, rw, rh) { if (cid) global.__ract_canvas_stroke_rect(cid, x, y, rw, rh, String(this.strokeStyle), Number(this.lineWidth) || 1); },
            beginPath() { if (cid) global.__ract_canvas_path(cid, "begin"); },
            closePath() { if (cid) global.__ract_canvas_path(cid, "close"); },
            moveTo(x, y) { if (cid) global.__ract_canvas_path(cid, "moveTo", x, y); },
            lineTo(x, y) { if (cid) global.__ract_canvas_path(cid, "lineTo", x, y); },
            rect(x, y, rw, rh) { if (cid) global.__ract_canvas_path(cid, "rect", x, y, rw, rh); },
            arc(x, y, r, s, e) { if (cid) global.__ract_canvas_path(cid, "arc", x, y, r, s, e); },
            fill() { if (cid) global.__ract_canvas_paint(cid, false, String(this.fillStyle), 1); },
            stroke() { if (cid) global.__ract_canvas_paint(cid, true, String(this.strokeStyle), Number(this.lineWidth) || 1); },
            save() { if (cid) global.__ract_canvas_path(cid, "save"); },
            restore() { if (cid) global.__ract_canvas_path(cid, "restore"); },
            translate(x, y) { if (cid) global.__ract_canvas_path(cid, "translate", x, y); },
            scale(x, y) { if (cid) global.__ract_canvas_path(cid, "scale", x, y); },
            rotate(rad) { if (cid) global.__ract_canvas_path(cid, "rotate", rad); },
            getImageData(x, y, rw, rh) {
              return cid ? global.__ract_canvas_get_image_data(cid, x | 0, y | 0, rw | 0, rh | 0) : { width: rw, height: rh, data: new Uint8Array(rw * rh * 4) };
            },
            drawImage(img) { if (img && img.src) drawnSrc = img.src; },
          };
          return {
            tagName: "CANVAS",
            nodeName: "CANVAS",
            nodeType: 1,
            _canvasId: cid,
            get width() { return w; },
            set width(v) { w = Math.max(1, v | 0); if (cid) global.__ract_canvas_resize(cid, w, h); },
            get height() { return h; },
            set height(v) { h = Math.max(1, v | 0); if (cid) global.__ract_canvas_resize(cid, w, h); },
            style: {},
            getContext(kind) { return kind === "2d" || !kind ? ctx2d : null; },
            toDataURL() { return drawnSrc || (cid ? global.__ract_canvas_to_data_url(cid) : "data:image/png;base64,"); },
          };
        }
        const childNodes = [];
        const el = {
          _connected: false,
          tagName: String(tag).toUpperCase(),
          nodeName: String(tag).toUpperCase(),
          nodeType: 1,
          parentNode: null,
          offsetLeft: 0,
          offsetTop: 0,
          offsetWidth: 0,
          offsetHeight: 0,
          style: {},
          dataset: {},
          childNodes: childNodes,
          children: childNodes,
          content: { childNodes: [] },
          sheet: {
            cssRules: [],
            insertRule: function (rule, idx) {
              const pos = idx || 0;
              const txt = String(rule || "");
              this.cssRules.splice(pos, 0, { cssText: txt });
              if (typeof global.__ract_inject_css === "function" && txt) global.__ract_inject_css(txt);
              return pos;
            },
            deleteRule: function (idx) { this.cssRules.splice(idx, 1); },
          },
          classList: { add: function () {}, remove: function () {}, toggle: function () {}, contains: function () { return false; } },
          setAttribute: function (k, v) { this[k] = v; },
          getAttribute: function (k) { return this[k] !== undefined ? String(this[k]) : null; },
          hasAttribute: function (k) { return this[k] !== undefined; },
          removeAttribute: function (k) { delete this[k]; },
          nextSibling: null,
          addEventListener: function () {},
          removeEventListener: function () {},
          appendChild: function (c) {
            if (c) {
              c._connected = !!el._connected;
              c.parentNode = el;
              childNodes.push(c);
              if (el.tagName === "STYLE" && c.data && typeof global.__ract_inject_css === "function") {
                global.__ract_inject_css(String(c.data));
              }
            }
            return c;
          },
          insertBefore: function (c, ref) {
            if (c) {
              c._connected = !!el._connected;
              c.parentNode = el;
              const idx = ref ? childNodes.indexOf(ref) : -1;
              if (idx >= 0) childNodes.splice(idx, 0, c);
              else childNodes.push(c);
              if (el.tagName === "STYLE" && c.data && typeof global.__ract_inject_css === "function") {
                global.__ract_inject_css(String(c.data));
              }
            }
            return c;
          },
          removeChild: function (c) {
            if (c) c._connected = false;
            const idx = childNodes.indexOf(c);
            if (idx !== -1) childNodes.splice(idx, 1);
            return c;
          },
        };
        Object.defineProperty(el, "firstChild", {
          get: function () { return childNodes[0] || null; },
          configurable: true,
        });
        let _text = "";
        Object.defineProperty(el, "innerHTML", {
          get: function () { return _text; },
          set: function (v) {
            _text = String(v || "");
            childNodes.length = 0;
            if (_text.length > 0) {
              childNodes.push({ nodeType: 3, data: _text, nodeValue: _text });
              if (el.tagName === "STYLE" && typeof global.__ract_inject_css === "function") {
                global.__ract_inject_css(_text);
              }
            }
          },
          configurable: true,
        });
        Object.defineProperty(el, "textContent", {
          get: function () { return _text; },
          set: function (v) {
            _text = String(v || "");
            childNodes.length = 0;
            if (_text.length > 0) {
              childNodes.push({ nodeType: 3, data: _text, nodeValue: _text });
              if (el.tagName === "STYLE" && typeof global.__ract_inject_css === "function") {
                global.__ract_inject_css(_text);
              }
            }
          },
          configurable: true,
        });
        return el;
      },
      createTextNode: function (t) {
        const s = String(t || "");
        return { nodeType: 3, data: s, nodeValue: s };
      },
      querySelector: function (sel) {
        if (sel === "html" || sel === ":root") return this.documentElement;
        if (sel === "head") return this.head;
        if (sel === "body") return this.body;
        if (typeof sel === "string" && sel.charAt(0) === "#") {
          return this.getElementById(sel.slice(1));
        }
        const headMatch = this.head.querySelector(sel);
        if (headMatch) return headMatch;
        if (global.__ract_debug && typeof console !== "undefined") {
          console.warn("[RACT_DEBUG][DOM] querySelector miss:", sel);
        }
        return null;
      },
      querySelectorAll: function (sel) {
        if (global.__ract_debug && typeof console !== "undefined") {
          console.warn("[RACT_DEBUG][DOM] querySelectorAll miss:", sel);
        }
        return [];
      },
      getElementsByTagName: function (tag) {
        const name = String(tag).toUpperCase();
        const matches = [];
        const visit = function (node) {
          if (node.tagName && (name === "*" || node.tagName === name)) matches.push(node);
          for (const child of node.childNodes || []) visit(child);
        };
        visit(this.head);
        visit(this.body);
        return matches;
      },
      activeElement: null,
    };
    global.document.documentElement.classList = makeClassList(global.document.documentElement);
    global.document.body.classList = makeClassList(global.document.body);
    global.__ract_install_document = function (bodyAttributes, children) {
      global.document.body.className = bodyAttributes.class || "";
      function visit(items, convert) {
        return items.map(item => {
          if (typeof item === "string") return item;
          const [tag, attributes, children] = item;
          return convert(tag, attributes, children);
        });
      }
      function index(tag, attributes, nodes) {
        if (attributes.id) {
          const element = global.document.getElementById(attributes.id);
          element.tagName = tag.toUpperCase();
          element.className = attributes.class || "";
        }
        visit(nodes, index);
      }
      visit(children, index);
      global.__ract_document_tree = function (container, root) {
        function render(tag, attributes, nodes) {
          const props = { ...attributes };
          if ("class" in props) {
            props.className = props.class;
            delete props.class;
          }
          if ("hidden" in props) props.hidden = true;
          if ("autofocus" in props) {
            props.autoFocus = true;
            delete props.autofocus;
          }
          const contents = attributes.id && attributes.id === container?.id
            ? root
            : visit(nodes, render);
          return R.createElement(tag, props, contents);
        }
        return visit(children, render);
      };
    };
  }
  if (!global.Window) {
    global.Window = class Window {
      constructor() { throw new TypeError("Illegal constructor"); }
      static [Symbol.hasInstance](value) { return value === global; }
    };
  }
  if (!global.scrollTo) {
    global.scrollTo = function () {};
  }
  if (!global.getComputedStyle) {
    global.getComputedStyle = function (element) {
      const style = element.style;
      const computed = {
        getPropertyValue: function (name) {
          const inline = style?.getPropertyValue?.(name) || style?.[name];
          if (inline != null && inline !== "") return String(inline);
          return name.startsWith("--") ? global.__ract_get_custom_property(name) : "";
        },
      };
      const edges = global.__ract_layout_edges(element);
      ["Top", "Right", "Bottom", "Left"].forEach(function (side, index) {
        const padding = "padding" + side;
        const border = "border" + side + "Width";
        const pixels = value => typeof value === "number" ? value + "px" : value ?? "0px";
        computed[padding] = pixels(edges?.[index] ?? style?.[padding] ?? style?.padding);
        computed[border] = pixels(edges?.[index + 4] ?? style?.[border] ?? style?.borderWidth);
      });
      return computed;
    };
  }
  if (!global.window) {
    global.window = global;
  }
  if (!global.self) {
    global.self = global;
  }
  if (!global.screen) {
    global.screen = {
      width: 1280,
      height: 800,
      availWidth: 1280,
      availHeight: 800,
      colorDepth: 24,
      pixelDepth: 24,
      orientation: {
        angle: 0,
        type: "landscape-primary",
        addEventListener: function () {},
        removeEventListener: function () {},
      },
    };
  }
  if (!global.visualViewport) {
    global.visualViewport = {
      get width() { return viewportWidth; },
      get height() { return viewportHeight; },
      scale: 1,
      offsetLeft: 0,
      offsetTop: 0,
      addEventListener: function () {},
      removeEventListener: function () {},
      styleSheets: [],
      implementation: {
        hasFeature: function () { return true; },
        createHTMLDocument: function () { return global.document; },
      },
    };
  }
  if (!global.history) {
    function updateLoc(url) {
      if (!url) return;
      try {
        const u = new global.URL(String(url), global.location.href || "http://localhost/");
        global.location.pathname = u.pathname;
        global.location.search = u.search;
        global.location.hash = u.hash;
        global.location.href = u.href;
      } catch (_) {}
    }
    global.history = {
      length: 1,
      state: null,
      pushState: function (state, _title, url) {
        if (global.__ract_debug && typeof console !== "undefined") console.log("[RACT_DEBUG][HISTORY] pushState", url);
        this.state = state;
        this.length += 1;
        updateLoc(url);
      },
      replaceState: function (state, _title, url) {
        if (global.__ract_debug && typeof console !== "undefined") console.log("[RACT_DEBUG][HISTORY] replaceState", url);
        this.state = state;
        updateLoc(url);
      },
      back: function () {},
      forward: function () {},
      go: function () {},
    };
  }
  if (!global.location) {
    global.location = {
      hash: "",
      pathname: "/",
      href: "http://localhost/",
      search: "",
      origin: "http://localhost",
      protocol: "http:",
      host: "localhost",
      hostname: "localhost",
      port: "",
    };
  }
  if (!global.navigator) {
    global.navigator = {
      userAgent: "Ract/0.1 (Windows)",
      language: "pt-BR",
      clipboard: { writeText: function () { return Promise.resolve(); } },
      getGamepads: function () { return []; },
    };
  }
  if (!global.addEventListener) {
    const listeners = new Map();
    global.addEventListener = function (type, listener) {
      if (!listener) return;
      if (!listeners.has(type)) listeners.set(type, new Set());
      listeners.get(type).add(listener);
    };
    global.removeEventListener = function (type, listener) {
      if (listeners.has(type)) listeners.get(type).delete(listener);
    };
    global.dispatchEvent = function (event) {
      const registered = listeners.get(event.type);
      if (registered) {
        for (const listener of Array.from(registered)) {
          if (!registered.has(listener)) continue;
          if (typeof listener === "function") listener.call(global, event);
          else if (typeof listener.handleEvent === "function") listener.handleEvent(event);
        }
      }
      return !event.defaultPrevented;
    };
  }
  let viewportWidth = 0;
  let viewportHeight = 0;
  global.__ract_set_viewport = function (width, height, scale) {
    const changed = width !== viewportWidth || height !== viewportHeight;
    global.innerWidth = Math.round(width);
    global.innerHeight = Math.round(height);
    global.devicePixelRatio = scale;
    viewportWidth = width;
    viewportHeight = height;
    if (changed) global.dispatchEvent(new global.Event("resize"));
  };
  if (!global.matchMedia) {
    global.matchMedia = function (q) {
      const minM = /min-width:\s*(\d+(?:\.\d+)?)px/.exec(q);
      const maxM = /max-width:\s*(\d+(?:\.\d+)?)px/.exec(q);
      const light = /prefers-color-scheme:\s*light\b/.test(q);
      return {
        get matches() {
          const w = global.innerWidth;
          return minM || maxM
            ? (!minM || w >= Number(minM[1])) && (!maxM || w <= Number(maxM[1]))
            : light;
        },
        media: q,
        addEventListener: function () {},
        removeEventListener: function () {},
      };
    };
  }
  if (!global.DOMTokenList) {
    global.DOMTokenList = class DOMTokenList {
      constructor(tokens = []) {
        this._set = new Set(Array.isArray(tokens) ? tokens : String(tokens).split(/\s+/).filter(Boolean));
      }
      get length() { return this._set.size; }
      get value() { return Array.from(this._set).join(" "); }
      set value(v) { this._set = new Set(String(v || "").split(/\s+/).filter(Boolean)); }
      item(i) { return Array.from(this._set)[i] || null; }
      contains(t) { return this._set.has(t); }
      add(...ts) { for (const t of ts) if (t) this._set.add(t); }
      remove(...ts) { for (const t of ts) this._set.delete(t); }
      toggle(t, force) {
        if (force === true) { this._set.add(t); return true; }
        if (force === false) { this._set.delete(t); return false; }
        if (this._set.has(t)) { this._set.delete(t); return false; }
        this._set.add(t); return true;
      }
      replace(o, n) { if (!this._set.has(o)) return false; this._set.delete(o); if (n) this._set.add(n); return true; }
      forEach(cb, thisArg) { Array.from(this._set).forEach((v, i) => cb.call(thisArg, v, i, this)); }
      [Symbol.iterator]() { return this._set.values(); }
      toString() { return this.value; }
    };
  }
  if (global.document && !("currentScript" in global.document)) {
    Object.defineProperty(global.document, "currentScript", {
      configurable: true,
      get: function () {
        return {
          tagName: "SCRIPT",
          nodeName: "SCRIPT",
          nodeType: 1,
          src: (global.location && global.location.href) || "http://localhost/",
        };
      },
    });
  }
  if (!global.EventTarget) {
    global.EventTarget = class EventTarget {
      constructor() { this._listeners = new Map(); }
      addEventListener(type, listener) {
        if (!listener) return;
        if (!this._listeners.has(type)) this._listeners.set(type, new Set());
        this._listeners.get(type).add(listener);
      }
      removeEventListener(type, listener) {
        if (this._listeners.has(type)) this._listeners.get(type).delete(listener);
      }
      dispatchEvent(event) {
        const set = this._listeners.get(event && event.type);
        if (set) {
          for (const l of Array.from(set)) {
            if (typeof l === "function") l.call(this, event);
            else if (l && typeof l.handleEvent === "function") l.handleEvent(event);
          }
        }
        return !(event && event.defaultPrevented);
      }
    };
  }
  if (!global.Event) {
    global.Event = class Event {
      constructor(type, opts = {}) {
        this.type = String(type);
        this.bubbles = !!opts.bubbles;
        this.cancelable = !!opts.cancelable;
        this.defaultPrevented = false;
      }
      preventDefault() { if (this.cancelable) this.defaultPrevented = true; }
      stopPropagation() {}
      stopImmediatePropagation() {}
    };
  }
  if (!global.CustomEvent) {
    global.CustomEvent = class CustomEvent extends global.Event {
      constructor(type, opts = {}) { super(type, opts); this.detail = opts.detail !== undefined ? opts.detail : null; }
    };
  }
  for (const name of ["UIEvent", "MouseEvent", "KeyboardEvent", "FocusEvent", "InputEvent", "PointerEvent"]) {
    if (!global[name]) {
      global[name] = class extends global.Event {
        constructor(type, opts = {}) { super(type, opts); Object.assign(this, opts); }
      };
    }
  }
  if (global.isSecureContext === undefined) global.isSecureContext = true;
  if (!global.CSS) global.CSS = { supports: function () { return true; } };
  if (!global.SVGFEColorMatrixElement) global.SVGFEColorMatrixElement = { SVG_FECOLORMATRIX_TYPE_SATURATE: 2 };
})(globalThis);
