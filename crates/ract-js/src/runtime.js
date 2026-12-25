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
  // Bumped per frame; components not reached in the latest frame are unmounted (see pruneComponents).
  let renderGen = 0;
  // Why the next frame is wanted. A frame re-renders only the components that asked for it by their own state update
  // (markStateDirty) or by a box they read that moved (markBoxMoved), and expands the rest of the tree from the elements
  // of the last frame. Any other request (a DOM write, an event, a viewport change) renders the whole tree, as does a
  // frame that no state update asked for.
  let fullRequest = false;
  let ownedRequest = false;
  let fullRender = true;
  // The component whose hooks are rendering, so a state update marks its owner.
  let currentEntry = null;
  // The value each context provider gave at its path in the last frame.
  const providedAt = new Map();
  // The root element, kept while the root component is the same, so the root can skip its render.
  let rootVnodeOf = null;
  let rootVnode = null;

  // Frame dirtiness is an accessor, so a write that means the tree changed also bumps mutationGen, which geometry
  // reads compare against. Repaint-only writes use markFrameDirty, and a commit's own bookkeeping does not count.
  let dirtyFlag = false;
  let mutationGen = 0;
  let committing = false;
  let lastCommitGen = 0;
  let rendering = false;
  // A DOM write made while a frame renders (by an effect or a render body) changes the host tree after that frame's
  // commit. The frame commits again before it returns, so the write shows in that frame; React does not render again.
  // Only React state (markStateDirty) and writes outside a render ask for another frame.
  let frameWrites = false;
  // While the refs and effects of a frame run, its tree is committed and may be laid out for what they read (see
  // layOutCommit). A state update made by a ref or a layout effect renders again before the frame is shown, as in React.
  let settling = false;
  let layoutPhase = false;
  let layoutUpdate = false;
  // Renders of one frame at most. An update left over asks for the next frame.
  const MAX_FRAME_RENDERS = 4;
  let frameTree = null;
  let committedRoot = null;
  const askFrame = value => {
    if (value && rendering) {
      if (!committing) {
        mutationGen++;
        frameWrites = true;
      }
      return;
    }
    dirtyFlag = Boolean(value);
    if (dirtyFlag && !committing) mutationGen++;
    if (dirtyFlag) fullRequest = true;
  };
  Object.defineProperty(global, "__ract_dirty", {
    configurable: true,
    enumerable: true,
    get() { return dirtyFlag; },
    set(value) { askFrame(value); },
  });
  // A state update marks its owner (a component entry), so the frame renders that component alone. No owner means the
  // whole tree renders.
  const markStateDirty = owner => {
    dirtyFlag = true;
    if (!committing) mutationGen++;
    if (layoutPhase) layoutUpdate = true;
    if (owner) {
      owner.dirty = true;
      ownedRequest = true;
    } else {
      fullRequest = true;
    }
  };
  const markFrameDirty = () => { dirtyFlag = true; fullRequest = true; };
  global.__ract_dirty = true;
  // Counts reads of the viewport (dom_shim.js) and of geometry (boundsOf). A resize may skip the render only while it
  // has not moved since the render began (see run_engine_loop in ract-dom).
  global.__ract_viewport_reads = 0;
  // A viewport change renders the whole tree: a component may read the size in its render with no state of its own. The
  // boxes measured before are those of the old size.
  global.__ract_full_frame = function () { fullRequest = true; mutationGen++; };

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
      const owner = currentEntry;
      const slot = {
        val: initVal,
        set: function (next) {
          const prev = slot.val;
          const nextVal = typeof next === "function" ? next(prev) : next;
          if (!Object.is(prev, nextVal)) {
            slot.val = nextVal;
            markStateDirty(owner);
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
    function LazyWrapper(props, ref) {
      if (!modulePromise) modulePromise = Promise.resolve().then(loader);
      const mod = use(modulePromise);
      return createElement(mod.default, ref ? Object.assign({}, props, { ref }) : props);
    }
    LazyWrapper.__ractRender = LazyWrapper;
    return LazyWrapper;
  }

  function Component(props) {
    this.props = props || {};
    this.state = {};
  }
  Component.prototype.isReactComponent = {};
  Component.prototype.setState = function (partial, callback) {
    const next = typeof partial === "function" ? partial(this.state, this.props) : partial;
    if (next != null) this.state = Object.assign({}, this.state, next);
    if (typeof callback === "function") (this.__ractAfterUpdate || (this.__ractAfterUpdate = [])).push(callback);
    this.__ractForce = true;
    markStateDirty(instanceEntry.get(this));
  };
  Component.prototype.forceUpdate = function (callback) {
    if (typeof callback === "function") (this.__ractAfterUpdate || (this.__ractAfterUpdate = [])).push(callback);
    this.__ractForce = true;
    markStateDirty(instanceEntry.get(this));
  };
  Component.prototype.render = function () {
    return null;
  };

  const instanceEntry = new WeakMap();

  // findDOMNode: the first host the component's last expansion produced.
  function findDOMNode(target) {
    if (target == null) return null;
    if (target.nodeType) return target;
    const entry = instanceEntry.get(target);
    let node = entry ? entry.out : null;
    while (node && node.type === "__fragment__") node = node.children[0];
    if (!node || node.type === "__text__" || node.slot == null) return null;
    const record = hostNodes.get(node.slot + ":" + node.type);
    return record ? record.host : null;
  }

  function PureComponent(props) {
    Component.call(this, props);
  }
  PureComponent.prototype = Object.create(Component.prototype);
  PureComponent.prototype.constructor = PureComponent;
  PureComponent.prototype.isPureReactComponent = true;

  function shallowEqual(a, b) {
    if (Object.is(a, b)) return true;
    if (!a || !b || typeof a !== "object" || typeof b !== "object") return false;
    const ka = Object.keys(a);
    if (ka.length !== Object.keys(b).length) return false;
    for (const k of ka) {
      if (!Object.prototype.hasOwnProperty.call(b, k) || !Object.is(a[k], b[k])) return false;
    }
    return true;
  }

  // Class components run on the hook slots of their entry, so lifecycles ride on useLayoutEffect:
  // mount/unmount on a [] effect, didUpdate and setState callbacks on an every-commit effect.
  function renderClass(entry, Ctor, props, ref) {
    let inst = entry.instance;
    const mounting = !inst;
    if (mounting) {
      inst = entry.instance = new Ctor(props);
      if (inst.state == null) inst.state = {};
      instanceEntry.set(inst, entry);
    }
    const prevProps = mounting ? props : inst.props;
    const prevState = mounting ? inst.state : entry.committedState;
    if (typeof Ctor.getDerivedStateFromProps === "function") {
      const derived = Ctor.getDerivedStateFromProps(props, inst.state);
      if (derived != null) inst.state = Object.assign({}, inst.state, derived);
    }
    const nextContext = Ctor.contextType ? Ctor.contextType._current : inst.context;
    let skip = false;
    const forced = inst.__ractForce === true;
    if (!mounting && !forced) {
      if (typeof inst.shouldComponentUpdate === "function") {
        skip = inst.shouldComponentUpdate(props, inst.state, nextContext) === false;
      } else if (inst.isPureReactComponent) {
        skip = shallowEqual(prevProps, props) && shallowEqual(prevState, inst.state);
      }
    }
    inst.__ractForce = false;
    inst.props = props;
    inst.context = nextContext;
    const rendered = skip ? entry.lastRendered : inst.render();
    entry.lastRendered = rendered;
    const state = inst.state;
    // Ract re-expands the whole tree on any dirty frame, so "re-rendered" alone says little:
    // didUpdate fires when this component's inputs actually changed.
    const changed = forced || !shallowEqual(prevState, state) || !shallowEqual(prevProps, props);
    useLayoutEffect(function () {
      if (typeof inst.componentDidMount === "function") inst.componentDidMount();
      return function () {
        if (typeof inst.componentWillUnmount === "function") inst.componentWillUnmount();
      };
    }, []);
    useLayoutEffect(function () {
      setHostRef(ref, inst);
      return function () { setHostRef(ref, null); };
    }, [ref]);
    useLayoutEffect(function () {
      if (!mounting && !skip && changed && typeof inst.componentDidUpdate === "function") {
        inst.componentDidUpdate(prevProps, prevState);
      }
      const after = inst.__ractAfterUpdate;
      if (after) {
        inst.__ractAfterUpdate = null;
        for (const cb of after) cb.call(inst);
      }
    });
    entry.committedState = state;
    return rendered;
  }

  // Error boundary: a child that throws (not a suspension) re-renders the boundary from
  // getDerivedStateFromError, and componentDidCatch runs after the commit.
  function catchInBoundary(entry, Ctor, error) {
    const inst = entry.instance;
    if (!inst || (typeof Ctor.getDerivedStateFromError !== "function" && typeof inst.componentDidCatch !== "function")) {
      return false;
    }
    if (error && typeof error.then === "function") return false;
    if (typeof Ctor.getDerivedStateFromError === "function") {
      const derived = Ctor.getDerivedStateFromError(error);
      if (derived != null) inst.state = Object.assign({}, inst.state, derived);
    }
    if (typeof inst.componentDidCatch === "function") {
      Promise.resolve().then(function () { inst.componentDidCatch(error, { componentStack: "" }); });
    }
    entry.committedState = inst.state;
    markStateDirty(entry);
    return true;
  }

  const useEffect = (effect, deps) => queueEffect(effect, deps, false);
  const useLayoutEffect = (effect, deps) => queueEffect(effect, deps, true);
  function queueEffect(effect, deps, layout) {
    const hooks = activeHooks;
    const idx = hookCursor++;
    if (idx >= hooks.length) {
      hooks.push({ deps: undefined, cleanup: null });
    }
    const slot = hooks[idx];
    if (depsChanged(slot.deps, deps)) {
      pendingEffects.push({ slot, effect, deps, layout, owner: currentEntry });
    }
  }

  // Each kept child records its React position ("2", or "1:0" inside a nested array), so a
  // `cond && <A/>` hole does not shift its siblings onto new paths (and remount them).
  function flattenChildren(arr, out, slots, prefix) {
    const own = arr.__ractSlots;
    for (let i = 0; i < arr.length; i++) {
      const c = arr[i];
      if (c === null || c === undefined || c === false || c === true) continue;
      const slot = prefix === undefined ? String(own ? own[i] : i) : prefix + ":" + (own ? own[i] : i);
      if (Array.isArray(c)) {
        flattenChildren(c, out, slots, slot);
        continue;
      }
      if (typeof c === "string" || typeof c === "number") {
        out.push({ type: "__text__", props: { value: String(c) }, children: [] });
      } else {
        out.push(c);
      }
      slots.push(slot);
    }
  }

  const Fragment = "__fragment__";

  function createElement(type, props) {
    let rawChildren = [];
    if (arguments.length > 2) {
      for (let i = 2; i < arguments.length; i++) {
        rawChildren.push(arguments[i]);
      }
    } else if (props && props.children !== undefined) {
      // jsx() passes static children as one array: its entries are positions, like arguments.
      if (Array.isArray(props.children)) rawChildren = props.children;
      else rawChildren.push(props.children);
    }
    const children = [];
    let slots = [];
    flattenChildren(rawChildren, children, slots);
    if (slots.every((slot, i) => slot === String(i))) slots = null;
    else Object.defineProperty(children, "__ractSlots", { value: slots });

    const safeProps = props ? Object.assign({}, props) : {};
    const elementRef = safeProps.ref;
    // Libraries index children by element.key (React.Children.forEach), as React exposes it; the reconciler reads props.key.
    const elementKey = safeProps.key != null ? String(safeProps.key) : null;
    if (type && type.defaultProps) {
      for (const name in type.defaultProps) {
        if (safeProps[name] === undefined) safeProps[name] = type.defaultProps[name];
      }
    }
    // As React: one child argument is props.children as passed (an array stays an array), several are their raw
    // array, and child arguments override props.children. jsx() passes props.children itself, kept as given.
    if (arguments.length === 3) safeProps.children = arguments[2];
    else if (arguments.length > 3) safeProps.children = rawChildren;

    if (typeof type === "function" || (typeof type === "object" && type !== null && type.$$typeof === "ract.context")) {
      // As in React 18, a component never sees `ref` in its props: forwardRef receives it as the
      // second argument and a class instance is assigned to it. Libraries read it as element.ref.
      if (safeProps.ref !== undefined) {
        const ref = safeProps.ref;
        delete safeProps.ref;
        return { type: type, props: safeProps, children: children, ref: ref, key: elementKey };
      }
      return { type: type, props: safeProps, children: children, key: elementKey };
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
        // A real host (HostProto) so DOM queries and attribute reads work on input refs too.
        inputEl = Object.create(HostProto);
        Object.defineProperties(inputEl, Object.getOwnPropertyDescriptors({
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
        }));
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

    const vnode = { type: String(type), props: safeProps, children, key: elementKey };
    if (slots) vnode.slots = slots;
    if (elementRef !== undefined) vnode.ref = elementRef;
    return vnode;
  }

  function bindHostEvents(type, safeProps) {
    const ceRef = safeProps.__ceRef;
    // Register callbacks for the current render, including reused elements.
    const eventKeys = ["onClick", "onPress", "onChangeText", "onChange", "onInput"];
    for (let k = 0; k < eventKeys.length; k++) {
      const key = eventKeys[k];
      const fn = safeProps[key];
      // A link the window navigates itself: a fragment, or a mail, phone or SMS link. Its click goes through
      // location.assign, so its events arrive as they do for a script's assign.
      const navLink = key === "onClick" && type === "a" &&
        typeof safeProps.href === "string" &&
        (safeProps.href.startsWith("#") || /^(mailto|tel|sms):/i.test(safeProps.href)) &&
        (!safeProps.target || safeProps.target === "_self") && safeProps.download == null;
      if (typeof fn === "function" || navLink) {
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
          const onClick = function (bounds) {
            const host = clickHostOf.get(onClick);
            const hostRecord = host ? hostGeometry.get(host) : null;
            if (hostRecord) hostRecord.clickRect = bounds ?? null;
            const target = host ?? {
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
            const event = makeMouseEvent(key === "onPress" ? "press" : "click", target);
            if (host) {
              dispatchThrough(host, event);
            } else {
              trackStopPropagation(event);
              if (typeof fn === "function") fn(event);
            }
            if (navLink && !event.defaultPrevented) global.location.assign(safeProps.href);
          };
          onClick.reactFn = typeof fn === "function" ? fn : null;
          safeProps.__onClickId = registerCallback(onClick);
        }
        delete safeProps[key];
      }
    }

  }

  // Sibling slots: a unique key names the slot, so reordering keeps each host and component. Duplicate
  // or missing keys fall back to the index. Returns null for lists without keys (the common case).
  // A key becomes one path segment; '.' and '%' are escaped so a key cannot forge separators.
  function keySegment(key) {
    return ".k" + String(key).replace(/[.%]/g, c => (c === "." ? "%2E" : "%25"));
  }

  function slotPaths(list, base, slots) {
    let keys = null;
    for (let i = 0; i < list.length; i++) {
      const item = list[i];
      if (item && typeof item === "object" && item.props && item.props.key != null) {
        if (!keys) keys = new Array(list.length).fill(null);
        keys[i] = String(item.props.key);
      }
    }
    if (!keys) return slots ? slots.map(slot => base + "." + slot) : null;
    const counts = new Map();
    for (const key of keys) if (key !== null) counts.set(key, (counts.get(key) ?? 0) + 1);
    return keys.map((key, i) => key !== null && counts.get(key) === 1 ? base + keySegment(key) : base + "." + (slots ? slots[i] : i));
  }

  // Components not reached in the latest frame are unmounted: their effects are cleaned up.
  function pruneComponents() {
    for (const [path, entry] of componentStore) {
      if (entry.gen === renderGen) continue;
      componentStore.delete(path);
      entry.dead = true;
      for (const slot of entry.hooks) {
        if (slot && typeof slot.cleanup === "function") {
          try { slot.cleanup(); } catch (_) {}
        }
      }
    }
  }

  // A provider that gives a value other than the one it gave last frame at this path renders the whole frame: a consumer
  // under a subtree that would otherwise be skipped must read the new value.
  function noteProvided(path, value) {
    const last = providedAt.get(path);
    if (!last || !Object.is(last.value, value)) fullRender = true;
    providedAt.set(path, { value, gen: renderGen });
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
      const slots = slotPaths(vnode, path);
      for (let i = 0; i < vnode.length; i++) {
        const exp = expandNode(vnode[i], slots ? slots[i] : path + "[" + i + "]");
        if (exp !== null) out.push(exp);
      }
      return { type: "__fragment__", props: {}, children: out };
    }
    if (typeof vnode.type === "object" && vnode.type !== null && vnode.type.$$typeof === "ract.context") {
      const ctx = vnode.type;
      noteProvided(path, vnode.props.value);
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
        noteProvided(path, vnode.props.value);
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
          entry.dead = true;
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
      entry.gen = renderGen;
      // A component with no state update of its own, given the element it had last frame, renders what it rendered then.
      // Its output is expanded again, so the components inside it are checked the same way.
      let rendered;
      if (!fullRender && !entry.dirty && entry.vnode === vnode) {
        rendered = entry.rendered;
      } else {
        entry.dirty = false;
        entry.vnode = null;
        const prevHooks = activeHooks;
        const prevCursor = hookCursor;
        const prevOwner = currentEntry;
        activeHooks = entry.hooks;
        currentEntry = entry;
        hookCursor = 0;
        try {
          if (vnode.type.prototype && vnode.type.prototype.isReactComponent) {
            rendered = renderClass(entry, vnode.type, vnode.props || {}, vnode.ref);
          } else if (vnode.type.__ractRender) {
            rendered = vnode.type.__ractRender(vnode.props || {}, vnode.ref ?? null);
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
          currentEntry = prevOwner;
        }
        entry.vnode = vnode;
        entry.rendered = rendered;
      }
      // A keyed element returned by a component is identified by its key, so changing it remounts the host.
      const renderedKey = rendered && rendered.props && rendered.props.key != null ? keySegment(rendered.props.key) : "";
      if (entry.instance) {
        try {
          return (entry.out = expandNode(rendered, path + ".c" + renderedKey));
        } catch (error) {
          if (!catchInBoundary(entry, vnode.type, error)) throw error;
          const fallback = entry.instance.render();
          entry.lastRendered = fallback;
          entry.rendered = fallback;
          const fallbackKey = fallback && fallback.props && fallback.props.key != null ? keySegment(fallback.props.key) : "";
          return (entry.out = expandNode(fallback, path + ".c" + fallbackKey));
        }
      }
      return expandNode(rendered, path + ".c" + renderedKey);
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
      const slots = slotPaths(vnode.children, path, vnode.slots);
      for (let i = 0; i < vnode.children.length; i++) {
        const exp = expandNode(vnode.children[i], slots ? slots[i] : path + "." + i);
        if (exp !== null) expandedChildren.push(exp);
      }
    }
    let props = { ...vnode.props };
    let inputKey = null;
    let inputUncontrolled = false;
    bindHostEvents(vnode.type, props);
    if (vnode.type === "input" && (props.type === "checkbox" || props.type === "radio")) {
      inputKey = path;
      renderedInputs.add(inputKey);
      const uncontrolled = props.checked == null;
      inputUncontrolled = uncontrolled;
      if (uncontrolled && !inputValues.has(inputKey)) inputValues.set(inputKey, props.defaultChecked === true);
      props = { ...props, checked: uncontrolled ? inputValues.get(inputKey) === true : props.checked === true };
      if (uncontrolled) {
        const onChange = callbacks[props.__onChangeId];
        props.__onChangeId = registerCallback(next => {
          inputValues.set(inputKey, next === true || next === "true");
          onChange?.(next);
        });
      }
    } else if ((vnode.type === "input" && !["checkbox", "radio", "file"].includes(props.type))
        || vnode.type === "textarea") {
      inputKey = path;
      renderedInputs.add(inputKey);
      const uncontrolled = props.value == null;
      inputUncontrolled = uncontrolled;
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
    return { type: vnode.type, props, children: expandedChildren, slot: path, inputKey, uncontrolled: inputUncontrolled };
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
  const clickHostOf = new WeakMap();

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

  // One listener store for hosts, document and window: target -> type -> {capture, bubble} sets.
  // The click counter is what commit reads to decide whether handlers must be injected.
  const eventListeners = new WeakMap();
  let clickListeners = 0;
  const isClickType = type => type === "click" || type === "press";
  // Pointer kinds in the order native sends them (PointerKind in aura-core): the mouse and pointer event type, the React
  // prop of each, and whether the event bubbles. Enter and leave do not bubble; native walks the ancestors for the rest.
  const POINTER_KINDS = [
    { type: "mouseenter", pointer: "pointerenter", react: "onMouseEnter", reactPointer: "onPointerEnter", bubbles: false },
    { type: "mouseleave", pointer: "pointerleave", react: "onMouseLeave", reactPointer: "onPointerLeave", bubbles: false },
    { type: "mouseover", pointer: "pointerover", react: "onMouseOver", reactPointer: "onPointerOver", bubbles: true },
    { type: "mouseout", pointer: "pointerout", react: "onMouseOut", reactPointer: "onPointerOut", bubbles: true },
    { type: "mousemove", pointer: "pointermove", react: "onMouseMove", reactPointer: "onPointerMove", bubbles: true },
  ];
  const POINTER_TYPES = new Set(POINTER_KINDS.flatMap(kind => [kind.type, kind.pointer]));
  // The hosts the last commit gave a pointer callback, by record id, so a callback can name its innermost target.
  let pointerRecords = new Map();

  function listenersFor(target, type, create) {
    let byType = eventListeners.get(target);
    if (!byType) {
      if (!create) return null;
      byType = new Map();
      eventListeners.set(target, byType);
    }
    let sets = byType.get(type);
    if (!sets && create) {
      sets = { capture: new Set(), bubble: new Set() };
      byType.set(type, sets);
    }
    return sets ?? null;
  }

  function isCapture(options) {
    return options === true || (options !== null && typeof options === "object" && !!options.capture);
  }

  // The pointer listeners a host has, of any pointer type. A host's first and last one mark the frame, so commit gives the
  // host (or takes away) the callback that native needs to hear the pointer for it.
  function pointerListenerCount(target) {
    const byType = eventListeners.get(target);
    if (!byType) return 0;
    let count = 0;
    for (const type of POINTER_TYPES) {
      const sets = byType.get(type);
      if (sets) count += sets.capture.size + sets.bubble.size;
    }
    return count;
  }

  function addListener(target, type, listener, options) {
    if (!listener) return;
    type = String(type);
    const pointerBefore = POINTER_TYPES.has(type) ? pointerListenerCount(target) : -1;
    const sets = listenersFor(target, type, true);
    const set = isCapture(options) ? sets.capture : sets.bubble;
    if (set.has(listener)) return;
    set.add(listener);
    // A host hears its scroll from its layout, so it is measured from now on.
    const scrolled = type === "scroll" ? hostGeometry.get(target) : null;
    if (scrolled) requestBounds(scrolled);
    if (isClickType(type) && ++clickListeners === 1) global.__ract_dirty = true;
    if (pointerBefore === 0) global.__ract_dirty = true;
  }

  function removeListener(target, type, listener, options) {
    type = String(type);
    const sets = listenersFor(target, type, false);
    if (!sets) return;
    const set = isCapture(options) ? sets.capture : sets.bubble;
    if (!set.delete(listener)) return;
    if (isClickType(type) && --clickListeners === 0) global.__ract_dirty = true;
    if (POINTER_TYPES.has(type) && pointerListenerCount(target) === 0) global.__ract_dirty = true;
  }

  // A discarded host cannot be reached by events again, so its click listeners stop counting.
  function dropListeners(target) {
    const byType = eventListeners.get(target);
    if (!byType) return;
    eventListeners.delete(target);
    let dropped = 0;
    for (const [type, sets] of byType) {
      if (isClickType(type)) dropped += sets.capture.size + sets.bubble.size;
    }
    if (dropped === 0) return;
    clickListeners -= dropped;
    if (clickListeners === 0) global.__ract_dirty = true;
  }

  function wireEventTarget(target) {
    target.addEventListener = (type, listener, options) => addListener(target, type, listener, options);
    target.removeEventListener = (type, listener, options) => removeListener(target, type, listener, options);
    target.dispatchEvent = event => dispatchThrough(target, event);
  }

  function makeMouseEvent(type, target, bubbles = true) {
    const event = new global.Event(type, { bubbles, cancelable: true });
    Object.assign(event, {
      target, currentTarget: target, button: 0, detail: 0, pointerType: "",
      ctrlKey: false, altKey: false, shiftKey: false, metaKey: false,
    });
    event.nativeEvent = event;
    return event;
  }

  // Stop flags live on the event instance, because Event implementations differ (shim vs web_apis).
  // stopPropagation lets the current node finish; stopImmediatePropagation also stops its listeners.
  function trackStopPropagation(event) {
    if (event.__ractStops) return event.__ractStops;
    const stops = { stop: false, immediate: false };
    Object.defineProperty(event, "__ractStops", { value: stops, configurable: true });
    const nativeStop = event.stopPropagation;
    const nativeImmediate = event.stopImmediatePropagation;
    event.stopPropagation = function () {
      stops.stop = true;
      event.cancelBubble = true;
      if (typeof nativeStop === "function") nativeStop.call(event);
    };
    event.stopImmediatePropagation = function () {
      stops.stop = true;
      stops.immediate = true;
      event.cancelBubble = true;
      if (typeof nativeImmediate === "function") nativeImmediate.call(event);
    };
    return stops;
  }

  function fireAt(node, event, phase, stops) {
    const sets = listenersFor(node, event.type, false);
    if (!sets) return;
    event.currentTarget = node;
    const lists = phase === "capture" ? [sets.capture]
      : phase === "bubble" ? [sets.bubble]
        : [sets.capture, sets.bubble];
    for (const set of lists) {
      for (const listener of Array.from(set)) {
        if (!set.has(listener)) continue;
        if (typeof listener === "function") listener.call(node, event);
        else if (listener && typeof listener.handleEvent === "function") listener.handleEvent(event);
        if (stops.immediate) return;
      }
    }
  }

  // Path: host -> parent host -> root container -> body -> html -> document (while connected) -> window.
  // The container is the element given to createRoot; the runtime knows no other mount points.
  let rootContainer = null;
  global.__ract_set_root_container = function (container) { rootContainer = container ?? null; };
  function eventParent(node) {
    if (node === global) return null;
    const doc = global.document;
    if (!doc) return null;
    if (node === doc) return global;
    const portal = hostGeometry.get(node)?.portalFrom;
    if (portal) return portal;
    if (node.parentElement) return node.parentElement;
    if (node === rootContainer) return doc.body;
    if (node === doc.body) return doc.documentElement;
    if (node === doc.documentElement) return doc;
    if (!node.isConnected || !hostGeometry.has(node)) return null;
    return rootContainer ?? doc.body;
  }

  const DISABLEABLE = new Set(["button", "input", "select", "textarea"]);

  // Order follows React 17+: capture root-to-target, the target's own listeners, native bubble listeners
  // below the root container, React handlers target-to-root (click and press only), then native bubble
  // listeners on the root container and above. stopPropagation applies across all of these.
  function dispatchThrough(origin, event) {
    const stops = trackStopPropagation(event);
    event.target = origin;
    const path = [];
    for (let node = origin; node; node = eventParent(node)) path.push(node);
    const top = rootContainer ? path.indexOf(rootContainer) : -1;
    const reactTop = top < 0 ? path.length : top;
    const reactAware = event.type === "click" || event.type === "press";
    try {
      for (let i = path.length - 1; i > 0 && !stops.stop; i--) fireAt(path[i], event, "capture", stops);
      if (!stops.stop) {
        event.currentTarget = origin;
        if (!stops.immediate) fireAt(origin, event, "target", stops);
      }
      if (event.bubbles) {
        for (let i = 1; i < reactTop && !stops.stop; i++) fireAt(path[i], event, "bubble", stops);
      }
      if (reactAware) {
        for (let i = 0; i < reactTop && !stops.stop; i++) {
          if (i > 0 && !event.bubbles) break;
          const record = hostGeometry.get(path[i]);
          // React gives a disabled control no click, not even one that bubbles from its content.
          if (record?.props?.disabled && DISABLEABLE.has(record.tag)) continue;
          const handler = record?.reactClick;
          if (typeof handler !== "function") continue;
          event.currentTarget = path[i];
          handler(event);
        }
      }
      if (event.bubbles) {
        for (let i = Math.max(reactTop, 1); i < path.length && !stops.stop; i++) fireAt(path[i], event, "bubble", stops);
      }
    } finally {
      stops.stop = false;
      stops.immediate = false;
      event.cancelBubble = false;
    }
    return !event.defaultPrevented;
  }

  wireEventTarget(global);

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
      if (!geometry.observers) geometry.observers = new Set();
      geometry.observers.add(this);
      markFrameDirty();
      this.schedule();
    }
    unobserve(target) {
      hostGeometry.get(target)?.observers?.delete(this);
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
        // The callback is user code that may change what the next frame shows (a value it keeps, not only state), so a frame that
        // reports a size change renders the whole tree, as every moved box did before boxes that nothing reads stopped asking for one.
        if (entries.length) {
          markFrameDirty();
          this.callback(entries, this);
        }
      }, 0);
    }
  }
  global.ResizeObserver = ResizeObserver;
  global.__ract_layout_edges = element => {
    const record = hostGeometry.get(element);
    if (!record) return undefined;
    return boundsOf(record)?.slice(4);
  };

  function setHostRef(ref, value) {
    if (typeof ref === "function") ref(value);
    else if (ref && typeof ref === "object") ref.current = value;
  }

  // Imperative writes (className/classList, attributes, style) live on the host record and are
  // merged into node.props at commit. Each override remembers the React value it was created
  // against and is dropped as soon as React changes that prop.
  function hasOverrides(record) {
    return record.classOverride !== undefined || record.styleOverride !== undefined || (record.attributes?.size ?? 0) > 0;
  }

  function pruneOverrides(record, props) {
    if (record.classOverride !== undefined && !Object.is(props.className, record.classBase)) {
      record.classOverride = undefined;
      record.classBase = undefined;
    }
    if (record.styleOverride) {
      for (const name of Object.keys(record.styleOverride)) {
        if (!Object.is(props.style?.[name], record.styleBase?.get(name))) {
          delete record.styleOverride[name];
          record.styleBase?.delete(name);
        }
      }
      if (Object.keys(record.styleOverride).length === 0) record.styleOverride = undefined;
    }
    for (const name of Array.from(record.attributes?.keys() ?? [])) {
      if (!Object.is(props[name], record.attrBase.get(name))) {
        record.attributes.delete(name);
        record.attrBase.delete(name);
      }
    }
  }

  function mergeOverrides(record, props) {
    const merged = { ...props };
    if (record.classOverride !== undefined) merged.className = record.classOverride;
    if (record.styleOverride) merged.style = mergeStyle(props.style, record.styleOverride);
    for (const [name, value] of record.attributes ?? []) {
      if (value === null) delete merged[name];
      else merged[name] = value;
    }
    return merged;
  }

  // A null entry in overrides is a removal marker for a React style key.
  function mergeStyle(base, overrides) {
    const merged = { ...base };
    for (const name of Object.keys(overrides)) {
      if (overrides[name] === null) delete merged[name];
      else merged[name] = overrides[name];
    }
    return merged;
  }

  function classValue(record) {
    return record.classOverride !== undefined ? record.classOverride : record.props.className;
  }

  function setClassValue(record, value) {
    const next = value == null ? "" : String(value);
    if (next === String(classValue(record) ?? "")) return;
    if (record.classOverride === undefined) record.classBase = record.props.className;
    record.classOverride = next;
    global.__ract_dirty = true;
  }

  function makeHostClassList(record) {
    const names = () => String(classValue(record) ?? "").split(/\s+/).filter(Boolean);
    const write = list => setClassValue(record, list.join(" "));
    return {
      get length() { return names().length; },
      item(index) { return names()[index] ?? null; },
      contains(token) { return names().includes(String(token)); },
      add(...tokens) {
        const list = names();
        for (const token of tokens.map(String)) if (!list.includes(token)) list.push(token);
        write(list);
      },
      remove(...tokens) {
        const drop = tokens.map(String);
        write(names().filter(token => !drop.includes(token)));
      },
      toggle(token, force) {
        token = String(token);
        const has = names().includes(token);
        const want = force === undefined ? !has : Boolean(force);
        if (want && !has) write([...names(), token]);
        else if (!want && has) write(names().filter(name => name !== token));
        return want;
      },
      toString() { return names().join(" "); },
    };
  }

  function cssName(name) {
    const s = String(name);
    return s.startsWith("--") ? s : s.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
  }

  function styleGet(record, name) {
    const overrides = record.styleOverride;
    if (overrides && Object.prototype.hasOwnProperty.call(overrides, name)) return overrides[name] ?? undefined;
    return record.props.style?.[name];
  }

  function styleSet(record, name, value) {
    name = cssName(name);
    const next = value == null || value === "" ? undefined : value;
    if (styleGet(record, name) === next) return;
    const reactValue = record.props.style?.[name];
    if (next === undefined && reactValue === undefined) {
      if (record.styleOverride) delete record.styleOverride[name];
      record.styleBase?.delete(name);
    } else {
      if (!record.styleBase) record.styleBase = new Map();
      if (!record.styleBase.has(name)) record.styleBase.set(name, reactValue);
      if (!record.styleOverride) record.styleOverride = {};
      record.styleOverride[name] = next === undefined ? null : next;
    }
    if (record.styleOverride && Object.keys(record.styleOverride).length === 0) record.styleOverride = undefined;
    global.__ract_dirty = true;
  }

  // Splits a declaration list at top-level ';' only, so url(data:...;base64,...) and quoted text survive.
  function parseDeclarations(text) {
    const out = [];
    const src = String(text);
    let depth = 0;
    let quote = "";
    let start = 0;
    for (let i = 0; i <= src.length; i++) {
      const ch = src[i];
      if (quote) {
        if (ch === quote) quote = "";
      } else if (ch === '"' || ch === "'") {
        quote = ch;
      } else if (ch === "(") {
        depth++;
      } else if (ch === ")") {
        if (depth > 0) depth--;
      } else if ((ch === ";" && depth === 0) || i === src.length) {
        const decl = src.slice(start, i);
        const colon = decl.indexOf(":");
        if (colon > 0) {
          const name = decl.slice(0, colon).trim();
          const value = decl.slice(colon + 1).trim();
          if (name && value) out.push([name, value]);
        }
        start = i + 1;
      }
    }
    return out;
  }

  // Replaces every declaration: names missing from the new text are removed.
  function setCssText(record, text) {
    const next = parseDeclarations(text);
    const keep = new Set(next.map(([name]) => cssName(name)));
    const current = new Set([...Object.keys(record.props.style ?? {}), ...Object.keys(record.styleOverride ?? {})]);
    for (const name of current) if (!keep.has(name)) styleSet(record, name, null);
    for (const [name, value] of next) styleSet(record, name, value);
  }

  const UNITLESS = new Set(["flex", "flexGrow", "flexShrink", "fontWeight", "lineHeight", "opacity", "order", "zIndex", "zoom"]);

  function cssProperty(name) {
    if (name.startsWith("--")) return name;
    const kebab = name.replace(/[A-Z]/g, c => "-" + c.toLowerCase());
    return /^(webkit|moz|ms)-/.test(kebab) ? "-" + kebab : kebab;
  }

  // Serializes the effective style (React props merged with overrides) as CSS text, or null if empty.
  function styleText(record) {
    const merged = mergeStyle(record.props.style, record.styleOverride ?? {});
    const parts = [];
    for (const name of Object.keys(merged)) {
      const value = merged[name];
      if (value == null || value === "") continue;
      const px = typeof value === "number" && value !== 0 && !UNITLESS.has(name) && !name.startsWith("--");
      parts.push(cssProperty(name) + ": " + (px ? value + "px" : String(value)) + ";");
    }
    return parts.length ? parts.join(" ") : null;
  }

  // Standard CSS property names in kebab-case; they are exposed in camelCase. `in` is true for these,
  // and an unset one reads as "", as in a browser. Vendor-prefixed names are not listed: the native
  // side (camel_to_kebab) turns webkitX into webkit-x, which ract-css does not match.
  // shortcut: ract-css accepts object-fit, filter, transition and animation but does not paint them;
  // they answer `in` as CSSOM properties anyway. Upgrade when ract-css paints them.
  const CSS_PROPERTY_NAMES = new Set(`
    width height min-width min-height max-width max-height block-size inline-size min-block-size
    min-inline-size max-block-size max-inline-size aspect-ratio box-sizing
    margin margin-top margin-right margin-bottom margin-left margin-block margin-block-start
    margin-block-end margin-inline margin-inline-start margin-inline-end
    padding padding-top padding-right padding-bottom padding-left padding-block padding-block-start
    padding-block-end padding-inline padding-inline-start padding-inline-end
    position top right bottom left inset inset-block inset-block-start inset-block-end inset-inline
    inset-inline-start inset-inline-end z-index css-float clear
    display visibility opacity overflow overflow-x overflow-y overflow-wrap overflow-anchor
    overflow-clip-margin clip clip-path mask mask-image mask-mode mask-repeat mask-position mask-clip
    mask-origin mask-size mask-composite mask-type
    object-fit object-position image-rendering image-orientation
    flex flex-basis flex-direction flex-flow flex-grow flex-shrink flex-wrap order align-content
    align-items align-self justify-content justify-items justify-self place-content place-items
    place-self gap row-gap column-gap
    grid grid-area grid-auto-columns grid-auto-flow grid-auto-rows grid-column grid-column-start
    grid-column-end grid-row grid-row-start grid-row-end grid-template grid-template-areas
    grid-template-columns grid-template-rows
    columns column-count column-fill column-width column-span column-gap column-rule column-rule-color
    column-rule-style column-rule-width break-after break-before break-inside
    font font-family font-size font-size-adjust font-stretch font-style font-variant font-variant-caps
    font-variant-ligatures font-variant-numeric font-variant-east-asian font-variant-position
    font-variant-alternates font-weight font-feature-settings font-variation-settings font-kerning
    font-optical-sizing font-synthesis font-palette font-smooth line-height letter-spacing
    word-spacing text-align text-align-last text-decoration text-decoration-line text-decoration-style
    text-decoration-color text-decoration-thickness text-underline-offset text-underline-position
    text-indent text-justify text-overflow text-transform text-shadow text-rendering text-wrap
    text-orientation text-combine-upright text-emphasis text-emphasis-color text-emphasis-style
    text-emphasis-position text-size-adjust white-space white-space-collapse word-break hyphens
    hyphenate-character line-break direction writing-mode unicode-bidi color tab-size quotes widows
    orphans initial-letter ruby-align ruby-position vertical-align list-style list-style-type
    list-style-position list-style-image caret-color accent-color
    background background-attachment background-blend-mode background-clip background-color
    background-image background-origin background-position background-position-x background-position-y
    background-repeat background-size
    border border-top border-right border-bottom border-left border-color border-top-color
    border-right-color border-bottom-color border-left-color border-style border-top-style
    border-right-style border-bottom-style border-left-style border-width border-top-width
    border-right-width border-bottom-width border-left-width border-radius border-top-left-radius
    border-top-right-radius border-bottom-left-radius border-bottom-right-radius border-collapse
    border-spacing border-image border-image-source border-image-slice border-image-width
    border-image-outset border-image-repeat border-block border-block-color border-block-style
    border-block-width border-block-start border-block-start-color border-block-start-style
    border-block-start-width border-block-end border-block-end-color border-block-end-style
    border-block-end-width border-inline border-inline-color border-inline-style border-inline-width
    border-inline-start border-inline-start-color border-inline-start-style border-inline-start-width
    border-inline-end border-inline-end-color border-inline-end-style border-inline-end-width
    border-start-start-radius border-start-end-radius border-end-start-radius border-end-end-radius
    outline outline-color outline-style outline-width outline-offset
    box-shadow filter backdrop-filter mix-blend-mode isolation
    transform transform-origin transform-style transform-box perspective perspective-origin
    backface-visibility translate rotate scale offset offset-path offset-distance offset-rotate
    offset-anchor offset-position
    transition transition-property transition-duration transition-timing-function transition-delay
    transition-behavior
    animation animation-name animation-duration animation-timing-function animation-delay
    animation-iteration-count animation-direction animation-fill-mode animation-play-state
    animation-composition animation-timeline animation-range animation-range-start animation-range-end
    view-timeline view-timeline-name view-timeline-axis view-timeline-inset scroll-timeline
    scroll-timeline-name scroll-timeline-axis
    cursor pointer-events user-select touch-action appearance resize will-change all content
    counter-reset counter-increment counter-set scroll-behavior scroll-margin scroll-margin-top
    scroll-margin-right scroll-margin-bottom scroll-margin-left scroll-padding scroll-padding-top
    scroll-padding-right scroll-padding-bottom scroll-padding-left scroll-snap-type scroll-snap-align
    scroll-snap-stop overscroll-behavior overscroll-behavior-x overscroll-behavior-y scrollbar-color
    scrollbar-width scrollbar-gutter contain contain-intrinsic-size content-visibility container
    container-name container-type zoom print-color-adjust color-scheme forced-color-adjust
    color-adjust shape-outside shape-margin shape-image-threshold table-layout empty-cells
    caption-side
    fill fill-opacity fill-rule stroke stroke-width stroke-opacity stroke-linecap stroke-linejoin
    stroke-dasharray stroke-dashoffset stroke-miterlimit marker marker-start marker-mid marker-end
    paint-order vector-effect dominant-baseline alignment-baseline baseline-shift stop-color
    stop-opacity flood-color flood-opacity lighting-color shape-rendering color-interpolation
  `.split(/\s+/).filter(Boolean).map(cssName));
  function isCssProperty(key) { return typeof key === "string" && CSS_PROPERTY_NAMES.has(key); }
  function unsetAsEmpty(key, value) { return value === undefined && isCssProperty(key) ? "" : value; }

  // Plain style objects (documentElement, canvas, mount points) answer the same way as host styles.
  global.__ract_plain_style = function (target) {
    if (typeof Proxy !== "function") return target;
    return new Proxy(target, {
      has(t, key) { return key in t || isCssProperty(key); },
      get(t, key) { return unsetAsEmpty(key, t[key]); },
    });
  };

  function makeHostStyle(record) {
    const methods = {
      get cssText() { return styleText(record) ?? ""; },
      set cssText(value) { setCssText(record, value == null ? "" : String(value)); },
      setProperty(name, value) { styleSet(record, name, value); },
      removeProperty(name) {
        const old = styleGet(record, cssName(name));
        styleSet(record, name, null);
        return old == null ? "" : String(old);
      },
      getPropertyValue(name) {
        const value = styleGet(record, cssName(name));
        return value == null ? "" : String(value);
      },
      // shortcut: !important is not modelled (setProperty keeps the value, drops the priority).
      getPropertyPriority() { return ""; },
    };
    if (typeof Proxy !== "function") return methods;
    return new Proxy(methods, {
      get(target, key) {
        if (typeof key !== "string" || key in target) return target[key];
        return unsetAsEmpty(key, styleGet(record, key));
      },
      has(target, key) { return key in target || isCssProperty(key); },
      set(target, key, value) {
        if (typeof key !== "string") return true;
        if (key in target) target[key] = value;
        else styleSet(record, key, value);
        return true;
      },
      deleteProperty(target, key) {
        if (typeof key === "string" && !(key in target)) styleSet(record, key, null);
        return true;
      },
    });
  }

  // HTML attribute names whose React prop is camelCase (or differs from the attribute).
  const REACT_PROP = new Map([
    ["tabindex", "tabIndex"], ["for", "htmlFor"], ["class", "className"], ["colspan", "colSpan"],
    ["rowspan", "rowSpan"], ["maxlength", "maxLength"], ["readonly", "readOnly"],
    ["contenteditable", "contentEditable"], ["autocomplete", "autoComplete"], ["autofocus", "autoFocus"],
    ["spellcheck", "spellCheck"], ["srcset", "srcSet"], ["crossorigin", "crossOrigin"],
    ["datetime", "dateTime"], ["enctype", "encType"], ["formaction", "formAction"],
    ["novalidate", "noValidate"], ["usemap", "useMap"],
  ]);
  const PROP_ATTR = new Map([...REACT_PROP].map(([attr, prop]) => [prop, attr]));

  // Canonical key used for overrides, so setAttribute('tabindex') meets React's tabIndex prop.
  function attrName(name) {
    const lower = String(name).toLowerCase();
    return REACT_PROP.get(lower) ?? lower;
  }

  function ownProp(props, name) {
    return Object.prototype.hasOwnProperty.call(props, name) ? props[name] : undefined;
  }

  function readAttribute(record, name) {
    name = attrName(name);
    if (name === "className") {
      const value = classValue(record);
      return value == null ? null : String(value);
    }
    if (name === "style") return styleText(record);
    if (record.attributes?.has(name)) {
      const stored = record.attributes.get(name);
      return typeof stored === "boolean" ? (stored ? "" : null) : stored;
    }
    const value = ownProp(record.props, name);
    return value != null ? String(value) : null;
  }

  function isCheckable(record) {
    const type = record.props.type;
    return type === "checkbox" || type === "radio";
  }

  // Boolean reflection (disabled, checked): the value stays a real boolean for the native tree.
  function readBool(record, name) {
    const value = record.attributes?.has(name) ? record.attributes.get(name) : ownProp(record.props, name);
    return value === true || value === "true";
  }

  // Boolean attributes are present or absent. A string written to one is stored as true, because the
  // native tree reads props with as_bool and would miss "" (see mergeOverrides).
  const BOOLEAN_ATTRS = new Set(["disabled", "checked"]);

  // value is a string, a boolean (reflected booleans), or null for removeAttribute.
  function writeAttribute(record, name, value) {
    name = attrName(name);
    if (typeof value === "string" && BOOLEAN_ATTRS.has(name)) value = true;
    if (name === "className") return setClassValue(record, value);
    if (name === "style") return setCssText(record, value ?? "");
    if ((typeof value === "boolean" ? readBool(record, name) : readAttribute(record, name)) === value) return;
    const reactValue = ownProp(record.props, name);
    if (value === null && reactValue == null) {
      record.attributes?.delete(name);
      record.attrBase?.delete(name);
    } else {
      if (!record.attributes) {
        record.attributes = new Map();
        record.attrBase = new Map();
      }
      if (!record.attrBase.has(name)) record.attrBase.set(name, reactValue);
      record.attributes.set(name, value);
    }
    if (name === "disabled" && record.tag === "link") mirrorSheetDisabled(record);
    global.__ract_dirty = true;
  }

  // A link's disabled flag is mirrored onto its document.styleSheets entry, whose setter applies or removes the sheet (DOM shim).
  function mirrorSheetDisabled(record) {
    const sheets = global.document?.styleSheets;
    if (!sheets) return;
    const disabled = readBool(record, "disabled");
    for (const sheet of sheets) {
      if (sheet.ownerNode === record.host) sheet.disabled = disabled;
    }
  }
  // Selectors run in the native engine (ract-css) over a snapshot of the host tree: the tree is flattened in document
  // order, the engine returns the indices that match, and they map back to hosts here.
  // shortcut: each query flattens the snapshot it needs, O(N) per call; upgrade with one snapshot per frame if a frame loop queries the tree.
  function selectHosts(selector, groups) {
    const text = String(selector);
    const names = global.__ract_selector_attrs(text);
    const hosts = [];
    const nodes = [];
    const visit = (host, parent, prev) => {
      const index = hosts.length;
      hosts.push(host);
      const items = renderedChildren(hostGeometry.get(host));
      const attrs = [];
      for (const name of names) {
        const value = host.getAttribute(name);
        if (value !== null) attrs.push(name, value);
      }
      nodes.push({
        tag: String(host.tagName).toLowerCase(),
        parent,
        prev,
        text: items.some(item => !hostGeometry.has(item)),
        attrs,
      });
      let last = -1;
      for (const child of items) {
        if (hostGeometry.has(child)) last = visit(child, index, last);
      }
      return index;
    };
    for (const group of groups) {
      let last = -1;
      for (const root of group) last = visit(root, -1, last);
    }
    return global.__ract_select(text, nodes).map(index => hosts[index]);
  }

  // The hosts that share host's parent, in the order the parent's childNodes gives (a plain parent such as
  // document.body keeps its order there). A host whose parent is not in the list stands alone.
  function siblingHosts(host) {
    const parent = host.parentElement;
    const list = parent && Array.isArray(parent.childNodes) ? parent.childNodes.filter(item => hostGeometry.has(item)) : [];
    return list.includes(host) ? list : [host];
  }

  // The sibling group of the highest host above host, so a query sees every ancestor. Empty for a plain object.
  function treeGroups(host) {
    let top = host;
    while (hostGeometry.has(top.parentElement)) top = top.parentElement;
    return hostGeometry.has(top) ? [siblingHosts(top)] : [];
  }

  function matchesSelector(host, selector) {
    return hostGeometry.has(host) && selectHosts(selector, treeGroups(host)).includes(host);
  }

  function isWithin(host, ancestor) {
    for (let a = host.parentElement; a; a = a.parentElement) {
      if (a === ancestor) return true;
    }
    return false;
  }

  function childHosts(record) {
    return renderedChildren(record).filter(item => hostGeometry.has(item));
  }

  // Without a root, the connected hosts are searched (hostNodes); with a root, the hosts below it.
  function queryHosts(selector, root) {
    if (root) {
      if (!hostGeometry.has(root)) return [];
      return selectHosts(selector, treeGroups(root)).filter(host => isWithin(host, root));
    }
    const groups = new Map();
    for (const record of hostNodes.values()) {
      const host = record.host;
      if (hostGeometry.has(host.parentElement)) continue;
      const group = siblingHosts(host);
      if (!groups.has(group[0])) groups.set(group[0], group);
    }
    return selectHosts(selector, [...groups.values()]);
  }
  global.__ract_query_hosts = queryHosts;

  // Filters a plain list of hosts (document.head's children). Their descendants match too.
  global.__ract_match_hosts = function (hosts, selector) {
    return selectHosts(selector, [hosts.filter(host => hostGeometry.has(host))]);
  };

  // Host records are created by commit (React children) or by document.createElement (imperative).
  let nextHostId = 1;
  const EMPTY_PROPS = {};
  const NO_ITEMS = [];
  // Host records are created by commit (React children) or by document.createElement (imperative).
  function createRecord(tag) {
    return {
      id: nextHostId++, tag, host: null, props: EMPTY_PROPS, bounds: null, clickRect: null,
      ref: null, seq: 0, index: 0, texts: null, reactClick: null, portalFrom: null,
      observers: null, attributes: null, attrBase: null, classOverride: undefined,
      classBase: undefined, styleOverride: undefined, styleBase: null, classList: null, style: null, dataset: null,
      imp: NO_ITEMS, clickFn: null, wantsBounds: false, readers: null, unownedRead: false,
      scrollKeyed: false, scrollNamed: false, scrollState: null,
      inputKey: null, uncontrolled: false,
      sheet: undefined, sheetCss: "", pointerFn: null,
    };
  }

  // Imperative children are created on first write, so a host without them owns no array.
  function ownImp(record) {
    if (record.imp === NO_ITEMS) record.imp = [];
    return record.imp;
  }

  // Imperative child items: a host, or a text node. impOwner maps each item to the host holding it.
  const impOwner = new WeakMap();
  // item -> the React child it renders before (insertBefore). Items without an anchor render last.
  const impAnchor = new WeakMap();
  // Parent host -> React host children, rebuilt on demand. Dropped when the tree or the imperative
  // parent links change.
  let childIndex = null;
  function invalidateChildIndex() { childIndex = null; }

  function renderedChildren(record) {
    if (!childIndex) {
      childIndex = new Map();
      for (const entry of hostNodes.values()) {
        const parent = entry.host.parentElement;
        if (!parent || impOwner.has(entry.host)) continue;
        let list = childIndex.get(parent);
        if (!list) {
          list = [];
          childIndex.set(parent, list);
        }
        list.push(entry);
      }
      for (const list of childIndex.values()) list.sort((a, b) => a.index - b.index);
    }
    const pieces = (childIndex.get(record.host) ?? []).map(entry => ({ index: entry.index, item: entry.host }));
    if (record.texts) {
      for (let i = 0; i < record.texts.length; i += 2) pieces.push({ index: record.texts[i], item: record.texts[i + 1] });
    }
    pieces.sort((a, b) => a.index - b.index);
    return orderImp(pieces.map(piece => piece.item), record);
  }

  // Imperative items go before their anchor, or after every React child.
  function orderImp(react, record) {
    if (record.imp.length === 0) return react;
    const anchored = new Map();
    const tail = [];
    for (const item of record.imp) {
      const anchor = impAnchor.get(item);
      if (anchor && react.indexOf(anchor) >= 0) {
        let list = anchored.get(anchor);
        if (!list) {
          list = [];
          anchored.set(anchor, list);
        }
        list.push(item);
      } else {
        tail.push(item);
      }
    }
    const out = [];
    for (const host of react) {
      const group = anchored.get(host);
      if (group) out.push(...group);
      out.push(host);
    }
    return out.concat(tail);
  }

  function makeTextNode(text) {
    let value = String(text);
    const node = {
      nodeType: 3,
      nodeName: "#text",
      get data() { return value; },
      set data(next) { value = String(next ?? ""); styleTextChanged(node); global.__ract_dirty = true; },
      get nodeValue() { return value; },
      set nodeValue(next) { value = String(next ?? ""); styleTextChanged(node); global.__ract_dirty = true; },
      get textContent() { return value; },
    };
    return node;
  }

  function detachImp(child) {
    impAnchor.delete(child);
    invalidateChildIndex();
    const owner = impOwner.get(child);
    if (owner) {
      const record = hostGeometry.get(owner);
      const i = record ? record.imp.indexOf(child) : -1;
      if (i >= 0) record.imp.splice(i, 1);
      impOwner.delete(child);
      syncStyleSheet(record);
    }
    if (hostGeometry.has(child)) child.parentElement = null;
  }

  // before: an imperative sibling, or null to append. A React child cannot be ordered against, so
  // the node goes first among the imperative children (after all React ones).
  // shortcut: React children always render before imperative ones, so insertBefore a React child is approximate.
  function insertImp(parent, child, before) {
    const record = hostGeometry.get(parent);
    if (!record || !child || typeof child !== "object" || child === before) return child;
    const isHost = hostGeometry.has(child);
    if (!isHost && child.nodeType !== 3) return child;
    if (isHost) {
      for (let a = parent; a; a = a.parentElement) {
        if (a === child) return child;
      }
    }
    // Inserting a DocumentFragment moves its children and leaves it empty, as in the DOM.
    if (isHost && child.nodeType === 11) {
      for (const item of ownImp(hostGeometry.get(child)).slice()) insertImp(parent, item, before);
      return child;
    }
    detachImp(child);
    let at = before ? record.imp.indexOf(before) : -1;
    let anchor = null;
    if (before && at >= 0) anchor = impAnchor.get(before) ?? null;
    else if (before && renderedChildren(record).indexOf(before) >= 0) anchor = before;
    const list = ownImp(record);
    if (at < 0) list.push(child);
    else list.splice(at, 0, child);
    if (anchor) impAnchor.set(child, anchor);
    impOwner.set(child, parent);
    invalidateChildIndex();
    if (isHost) {
      child.parentElement = parent;
      // A host added under a connected parent is connected at once, so portals into it render this frame.
      child.isConnected = parent.isConnected === true;
    }
    if (isHost) syncStyleSheets(child);
    syncStyleSheet(record);
    global.__ract_dirty = true;
    return child;
  }

  function removeImp(parent, child) {
    const record = hostGeometry.get(parent);
    const i = record ? record.imp.indexOf(child) : -1;
    if (i < 0) return child;
    record.imp.splice(i, 1);
    impOwner.delete(child);
    impAnchor.delete(child);
    invalidateChildIndex();
    if (hostGeometry.has(child)) {
      child.parentElement = null;
      child.isConnected = false;
      dropStyleSheets(child);
    }
    syncStyleSheet(record);
    global.__ract_dirty = true;
    return child;
  }

  function detachAll(record) {
    for (const item of record.imp) {
      impOwner.delete(item);
      if (hostGeometry.has(item)) {
        item.parentElement = null;
        item.isConnected = false;
        dropStyleSheets(item);
      }
    }
    record.imp = NO_ITEMS;
    global.__ract_dirty = true;
  }

  function textOf(record) {
    let out = "";
    for (const item of renderedChildren(record)) {
      if (typeof item === "string") out += item;
      else out += hostGeometry.has(item) ? textOf(hostGeometry.get(item)) : item.data;
    }
    return out;
  }

  // A <style> host applies its text as one sheet, held in record.sheet. Each change to that text, and removal
  // of the host, drops the old sheet first, so repeated writes never stack duplicate rules.
  function syncStyleSheet(record) {
    if (!record || record.tag !== "style") return;
    const css = textOf(record);
    if (record.sheet !== undefined && css === record.sheetCss) return;
    dropStyleSheet(record);
    if (css.trim() === "" || typeof global.__ract_inject_css !== "function") return;
    record.sheet = global.__ract_inject_css(css);
    record.sheetCss = css;
  }

  function dropStyleSheet(record) {
    if (record.sheet === undefined) return;
    if (typeof global.__ract_remove_css === "function") global.__ract_remove_css(record.sheet);
    record.sheet = undefined;
    record.sheetCss = "";
  }

  // A host that leaves the tree takes the sheets of itself and of every host below it.
  function dropStyleSheets(item) {
    const record = hostGeometry.get(item);
    if (!record) return;
    dropStyleSheet(record);
    for (const child of record.imp) dropStyleSheets(child);
  }

  function syncStyleSheets(item) {
    const record = hostGeometry.get(item);
    if (!record) return;
    syncStyleSheet(record);
    for (const child of record.imp) syncStyleSheets(child);
  }

  // Text written into a node that a <style> owns changes that style's sheet.
  function styleTextChanged(node) {
    const owner = impOwner.get(node);
    syncStyleSheet(owner && hostGeometry.get(owner));
  }

  // The DOM shim calls these when a <style> joins or leaves document.head.
  global.__ract_style_sheets_attach = function (host) {
    syncStyleSheets(host);
    global.__ract_dirty = true;
  };
  global.__ract_style_sheets_detach = function (host) {
    dropStyleSheets(host);
  };

  function setImpText(record, text) {
    detachAll(record);
    if (text !== "") {
      const node = makeTextNode(text);
      impOwner.set(node, record.host);
      ownImp(record).push(node);
    }
    syncStyleSheet(record);
    global.__ract_dirty = true;
  }

  function escapeHtml(text, attribute) {
    const out = String(text).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
    return attribute ? out.replace(/"/g, "&quot;") : out;
  }

  function attributesText(record) {
    let out = "";
    const cls = classValue(record);
    if (cls) out += ' class="' + escapeHtml(cls, true) + '"';
    const style = styleText(record);
    if (style) out += ' style="' + escapeHtml(style, true) + '"';
    for (const [name, value] of record.attributes ?? []) {
      if (value === null || name === "className" || name === "style") continue;
      if (typeof value === "boolean") {
        if (value) out += " " + name.toLowerCase();
        continue;
      }
      out += " " + (PROP_ATTR.get(name) ?? name.toLowerCase()) + '="' + escapeHtml(value, true) + '"';
    }
    return out;
  }

  function serializeImp(record) {
    let out = "";
    for (const item of renderedChildren(record)) {
      if (typeof item === "string") {
        out += escapeHtml(item, false);
        continue;
      }
      const child = hostGeometry.get(item);
      if (!child) {
        out += escapeHtml(item.data, false);
        continue;
      }
      out += "<" + child.tag + attributesText(child) + ">";
      if (!VOID_TAGS.has(child.tag)) out += serializeImp(child) + "</" + child.tag + ">";
    }
    return out;
  }

  const VOID_TAGS = new Set(["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr"]);
  const ENTITY = new Map([["amp", "&"], ["lt", "<"], ["gt", ">"], ["quot", '"'], ["apos", "'"], ["nbsp", " "]]);

  function decodeEntities(text) {
    return String(text).replace(/&(#[xX][0-9a-fA-F]+|#\d+|[A-Za-z]+);/g, (all, name) => {
      if (name[0] === "#") {
        const code = name[1] === "x" || name[1] === "X" ? parseInt(name.slice(2), 16) : parseInt(name.slice(1), 10);
        return code <= 0x10ffff ? String.fromCodePoint(code) : all;
      }
      return ENTITY.get(name.toLowerCase()) ?? all;
    });
  }

  function applyAttributes(host, text) {
    const record = hostGeometry.get(host);
    const re = /([^\s"'<>\/=]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+)))?/g;
    let m;
    while ((m = re.exec(text))) {
      writeAttribute(record, m[1], decodeEntities(m[2] ?? m[3] ?? m[4] ?? ""));
    }
  }

  // Small HTML subset for innerHTML: elements, void tags, quoted or bare attributes, text, comments
  // and raw style/script bodies. Anything it does not understand is skipped, never thrown.
  function parseHtml(html) {
    const src = String(html);
    const top = [];
    const stack = [{ tag: null, host: null, items: top }];
    const addText = raw => {
      if (!raw) return;
      const node = makeTextNode(decodeEntities(raw));
      const owner = stack[stack.length - 1];
      impOwner.set(node, owner.host);
      owner.items.push(node);
    };
    let i = 0;
    while (i < src.length) {
      const lt = src.indexOf("<", i);
      if (lt < 0) {
        addText(src.slice(i));
        break;
      }
      addText(src.slice(i, lt));
      i = lt;
      const rest = src.slice(i);
      if (rest.startsWith("<!--")) {
        const end = src.indexOf("-->", i + 4);
        i = end < 0 ? src.length : end + 3;
        continue;
      }
      let m = /^<\/([A-Za-z][\w-]*)[^>]*>/.exec(rest);
      if (m) {
        const tag = m[1].toLowerCase();
        for (let k = stack.length - 1; k > 0; k--) {
          if (stack[k].tag === tag) {
            stack.length = k;
            break;
          }
        }
        i += m[0].length;
        continue;
      }
      m = /^<([A-Za-z][\w-]*)((?:\s+[^\s"'<>\/=]+(?:\s*=\s*(?:"[^"]*"|'[^']*'|[^\s"'=<>`]+))?)*)\s*(\/?)>/.exec(rest);
      if (!m) {
        if (/^<[A-Za-z\/!]/.test(rest)) {
          const gt = src.indexOf(">", i);
          i = gt < 0 ? src.length : gt + 1;
        } else {
          addText("<");
          i += 1;
        }
        continue;
      }
      const tag = m[1].toLowerCase();
      const owner = stack[stack.length - 1];
      const host = createHost(tag);
      applyAttributes(host, m[2]);
      impOwner.set(host, owner.host);
      host.parentElement = owner.host;
      owner.items.push(host);
      i += m[0].length;
      const record = hostGeometry.get(host);
      if (tag === "style" || tag === "script") {
        const close = src.toLowerCase().indexOf("</" + tag, i);
        const raw = src.slice(i, close < 0 ? src.length : close);
        if (raw) {
          const node = makeTextNode(raw);
          impOwner.set(node, host);
          ownImp(record).push(node);
          if (tag === "style") syncStyleSheet(record);
        }
        const gt = close < 0 ? -1 : src.indexOf(">", close);
        i = gt < 0 ? src.length : gt + 1;
      } else if (!m[3] && !VOID_TAGS.has(tag)) {
        stack.push({ tag, host, items: ownImp(record) });
      }
    }
    return top;
  }

  function setImpHtml(record, html) {
    detachAll(record);
    let items = [];
    try {
      items = parseHtml(html);
    } catch (_) {
      // shortcut: a parser bug drops this innerHTML instead of throwing into the app; no error surfaces.
      items = [];
    }
    for (const item of items) {
      impOwner.set(item, record.host);
      if (hostGeometry.has(item)) item.parentElement = record.host;
    }
    record.imp = items;
    syncStyleSheet(record);
    global.__ract_dirty = true;
  }

  function impVnode(item) {
    const record = hostGeometry.get(item);
    if (!record) return { type: "__text__", props: { value: String(item.data) }, children: [], imp: item };
    if (record.tag === "style" || record.tag === "script") return null;
    // Imperative attributes such as id reach CSS only through the merged props, as React hosts get them.
    const props = hasOverrides(record) ? mergeOverrides(record, record.props) : record.props;
    return { type: record.tag, props, children: [], imp: record };
  }


  // The record's click closure is created once and reused, so a frame only pushes its id.
  function clickFnOf(record) {
    if (!record.clickFn) {
      const onClick = function (bounds) {
        const host = clickHostOf.get(onClick);
        hostGeometry.get(host).clickRect = bounds ?? null;
        dispatchThrough(host, makeMouseEvent("click", host));
      };
      record.clickFn = onClick;
      clickHostOf.set(onClick, record.host);
    }
    return record.clickFn;
  }

  // The kinds a host's pointer callback serves, as a mask in POINTER_KINDS order: each kind a React prop or a listener asks for.
  function pointerKindsOf(record, props) {
    let kinds = 0;
    const host = record.host;
    // A host that never had a listener costs one WeakMap probe here, not one per kind.
    const listening = eventListeners.has(host);
    for (let k = 0; k < POINTER_KINDS.length; k++) {
      const kind = POINTER_KINDS[k];
      const asked = typeof props[kind.react] === "function" || typeof props[kind.reactPointer] === "function" ||
        (listening && (hasListeners(host, kind.type) || hasListeners(host, kind.pointer)));
      if (asked) kinds |= 1 << k;
    }
    return kinds;
  }

  function hasListeners(target, type) {
    const sets = eventListeners.get(target)?.get(type);
    return !!sets && sets.capture.size + sets.bubble.size > 0;
  }

  // One kind at one host: its listeners (at target, so no bubbling here) and its React handler, each with a fresh event.
  // A stopPropagation in a listener also keeps the React handler from running, as it keeps React's root from hearing it.
  function firePointer(record, kind, x, y, target) {
    const host = record.host;
    const props = record.props;
    for (const [type, reactName] of [[kind.type, kind.react], [kind.pointer, kind.reactPointer]]) {
      const handler = typeof props[reactName] === "function" ? props[reactName] : null;
      const listening = hasListeners(host, type);
      if (!handler && !listening) continue;
      const event = makeMouseEvent(type, target.host, kind.bubbles);
      event.clientX = x;
      event.clientY = y;
      if (type !== kind.type) event.pointerType = "mouse";
      const stops = trackStopPropagation(event);
      if (listening) fireAt(host, event, "target", stops);
      if (handler && !stops.stop) {
        event.currentTarget = host;
        handler(event);
      }
    }
  }

  // The callback native calls for this host: [kind, x, y, target id]. The target is the innermost host under the pointer.
  function pointerFnOf(record) {
    if (!record.pointerFn) {
      record.pointerFn = function (nums) {
        const kind = POINTER_KINDS[nums[0]];
        if (!kind) return;
        const target = pointerRecords.get(nums[3]) ?? record;
        firePointer(record, kind, nums[1], nums[2], target);
      };
    }
    return record.pointerFn;
  }

  // Reading geometry asks the next commit to measure this host; hosts never read stay unmeasured.
  function requestBounds(record) {
    if (record.wantsBounds) return;
    record.wantsBounds = true;
    if (!settling) markFrameDirty();
    // A box the commit left unmeasured is measured once the frame commits again.
    else if (record.layoutSeq !== commitSeq) frameWrites = true;
  }

  // Bounds are current while no tree mutation has happened since the commit that measured them. A stale read
  // lays out now: a ref or an effect reads the tree its frame committed, any other read renders first. A read made in a
  // render body gets the bounds it last had, because a render is not re-entered.
  function boundsOf(record) {
    global.__ract_viewport_reads++;
    requestBounds(record);
    // A ref or an effect reads what its own layout gives, so that layout does not ask for its render again.
    if (!settling) noteBoundsRead(record);
    const scroll = global.__ract_scroll_stamp();
    const stale = record.measuredGen !== mutationGen || record.measuredScroll !== scroll
      || record.measuredWrites !== scrollWrites;
    if (stale && (settling || !rendering)) {
      if (settling) layOutCommit();
      else syncLayout();
      record.measuredGen = lastCommitGen;
      record.measuredScroll = scroll;
      record.measuredWrites = scrollWrites;
    }
    if (settling) noteBoundsRead(record);
    return record.bounds ?? null;
  }

  // App-driven scrolling. A write records [key, kind, a, b], which the host takes with the next frame and applies once,
  // clamped to that frame's layout. The key is the record's id, or 0 for the document. Kind 0 is an offset (top, left,
  // NaN for an axis left alone), kind 1 an alignment (block, inline).
  let scrollRequests = [];
  // The records of the pending requests whose box no commit has named yet.
  const scrollUnnamed = new Map();
  let scrollWrites = 0;
  const SCROLL_ALIGN = { start: 0, center: 1, end: 2, nearest: 3 };
  const NO_METRICS = [0, 0, 0, 0];
  function requestScroll(record, kind, a, b) {
    // The next commit names the element's box, so the host can find it.
    if (record) record.scrollKeyed = true;
    scrollRequests.push([record ? record.id : 0, kind, a, b]);
    if (record && !record.scrollNamed) scrollUnnamed.set(record.id, record);
    scrollWrites++;
    markFrameDirty();
  }
  global.__ract_peek_scroll_requests = () => scrollRequests;
  global.__ract_take_scroll_requests = () => {
    // An effect that runs after its frame's commit, as at the mount, asks for a box that frame does not name. Its request
    // and those after it wait for the next frame, which the request has already asked for.
    const waits = ([id]) => {
      const record = scrollUnnamed.get(id);
      return record !== undefined && !record.scrollNamed && record.host.isConnected === true;
    };
    const first = scrollUnnamed.size ? scrollRequests.findIndex(waits) : -1;
    const taken = scrollRequests;
    scrollRequests = first < 0 ? [] : taken.splice(first);
    if (first < 0) scrollUnnamed.clear();
    return taken;
  };

  // [client width, client height, scroll height, scroll top] as of the last layout, pending scrolls applied.
  function scrollMetrics(host) {
    const record = recordOf(host);
    if (!record) return NO_METRICS;
    boundsOf(record);
    return record.scrollState ?? NO_METRICS;
  }

  // scrollTo(x, y) and scrollTo({ top, left }) as [top, left].
  const scrollArgs = (x, y) => (x !== null && typeof x === "object" ? [x.top, x.left] : [y, x]);
  const offsetArg = value => (value === undefined ? NaN : Number(value) || 0);

  function scrollHost(host, top, left) {
    const record = recordOf(host);
    if (!record) return;
    let y = offsetArg(top);
    // scrollHeight read in a render body is the last frame's. Writing that value back means "to the end", which is the end
    // of the new content.
    if (rendering && y === record.heightRead) y = Infinity;
    requestScroll(record, 0, y, offsetArg(left));
    const state = record.scrollState;
    if (state && !Number.isNaN(y)) {
      record.scrollState = [state[0], state[1], state[2], Math.max(0, Math.min(y, state[2] - state[1]))];
    }
  }

  global.scrollTo = global.scroll = (x, y) => {
    const [top, left] = scrollArgs(x, y);
    requestScroll(null, 0, offsetArg(top), offsetArg(left));
  };

  // The scroll event of a host whose offset moved, by the user or by the app. It comes after the layout that showed it.
  function queueScrollEvent(record) {
    if (record.scrollQueued) return;
    record.scrollQueued = true;
    global.setTimeout(() => {
      record.scrollQueued = false;
      const host = record.host;
      if (!host || host.isConnected !== true) return;
      const event = new global.Event("scroll", { bubbles: false });
      Object.assign(event, { target: host, currentTarget: host });
      event.nativeEvent = event;
      try {
        record.props.onScroll?.(event);
      } catch (e) {
        if (typeof console !== "undefined") console.error("SCROLL_THROW:", e && e.stack ? e.stack : String(e));
      }
      dispatchThrough(host, event);
    }, 0);
  }

  // A read belongs to the component that makes it (its render, or the effect it queued), so a box that moves re-renders
  // that component alone. A read with no component (an event handler, a ref callback) keeps the full frame.
  function noteBoundsRead(record) {
    if (currentEntry) {
      if (!record.readers) record.readers = new Set();
      record.readers.add(currentEntry);
    } else {
      record.unownedRead = true;
    }
  }

  // A layout that moved a box asks for the frame its readers need. A box that nothing read (a ref alone, or a parent
  // measured for one) asks for the full frame once it stops moving (see deferFeedback).
  function markBoxMoved(record) {
    if (record.unownedRead) {
      markFrameDirty();
      return;
    }
    let read = false;
    if (record.readers) {
      for (const entry of record.readers) {
        if (entry.dead) {
          record.readers.delete(entry);
          continue;
        }
        read = true;
        entry.dirty = true;
        ownedRequest = true;
        dirtyFlag = true;
      }
    }
    if (!read) deferFeedback();
  }

  // A drag moves such boxes at every step, and a frame for each step would render the whole tree. So their full frame
  // waits until they have stopped: each move restarts the settle timer, and the max timer bounds the wait while they
  // keep moving. Timers run in the tick, so the frame they ask for is rendered by the runner's next tick.
  const FEEDBACK_SETTLE_MS = 100;
  const FEEDBACK_MAX_MS = 500;
  let feedbackSettle = null;
  let feedbackMax = null;
  function flushFeedback() {
    if (feedbackSettle !== null) global.clearTimeout(feedbackSettle);
    if (feedbackMax !== null) global.clearTimeout(feedbackMax);
    feedbackSettle = null;
    feedbackMax = null;
    markFrameDirty();
  }
  function deferFeedback() {
    if (feedbackSettle !== null) global.clearTimeout(feedbackSettle);
    feedbackSettle = global.setTimeout(flushFeedback, FEEDBACK_SETTLE_MS);
    if (feedbackMax === null) feedbackMax = global.setTimeout(flushFeedback, FEEDBACK_MAX_MS);
  }

  // `onLayout`: the records whose box, relative to their parent's, may differ from the one their handler last had.
  const layoutQueue = [];
  let layoutTimer = null;
  // Set by a commit that holds a host with `onLayout`, so the frame lays out and the handlers run before it shows.
  let hearsLayout = false;

  // A box is delivered after its parent's, which the same commit measured. A scrolled parent moves its children's boxes
  // without moving them inside it, so its offset is taken back.
  function noteLayout(record, box) {
    const parent = record.layoutParent;
    const from = parent?.bounds;
    record.layoutRect = [box[0] - (from?.[0] ?? 0), box[1] - (from?.[1] ?? 0) + (parent?.scrollState?.[3] ?? 0), box[2], box[3]];
    if (record.layoutQueued || sameNumbers(record.layoutSent, record.layoutRect)) return;
    record.layoutQueued = true;
    layoutQueue.push(record);
    scheduleLayoutEvents();
  }

  const sameNumbers = (a, b) => a !== undefined && a.every((value, index) => value === b[index]);

  // A layout made outside a render, by a paint, a resize or a read, is heard on the next tick. One made by a frame for
  // itself is heard there, and the timer finds nothing left.
  function scheduleLayoutEvents() {
    if (rendering || layoutTimer !== null) return;
    layoutTimer = global.setTimeout(() => {
      layoutTimer = null;
      sendLayoutEvents();
    }, 0);
  }

  function sendLayoutEvents() {
    for (const record of layoutQueue.splice(0)) {
      record.layoutQueued = false;
      const handler = record.props.onLayout;
      // The box may be back where it was, and the element or its handler may be gone.
      if (typeof handler !== "function" || record.host.isConnected !== true) continue;
      if (sameNumbers(record.layoutSent, record.layoutRect)) continue;
      record.layoutSent = record.layoutRect;
      const [x, y, width, height] = record.layoutRect;
      try {
        handler({ nativeEvent: { layout: { x, y, width, height } } });
      } catch (e) {
        if (typeof console !== "undefined") console.error("LAYOUT_THROW:", e && e.stack ? e.stack : String(e));
      }
    }
    if (layoutQueue.length) scheduleLayoutEvents();
  }

  // The native renders and lays the tree out, then returns each measured host's box. The frame's callbacks are
  // restored afterwards, so the ids that the frame on screen holds still reach their own closures.
  function syncLayout() {
    const frameCallbacks = callbacks;
    deliverBoxes(global.__ract_layout_now());
    callbacks = frameCallbacks;
    markFrameDirty();
  }

  // Lays out the tree the running frame committed, with what its refs and effects have written since. Nothing renders.
  function layOutCommit() {
    if (frameWrites) commitTree();
    deliverBoxes(global.__ract_layout_now(committedRoot));
  }

  function deliverBoxes(boxes) {
    for (const box of boxes ?? []) {
      const fn = callbacks[box[0]];
      if (typeof fn === "function") fn(box.slice(1));
    }
  }

  const recordOf = host => hostGeometry.get(host);
  const asNode = item => (typeof item === "string" ? makeTextNode(item) : item);

  function siblingOf(host, step, elementsOnly) {
    const parent = host.parentElement;
    const record = parent ? hostGeometry.get(parent) : null;
    if (!record) return null;
    const list = elementsOnly ? childHosts(record) : renderedChildren(record);
    const at = list.indexOf(host);
    const next = at < 0 ? undefined : list[at + step];
    return next === undefined ? null : elementsOnly ? next : asNode(next);
  }

  // The document base resolves link hrefs; an unparsable value reads back raw, as in the browser.
  function absoluteUrl(raw) {
    if (typeof global.URL !== "function") return raw;
    try {
      return new global.URL(raw, global.document?.baseURI ?? "http://localhost/").href;
    } catch (_) {
      return raw;
    }
  }

  // dataset is live: camelCase keys map to data-* attributes in the same attribute store.
  function makeDataset(host) {
    if (typeof Proxy !== "function") return {};
    const attr = key => "data-" + String(key).replace(/[A-Z]/g, c => "-" + c.toLowerCase());
    // shortcut: keys are not enumerable (no ownKeys trap), so Object.keys(dataset) is empty. Upgrade by adding ownKeys.
    return new Proxy({}, {
      get(_, key) { return typeof key === "string" ? host.getAttribute(attr(key)) ?? undefined : undefined; },
      set(_, key, value) { if (typeof key === "string") host.setAttribute(attr(key), String(value)); return true; },
      has(_, key) { return typeof key === "string" && host.hasAttribute(attr(key)); },
      deleteProperty(_, key) { if (typeof key === "string") host.removeAttribute(attr(key)); return true; },
    });
  }

  const HostProto = {
    get tagName() { return String(recordOf(this).tag).toUpperCase(); },
    get nodeName() { return String(recordOf(this).tag).toUpperCase(); },
    nodeType: 1,
    get ownerDocument() { return global.document; },
    get _connected() { return this.isConnected === true; },
    set _connected(_value) {},
    getAttribute(name) { return readAttribute(recordOf(this), name); },
    setAttribute(name, value) { writeAttribute(recordOf(this), name, String(value)); },
    // Scrolling, which the host applies to the next frame (see requestScroll). Views scroll vertically only, so the left
    // offset is always 0, and `behavior: "smooth"` is instant.
    scrollTo(x, y) { scrollHost(this, ...scrollArgs(x, y)); },
    scroll(x, y) { scrollHost(this, ...scrollArgs(x, y)); },
    scrollBy(x, y) {
      const [top, left] = scrollArgs(x, y);
      if (top !== undefined) scrollHost(this, scrollMetrics(this)[3] + (Number(top) || 0), left);
    },
    scrollIntoView(arg) {
      const record = recordOf(this);
      if (!record) return;
      const options = arg !== null && typeof arg === "object" ? arg : { block: arg === false ? "end" : "start" };
      requestScroll(record, 1, SCROLL_ALIGN[options.block] ?? 0, SCROLL_ALIGN[options.inline] ?? 3);
    },
    get scrollTop() { return scrollMetrics(this)[3]; },
    set scrollTop(value) { scrollHost(this, value, undefined); },
    get scrollLeft() { return 0; },
    set scrollLeft(value) { scrollHost(this, undefined, value); },
    get scrollHeight() {
      const height = scrollMetrics(this)[2];
      const record = recordOf(this);
      if (rendering && record) record.heightRead = height;
      return height;
    },
    get scrollWidth() { return scrollMetrics(this)[0]; },
    get clientWidth() { return scrollMetrics(this)[0]; },
    get clientHeight() { return scrollMetrics(this)[1]; },
    removeAttribute(name) { writeAttribute(recordOf(this), name, null); },
    hasAttribute(name) { return readAttribute(recordOf(this), name) !== null; },
    getAttributeNames() {
      const record = recordOf(this);
      const names = [];
      const seen = new Set();
      const add = prop => {
        const attr = PROP_ATTR.get(prop) ?? String(prop).toLowerCase();
        if (seen.has(attr)) return;
        seen.add(attr);
        if (readAttribute(record, attr) !== null) names.push(attr);
      };
      for (const key of Object.keys(record.props)) {
        const value = record.props[key];
        if (key === "children" || key === "key" || key === "ref" || key.startsWith("__")) continue;
        if (typeof value === "function" || (value !== null && typeof value === "object" && key !== "style")) continue;
        add(key);
      }
      if (record.attributes) for (const key of record.attributes.keys()) add(key);
      add("className");
      add("style");
      return names;
    },
    // Libraries detect elements with Object.prototype.toString ("[object HTMLDivElement]").
    get [Symbol.toStringTag]() {
      return this.nodeType === 11 ? "DocumentFragment" : "HTMLElement";
    },
    getBoundingClientRect() {
      const record = recordOf(this);
      return rectFromBounds(boundsOf(record) ?? record.clickRect ?? [0, 0, 0, 0]);
    },
    contains(candidate) {
      for (let current = candidate; current; current = current.parentElement) {
        if (current === this) return true;
      }
      return false;
    },
    querySelector(selector) { return queryHosts(selector, this)[0] ?? null; },
    querySelectorAll(selector) { return queryHosts(selector, this); },
    matches(selector) { return matchesSelector(this, selector); },
    closest(selector) {
      const hits = new Set(selectHosts(selector, treeGroups(this)));
      for (let el = this; el; el = el.parentElement) {
        if (hits.has(el)) return el;
      }
      return null;
    },
    appendChild(child) { return insertImp(this, child, null); },
    insertBefore(child, before) { return insertImp(this, child, before ?? null); },
    removeChild(child) { return removeImp(this, child); },
    replaceChild(child, old) {
      if (child !== old) {
        insertImp(this, child, old);
        removeImp(this, old);
      }
      return old;
    },
    remove() {
      const parent = this.parentElement;
      if (!parent) return;
      if (hostGeometry.has(parent)) removeImp(parent, this);
      // A plain parent such as document.head removes its own child.
      else if (typeof parent.removeChild === "function") parent.removeChild(this);
    },
    focus() {},
    addEventListener(type, listener, options) { addListener(this, type, listener, options); },
    removeEventListener(type, listener, options) { removeListener(this, type, listener, options); },
    dispatchEvent(event) { return dispatchThrough(this, event); },
    get className() { return String(classValue(recordOf(this)) ?? ""); },
    set className(value) { setClassValue(recordOf(this), value); },
    get id() { return readAttribute(recordOf(this), "id") ?? ""; },
    set id(value) { writeAttribute(recordOf(this), "id", String(value)); },
    get children() { return childHosts(recordOf(this)); },
    get textContent() { return textOf(recordOf(this)); },
    set textContent(value) { setImpText(recordOf(this), value == null ? "" : String(value)); },
    get innerHTML() { return serializeImp(recordOf(this)); },
    set innerHTML(value) { setImpHtml(recordOf(this), value == null ? "" : String(value)); },
    get childNodes() { return renderedChildren(recordOf(this)).map(asNode); },
    get firstChild() { return renderedChildren(recordOf(this)).map(asNode)[0] ?? null; },
    get lastChild() {
      const list = renderedChildren(recordOf(this));
      return list.length ? asNode(list[list.length - 1]) : null;
    },
    get firstElementChild() { return childHosts(recordOf(this))[0] ?? null; },
    get lastElementChild() {
      const list = childHosts(recordOf(this));
      return list[list.length - 1] ?? null;
    },
    get childElementCount() { return childHosts(recordOf(this)).length; },
    get parentNode() { return this.parentElement ?? null; },
    set parentNode(value) { this.parentElement = value; },
    get nextSibling() { return siblingOf(this, 1, false); },
    get previousSibling() { return siblingOf(this, -1, false); },
    get nextElementSibling() { return siblingOf(this, 1, true); },
    get previousElementSibling() { return siblingOf(this, -1, true); },
    get offsetLeft() { return boundsOf(recordOf(this))?.[0] ?? 0; },
    get offsetTop() { return boundsOf(recordOf(this))?.[1] ?? 0; },
    get offsetWidth() { return boundsOf(recordOf(this))?.[2] ?? 0; },
    get offsetHeight() { return boundsOf(recordOf(this))?.[3] ?? 0; },
    get classList() {
      const record = recordOf(this);
      if (!record.classList) record.classList = makeHostClassList(record);
      return record.classList;
    },
    get style() {
      const record = recordOf(this);
      if (!record.style) record.style = makeHostStyle(record);
      return record.style;
    },
    set style(value) {
      const record = recordOf(this);
      if (typeof value === "string") setCssText(record, value);
      else if (value && typeof value === "object") {
        for (const name of Object.keys(value)) styleSet(record, name, value[name]);
      }
    },
    get title() { return readAttribute(recordOf(this), "title") ?? ""; },
    set title(value) { writeAttribute(recordOf(this), "title", value == null ? null : String(value)); },
    get alt() { return readAttribute(recordOf(this), "alt") ?? ""; },
    set alt(value) { writeAttribute(recordOf(this), "alt", value == null ? null : String(value)); },
    get src() { return readAttribute(recordOf(this), "src") ?? ""; },
    set src(value) { writeAttribute(recordOf(this), "src", value == null ? null : String(value)); },
    get href() {
      const record = recordOf(this);
      const raw = readAttribute(record, "href");
      if (raw === null) return "";
      // Only links read back absolute; the attribute itself stays as written.
      return record.tag === "link" ? absoluteUrl(raw) : raw;
    },
    set href(value) { writeAttribute(recordOf(this), "href", value == null ? null : String(value)); },
    get rel() { return readAttribute(recordOf(this), "rel") ?? ""; },
    set rel(value) { writeAttribute(recordOf(this), "rel", value == null ? null : String(value)); },
    get dataset() {
      const record = recordOf(this);
      if (!record.dataset) record.dataset = makeDataset(this);
      return record.dataset;
    },
    get disabled() { return readBool(recordOf(this), "disabled"); },
    set disabled(value) { writeAttribute(recordOf(this), "disabled", Boolean(value)); },
    get value() {
      const record = recordOf(this);
      if (record.uncontrolled && !isCheckable(record)) return String(inputValues.get(record.inputKey) ?? "");
      return readAttribute(record, "value") ?? "";
    },
    set value(value) {
      const record = recordOf(this);
      const next = value == null ? "" : String(value);
      if (record.uncontrolled && !isCheckable(record)) {
        inputValues.set(record.inputKey, next);
        global.__ract_dirty = true;
      } else {
        writeAttribute(record, "value", next);
      }
    },
    get checked() {
      const record = recordOf(this);
      if (record.uncontrolled && isCheckable(record)) return inputValues.get(record.inputKey) === true;
      return readBool(record, "checked");
    },
    set checked(value) {
      const record = recordOf(this);
      if (record.uncontrolled && isCheckable(record)) {
        inputValues.set(record.inputKey, Boolean(value));
        global.__ract_dirty = true;
      } else {
        writeAttribute(record, "checked", Boolean(value));
      }
    },
  };

  function createHost(tag) {
    const record = createRecord(String(tag).toLowerCase());
    const host = Object.create(HostProto);
    record.host = host;
    hostGeometry.set(host, record);
    host.isConnected = false;
    host.parentElement = null;
    return host;
  }

  // Debug aid for the footprint claim: own function properties and lazily allocated maps of a host.
  global.__ract_host_footprint = function (host) {
    const record = hostGeometry.get(host);
    if (!record) return null;
    let ownFunctions = 0;
    for (const key of Object.getOwnPropertyNames(host)) {
      if (typeof host[key] === "function") ownFunctions++;
    }
    const lazy = [record.attributes, record.attrBase, record.styleBase, record.observers].filter(Boolean).length;
    return { ownFunctions, lazyMaps: lazy, imperativeChildren: record.imp.length };
  };
  global.__ract_create_element = tag => createHost(tag);
  global.__ract_find_dom_node = findDOMNode;
  global.__ract_create_fragment = function () {
    const fragment = createHost("#document-fragment");
    Object.defineProperties(fragment, {
      nodeType: { value: 11 },
      nodeName: { value: "#document-fragment" },
      tagName: { value: undefined },
    });
    return fragment;
  };
  global.__ract_text_node = text => makeTextNode(text);
  global.__ract_wire_event_target = target => wireEventTarget(target);

  // Splices imperative items into the committed children, before their anchors where they have one.
  function interleaveImp(children, record) {
    const pending = new Map();
    const tail = [];
    for (const item of record.imp) {
      const vnode = impVnode(item);
      if (!vnode) continue;
      const anchor = impAnchor.get(item);
      if (anchor) {
        let list = pending.get(anchor);
        if (!list) {
          list = [];
          pending.set(anchor, list);
        }
        list.push(vnode);
      } else {
        tail.push(vnode);
      }
    }
    const out = [];
    for (const child of children) {
      const entry = child.type !== "__text__" && child.slot !== undefined
        ? hostNodes.get(child.slot + ":" + child.type) : undefined;
      const group = entry ? pending.get(entry.host) : undefined;
      if (group) {
        out.push(...group);
        pending.delete(entry.host);
      }
      out.push(child);
    }
    for (const group of pending.values()) out.push(...group);
    return out.concat(tail);
  }

  // The prop that carries an image's URL, for the element types that load one.
  const IMAGE_SRC_PROPS = new Map([["img", "src"], ["Image", "src"], ["video", "poster"]]);

  function commitHostNodes(tree) {
    const next = new Map();
    const attach = [];
    // [mount id, src] pairs for image elements, applied once the tree is committed.
    const imageOps = [];
    const seq = ++commitSeq;
    hearsLayout = false;
    const inject = clickListeners > 0;
    const pointerNext = new Map();
    let order = 0;
    function visit(node, parent, portal) {
      if (!node || node.type === "__text__") return;
      let reach = portal ?? null;
      if (node.type === "__fragment__") {
        if (node.props && node.props.portal != null) reach = node.props.portal;
      } else {
        // The render's own props are the base for imperative writes. node.props is replaced at every commit, so a
        // second commit in the same frame must not read the merged props back in as React's props.
        const props = node.reactProps ?? (node.reactProps = node.props);
        const imp = node.imp;
        const key = imp ? "#" + imp.id : node.slot + ":" + node.type;
        let record = imp ?? hostNodes.get(key);
        if (!record || (props.__ractExistingRef && props.__ractExistingRef !== record.host)) {
          record = createRecord(node.type);
          record.host = props.__ractExistingRef ?? Object.create(HostProto);
          hostGeometry.set(record.host, record);
        }
        record.seq = seq;
        record.boundsRead = false;
        record.props = props;
        record.inputKey = node.inputKey ?? null;
        record.uncontrolled = node.uncontrolled === true;
        let committedProps = props;
        if (hasOverrides(record)) {
          pruneOverrides(record, props);
          if (hasOverrides(record)) committedProps = mergeOverrides(record, props);
        }
        // Callback ids live on the node, so a later commit of the same node reuses them instead of registering again.
        if (committedProps.__onClickId == null) {
          if (inject && node.clickId === undefined) node.clickId = registerCallback(clickFnOf(record));
          if (node.clickId !== undefined) committedProps = { ...committedProps, __onClickId: node.clickId };
        }
        if (node.layoutId !== undefined) committedProps = { ...committedProps, __onLayoutId: node.layoutId };
        if (record.scrollKeyed) {
          committedProps = { ...committedProps, __scrollKey: record.id };
          record.scrollNamed = true;
        }
        // A host that a React pointer prop or a pointer listener serves gets a pointer callback, on the node as click's is. A
        // host with neither gets nothing, so native makes no box for it.
        const pointerKinds = pointerKindsOf(record, props);
        if (pointerKinds !== 0) {
          if (node.pointerId === undefined) node.pointerId = registerCallback(pointerFnOf(record));
          committedProps = {
            ...committedProps, __onPointerId: node.pointerId, __pointerKinds: pointerKinds, __pointerKey: record.id,
          };
          pointerNext.set(record.id, record);
        }
        node.props = committedProps;
        if (committedProps.__onClickId != null) {
          const onClick = callbacks[committedProps.__onClickId];
          if (onClick) clickHostOf.set(onClick, record.host);
        }
        record.reactClick = committedProps.__onClickId != null ? (callbacks[committedProps.__onClickId]?.reactFn ?? null) : null;
        record.portalFrom = reach && (!parent || parent.portal !== reach) ? reach : null;
        if (!imp) record.host.parentElement = parent?.record.host ?? null;
        record.host.isConnected = true;
        next.set(key, record);
        // A new record is a mount. Its id goes on the node, where bridge_elements reads it for CSS backgrounds.
        if (record.mountId == null) record.mountId = global.__ract_image_mount(record);
        node.__mountId = record.mountId;
        if (IMAGE_SRC_PROPS.has(node.type)) {
          // node.props holds a host write to src (an attribute override), which replaces the React value.
          const url = node.props[IMAGE_SRC_PROPS.get(node.type)];
          imageOps.push(record.mountId, url == null ? "" : String(url));
        }
        const ref = props.ref;
        if (record.ref !== ref) {
          setHostRef(record.ref, null);
          record.ref = ref;
          attach.push(() => setHostRef(ref, record.host));
        }
        // A box measured only for `onLayout` asks for no frame when it moves: the handler hears of it, and no more.
        const read = !!(ref || props.__ractExistingRef || record.observers?.size || record.wantsBounds || props.onScroll);
        const heard = typeof props.onLayout === "function";
        record.layoutParent = parent?.record ?? null;
        if (!heard) record.layoutSent = undefined;
        if (read || heard) {
          hearsLayout ||= heard;
          if (parent) measure(parent.node, parent.record, read);
          measure(node, record, read);
        }
        record.index = ++order;
        record.texts = null;
        // A frame can commit twice, so the imperative items interleave into the children the render produced.
        if (node.__ractOwnChildren === undefined) node.__ractOwnChildren = node.children;
        node.children = record.imp.length ? interleaveImp(node.__ractOwnChildren, record) : node.__ractOwnChildren;
        parent = { node, record, portal: reach };
      }
      for (const child of node.children) {
        if (child.type !== "__text__") {
          visit(child, parent, reach);
        } else if (parent && !child.imp) {
          // React text is numbered like a sibling, so textContent keeps its place among the elements.
          const owner = parent.record;
          if (!owner.texts) owner.texts = [];
          owner.texts.push(++order, child.props.value);
        }
      }
    }
    function measure(node, record, read) {
      record.boundsRead ||= read;
      record.layoutSeq = seq;
      if (node.layoutId !== undefined) return;
      node.layoutId = registerCallback(numbers => {
        // A frame may commit again, and its layout is of the last commit.
        record.measuredGen = lastCommitGen;
        record.measuredScroll = global.__ract_scroll_stamp();
        record.measuredWrites = scrollWrites;
        // The box, then the scroll metrics, which move no box: a new offset or content height renders nothing.
        const bounds = numbers.slice(0, 12);
        record.scrollState = numbers.slice(12);
        const top = record.scrollState[3] ?? 0;
        if (top !== (record.scrollSeen ?? 0)) {
          record.scrollSeen = top;
          queueScrollEvent(record);
        }
        if (typeof record.props.onLayout === "function") noteLayout(record, bounds);
        if (record.bounds?.every((value, index) => value === bounds[index])) return;
        record.bounds = bounds;
        if (record.boundsRead || record.wantsBounds) markBoxMoved(record);
        if (record.observers) for (const observer of record.observers) observer.schedule();
      });
      node.props = { ...node.props, __onLayoutId: node.layoutId };
    }
    visit(tree, null);
    pointerRecords = pointerNext;
    // Records not visited this commit are gone. A host that another record now owns is skipped.
    for (const record of hostNodes.values()) {
      if (record.seq === seq) continue;
      // Unmounted even when another record now owns the host, so its image state is dropped either way.
      if (record.mountId != null) global.__ract_image_unmount(record.mountId);
      if (hostGeometry.get(record.host) !== record) continue;
      record.host.isConnected = false;
      setHostRef(record.ref, null);
      dropListeners(record.host);
      dropStyleSheets(record.host);
    }
    hostNodes = next;
    invalidateChildIndex();
    for (let i = 0; i < imageOps.length; i += 2) global.__ract_image_src(imageOps[i], imageOps[i + 1]);
    return attach;
  }

  // Commits the tree of the frame, then gives the refs their hosts. A second commit in a frame brings what was written since.
  function commitTree() {
    committedRoot = withBodyItems(frameTree);
    frameWrites = false;
    committing = true;
    let attach;
    try {
      attach = commitHostNodes(committedRoot);
    } finally {
      committing = false;
    }
    lastCommitGen = mutationGen;
    global.__ract_commit_seq = commitSeq;
    const inLayout = layoutPhase;
    layoutPhase = true;
    try {
      for (const apply of attach) apply();
    } finally {
      layoutPhase = inLayout;
    }
  }
  let commitSeq = 0;

  let bodyHost = null;
  global.__ract_body_host = function () {
    if (!bodyHost) {
      bodyHost = createHost("body");
      bodyHost.isConnected = true;
    }
    return bodyHost;
  };

  function withBodyItems(tree) {
    if (!bodyHost || hostGeometry.get(bodyHost).imp.length === 0) return tree;
    const extra = [];
    for (const item of hostGeometry.get(bodyHost).imp) {
      const vnode = impVnode(item);
      if (vnode) extra.push(vnode);
    }
    return { type: "__fragment__", props: {}, children: tree ? [tree, ...extra] : extra };
  }

  global.__ract_render_frame = function () {
    const wasRendering = rendering;
    rendering = true;
    try {
      let root = renderFrame();
      for (let renders = 1; layoutUpdate && renders < MAX_FRAME_RENDERS; renders++) root = renderFrame();
      return root;
    } finally {
      rendering = wasRendering;
      settling = layoutPhase = false;
      frameTree = committedRoot = null;
    }
  };

  function renderFrame() {
    renderGen++;
    fullRender = fullRequest || !ownedRequest;
    fullRequest = false;
    ownedRequest = false;
    activeHooks = [];
    hookCursor = 0;
    callbacks = [];
    renderedInputs = new Set();
    renderedStyles = [];
    pendingEffects = [];
    global.__ract_dirty = false;
    settling = layoutPhase = layoutUpdate = false;
    let tree = null;
    try {
      if (rootComponent) {
        // The same root element each frame, so the root can skip its render when no state update of its own asked for one.
        if (rootVnodeOf !== rootComponent) {
          rootVnodeOf = rootComponent;
          rootVnode = typeof rootComponent === "function" ? { type: rootComponent, props: {}, children: [] } : rootComponent;
        }
        tree = expandNode(rootVnode, "root");
      }
    } catch (error) {
      if (!error || typeof error.then !== "function") throw error;
      trackSuspensePromise(error);
      return null;
    }
    pruneComponents();
    for (const [path, last] of providedAt) {
      if (last.gen !== renderGen) providedAt.delete(path);
    }
    for (const key of inputValues.keys()) {
      if (!renderedInputs.has(key)) inputValues.delete(key);
    }
    if (!withBodyItems(tree)) return null;
    global.__ract_rendered_styles = renderedStyles.join("\n");
    frameTree = tree;
    settling = true;
    commitTree();
    for (let i = 0; i < pendingEffects.length; i++) {
      const item = pendingEffects[i];
      // The geometry an effect reads belongs to the component that queued it (see noteBoundsRead).
      currentEntry = item.owner;
      layoutPhase = item.layout;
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
      currentEntry = null;
    }
    layoutPhase = false;
    if (frameWrites) commitTree();
    // What an `onLayout` sets is rendered before the frame shows, as what a layout effect sets is.
    if (hearsLayout) {
      layOutCommit();
      layoutPhase = true;
      sendLayoutEvents();
      layoutPhase = false;
      if (frameWrites) commitTree();
    }
    settling = false;
    return committedRoot;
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
    PureComponent,
    createRef,
    useState,
    useReducer,
    useEffect,
    useLayoutEffect,
    useInsertionEffect: useLayoutEffect,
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
  // The session the app runs in. `user` is who a server's client said it is, and "" with no server or no authentication
  // (JsEngine::set_user).
  Object.defineProperty(global, "ract", { value: Object.freeze({ user: "" }), writable: true, configurable: true });
})(globalThis);
