// Opt-in Electron renderer compatibility (RACT_ELECTRON_COMPAT=1 or
// JsEngine::enable_electron_compat()). Lets an app's own Electron preload run unchanged:
//   - Ract.require("electron") gives { ipcRenderer, contextBridge, shell, webUtils, webFrame }.
//   - ipcRenderer.invoke/sendSync/send route to native commands of the same channel name
//     (register them with JsEngine::register_command / register_async_command).
//   - Ract.electron.handle(channel, fn) answers a channel in JS (ipcMain.handle equivalent).
//   - The host pushes main→renderer messages with __ract_electron_emit(channel, ...args).
// The global `require` is left alone on purpose: bundles probe it to detect Node and
// misbehave when it returns something.
(function (global) {
  if (global.__ract_electron) return;

  const listeners = new Map();
  // JS-side main-process handlers (ipcMain.handle equivalent), checked before native commands.
  const handlers = new Map();
  // Electron rejects invoke() on a channel with no ipcMain handler. Lenient mode resolves
  // with `fallback` instead, so a UI can boot before every channel has a native handler.
  const config = { lenient: true, fallback: undefined };
  const isMissing = (e) => /Unknown native command/.test(String(e && e.message ? e.message : e));
  const payload = (args) => (args.length === 0 ? null : args.length === 1 ? args[0] : args);
  const event = (channel) => ({ sender: ipcRenderer, senderId: 0, channel: channel, ports: [] });

  function on(channel, fn) {
    if (!listeners.has(channel)) listeners.set(channel, []);
    listeners.get(channel).push(fn);
    return ipcRenderer;
  }
  function removeListener(channel, fn) {
    const list = listeners.get(channel);
    if (list) {
      const i = list.indexOf(fn);
      if (i >= 0) list.splice(i, 1);
    }
    return ipcRenderer;
  }

  const ipcRenderer = {
    invoke(channel) {
      const args = Array.prototype.slice.call(arguments, 1);
      const lenient = config.lenient, fallback = config.fallback;
      if (handlers.has(channel)) {
        try {
          return Promise.resolve(handlers.get(channel).apply(null, [event(channel)].concat(args)));
        } catch (e) {
          return Promise.reject(e);
        }
      }
      return global.Ract.invoke(String(channel), payload(args)).catch(function (e) {
        if (lenient && isMissing(e)) return fallback;
        throw e;
      });
    },
    send(channel) {
      ipcRenderer.invoke.apply(null, arguments).catch(function (e) {
        console.warn("[electron-compat] send(" + channel + ") failed: " + (e && e.message ? e.message : e));
      });
    },
    sendSync(channel) {
      const args = Array.prototype.slice.call(arguments, 1);
      if (handlers.has(channel)) return handlers.get(channel).apply(null, [event(channel)].concat(args));
      try {
        return global.Ract.invokeSync(String(channel), payload(args));
      } catch (e) {
        if (config.lenient && isMissing(e)) return config.fallback;
        throw e;
      }
    },
    on: on,
    addListener: on,
    once(channel, fn) {
      const wrap = function () {
        removeListener(channel, wrap);
        return fn.apply(this, arguments);
      };
      return on(channel, wrap);
    },
    off: removeListener,
    removeListener: removeListener,
    removeAllListeners(channel) {
      if (channel === undefined) listeners.clear();
      else listeners.delete(channel);
      return ipcRenderer;
    },
    listenerCount(channel) {
      return (listeners.get(channel) || []).length;
    },
    postMessage(channel, message) {
      ipcRenderer.send(channel, message);
    },
  };

  const contextBridge = {
    // There is no isolated world here, so exposing is a plain global assignment.
    exposeInMainWorld(key, api) {
      global[key] = api;
    },
    exposeInIsolatedWorld(_worldId, key, api) {
      global[key] = api;
    },
  };

  const electron = {
    ipcRenderer: ipcRenderer,
    contextBridge: contextBridge,
    shell: {
      // Opens in the system browser, as Electron does from a preload.
      openExternal(url) {
        return global.__ract_open_external && global.__ract_open_external(String(url))
          ? Promise.resolve()
          : Promise.reject(new Error("openExternal failed: " + url));
      },
    },
    webUtils: {
      getPathForFile: (file) => (file && (file.path || file.name)) || "",
    },
    webFrame: {
      getZoomFactor: () => 1,
      setZoomFactor() {},
      getZoomLevel: () => 0,
      setZoomLevel() {},
    },
  };

  global.__ract_electron_emit = function (channel) {
    const args = Array.prototype.slice.call(arguments, 1);
    const list = (listeners.get(channel) || []).slice();
    for (const fn of list) {
      try {
        fn.apply(null, [event(channel)].concat(args));
      } catch (e) {
        console.error("[electron-compat] listener for " + channel + " threw: " + (e && e.stack ? e.stack : e));
      }
    }
    global.__ract_dirty = true;
    return list.length;
  };

  global.__ract_electron = {
    config: config,
    electron: electron,
    handle(channel, fn) { handlers.set(String(channel), fn); },
    removeHandler(channel) { handlers.delete(String(channel)); },
    emit: global.__ract_electron_emit,
  };
  global.__ract_register_module("electron", electron);
  if (global.Ract) global.Ract.electron = global.__ract_electron;
})(globalThis);
