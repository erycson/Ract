(function (global) {
  const workers = new Map();
  // The worker transport copies messages. A shared buffer cannot cross this
  // boundary, so expose the same capabilities as a non-isolated browser.
  delete global.SharedArrayBuffer;

  function addListeners(target) {
    const listeners = new Map();
    target.addEventListener = function (type, callback) {
      if (!callback) return;
      if (!listeners.has(type)) listeners.set(type, new Set());
      listeners.get(type).add(callback);
    };
    target.removeEventListener = function (type, callback) {
      listeners.get(type)?.delete(callback);
    };
    target.dispatchEvent = function (event) {
      const callbacks = listeners.get(event.type);
      if (callbacks) {
        for (const callback of Array.from(callbacks)) {
          if (!callbacks.has(callback)) continue;
          if (typeof callback === "function") callback.call(target, event);
          else callback.handleEvent?.(event);
        }
      }
      const handler = target["on" + event.type];
      if (typeof handler === "function") handler.call(target, event);
      return !event.defaultPrevented;
    };
  }

  function serialize(message, transfer) {
    if (transfer && (transfer.length || transfer.transfer?.length)) {
      throw new TypeError("Worker transfer lists are unsupported");
    }
    return JSON.stringify([message], (_key, value) => {
      if (value instanceof ArrayBuffer || ArrayBuffer.isView(value)) {
        throw new TypeError("Binary Worker messages are unsupported");
      }
      return value;
    });
  }

  class MessagePort {
    #peer;
    #open = true;
    #started = false;
    #queue = [];
    #handler = null;

    constructor() {
      addListeners(this);
    }

    static pair() {
      const port1 = new MessagePort();
      const port2 = new MessagePort();
      port1.#peer = port2;
      port2.#peer = port1;
      return { port1, port2 };
    }

    postMessage(message, transfer) {
      const peer = this.#peer;
      if (!this.#open || !peer?.#open) return;
      const data = JSON.parse(serialize(message, transfer))[0];
      peer.#queue.push(data);
      peer.#flush();
    }

    get onmessage() { return this.#handler; }
    set onmessage(handler) {
      this.#handler = handler;
      this.start();
    }

    start() {
      this.#started = true;
      this.#flush();
    }

    close() {
      this.#open = false;
      this.#queue.length = 0;
    }

    #flush() {
      if (!this.#started || !this.#open) return;
      for (const data of this.#queue.splice(0)) {
        global.setTimeout(() => {
          if (this.#open) this.dispatchEvent({ type: "message", data });
        }, 0);
      }
    }
  }

  global.MessagePort = MessagePort;
  global.MessageChannel = class MessageChannel {
    constructor() { Object.assign(this, MessagePort.pair()); }
  };

  global.Worker = class Worker {
    constructor(script, options) {
      if (options?.type && options.type !== "classic") {
        throw new TypeError("Only classic Worker scripts are supported");
      }
      const page = global.location?.href || "http://localhost/";
      const url = new global.URL(String(script), page);
      if (url.origin !== new global.URL(page).origin) {
        throw new TypeError("Worker requires a same-origin script");
      }
      addListeners(this);
      const id = global.__ract_worker_start(url.pathname, url.href);
      workers.set(id, this);
      this.postMessage = function (message, transfer) {
        if (workers.has(id)) global.__ract_worker_send(id, serialize(message, transfer));
      };
      this.terminate = function () {
        workers.delete(id);
        global.__ract_worker_terminate(id);
      };
    }
  };

  global.__ract_worker_dispatch = function (id, payload, isError) {
    const worker = workers.get(id);
    if (!worker) return;
    if (isError) {
      worker.terminate();
      const event = new global.Event("error", { cancelable: true });
      event.message = payload;
      if (worker.dispatchEvent(event)) console.error("Worker error:", payload);
    } else {
      worker.dispatchEvent({ type: "message", data: JSON.parse(payload)[0] });
    }
  };

  global.__ract_enter_worker = function (url) {
    global.self = global;
    global.location = new global.URL(url);
    global.navigator = {
      userAgent: "Ract/0.1 (Windows)",
      platform: "Win32",
      language: "en-US",
      languages: ["en-US", "en"],
    };
    addListeners(global);
    global.postMessage = function (message, transfer) {
      global.__ract_worker_reply(serialize(message, transfer));
    };
    global.importScripts = function (...scripts) {
      for (const script of scripts) global.__ract_worker_import(String(script));
    };
  };

  global.__ract_worker_receive = function (payload) {
    global.dispatchEvent({ type: "message", data: JSON.parse(payload)[0] });
  };
})(globalThis);
