// Ract Pure-JS Runtime (runs inside boa_engine, zero WebView)
(function (global) {
  const componentStore = new Map();
  const inputValues = new Map();
  let renderedInputs = new Set();
  let renderedStyles = [];
  let activeHooks = [];
  let hookCursor = 0;
  let pendingEffects = [];
  let rootComponent = null;
  let callbacks = [];
  const reportedSuspensions = new WeakSet();

  global.__ract_dirty = true;

  function registerCallback(fn) {
    const id = callbacks.length;
    callbacks.push(fn);
    return id;
  }

  global.__ract_invoke_cb = function (id, arg, redraw = true) {
    const fn = callbacks[id];
    if (typeof fn === "function") {
      fn(arg);
      if (redraw) global.__ract_dirty = true;
    }
  };

  function useState(initial) {
    const hooks = activeHooks;
    const idx = hookCursor++;
    if (idx >= hooks.length) {
      const initVal = typeof initial === "function" ? initial() : initial;
      const slot = {
        val: initVal,
        set: function (next) {
          const prev = slot.val;
          const nextVal = typeof next === "function" ? next(prev) : next;
          if (!Object.is(prev, nextVal)) {
            slot.val = nextVal;
            global.__ract_dirty = true;
          }
        },
      };
      hooks.push(slot);
    }
    return [hooks[idx].val, hooks[idx].set];
  }

  function useReducer(reducer, initialArg, init) {
    const [state, setState] = useState(function () {
      return typeof init === "function" ? init(initialArg) : initialArg;
    });
    const dispatch = useCallback(function (action) {
      setState(function (prev) {
        return reducer(prev, action);
      });
    }, []);
    return [state, dispatch];
  }

  function useRef(initial) {
    const hooks = activeHooks;
    const idx = hookCursor++;
    if (idx >= hooks.length) {
      hooks.push({ current: initial });
    }
    return hooks[idx];
  }

  function depsChanged(prev, next) {
    if (!prev || !next) return true;
    if (prev.length !== next.length) return true;
    for (let i = 0; i < prev.length; i++) {
      if (prev[i] !== next[i]) return true;
    }
    return false;
  }

  function useMemo(factory, deps) {
    const hooks = activeHooks;
    const idx = hookCursor++;
    if (idx >= hooks.length) {
      const val = factory();
      hooks.push({ deps, val });
      return val;
    }
    const slot = hooks[idx];
    if (depsChanged(slot.deps, deps)) {
      slot.deps = deps;
      slot.val = factory();
    }
    return slot.val;
  }

  function useMemoCache(size) {
    const sentinel = Symbol.for("react.memo_cache_sentinel");
    const ref = useRef(null);
    if (ref.current === null) {
      const arr = new Array(size);
      for (let i = 0; i < size; i++) arr[i] = sentinel;
      ref.current = arr;
    }
    return ref.current;
  }

  function useCallback(fn, deps) {
    return useMemo(function () { return fn; }, deps);
  }

  let nextIdCounter = 1;
  function useId() {
    const ref = useRef(null);
    if (ref.current === null) {
      ref.current = ":ract-" + (nextIdCounter++) + ":";
    }
    return ref.current;
  }

  function useSyncExternalStore(subscribe, getSnapshot) {
    const value = getSnapshot();
    const [, rerender] = useState(0);
    const snapshot = useRef({ value, getSnapshot });
    snapshot.current = { value, getSnapshot };
    useEffect(function () {
      const check = function () {
        const current = snapshot.current;
        if (!Object.is(current.value, current.getSnapshot())) {
          rerender(function (version) { return version + 1; });
        }
      };
      const unsub = subscribe(check);
      check();
      return typeof unsub === "function" ? unsub : undefined;
    }, [subscribe]);
    return value;
  }

  function useEffectEvent(fn) {
    const ref = useRef(fn);
    ref.current = fn;
    return useCallback(function () {
      return ref.current.apply(this, arguments);
    }, []);
  }

  function useOptimistic(passthrough, reducer) {
    const [opt, setOpt] = useState(passthrough);
    const addOptimistic = useCallback(function (action) {
      setOpt(function (prev) {
        return typeof reducer === "function" ? reducer(prev, action) : action;
      });
    }, []);
    return [passthrough !== undefined ? passthrough : opt, addOptimistic];
  }

  function useImperativeHandle(ref, createHandle, deps) {
    useEffect(function () {
      if (typeof ref === "function") {
        ref(createHandle());
      } else if (ref && typeof ref === "object") {
        ref.current = createHandle();
      }
    }, deps);
  }

  function createRef() {
    return { current: null };
  }

  const watchedPromises = typeof WeakSet === "function" ? new WeakSet() : null;
  function trackSuspensePromise(p) {
    if (!p || typeof p.then !== "function") return;
    if (watchedPromises) {
      if (watchedPromises.has(p)) return;
      watchedPromises.add(p);
    }
    p.then(
      function (v) { p._ractStatus = "fulfilled"; p._ractValue = v; global.__ract_dirty = true; },
      function (e) { p._ractStatus = "rejected"; p._ractReason = e; global.__ract_dirty = true; }
    );
  }

  function use(resource) {
    if (resource && typeof resource === "object" && resource.$$typeof === "ract.context") {
      return resource._current;
    }
    if (resource && typeof resource.then === "function") {
      if (resource._ractStatus === "fulfilled") return resource._ractValue;
      if (resource._ractStatus === "rejected") throw resource._ractReason;
      trackSuspensePromise(resource);
      throw resource;
    }
    return resource;
  }

  function Suspense(props) {
    return props && props.children !== undefined ? props.children : null;
  }

  function lazy(loader) {
    let modulePromise;
    return function LazyWrapper(props) {
      if (!modulePromise) modulePromise = Promise.resolve().then(loader);
      const mod = use(modulePromise);
      return createElement(mod.default, props);
    };
  }

  function Component(props) {
    this.props = props || {};
    this.state = {};
  }
  Component.prototype.isReactComponent = {};
  Component.prototype.setState = function (partial) {
    const next = typeof partial === "function" ? partial(this.state, this.props) : partial;
    this.state = Object.assign({}, this.state, next);
    global.__ract_dirty = true;
  };
  Component.prototype.forceUpdate = function () {
    global.__ract_dirty = true;
  };
  Component.prototype.render = function () {
    return null;
  };

  function useEffect(effect, deps) {
    const hooks = activeHooks;
    const idx = hookCursor++;
    if (idx >= hooks.length) {
      hooks.push({ deps: undefined, cleanup: null });
    }
    const slot = hooks[idx];
    if (depsChanged(slot.deps, deps)) {
      pendingEffects.push({ slot, effect, deps });
    }
  }

  function flattenChildren(arr, out) {
    for (let i = 0; i < arr.length; i++) {
      const c = arr[i];
      if (c === null || c === undefined || c === false || c === true) continue;
      if (Array.isArray(c)) {
        flattenChildren(c, out);
      } else if (typeof c === "string" || typeof c === "number") {
        out.push({ type: "__text__", props: { value: String(c) }, children: [] });
      } else {
        out.push(c);
      }
    }
  }

  const Fragment = "__fragment__";

  function createElement(type, props) {
    const rawChildren = [];
    if (arguments.length > 2) {
      for (let i = 2; i < arguments.length; i++) {
        rawChildren.push(arguments[i]);
      }
    } else if (props && props.children !== undefined) {
      rawChildren.push(props.children);
    }
    const children = [];
    flattenChildren(rawChildren, children);

    const safeProps = props ? Object.assign({}, props) : {};
    if (children.length > 0 && safeProps.children === undefined) {
      safeProps.children = children.length === 1 ? children[0] : children;
    }

    if (typeof type === "function" || (typeof type === "object" && type !== null && type.$$typeof === "ract.context")) {
      return { type: type, props: safeProps, children: children };
    }

    if (safeProps.ref && typeof safeProps.ref === "object" && String(type) === "input" && safeProps.type === "file") {
      const fileOnChange = safeProps.onChange;
      safeProps.ref.current = {
        click: function () {
          if (typeof global.__ract_pick_image_file === "function") {
            const file = global.__ract_pick_image_file();
            if (file && typeof fileOnChange === "function") {
              fileOnChange({
                target: {
                  files: [file],
                  value: "",
                },
              });
            }
          }
        },
      };
      delete safeProps.ref;
    }

    if (safeProps.ref && (String(type) === "input" || String(type) === "textarea") && safeProps.type !== "file") {
      const refArg = safeProps.ref;
      let inputEl = (typeof refArg === "object" && refArg.current && refArg.current.__ractInput) ? refArg.current : null;
      if (!inputEl) {
        const initVal = safeProps.value !== undefined ? String(safeProps.value) : (safeProps.defaultValue !== undefined ? String(safeProps.defaultValue) : "");
        inputEl = {
          __ractInput: true,
          _val: initVal,
          get value() { return this._val; },
          set value(v) {
            const s = String(v == null ? "" : v);
            if (this._val !== s) {
              this._val = s;
              global.__ract_dirty = true;
            }
          },
          focus: function () {},
          blur: function () {},
          select: function () {},
          setSelectionRange: function () {},
        };
      }
      if (safeProps.value !== undefined) {
        inputEl._val = String(safeProps.value);
      } else if (inputEl._val !== "") {
        safeProps.value = inputEl._val;
      }
      if (typeof refArg === "function") {
        refArg(inputEl);
      } else if (typeof refArg === "object") {
        refArg.current = inputEl;
      }
      safeProps.__ractExistingRef = inputEl;
      delete safeProps.ref;
    }

    const ceRef = safeProps.contentEditable && safeProps.ref && typeof safeProps.ref === "object"
      ? safeProps.ref
      : null;
    if (ceRef) {
      if (!ceRef.current) {
        ceRef.current = {
          innerHTML: "",
          focus: function () {},
          querySelectorAll: function () { return []; },
        };
      }
      safeProps.__ceRef = ceRef;
      delete safeProps.ref;
    }

    return { type: String(type), props: safeProps, children };
  }

  function bindHostEvents(type, safeProps) {
    const ceRef = safeProps.__ceRef;
    // Register callbacks for the current render, including reused elements.
    const eventKeys = ["onClick", "onPress", "onChangeText", "onChange", "onInput"];
    for (let k = 0; k < eventKeys.length; k++) {
      const key = eventKeys[k];
      const fn = safeProps[key];
      const fragmentLink = key === "onClick" && type === "a" &&
        typeof safeProps.href === "string" && safeProps.href.startsWith("#") &&
        (!safeProps.target || safeProps.target === "_self") && safeProps.download == null;
      if (typeof fn === "function" || fragmentLink) {
        if (key === "onChange") {
          safeProps.__onChangeId = registerCallback(function (val) {
            fn({ target: { value: val, checked: val === true || val === "true" } });
          });
        } else if (key === "onInput") {
          safeProps.__onChangeId = registerCallback(function (val) {
            if (ceRef && ceRef.current) {
              ceRef.current.innerHTML = val;
            }
            fn({ target: { value: val } });
          });
        } else if (key === "onChangeText") {
          safeProps.__onChangeId = registerCallback(fn);
        } else {
          safeProps.__onClickId = registerCallback(function (bounds) {
            const target = {
              tagName: String(type).toUpperCase(),
              ownerDocument: global.document,
              isConnected: true,
              contains(node) { return node === this; },
              getAttribute(name) { return safeProps[name] == null ? null : String(safeProps[name]); },
              hasAttribute(name) { return safeProps[name] != null; },
              focus() {},
              getBoundingClientRect() {
                const [x, y, width, height] = bounds ?? [0, 0, 0, 0];
                return { x, y, width, height, left: x, top: y, right: x + width, bottom: y + height };
              },
            };
            const event = new global.Event(key === "onPress" ? "press" : "click", { bubbles: true, cancelable: true });
            Object.assign(event, {
              target, currentTarget: target, button: 0, detail: 0, pointerType: "",
              ctrlKey: false, altKey: false, shiftKey: false, metaKey: false,
            });
            event.nativeEvent = event;
            if (typeof fn === "function") fn(event);
            if (fragmentLink && !event.defaultPrevented) {
              const oldURL = global.location.href;
              const href = new global.URL(safeProps.href, oldURL).href;
              if (href !== oldURL) {
                global.history.pushState(null, "", href);
                const popstate = new global.Event("popstate");
                popstate.state = global.history.state;
                global.dispatchEvent(popstate);
                const hashchange = new global.Event("hashchange");
                Object.assign(hashchange, { oldURL, newURL: href });
                global.dispatchEvent(hashchange);
              }
            }
          });
        }
        delete safeProps[key];
      }
    }

  }

  function expandNode(vnode, path) {
    if (vnode === null || vnode === undefined || vnode === false || vnode === true) {
      return null;
    }
    if (typeof vnode === "string" || typeof vnode === "number") {
      return { type: "__text__", props: { value: String(vnode) }, children: [] };
    }
    if (Array.isArray(vnode)) {
      const out = [];
      for (let i = 0; i < vnode.length; i++) {
        const exp = expandNode(vnode[i], path + "[" + i + "]");
        if (exp !== null) out.push(exp);
      }
      return { type: "__fragment__", props: {}, children: out };
    }
    if (typeof vnode.type === "object" && vnode.type !== null && vnode.type.$$typeof === "ract.context") {
      const ctx = vnode.type;
      const prev = ctx._current;
      ctx._current = vnode.props.value;
      try {
        return expandNode(vnode.props.children, path + ".ctx");
      } finally {
        ctx._current = prev;
      }
    }
    if (vnode.type === Suspense) {
      const effectCount = pendingEffects.length;
      const styleCount = renderedStyles.length;
      try {
        return expandNode(vnode.props ? vnode.props.children : null, path + ".suspense");
      } catch (e) {
        if (e && typeof e.then === "function") {
          pendingEffects.length = effectCount;
          renderedStyles.length = styleCount;
          trackSuspensePromise(e);
          const fb = vnode.props && vnode.props.fallback !== undefined ? vnode.props.fallback : null;
          return expandNode(fb, path + ".fallback");
        }
        throw e;
      }
    }
    if (typeof vnode.type === "function") {
      if (vnode.type._ractContext) {
        const ctx = vnode.type._ractContext;
        const prev = ctx._current;
        ctx._current = vnode.props.value;
        try {
          return expandNode(vnode.props.children, path + ".ctx");
        } finally {
          ctx._current = prev;
        }
      }
      const vkey = vnode.props && vnode.props.key !== undefined ? String(vnode.props.key) : "";
      let entry = componentStore.get(path);
      if (!entry || entry.type !== vnode.type || entry.key !== vkey) {
        if (entry) {
          for (let h = 0; h < entry.hooks.length; h++) {
            const slot = entry.hooks[h];
            if (slot && typeof slot.cleanup === "function") {
              try { slot.cleanup(); } catch (_) {}
            }
          }
        }
        entry = { type: vnode.type, key: vkey, hooks: [] };
        componentStore.set(path, entry);
      }
      const prevHooks = activeHooks;
      const prevCursor = hookCursor;
      activeHooks = entry.hooks;
      hookCursor = 0;
      let rendered;
      try {
        if (vnode.type.prototype && vnode.type.prototype.isReactComponent) {
          if (!entry.instance) {
            entry.instance = new vnode.type(vnode.props || {});
          } else {
            entry.instance.props = vnode.props || {};
          }
          rendered = entry.instance.render();
        } else {
          rendered = vnode.type(vnode.props || {});
        }
      } catch (error) {
        if (global.__ract_debug && error && typeof error.then === "function" &&
            !reportedSuspensions.has(vnode.type)) {
          reportedSuspensions.add(vnode.type);
          const name = vnode.type.displayName || vnode.type.name || "(anonymous)";
          console.log("[RACT_DEBUG][SUSPENSE]", name, path);
        }
        throw error;
      } finally {
        activeHooks = prevHooks;
        hookCursor = prevCursor;
      }
      return expandNode(rendered, path + ".c");
    }
    if (vnode.type === "style") {
      const text = vnode.props?.dangerouslySetInnerHTML?.__html ??
        (vnode.children || []).map(child => child.props?.value ?? "").join("");
      const media = vnode.props?.media;
      renderedStyles.push(media ? `@media ${media} {\n${text}\n}` : String(text));
      return null;
    }
    const expandedChildren = [];
    if (vnode.children) {
      for (let i = 0; i < vnode.children.length; i++) {
        const exp = expandNode(vnode.children[i], path + "." + i);
        if (exp !== null) expandedChildren.push(exp);
      }
    }
    let props = { ...vnode.props };
    bindHostEvents(vnode.type, props);
    if ((vnode.type === "input" && !["checkbox", "radio", "file"].includes(props.type))
        || vnode.type === "textarea") {
      const inputKey = path + ":" + (props.key ?? "");
      renderedInputs.add(inputKey);
      const uncontrolled = props.value == null;
      if (uncontrolled && !inputValues.has(inputKey)) {
        inputValues.set(inputKey, String(props.defaultValue ?? ""));
      }
      const value = uncontrolled ? inputValues.get(inputKey) : String(props.value);
      props = { ...props, value };
      if (uncontrolled) {
        const onChange = callbacks[props.__onChangeId];
        props.__onChangeId = registerCallback(next => {
          inputValues.set(inputKey, String(next));
          onChange?.(next);
        });
      }
      if (typeof props.onKeyDown === "function") {
        props.__onKeyDownId = registerCallback(key => {
          const target = { value };
          props.onKeyDown({ key, target, currentTarget: target });
          if (uncontrolled && target.value !== value) inputValues.set(inputKey, String(target.value));
        });
      }
    }
    return { type: vnode.type, props, children: expandedChildren };
  }

  const StyleSheet = {
    create: function (styles) {
      return styles;
    },
  };

  function makeNativeComponent(nativeTag) {
    return function (props) {
      const args = [nativeTag, props];
      if (props && props.children) {
        args.push(props.children);
      }
      return createElement.apply(null, args);
    };
  }

  global.__ract_set_root = function (comp) {
    rootComponent = comp;
    global.__ract_dirty = true;
  };

  let hostNodes = new Map();
  const hostGeometry = new WeakMap();

  const rectValues = new WeakMap();
  class DOMRectReadOnly {
    constructor(x = 0, y = 0, width = 0, height = 0) {
      rectValues.set(this, [Number(x), Number(y), Number(width), Number(height)]);
    }
    get x() { return rectValues.get(this)[0]; }
    get y() { return rectValues.get(this)[1]; }
    get width() { return rectValues.get(this)[2]; }
    get height() { return rectValues.get(this)[3]; }
    get left() { return Math.min(this.x, this.x + this.width); }
    get top() { return Math.min(this.y, this.y + this.height); }
    get right() { return Math.max(this.x, this.x + this.width); }
    get bottom() { return Math.max(this.y, this.y + this.height); }
    toJSON() {
      const { x, y, width, height, left, top, right, bottom } = this;
      return { x, y, width, height, left, top, right, bottom };
    }
    static fromRect({ x, y, width, height } = {}) {
      return new DOMRectReadOnly(x, y, width, height);
    }
  }
  global.DOMRectReadOnly = DOMRectReadOnly;

  function rectFromBounds(bounds) { return new DOMRectReadOnly(bounds[0], bounds[1], bounds[2], bounds[3]); }

  function contentRect(bounds) {
    const [, , width, height, top, right, bottom, left, borderTop, borderRight, borderBottom, borderLeft] = bounds;
    return new DOMRectReadOnly(left, top,
      Math.max(0, width - left - right - borderLeft - borderRight),
      Math.max(0, height - top - bottom - borderTop - borderBottom));
  }

  function hostEvents(host) {
    const listeners = new Map();
    host.addEventListener = (type, listener) => {
      if (!listener) return;
      if (!listeners.has(type)) listeners.set(type, new Set());
      listeners.get(type).add(listener);
    };
    host.removeEventListener = (type, listener) => listeners.get(type)?.delete(listener);
    host.dispatchEvent = event => {
      const registered = listeners.get(event.type);
      for (const listener of Array.from(registered ?? [])) {
        if (!registered.has(listener)) continue;
        if (typeof listener === "function") listener.call(host, event);
        else listener.handleEvent?.(event);
      }
      return !event.defaultPrevented;
    };
  }

  class ResizeObserver {
    constructor(callback) {
      if (typeof callback !== "function") throw new TypeError("Expected a resize callback");
      this.callback = callback;
      this.targets = new Map();
    }
    observe(target, options = {}) {
      if (!target || typeof target !== "object") throw new TypeError("Expected a Ract DOM element");
      const geometry = hostGeometry.get(target);
      if (!geometry) return;
      const box = options.box ?? "content-box";
      if (this.targets.get(target)?.box === box) return;
      this.targets.set(target, { box, size: null });
      geometry.observers.add(this);
      global.__ract_dirty = true;
      this.schedule();
    }
    unobserve(target) {
      hostGeometry.get(target)?.observers.delete(this);
      this.targets.delete(target);
    }
    disconnect() {
      for (const target of this.targets.keys()) this.unobserve(target);
    }
    schedule() {
      if (this.pending) return;
      this.pending = true;
      global.setTimeout(() => {
        this.pending = false;
        const entries = [];
        for (const [target, observation] of this.targets) {
          const bounds = hostGeometry.get(target).bounds;
          if (!bounds) continue;
          const content = contentRect(bounds);
          const contentSize = { inlineSize: content.width, blockSize: content.height };
          const borderSize = { inlineSize: bounds[2], blockSize: bounds[3] };
          const size = observation.box === "border-box" ? borderSize : contentSize;
          if (observation.size?.inlineSize === size.inlineSize &&
              observation.size?.blockSize === size.blockSize) continue;
          observation.size = size;
          entries.push({ target, contentRect: content,
            borderBoxSize: [borderSize], contentBoxSize: [contentSize] });
        }
        if (entries.length) this.callback(entries, this);
      }, 0);
    }
  }
  global.ResizeObserver = ResizeObserver;
  global.__ract_layout_edges = element => hostGeometry.get(element)?.bounds?.slice(4);

  function setHostRef(ref, value) {
    if (typeof ref === "function") ref(value);
    else if (ref && typeof ref === "object") ref.current = value;
  }

  function commitHostNodes(tree) {
    const next = new Map();
    const attach = [];
    function visit(node, path, parent) {
      if (!node || node.type === "__text__") return;
      if (node.type !== "__fragment__") {
        const props = node.props;
        const key = path + ":" + node.type + ":" + (props.key ?? "");
        let record = hostNodes.get(key);
        if (!record || (props.__ractExistingRef && props.__ractExistingRef !== record.host)) {
          const host = props.__ractExistingRef ?? {};
          record = { host, bounds: null, observers: new Set(), ref: null, attributes: new Map() };
          hostGeometry.set(host, record);
          hostEvents(host);
          Object.assign(host, {
            tagName: node.type.toUpperCase(), nodeType: 1, ownerDocument: global.document,
            getBoundingClientRect() { return rectFromBounds(record.bounds ?? [0, 0, 0, 0]); },
            contains(candidate) {
              for (let current = candidate; current; current = current.parentElement) {
                if (current === host) return true;
              }
              return false;
            },
            getAttribute(name) {
              name = String(name).toLowerCase();
              if (record.attributes.has(name)) return record.attributes.get(name);
              const value = record.props[name === "class" ? "className" : name];
              return value != null ? String(value) : null;
            },
            setAttribute(name, value) { record.attributes.set(String(name).toLowerCase(), String(value)); },
            removeAttribute(name) { record.attributes.set(String(name).toLowerCase(), null); },
            hasAttribute(name) { return host.getAttribute(name) !== null; },
          });
        }
        record.props = props;
        record.host.parentElement = parent?.record.host ?? null;
        record.host.style = props.style;
        record.host.isConnected = true;
        next.set(key, record);
        const ref = props.ref;
        if (record.ref !== ref) {
          setHostRef(record.ref, null);
          record.ref = ref;
          attach.push(() => setHostRef(ref, record.host));
        }
        if (ref || props.__ractExistingRef || record.observers.size) {
          measure(node, record);
          if (parent) measure(parent.node, parent.record);
        }
        parent = { node, record };
      }
      node.children.forEach((child, index) => visit(child, path + "." + index, parent));
    }
    function measure(node, record) {
      if (node.props.__onLayoutId != null) return;
      node.props = { ...node.props, __onLayoutId: registerCallback(bounds => {
        if (record.bounds?.every((value, index) => value === bounds[index])) return;
        record.bounds = bounds;
        global.__ract_dirty = true;
        for (const observer of record.observers) observer.schedule();
      }) };
    }
    visit(tree, "root", null);
    for (const [key, record] of hostNodes) {
      if (next.get(key) === record) continue;
      record.host.isConnected = false;
      setHostRef(record.ref, null);
    }
    hostNodes = next;
    for (const apply of attach) apply();
  }

  global.__ract_render_frame = function () {
    if (!rootComponent) return null;
    activeHooks = [];
    hookCursor = 0;
    callbacks = [];
    renderedInputs = new Set();
    renderedStyles = [];
    pendingEffects = [];
    const rootVnode = typeof rootComponent === "function" ? { type: rootComponent, props: {}, children: [] } : rootComponent;
    global.__ract_dirty = false;
    let tree;
    try {
      tree = expandNode(rootVnode, "root");
    } catch (error) {
      if (!error || typeof error.then !== "function") throw error;
      trackSuspensePromise(error);
      return null;
    }
    for (const key of inputValues.keys()) {
      if (!renderedInputs.has(key)) inputValues.delete(key);
    }
    commitHostNodes(tree);
    global.__ract_rendered_styles = renderedStyles.join("\n");
    for (let i = 0; i < pendingEffects.length; i++) {
      const item = pendingEffects[i];
      try {
        item.slot.deps = item.deps;
        if (typeof item.slot.cleanup === "function") {
          item.slot.cleanup();
          item.slot.cleanup = null;
        }
        const cleanup = item.effect();
        if (typeof cleanup === "function") {
          item.slot.cleanup = cleanup;
        } else if (cleanup && typeof cleanup.catch === "function") {
          cleanup.catch(function (e) {
            if (typeof console !== "undefined") console.error("EFFECT_REJECT:", e && e.stack ? e.stack : String(e));
          });
        }
      } catch (e) {
        if (typeof console !== "undefined") console.error("EFFECT_THROW:", e && e.message ? e.message : String(e), e && e.stack ? e.stack : "");
      }
    }
    return tree;
  };

  const cmdCallbacks = new Map();
  let nextCmdId = 1;
  global.__ract_resolve_command = function (id, ok, val) {
    const entry = cmdCallbacks.get(id);
    if (!entry) return;
    cmdCallbacks.delete(id);
    if (ok) entry.resolve(val);
    else entry.reject(new Error(String(val)));
    global.__ract_dirty = true;
  };

  global.Ract = {
    invokeSync(cmd, payload) {
      return global.__ract_invoke_sync(String(cmd), payload);
    },
    invoke(cmd, payload) {
      return new Promise(function (resolve, reject) {
        const id = nextCmdId++;
        cmdCallbacks.set(id, { resolve, reject });
        try {
          global.__ract_invoke_async(String(cmd), payload, id);
        } catch (e) {
          cmdCallbacks.delete(id);
          reject(e);
        }
      });
    },
    createElement,
    Fragment,
    Suspense,
    lazy,
    use,
    Component,
    PureComponent: Component,
    createRef,
    useState,
    useReducer,
    useEffect,
    useLayoutEffect: useEffect,
    useInsertionEffect: useEffect,
    useMemo,
    useMemoCache,
    useCallback,
    useRef,
    useId,
    useSyncExternalStore,
    useEffectEvent,
    useOptimistic,
    useImperativeHandle,
    StyleSheet,
    View: makeNativeComponent("View"),
    Text: makeNativeComponent("Text"),
    Pressable: makeNativeComponent("Pressable"),
    ScrollView: makeNativeComponent("ScrollView"),
    TextInput: makeNativeComponent("TextInput"),
    Image: makeNativeComponent("Image"),
  };
  if (!global.React) {
    global.React = global.Ract;
  }
})(globalThis);
