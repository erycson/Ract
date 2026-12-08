// Service workers and the Cache API. A service worker is a Worker thread. Messages both ways are
// envelopes { t, ... } sent through the Worker clone codec, so transfer and SharedArrayBuffer work too.
// The window keeps the registration state; the worker keeps its own lifecycle state. Installed in every
// engine, including workers, where it only defines the worker scope.
(function (global) {
  const { addListeners, encodeMessage, decodeMessage, attach, detach } = global.__ract_worker_internals;
  const windowClientId = "window-" + Math.random().toString(36).slice(2);
  let inWorker = false;

  function pageHref() {
    return global.location?.href || "http://localhost/";
  }

  function errorText(error) {
    return String(error?.message ?? error);
  }

  function invalidState(message) {
    return new global.DOMException(message, "InvalidStateError");
  }

  function abortError() {
    return new global.DOMException("The operation was aborted.", "AbortError");
  }

  function flatHeaders(headers) {
    const flat = [];
    headers.forEach((value, name) => { flat.push(name, value); });
    return flat;
  }

  function pairsOf(flat) {
    const pairs = [];
    for (let i = 0; i + 1 < flat.length; i += 2) pairs.push([flat[i], flat[i + 1]]);
    return pairs;
  }

  function stripFragment(href) {
    return href.split("#")[0];
  }

  function sameBytes(a, b) {
    if (!a || !b || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
    return true;
  }

  function responseFrom(data) {
    const response = new global.Response(data.body, {
      status: data.status,
      statusText: data.statusText,
      headers: pairsOf(data.headers),
    });
    response.url = data.url;
    return response;
  }

  // ---------- Client (the worker's view of a page) ----------

  class Client {
    constructor(descriptor) {
      this.id = descriptor.id;
      this.url = descriptor.url;
      this.type = descriptor.type;
    }

    postMessage(message, transfer) {
      sendToPage({ t: "clientMessage", clientId: this.id, data: message }, transfer);
    }
  }

  // ---------- Worker scope ----------

  // The worker side is the only place these exist, so a page never sees a half-built event.
  class ExtendableEvent {
    constructor(type) {
      this.type = type;
      this.defaultPrevented = false;
      this._open = false;
      this._waits = [];
    }

    waitUntil(promise) {
      if (!this._open) throw invalidState("waitUntil() must be called while the event is dispatched");
      this._waits.push(Promise.resolve(promise));
    }
  }

  class FetchEvent extends ExtendableEvent {
    constructor(request, clientId) {
      super("fetch");
      this.request = request;
      this.clientId = clientId;
      this.resultingClientId = "";
      this._response = null;
    }

    respondWith(response) {
      if (!this._open || this._response) throw invalidState("respondWith() must be called once, during dispatch");
      this._response = Promise.resolve(response);
    }
  }

  // shortcut: waitUntil() on a FetchEvent is accepted but does not hold the response, upgrade when a worker must keep running after respondWith()
  let workerState = "installing";
  let nextRequestId = 1;
  const pendingRequests = new Map();

  function sendToPage(envelope, transfer) {
    const encoded = encodeMessage(envelope, transfer);
    global.__ract_worker_reply(encoded.json, encoded.blobs, encoded.shared, encoded.transfer);
  }

  // A request the worker makes of its page (clients.*). The page answers with a "reply" envelope.
  function askPage(op, args) {
    return new Promise((resolve, reject) => {
      const reqId = nextRequestId++;
      pendingRequests.set(reqId, { resolve, reject });
      sendToPage({ t: "request", reqId, op, args });
    });
  }

  const clients = {
    claim() {
      return askPage("claim", {}).then(() => undefined);
    },
    // shortcut: matchAll lists window clients only, so the worker and sharedworker types match nothing; upgrade when workers can be clients
    matchAll(options) {
      const args = { includeUncontrolled: Boolean(options?.includeUncontrolled), type: options?.type ?? "window" };
      return askPage("matchAll", args).then(list => list.map(descriptor => new Client(descriptor)));
    },
    get(id) {
      return askPage("clientGet", { id: String(id) })
        .then(descriptor => (descriptor ? new Client(descriptor) : undefined));
    },
  };

  function runLifecycle(type, succeed, fail) {
    const event = new ExtendableEvent(type);
    event._open = true;
    try {
      global.dispatchEvent(event);
    } catch (error) {
      event._open = false;
      return fail(errorText(error));
    }
    event._open = false;
    Promise.all(event._waits).then(succeed, error => fail(errorText(error)));
  }

  function runActivate() {
    workerState = "activating";
    runLifecycle(
      "activate",
      () => { workerState = "activated"; sendToPage({ t: "activated" }); },
      error => { workerState = "redundant"; sendToPage({ t: "activateFailed", error }); },
    );
  }

  // Runs the page's fetch against this worker's fetch listeners. The page falls back to the network
  // when no respondWith() was called, and rejects when the listener threw or the response is unusable.
  function serveFetch(envelope) {
    let event = null;
    try {
      const request = new global.Request(envelope.url, {
        method: envelope.method,
        headers: pairsOf(envelope.headers),
        body: envelope.body,
      });
      event = new FetchEvent(request, envelope.clientId);
      event._open = true;
      global.dispatchEvent(event);
      event._open = false;
    } catch (error) {
      if (event) event._open = false;
      sendToPage({ t: "fetchResult", reqId: envelope.reqId, kind: "error", error: errorText(error) });
      return;
    }
    if (!event._response) {
      sendToPage({ t: "fetchResult", reqId: envelope.reqId, kind: "passthrough" });
      return;
    }
    event._response
      .then(response => {
        if (!(response instanceof global.Response)) throw new TypeError("respondWith() needs a Response");
        if (response.type === "error") throw new TypeError("respondWith() received a network error response");
        return response.arrayBuffer().then(buffer => ({
          status: response.status,
          statusText: response.statusText,
          url: response.url,
          headers: flatHeaders(response.headers),
          body: new Uint8Array(buffer),
        }));
      })
      .then(
        response => sendToPage({ t: "fetchResult", reqId: envelope.reqId, kind: "response", response }),
        error => sendToPage({ t: "fetchResult", reqId: envelope.reqId, kind: "error", error: errorText(error) }),
      );
  }

  function settleRequest(envelope) {
    const pending = pendingRequests.get(envelope.reqId);
    if (!pending) return;
    pendingRequests.delete(envelope.reqId);
    if (envelope.ok) pending.resolve(envelope.value);
    else pending.reject(invalidState(envelope.error));
  }

  function receiveFromPage(payload, blobs, shared) {
    let envelope;
    try {
      envelope = decodeMessage(payload, blobs, shared);
    } catch (error) {
      console.error("Service worker dropped a message:", errorText(error));
      return;
    }
    try {
      switch (envelope.t) {
        case "message":
          global.dispatchEvent({
            type: "message",
            data: envelope.data,
            source: new Client({ id: envelope.clientId, url: envelope.clientUrl, type: "window" }),
          });
          break;
        case "fetch":
          serveFetch(envelope);
          break;
        case "activate":
          runActivate();
          break;
        case "reply":
          settleRequest(envelope);
          break;
      }
    } catch (error) {
      console.error("Service worker error:", errorText(error));
    }
  }

  // Called by the worker thread after the script's top-level code has run.
  global.__ract_enter_service_worker = function (url, scope) {
    global.__ract_enter_worker(url);
    delete global.postMessage;
    inWorker = true;
    const selfWorker = {
      scriptURL: url,
      get state() { return workerState; },
    };
    // shortcut: the worker registration exposes only scope and active; installing and waiting are always null and update and unregister are absent; upgrade when workers need their pending versions
    global.registration = {
      scope,
      get active() { return selfWorker; },
      installing: null,
      waiting: null,
    };
    global.clients = clients;
    global.skipWaiting = function () {
      sendToPage({ t: "skipWaiting" });
      return Promise.resolve(undefined);
    };
    global.__ract_worker_receive = receiveFromPage;
    Promise.resolve().then(() => runLifecycle(
      "install",
      () => { workerState = "installed"; sendToPage({ t: "installed" }); },
      error => { workerState = "redundant"; sendToPage({ t: "installFailed", error }); },
    ));
  };

  // ---------- Window: navigator.serviceWorker ----------

  // shortcut: registrations live in memory for this engine only, so a restarted app starts with none; upgrade when Ract persists registrations
  const registrations = new Map();
  const fetches = new Map();
  let controller = null;
  let nextFetchId = 1;
  let resolveReady;
  const readyPromise = new Promise(resolve => { resolveReady = resolve; });
  let readyResolved = false;

  function sendToWorker(id, envelope, transfer) {
    const encoded = encodeMessage(envelope, transfer);
    global.__ract_worker_send(id, encoded.json, encoded.blobs, encoded.shared, encoded.transfer);
  }

  class ServiceWorker {
    constructor(registration, scriptURL, id) {
      this._registration = registration;
      this._id = id;
      this._state = "installing";
      this._previous = null;
      this._skipWaiting = false;
      this._retired = false;
      this.scriptURL = scriptURL;
      addListeners(this);
    }

    get state() {
      return this._state;
    }

    postMessage(message, transfer) {
      if (this._state === "redundant") throw invalidState("postMessage() on a redundant service worker");
      sendToWorker(this._id, { t: "message", clientId: windowClientId, clientUrl: pageHref(), data: message }, transfer);
    }
  }

  class ServiceWorkerRegistration {
    constructor(scope) {
      this.scope = scope;
      this._installing = null;
      this._waiting = null;
      this._active = null;
      this._scriptURL = null;
      this._script = null;
      addListeners(this);
    }

    get installing() {
      return this._installing;
    }

    get waiting() {
      return this._waiting;
    }

    get active() {
      return this._active;
    }

    // shortcut: an update reads the script with the main context's asset reader, which searches more roots than the worker spawn; upgrade when both share one resolver
    async update() {
      if (registrations.get(this.scope) !== this) throw invalidState("The registration has been unregistered.");
      const bytes = await fetchScript(new global.URL(this._scriptURL));
      if (registrations.get(this.scope) !== this || sameBytes(bytes, this._script)) return this;
      startInstalling(this, this._scriptURL, bytes);
      return this;
    }

    async unregister() {
      if (registrations.get(this.scope) !== this) return false;
      registrations.delete(this.scope);
      for (const worker of [this._installing, this._waiting, this._active]) {
        if (worker) retire(worker);
      }
      return true;
    }
  }

  class ServiceWorkerContainer {
    constructor() {
      addListeners(this);
      this.onmessage = null;
      this.oncontrollerchange = null;
    }

    get controller() {
      return controller;
    }

    get ready() {
      return readyPromise;
    }

    register(scriptURL, options) {
      return Promise.resolve().then(() => registerWorker(scriptURL, options));
    }

    getRegistration(clientURL) {
      return Promise.resolve().then(() => {
        const href = new global.URL(clientURL === undefined ? pageHref() : String(clientURL), pageHref()).href;
        let best;
        for (const registration of registrations.values()) {
          if (href.startsWith(registration.scope) && (!best || registration.scope.length > best.scope.length)) {
            best = registration;
          }
        }
        return best;
      });
    }

    getRegistrations() {
      return Promise.resolve().then(() => Array.from(registrations.values()));
    }

    // shortcut: messages are delivered as soon as they arrive, since Ract has no document-load step to wait for; startMessages() is accepted and does nothing
    startMessages() {}
  }

  const container = new ServiceWorkerContainer();

  // ract-dom's shim creates navigator with the host's fields, but only when it is missing. This accessor
  // lets that assignment happen and then attaches serviceWorker to the object it stores. Dedicated workers
  // also assign navigator, after location is set, and they must not gain a container.
  let navigatorValue;
  Object.defineProperty(global, "navigator", {
    configurable: true,
    enumerable: true,
    get() { return navigatorValue; },
    set(value) {
      navigatorValue = value;
      if (value && typeof value === "object" && global.location === undefined) {
        Object.defineProperty(value, "serviceWorker", { value: container, enumerable: true, configurable: true });
      }
    },
  });

  async function fetchScript(url) {
    const response = await global.__ract_network_fetch(url.href);
    if (!response.ok) throw new TypeError("Failed to register a ServiceWorker: the script returned " + response.status);
    return new Uint8Array(await response.arrayBuffer());
  }

  async function registerWorker(scriptURL, options) {
    const page = new global.URL(pageHref());
    const script = new global.URL(String(scriptURL), page);
    if (script.origin !== page.origin) throw new TypeError("Failed to register a ServiceWorker: the script must be same-origin.");
    // shortcut: any same-origin scope is accepted, where browsers also require it under the script directory unless Service-Worker-Allowed says otherwise; upgrade when that header is read
    const scope = options?.scope !== undefined
      ? new global.URL(String(options.scope), page).href
      : new global.URL("./", script).href;
    if (new global.URL(scope).origin !== page.origin) throw new TypeError("Failed to register a ServiceWorker: the scope must be same-origin.");
    const existing = registrations.get(scope);
    if (existing && existing._scriptURL === script.href) return existing;
    const bytes = await fetchScript(script);
    // Another register() may have finished while the script was fetched.
    const current = registrations.get(scope);
    if (current && current._scriptURL === script.href) return current;
    const registration = current ?? new ServiceWorkerRegistration(scope);
    startInstalling(registration, script.href, bytes);
    if (!current) registrations.set(scope, registration);
    return registration;
  }

  // Starts a worker thread for the script. Installation then runs on the thread, reported back as envelopes.
  function startInstalling(registration, href, bytes) {
    const id = global.__ract_service_worker_start(new global.URL(href).pathname, href, registration.scope);
    const worker = new ServiceWorker(registration, href, id);
    attach(id, workerEndpoint(worker));
    if (registration._installing) retire(registration._installing);
    registration._scriptURL = href;
    registration._script = bytes;
    registration._installing = worker;
    registration.dispatchEvent({ type: "updatefound" });
    return worker;
  }

  function workerEndpoint(worker) {
    return {
      dispatchEvent(event) {
        if (event.type === "message") onWorkerEnvelope(worker, event.data);
        else if (event.type === "error") {
          console.error("Service worker error:", event.message);
          retire(worker);
        }
        // Returning false keeps Worker's own error log quiet, since the error was reported above.
        return false;
      },
      terminate() {
        retire(worker);
      },
    };
  }

  function setState(worker, state) {
    if (worker._state === state) return;
    worker._state = state;
    worker.dispatchEvent({ type: "statechange", target: worker });
  }

  // Ends a worker: removes it from its registration, stops its thread and fails the page fetches it owned.
  // Idempotent, since a failing thread reaches it through both the error path and terminate().
  function retire(worker) {
    if (worker._retired) return;
    worker._retired = true;
    const registration = worker._registration;
    if (registration._installing === worker) registration._installing = null;
    if (registration._waiting === worker) registration._waiting = null;
    if (registration._active === worker) registration._active = null;
    setState(worker, "redundant");
    detach(worker._id);
    global.__ract_worker_terminate(worker._id);
    for (const [reqId, entry] of fetches) {
      if (entry.worker !== worker) continue;
      fetches.delete(reqId);
      entry.detach?.();
      entry.reject(new TypeError("Failed to fetch: the service worker stopped"));
    }
  }

  function onWorkerEnvelope(worker, envelope) {
    const registration = worker._registration;
    switch (envelope.t) {
      case "installed":
        if (worker._state !== "installing") return;
        setState(worker, "installed");
        if (registration._installing === worker) registration._installing = null;
        // Without an active worker, or with skipWaiting() called, the new worker activates now.
        if (registration._active && !worker._skipWaiting) {
          registration._waiting = worker;
        } else {
          activate(worker);
        }
        return;
      case "installFailed":
        console.error("Service worker install failed:", envelope.error);
        retire(worker);
        return;
      case "activated":
        onActivated(worker);
        return;
      case "activateFailed": {
        if (registration._active === worker) registration._active = worker._previous;
        worker._previous = null;
        console.error("Service worker activation failed:", envelope.error);
        retire(worker);
        return;
      }
      case "skipWaiting":
        worker._skipWaiting = true;
        if (registration._waiting === worker) activate(worker);
        return;
      case "request":
        answer(worker, envelope);
        return;
      case "clientMessage":
        if (envelope.clientId === windowClientId) {
          container.dispatchEvent({ type: "message", data: envelope.data, source: worker });
        }
        return;
      case "fetchResult":
        settleFetch(envelope);
        return;
    }
  }

  function activate(worker) {
    const registration = worker._registration;
    worker._previous = registration._active;
    registration._waiting = null;
    registration._active = worker;
    setState(worker, "activating");
    sendToWorker(worker._id, { t: "activate" });
  }

  function onActivated(worker) {
    const registration = worker._registration;
    setState(worker, "activated");
    const previous = worker._previous;
    worker._previous = null;
    if (previous && previous !== worker) retire(previous);
    if (!readyResolved && pageHref().startsWith(registration.scope)) {
      readyResolved = true;
      resolveReady(registration);
    }
  }

  // shortcut: each engine has one window client, so a worker sees only its own page; upgrade when one engine can host several pages
  function windowClient() {
    return { id: windowClientId, url: pageHref(), type: "window" };
  }

  // Answers a request from the worker's clients.* calls. Claiming hands this page to the worker.
  function answer(worker, envelope) {
    const registration = worker._registration;
    const inScope = pageHref().startsWith(registration.scope);
    const reply = (ok, value, error) => sendToWorker(worker._id, { t: "reply", reqId: envelope.reqId, ok, value, error });
    switch (envelope.op) {
      case "claim":
        if (registration._active !== worker) return reply(false, undefined, "clients.claim() needs the active service worker");
        if (controller !== worker) {
          controller = worker;
          reply(true);
          container.dispatchEvent({ type: "controllerchange", target: container });
        } else {
          reply(true);
        }
        return;
      case "matchAll": {
        const type = envelope.args.type;
        const list = [];
        if (inScope && (type === "window" || type === "all") && (envelope.args.includeUncontrolled || controller === worker)) {
          list.push(windowClient());
        }
        return reply(true, list);
      }
      case "clientGet":
        return reply(true, inScope && envelope.args.id === windowClientId ? windowClient() : undefined);
      default:
        return reply(false, undefined, "Unknown client request");
    }
  }

  // Routes a page fetch through the controlling worker. Null means no controller covers the page, so
  // the page uses the network. Otherwise the promise yields the worker's Response, or undefined to fall through.
  global.__ract_sw_route = function (input, init) {
    if (inWorker || !controller || controller._state !== "activated") return null;
    if (!pageHref().startsWith(controller._registration.scope)) return null;
    return routeFetch(controller, input, init);
  };

  async function routeFetch(worker, input, init) {
    const source = input instanceof global.Request ? input : null;
    const raw = source ? source.url : (typeof input === "string" ? input : String(input));
    const href = stripFragment(new global.URL(raw, pageHref()).href);
    const request = new global.Request(href, Object.assign({
      method: source?.method,
      headers: source?.headers,
      body: source?.body,
      signal: source?.signal,
    }, init || {}));
    if (request.signal?.aborted) throw abortError();
    const body = request.body == null ? null : new Uint8Array(await new global.Response(request.body).arrayBuffer());
    const reqId = nextFetchId++;
    return new Promise((resolve, reject) => {
      const entry = { worker, resolve, reject, detach: null };
      const signal = request.signal;
      if (signal) {
        const onAbort = () => {
          if (!fetches.delete(reqId)) return;
          entry.detach?.();
          reject(abortError());
        };
        signal.addEventListener("abort", onAbort);
        entry.detach = () => signal.removeEventListener("abort", onAbort);
      }
      fetches.set(reqId, entry);
      sendToWorker(worker._id, {
        t: "fetch",
        reqId,
        clientId: windowClientId,
        clientUrl: pageHref(),
        url: href,
        method: request.method,
        headers: flatHeaders(request.headers),
        body,
      });
    });
  }

  function settleFetch(envelope) {
    const entry = fetches.get(envelope.reqId);
    if (!entry) return;
    fetches.delete(envelope.reqId);
    entry.detach?.();
    if (envelope.kind === "passthrough") entry.resolve(undefined);
    else if (envelope.kind === "response") entry.resolve(responseFrom(envelope.response));
    else entry.reject(new TypeError("Failed to fetch: " + envelope.error));
  }

  // ---------- Cache API (window and worker) ----------

  function cacheKey(request) {
    const raw = typeof request === "string" ? request : (request instanceof global.Request ? request.url : String(request));
    return stripFragment(new global.URL(raw, pageHref()).href);
  }

  function methodOf(request) {
    if (typeof request === "string") return "GET";
    return request instanceof global.Request ? request.method : "GET";
  }

  // shortcut: Vary is ignored when matching, so a response matches on its URL alone; upgrade when a site relies on Vary
  class Cache {
    constructor(name) {
      this._name = name;
    }

    async match(request, options) {
      if (!options?.ignoreMethod && methodOf(request) !== "GET") return undefined;
      const [entry] = global.__ract_cache_find(this._name, cacheKey(request), Boolean(options?.ignoreSearch), false);
      return entry ? responseFrom(entry) : undefined;
    }

    async matchAll(request, options) {
      if (request !== undefined && !options?.ignoreMethod && methodOf(request) !== "GET") return [];
      const key = request === undefined ? undefined : cacheKey(request);
      return global.__ract_cache_find(this._name, key, Boolean(options?.ignoreSearch), true).map(entry => responseFrom(entry));
    }

    async put(request, response) {
      if (methodOf(request) !== "GET") throw new TypeError("Cache.put() only stores GET requests.");
      if (!(response instanceof global.Response)) throw new TypeError("Cache.put() needs a Response.");
      if (response.status === 206) throw new TypeError("Cache.put() cannot store a partial (206) response.");
      if (response.bodyUsed) throw new TypeError("Cache.put() needs a response whose body is unused.");
      const body = new Uint8Array(await response.arrayBuffer());
      global.__ract_cache_put(this._name, cacheKey(request), response.status, response.statusText, flatHeaders(response.headers), body);
    }

    add(request) {
      return this.addAll([request]);
    }

    async addAll(requests) {
      const list = Array.from(requests);
      const responses = await Promise.all(list.map(request => global.fetch(request)));
      for (const response of responses) {
        if (!response.ok) throw new TypeError("Cache.addAll() received a non-ok response: " + response.status);
      }
      for (let i = 0; i < list.length; i++) await this.put(list[i], responses[i]);
    }

    async delete(request, options) {
      if (!options?.ignoreMethod && methodOf(request) !== "GET") return false;
      return global.__ract_cache_remove(this._name, cacheKey(request), Boolean(options?.ignoreSearch));
    }

    async keys(request, options) {
      if (request !== undefined && !options?.ignoreMethod && methodOf(request) !== "GET") return [];
      const key = request === undefined ? undefined : cacheKey(request);
      return global.__ract_cache_keys(this._name, key, Boolean(options?.ignoreSearch)).map(url => new global.Request(url));
    }
  }

  class CacheStorage {
    async open(name) {
      const cacheName = String(name);
      global.__ract_cache_open(cacheName);
      return new Cache(cacheName);
    }

    async has(name) {
      return global.__ract_cache_has(String(name));
    }

    async delete(name) {
      return global.__ract_cache_drop(String(name));
    }

    async keys() {
      return global.__ract_cache_names();
    }

    async match(request, options) {
      if (!options?.ignoreMethod && methodOf(request) !== "GET") return undefined;
      const [entry] = global.__ract_cache_find(options?.cacheName, cacheKey(request), Boolean(options?.ignoreSearch), false);
      return entry ? responseFrom(entry) : undefined;
    }
  }

  global.Client = Client;
  global.ExtendableEvent = ExtendableEvent;
  global.FetchEvent = FetchEvent;
  global.ServiceWorker = ServiceWorker;
  global.ServiceWorkerRegistration = ServiceWorkerRegistration;
  global.ServiceWorkerContainer = ServiceWorkerContainer;
  global.Cache = Cache;
  global.CacheStorage = CacheStorage;
  global.caches = new CacheStorage();
})(globalThis);
