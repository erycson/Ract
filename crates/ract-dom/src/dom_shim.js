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
    // The runtime calls __ractRender(props, element.ref) for these (see expandNode).
    forwardRef: function (render) {
      const wrapper = function (props) { return render(props, null); };
      wrapper.__ractRender = render;
      wrapper.render = render;
      wrapper.displayName = render.displayName || render.name;
      return wrapper;
    },
    cloneElement: function (el, props) {
      if (!el || typeof el !== "object") return el;
      const mergedProps = Object.assign({}, el.props || {}, props || {});
      // The element's ref survives unless the clone names a new one (React keeps both rules).
      if (mergedProps.ref === undefined && el.ref !== undefined) mergedProps.ref = el.ref;
      if (arguments.length > 2) {
        const extra = [];
        for (let i = 2; i < arguments.length; i++) extra.push(arguments[i]);
        return R.createElement.apply(null, [el.type, mergedProps].concat(extra));
      }
      return R.createElement(el.type, mergedProps);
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

  // The automatic runtime passes the key as a separate argument, never inside props.
  global.jsx = function (type, props, key) {
    if (key !== undefined) props = Object.assign({}, props, { key: key });
    return R.createElement(type, props);
  };
  global.jsxs = global.jsx;
  global.jsxDEV = global.jsx;

  global.ReactDOM = {
    findDOMNode: function (target) { return global.__ract_find_dom_node(target); },
    // The container only changes where events go (see eventParent in the runtime); rendering stays inline.
    createPortal: function (children, container) {
      if (container && container._connected === false) return null;
      return R.createElement(R.Fragment, { portal: container }, children);
    },
    createRoot: function (container) {
      global.__ract_set_root_container(container);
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
  if (typeof global.DocumentFragment !== "function") {
    global.DocumentFragment = function DocumentFragment() { return global.__ract_create_fragment(); };
    Object.defineProperty(global.DocumentFragment, Symbol.hasInstance, {
      value: function (v) { return !!v && v.nodeType === 11; },
    });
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
      getGamepads: function () { return []; },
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
  const SVG_NS = "http://www.w3.org/2000/svg";
  const HTML_NS = "http://www.w3.org/1999/xhtml";

  // SVG root helpers (createSVGRect, createSVGPoint, createSVGMatrix), on svg elements only.
  function createSVGRect() { return { x: 0, y: 0, width: 0, height: 0 }; }
  function createSVGPoint() { return makeSVGPoint(0, 0); }
  function createSVGMatrix() {
    return typeof global.DOMMatrix === "function" ? new global.DOMMatrix() : makeSVGMatrix(1, 0, 0, 1, 0, 0);
  }
  function makeSVGPoint(x, y) {
    return {
      x,
      y,
      matrixTransform(m) {
        return makeSVGPoint(m.a * this.x + m.c * this.y + m.e, m.b * this.x + m.d * this.y + m.f);
      },
    };
  }
  // 2D affine matrix standing in for DOMMatrix: x' = a*x + c*y + e, y' = b*x + d*y + f.
  function makeSVGMatrix(a, b, c, d, e, f) {
    return {
      a, b, c, d, e, f,
      multiply(o) {
        return makeSVGMatrix(
          this.a * o.a + this.c * o.b, this.b * o.a + this.d * o.b,
          this.a * o.c + this.c * o.d, this.b * o.c + this.d * o.d,
          this.a * o.e + this.c * o.f + this.e, this.b * o.e + this.d * o.f + this.f);
      },
      // A singular matrix gives NaN elements, as DOMMatrix.inverse does.
      inverse() {
        const det = this.a * this.d - this.b * this.c;
        if (det === 0) return makeSVGMatrix(NaN, NaN, NaN, NaN, NaN, NaN);
        return makeSVGMatrix(this.d / det, -this.b / det, -this.c / det, this.a / det,
          (this.c * this.f - this.d * this.e) / det, (this.b * this.e - this.a * this.f) / det);
      },
      translate(tx = 0, ty = 0) { return this.multiply(makeSVGMatrix(1, 0, 0, 1, tx, ty)); },
      // shortcut: DOMMatrix.scale's origin arguments are ignored, so scaling is about 0,0. Upgrade by accepting originX and originY.
      scale(sx = 1, sy = sx) { return this.multiply(makeSVGMatrix(sx, 0, 0, sy, 0, 0)); },
    };
  }

  // DOMTokenList over one attribute. Every read and write goes through the attribute, so it stays live.
  // shortcut: empty and whitespace-containing tokens are skipped instead of throwing SyntaxError; upgrade by throwing like the DOM.
  function makeAttrTokenList(el, name) {
    const tokens = () => String(el.getAttribute(name) ?? "").split(/\s+/).filter(Boolean);
    const write = next => {
      // An absent attribute stays absent when there is nothing to write.
      if (next.length === 0 && el.getAttribute(name) === null) return;
      el.setAttribute(name, next.join(" "));
    };
    const list = {
      get value() { return el.getAttribute(name) ?? ""; },
      set value(next) { el.setAttribute(name, String(next)); },
      get length() { return tokens().length; },
      item(index) { return tokens()[index] ?? null; },
      contains(token) { return tokens().includes(String(token)); },
      add(...items) {
        const next = tokens();
        for (const token of items.map(String)) if (token && !next.includes(token)) next.push(token);
        write(next);
      },
      remove(...items) {
        const drop = items.map(String);
        write(tokens().filter(token => !drop.includes(token)));
      },
      toggle(token, force) {
        token = String(token);
        const next = tokens();
        const has = next.includes(token);
        const want = force === undefined ? !has : Boolean(force);
        if (want && !has) write([...next, token]);
        else if (!want && has) write(next.filter(t => t !== token));
        return want;
      },
      forEach(callback, thisArg) { tokens().forEach((token, i) => callback.call(thisArg, token, i, list)); },
      [Symbol.iterator]() { return tokens()[Symbol.iterator](); },
      toString() { return list.value; },
    };
    return list;
  }

  // Hosts read attributes through getAttribute; a plain object keeps its own properties.
  function attrOf(el, name) {
    if (typeof el.getAttribute === "function") return el.getAttribute(name);
    return el[name] == null ? null : String(el[name]);
  }

  if (!global.document) {
    const mountPoints = new Map();
    const hostQuery = sel => (typeof global.__ract_query_hosts === "function" ? global.__ract_query_hosts(sel) : []);
    class Document {
      constructor() { throw new TypeError("Illegal constructor"); }
    }
    global.Document = Document;
    // A head <link rel=stylesheet> applies its file as one sheet, keyed here by the link element.
    const linkSheets = new WeakMap();
    function applyLinkSheet(el, href) {
      const id = typeof global.__ract_eval_local_css === "function" ? global.__ract_eval_local_css(href) : -1;
      if (id < 0) return false;
      linkSheets.set(el, id);
      return true;
    }
    function removeLinkSheet(el) {
      const id = linkSheets.get(el);
      if (id === undefined) return;
      linkSheets.delete(el);
      if (typeof global.__ract_remove_css === "function") global.__ract_remove_css(id);
    }
    // The entry's disabled setter is what the runtime calls when link.disabled changes (see mirrorSheetDisabled).
    function linkSheetEntry(el, href, disabled) {
      let off = disabled;
      const entry = { href: el.href, ownerNode: el, cssRules: [], media: [] };
      Object.defineProperty(entry, "disabled", {
        enumerable: true,
        get() { return off; },
        set(value) {
          const next = value === true;
          if (next === off) return;
          off = next;
          if (off) {
            removeLinkSheet(el);
            return;
          }
          if (!applyLinkSheet(el, href) && typeof el.onerror === "function") el.onerror({ type: "error", target: el });
        },
      });
      return entry;
    }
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
            if (el.tagName === "LINK" && el.rel === "stylesheet" && attrOf(el, "href")) {
              const raw = attrOf(el, "href");
              Promise.resolve().then(function () {
                const doc = global.document;
                // A link removed before it loads is never read, so its file cannot reach the cascade.
                if (doc.head.childNodes.indexOf(el) === -1) {
                  if (typeof el.onload === "function") el.onload({ type: "load", target: el });
                  return;
                }
                // A disabled link loads without being applied, so its file is read only when enabled.
                const disabled = el.disabled === true;
                if (!disabled && !applyLinkSheet(el, raw)) {
                  if (typeof el.onerror === "function") el.onerror({ type: "error", target: el });
                  return;
                }
                doc.styleSheets.push(linkSheetEntry(el, raw, disabled));
                if (typeof el.onload === "function") el.onload({ type: "load", target: el });
              });
            }
            if (el.tagName === "STYLE" && typeof global.__ract_style_sheets_attach === "function") {
              global.__ract_style_sheets_attach(el);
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
          if (this.childNodes.indexOf(el) === -1) return el;
          this.childNodes = this.childNodes.filter(function (c) { return c !== el; });
          el.parentNode = null;
          removeLinkSheet(el);
          if (el.tagName === "STYLE" && typeof global.__ract_style_sheets_detach === "function") {
            global.__ract_style_sheets_detach(el);
          }
          const sheets = global.document.styleSheets;
          for (let i = sheets.length - 1; i >= 0; i--) {
            if (sheets[i].ownerNode === el) sheets.splice(i, 1);
          }
          return el;
        },
        insertBefore: function (el) {
          if (el) this.childNodes.unshift(el);
          return el;
        },
        querySelectorAll: function (sel) { return global.__ract_match_hosts(this.childNodes, sel); },
        querySelector: function (sel) { return this.querySelectorAll(sel)[0] ?? null; },
      },
      getElementById: function (id) {
        const key = String(id);
        const hostHit = hostQuery('[id="' + key + '"]')[0];
        if (hostHit) return hostHit;
        if (mountPoints.has(key)) return mountPoints.get(key);
        const element = {
          _connected: true,
          id: key,
          style: global.__ract_plain_style({}),
          dataset: {},
          appendChild: function (c) { if (c) c._connected = true; return c; },
          removeChild: function (c) { if (c) c._connected = false; return c; },
        };
        element.classList = makeClassList(element);
        global.__ract_wire_event_target(element);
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
        style: global.__ract_plain_style({
          _vars: {},
          setProperty: function (k, v) { this._vars[String(k)] = String(v); },
          getPropertyValue: function (k) { return this._vars[String(k)] || ""; },
          removeProperty: function (k) { const old = this._vars[String(k)] || ""; delete this._vars[String(k)]; return old; },
          getPropertyPriority: function () { return ""; },
        }),
        get scrollTop() { return 0; },
        set scrollTop(value) { global.scrollTo?.({ top: value }); },
        scrollLeft: 0,
        getBoundingClientRect: function () {
          const w = global.innerWidth, h = global.innerHeight;
          return { x: 0, y: 0, left: 0, top: 0, width: w, height: h, right: w, bottom: h };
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
      // A runtime host: its imperative children render after the React tree.
      body: global.__ract_body_host(),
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
            style: global.__ract_plain_style({}),
            getContext(kind) { return kind === "2d" || !kind ? ctx2d : null; },
            toDataURL() { return drawnSrc || (cid ? global.__ract_canvas_to_data_url(cid) : "data:image/png;base64,"); },
          };
        }
        const el = global.__ract_create_element(tag);
        el.sheet = {
          cssRules: [],
          insertRule: function (rule, idx) {
            const pos = idx || 0;
            const txt = String(rule || "");
            // shortcut: each rule is applied as its own sheet, last in cascade order, so idx only sets its place in cssRules; upgrade when rules inject in idx order.
            const id = typeof global.__ract_inject_css === "function" && txt ? global.__ract_inject_css(txt) : 0;
            this.cssRules.splice(pos, 0, { cssText: txt, _sheetId: id });
            return pos;
          },
          deleteRule: function (idx) {
            const gone = this.cssRules.splice(idx, 1)[0];
            if (gone && gone._sheetId && typeof global.__ract_remove_css === "function") global.__ract_remove_css(gone._sheetId);
          },
        };
        if (el.tagName === "IFRAME") {
          const sandbox = makeAttrTokenList(el, "sandbox");
          Object.defineProperty(el, "sandbox", {
            configurable: true,
            get() { return sandbox; },
            set(value) { el.setAttribute("sandbox", String(value)); },
          });
        }
        if (el.tagName === "TEMPLATE") el.content = { childNodes: [] };
        return el;
      },
      createElementNS: function (ns, qualifiedName) {
        const name = String(qualifiedName);
        const el = global.document.createElement(name);
        if (ns == null || ns === HTML_NS) return el;
        // Non-HTML elements report the qualified name as written, as the DOM does for SVG.
        Object.defineProperties(el, {
          tagName: { value: name, configurable: true },
          nodeName: { value: name, configurable: true },
        });
        if (ns === SVG_NS && name === "svg") {
          Object.defineProperties(el, {
            createSVGRect: { value: createSVGRect, configurable: true },
            createSVGPoint: { value: createSVGPoint, configurable: true },
            createSVGMatrix: { value: createSVGMatrix, configurable: true },
          });
        }
        return el;
      },
      createTextNode: function (t) {
        return global.__ract_text_node(String(t ?? ""));
      },
      createDocumentFragment: function () {
        return global.__ract_create_fragment();
      },
      querySelector: function (sel) {
        if (sel === "html" || sel === ":root") return this.documentElement;
        if (sel === "head") return this.head;
        if (sel === "body") return this.body;
        const hostHit = hostQuery(sel)[0];
        if (hostHit) return hostHit;
        // Head comes before body in document order, and before the #id mount point below.
        const headMatch = this.head.querySelector(sel);
        if (headMatch) return headMatch;
        if (typeof sel === "string" && /^#[A-Za-z_][\w-]*$/.test(sel)) {
          return this.getElementById(sel.slice(1));
        }
        if (global.__ract_debug && typeof console !== "undefined") {
          console.warn("[RACT_DEBUG][DOM] querySelector miss:", sel);
        }
        return null;
      },
      querySelectorAll: function (sel) {
        const hits = this.head.querySelectorAll(sel).concat(hostQuery(sel));
        if (hits.length === 0 && global.__ract_debug && typeof console !== "undefined") {
          console.warn("[RACT_DEBUG][DOM] querySelectorAll miss:", sel);
        }
        return hits;
      },
      getElementsByTagName: function (tag) {
        const name = String(tag).toUpperCase();
        const matches = [];
        const visit = function (node) {
          if (node.tagName && (name === "*" || String(node.tagName).toUpperCase() === name)) matches.push(node);
          for (const child of node.childNodes || []) visit(child);
        };
        visit(this.head);
        visit(this.body);
        return matches;
      },
      activeElement: null,
    };
    global.document.documentElement.classList = makeClassList(global.document.documentElement);
    global.__ract_wire_event_target(global.document);
    global.__ract_wire_event_target(global.document.documentElement);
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
        // An unset longhand reads as "" now (see __ract_plain_style), so "" falls through like undefined.
        const firstSet = (...values) => values.find(v => v !== undefined && v !== null && v !== "");
        computed[padding] = pixels(firstSet(edges?.[index], style?.[padding], style?.padding));
        computed[border] = pixels(firstSet(edges?.[index + 4], style?.[border], style?.borderWidth));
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
      get width() { global.__ract_viewport_reads++; return viewportWidth; },
      get height() { global.__ract_viewport_reads++; return viewportHeight; },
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
  // Location and History. The window has no page to load, so a navigation changes the URL in place. The
  // session stack keeps one parsed URL and one state per entry. Fragment changes and traversals fire their
  // events from queued tasks, as the browser does; pushState and replaceState fire nothing.
  if (!global.location || !global.history) {
    // A reload hands over the session it left (see reloadPage). The first engine has none and starts at the default.
    const handed = global.__ract_reload_state;
    delete global.__ract_reload_state;
    // Reads what snapshotSession wrote. Buffers travel as byte arrays and come back as their own kind.
    const readSession = text => {
      const saved = JSON.parse(text);
      const session = global.__ract_worker_internals.decodeMessage(
        saved.json,
        saved.blobs.map(bytes => new global.Uint8Array(bytes).buffer),
        saved.shared.map(bytes => {
          const shared = new global.SharedArrayBuffer(bytes.length);
          new global.Uint8Array(shared).set(bytes);
          return shared;
        }));
      return { index: session.index, entries: session.entries.map(e => ({ url: new global.URL(e.href), state: e.state })) };
    };
    const restored = handed === undefined ? null : readSession(handed);
    const entries = restored ? restored.entries : [{ url: new global.URL((global.location && global.location.href) || "http://localhost/"), state: null }];
    let index = restored ? restored.index : 0;
    let scrollRestoration = "auto";
    const current = () => entries[index].url;
    const base = url => url.origin + url.pathname + url.search;
    const queueTask = fn => global.setTimeout(fn, 0);
    // A scheme with no "//" (mailto:, tel:, javascript:, blob:, data:) is one the URL shim cannot parse.
    const hasOpaqueScheme = raw => /^[a-z][a-z0-9+.-]*:(?!\/\/)/i.test(raw);

    if (!global.PopStateEvent) {
      global.PopStateEvent = class PopStateEvent extends global.Event {
        constructor(type, init) { super(type, init); this.state = (init && init.state) ?? null; }
      };
    }
    if (!global.HashChangeEvent) {
      global.HashChangeEvent = class HashChangeEvent extends global.Event {
        constructor(type, init) {
          super(type, init);
          this.oldURL = String((init && init.oldURL) || "");
          this.newURL = String((init && init.newURL) || "");
        }
      };
    }

    // The events for a change from one URL to another. A change of fragment alone also fires hashchange, after popstate.
    function dispatchNavigation(from, to, state) {
      global.dispatchEvent(new global.PopStateEvent("popstate", { state }));
      if (base(from) === base(to) && from.hash !== to.hash) {
        global.dispatchEvent(new global.HashChangeEvent("hashchange", { oldURL: from.href, newURL: to.href }));
      }
    }

    // pushState and replaceState resolve their URL against the current one. Another origin is refused.
    function updateLoc(url, method) {
      if (url == null) return current();
      const raw = String(url);
      const next = new global.URL(raw, current().href);
      if (hasOpaqueScheme(raw) || next.origin !== current().origin) {
        throw new global.DOMException("Failed to execute '" + method + "' on 'History': the URL must be same-origin.", "SecurityError");
      }
      return next;
    }

    // The current URL with some parts replaced. The part setters navigate to the result.
    function rebuild(changes) {
      const u = current();
      const p = Object.assign({ protocol: u.protocol, host: u.host, pathname: u.pathname, search: u.search, hash: u.hash }, changes);
      return new global.URL(p.protocol + "//" + p.host + p.pathname + p.search + p.hash);
    }

    // A navigation pushes an entry (or replaces the current one) and fires its events in a queued task.
    function navigate(next, replaceEntry) {
      const from = current();
      if (next.origin !== from.origin) {
        // shortcut: only an http(s) URL leaves the app, opened in the system browser; other cross-origin URLs (file:) are dropped, upgrade when an app needs one loaded in place
        if (/^https?:$/.test(next.protocol) && typeof global.__ract_open_external === "function") global.__ract_open_external(next.href);
        return;
      }
      if (next.href === from.href) return;
      if (replaceEntry) {
        entries[index] = { url: next, state: null };
      } else {
        entries.splice(index + 1);
        entries.push({ url: next, state: null });
        index = entries.length - 1;
      }
      // shortcut: a same-origin navigation loads no page; it changes the URL and fires popstate like a same-document change, upgrade with a real document load if an app needs the new page to run
      queueTask(() => dispatchNavigation(from, next, null));
    }

    // The session as the worker codec writes it, so each state keeps its type and buffers travel as bytes.
    function snapshotSession() {
      const encoded = global.__ract_worker_internals.encodeMessage({ index, entries: entries.map(e => ({ href: e.url.href, state: e.state })) });
      const bytes = list => list.map(buffer => Array.from(new global.Uint8Array(buffer)));
      return JSON.stringify({ json: encoded.json, blobs: bytes(encoded.blobs), shared: bytes(encoded.shared) });
    }
    // A reload asks the window to build the page again with this session. The window does it between frames,
    // never inside this call. shortcut: scrollRestoration resets to auto across a reload, upgrade when the window keeps scroll positions.
    function reloadPage() {
      if (typeof global.__ract_reload === "function") global.__ract_reload(snapshotSession());
    }

    // back, forward and go move the index inside a queued task, as the browser does. go() and go(0) reload.
    function traverse(delta) {
      if (!delta) {
        reloadPage();
        return;
      }
      queueTask(() => {
        const target = index + delta;
        if (target < 0 || target >= entries.length) return;
        const from = current();
        index = target;
        dispatchNavigation(from, current(), entries[index].state);
      });
    }

    // assign and replace. A scheme with no "//" is not a page this window can load. mailto:, tel: and sms: go to the
    // OS, as a browser hands them over. javascript: stays ignored because it would run script in this page, and
    // blob: and data: stay ignored because they are page content, not a place to go.
    // shortcut: only mailto:, tel: and sms: reach the OS; other schemes stay ignored until each is reviewed, since an OS protocol handler can run code
    function navigateTo(raw, replaceEntry) {
      if (!hasOpaqueScheme(raw)) {
        navigate(new global.URL(raw, current().href), replaceEntry);
      } else if (/^(mailto|tel|sms):/i.test(raw) && typeof global.__ract_open_external === "function") {
        global.__ract_open_external(raw);
      }
    }

    class Location {
      constructor() { throw new TypeError("Illegal constructor"); }
      get href() { return current().href; }
      set href(value) { this.assign(value); }
      get origin() { return current().origin; }
      get protocol() { return current().protocol; }
      set protocol(value) { navigate(rebuild({ protocol: String(value).replace(/:.*$/, "") + ":" })); }
      get host() { return current().host; }
      set host(value) { navigate(rebuild({ host: String(value) })); }
      get hostname() { return current().hostname; }
      set hostname(value) { navigate(rebuild({ host: String(value) + (current().port ? ":" + current().port : "") })); }
      get port() { return current().port; }
      set port(value) { navigate(rebuild({ host: current().hostname + (String(value) ? ":" + String(value) : "") })); }
      get pathname() { return current().pathname; }
      set pathname(value) {
        // shortcut: only ? and # are percent-encoded in a set pathname; a browser encodes the other unsafe characters too
        const path = String(value);
        navigate(rebuild({ pathname: (path[0] === "/" ? path : "/" + path).replace(/[?#]/g, c => (c === "?" ? "%3F" : "%23")) }));
      }
      get search() { return current().search; }
      set search(value) { const text = String(value); navigate(rebuild({ search: text === "" || text[0] === "?" ? text : "?" + text })); }
      get hash() { return current().hash; }
      set hash(value) { const text = String(value); navigate(rebuild({ hash: text === "" || text[0] === "#" ? text : "#" + text })); }
      get ancestorOrigins() { return []; }
      assign(url) { navigateTo(String(url), false); }
      replace(url) { navigateTo(String(url), true); }
      reload() { reloadPage(); }
      toString() { return this.href; }
      valueOf() { return this.href; }
    }

    class History {
      constructor() { throw new TypeError("Illegal constructor"); }
      get length() { return entries.length; }
      get state() { return entries[index].state; }
      get scrollRestoration() { return scrollRestoration; }
      set scrollRestoration(value) {
        const text = String(value);
        if (text !== "auto" && text !== "manual") throw new TypeError("Failed to set 'scrollRestoration' on 'History': the value must be 'auto' or 'manual'.");
        scrollRestoration = text;
      }
      pushState(state, _title, url) {
        if (global.__ract_debug && typeof console !== "undefined") console.log("[RACT_DEBUG][HISTORY] pushState", url);
        const next = updateLoc(url, "pushState");
        const copy = global.structuredClone(state); // throws DataCloneError before the stack changes
        entries.splice(index + 1);
        entries.push({ url: next, state: copy });
        index = entries.length - 1;
      }
      replaceState(state, _title, url) {
        if (global.__ract_debug && typeof console !== "undefined") console.log("[RACT_DEBUG][HISTORY] replaceState", url);
        const next = updateLoc(url, "replaceState");
        entries[index] = { url: next, state: global.structuredClone(state) };
      }
      back() { traverse(-1); }
      forward() { traverse(1); }
      go(delta) { traverse(Math.trunc(Number(delta)) || 0); }
    }

    // onpopstate and onhashchange. The first time a handler is set it becomes one listener, so it runs in the
    // order the listeners were added, as a browser does.
    for (const type of ["popstate", "hashchange"]) {
      let handler = null;
      let attached = false;
      Object.defineProperty(global, "on" + type, {
        configurable: true,
        get() { return handler; },
        set(value) {
          handler = typeof value === "function" ? value : null;
          if (handler && !attached) {
            attached = true;
            global.addEventListener(type, event => { if (handler) handler.call(global, event); });
          }
        },
      });
    }

    // Browsers make the Location members own properties of the instance, so spreading or Object.assign copies them.
    const locationObject = Object.create(Location.prototype);
    for (const key of Object.getOwnPropertyNames(Location.prototype)) {
      if (key !== "constructor") Object.defineProperty(locationObject, key, { ...Object.getOwnPropertyDescriptor(Location.prototype, key), enumerable: true });
    }
    global.Location = Location;
    global.History = History;
    global.location = locationObject;
    global.history = Object.create(History.prototype);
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
  // Reads go through getters so each one counts in __ract_viewport_reads (see runtime.js).
  Object.defineProperty(global, "innerWidth", {
    configurable: true,
    enumerable: true,
    get() { global.__ract_viewport_reads++; return Math.round(viewportWidth); },
  });
  Object.defineProperty(global, "innerHeight", {
    configurable: true,
    enumerable: true,
    get() { global.__ract_viewport_reads++; return Math.round(viewportHeight); },
  });
  global.__ract_set_viewport = function (width, height, scale) {
    global.__ract_full_frame();
    const changed = width !== viewportWidth || height !== viewportHeight;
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
        // Libraries that read currentScript (Prism, for one) go straight on to the
        // attribute methods, so the stand-in has to carry the whole element surface.
        const attrs = {};
        return {
          tagName: "SCRIPT",
          nodeName: "SCRIPT",
          nodeType: 1,
          src: (global.location && global.location.href) || "http://localhost/",
          dataset: {},
          parentNode: null,
          getAttribute: function (name) {
            const key = String(name).toLowerCase();
            if (key === "src") return this.src;
            return Object.prototype.hasOwnProperty.call(attrs, key) ? attrs[key] : null;
          },
          setAttribute: function (name, value) { attrs[String(name).toLowerCase()] = String(value); },
          removeAttribute: function (name) { delete attrs[String(name).toLowerCase()]; },
          hasAttribute: function (name) { return this.getAttribute(name) !== null; },
          addEventListener: function () {},
          removeEventListener: function () {},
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
  // CSSOM serialize-an-identifier, which selector-building code relies on.
  if (!global.CSS.escape) {
    global.CSS.escape = function (value) {
      const str = String(value);
      let out = "";
      for (let i = 0; i < str.length; i++) {
        const code = str.charCodeAt(i);
        const ch = str.charAt(i);
        if (code === 0) out += "\uFFFD";
        else if ((code >= 1 && code <= 31) || code === 127 ||
                 (i === 0 && code >= 48 && code <= 57) ||
                 (i === 1 && code >= 48 && code <= 57 && str.charCodeAt(0) === 45)) {
          out += "\\" + code.toString(16) + " ";
        } else if (i === 0 && str.length === 1 && code === 45) out += "\\" + ch;
        else if (code >= 128 || code === 45 || code === 95 || (code >= 48 && code <= 57) ||
                 (code >= 65 && code <= 90) || (code >= 97 && code <= 122)) out += ch;
        else out += "\\" + ch;
      }
      return out;
    };
  }
  if (!global.SVGFEColorMatrixElement) global.SVGFEColorMatrixElement = { SVG_FECOLORMATRIX_TYPE_SATURATE: 2 };
})(globalThis);
