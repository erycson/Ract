// Host side of Bruno's main process, only what an empty first run needs to leave "Loading..." (measurement harness):
// the default workspace in answer to renderer:ready, and a directory for its scratch collection.
Ract.electron.handle("renderer:ready", async () => {
  // The renderer subscribes right after it invokes this channel, so the events go out after that.
  await null;
  Ract.electron.emit("main:workspace-opened", "C:/Temp/ract-visual/bruno/default-workspace", "default", {
    opencollection: "1.0.0", name: "My Workspace", type: "default", collections: [], specs: [], docs: "",
  });
  Ract.electron.emit("main:workspaces-ready");
});
Ract.electron.handle("renderer:mount-workspace-scratch", () => "C:/Temp/ract-visual/bruno/scratch");
Ract.electron.handle("renderer:load-workspace-collections", () => []);
Ract.electron.handle("renderer:load-unopenable-workspace-collections", () => []);
Ract.electron.handle("renderer:load-workspace-apispecs", () => []);
Ract.electron.handle("renderer:mock-server-list-instances", () => ({ success: true, instances: [] }));

(function (require, process) {
(() => {
  var __getOwnPropNames = Object.getOwnPropertyNames;
  var __require = /* @__PURE__ */ ((x) => typeof require !== "undefined" ? require : typeof Proxy !== "undefined" ? new Proxy(x, {
    get: (a, b) => (typeof require !== "undefined" ? require : a)[b]
  }) : x)(function(x) {
    if (typeof require !== "undefined") return require.apply(this, arguments);
    throw Error('Dynamic require of "' + x + '" is not supported');
  });
  var __commonJS = (cb, mod) => function __require2() {
    return mod || (0, cb[__getOwnPropNames(cb)[0]])((mod = { exports: {} }).exports, mod), mod.exports;
  };

  // src/benchmark/memory.js
  var require_memory = __commonJS({
    "src/benchmark/memory.js"(exports, module) {
      var { app } = __require("electron");
      var getMainMemorySnapshot = () => {
        const mem = process.memoryUsage();
        let workingSet = null;
        try {
          const metrics = app.getAppMetrics();
          const mainMetric = metrics.find((metric) => metric.type === "Browser") || metrics[0];
          if (mainMetric?.memory?.workingSetSize != null) {
            workingSet = mainMetric.memory.workingSetSize * 1024;
          }
        } catch (err) {
        }
        return {
          heapUsed: mem.heapUsed,
          rss: mem.rss,
          workingSet
        };
      };
      module.exports = { getMainMemorySnapshot };
    }
  });

  // package.json
  var require_package = __commonJS({
    "package.json"(exports, module) {
      module.exports = {
        version: "2.0.0",
        name: "bruno",
        description: "Opensource API Client for Exploring and Testing APIs",
        homepage: "https://www.usebruno.com",
        repository: {
          type: "git",
          url: "https://github.com/usebruno/bruno.git"
        },
        private: true,
        main: "src/index.js",
        author: "Anoop M D <anoop.md1421@gmail.com> (https://helloanoop.com/)",
        scripts: {
          clean: "rimraf dist",
          dev: "electron .",
          debug: "electron . --inspect=9229",
          "dist:mac": "electron-builder --mac --config electron-builder-config.js",
          "dist:win": "electron-builder --win --config electron-builder-config.js",
          "dist:linux": "electron-builder --linux AppImage --config electron-builder-config.js",
          "dist:deb": "electron-builder --linux deb --config electron-builder-config.js",
          "dist:rpm": "electron-builder --linux rpm --config electron-builder-config.js",
          "dist:snap": "electron-builder --linux snap --config electron-builder-config.js",
          pack: "electron-builder --dir",
          test: "node --experimental-vm-modules $(npx which jest)",
          "test:ci": "node --experimental-vm-modules ../../node_modules/jest/bin/jest.js"
        },
        jest: {
          modulePaths: [
            "node_modules"
          ]
        },
        dependencies: {
          "@ai-sdk/anthropic": "3.0.15",
          "@ai-sdk/openai": "3.0.12",
          "@apidevtools/json-schema-ref-parser": "14.2.1",
          "@aws-sdk/credential-providers": "3.1019.0",
          "@lydell/node-pty": "^1.1.0",
          "@usebruno/common": "0.1.0",
          "@usebruno/converters": "^0.1.0",
          "@usebruno/filestore": "^0.1.0",
          "@usebruno/js": "0.12.0",
          "@usebruno/mock-server": "0.1.0",
          "@usebruno/node-machine-id": "^2.0.0",
          "@usebruno/requests": "^0.1.0",
          "@usebruno/schema": "0.7.0",
          "@usebruno/sqlite": "0.1.0",
          "adm-zip": "0.6.1",
          ai: "6.0.39",
          archiver: "^7.0.1",
          "aws4-axios": "^3.3.15",
          axios: "1.21.0",
          "axios-ntlm": "^1.4.2",
          chokidar: "^3.5.3",
          "content-disposition": "^0.5.4",
          decomment: "^0.9.5",
          diff: "^8.0.3",
          dotenv: "^16.0.3",
          "electron-is-dev": "^2.0.0",
          "electron-store": "^8.1.0",
          "electron-util": "^0.17.2",
          "extract-zip": "^2.0.1",
          "form-data": "4.0.6",
          "fs-extra": "^10.1.0",
          graphql: "^16.6.0",
          "http-proxy-agent": "^7.0.0",
          "iconv-lite": "^0.6.3",
          "is-valid-path": "^0.1.1",
          "js-yaml": "4.3.2",
          lodash: "4.18.1",
          "mime-types": "^2.1.35",
          nanoid: "3.3.18",
          qs: "6.16.1",
          "simple-git": "3.32.3",
          "socks-proxy-agent": "^8.0.2",
          "tough-cookie": "^6.0.0",
          uuid: "^10.0.0",
          workerpool: "10.0.2",
          yup: "^0.32.11",
          zod: "4.6.7"
        },
        optionalDependencies: {
          "dmg-license": "^1.0.11"
        },
        devDependencies: {
          "@electron/notarize": "^3.1.2",
          electron: "~43.8.4",
          "electron-builder": "^26.18.0",
          "electron-devtools-installer": "^4.0.0"
        }
      };
    }
  });

  // src/utils/benchmark.js
  var require_benchmark = __commonJS({
    "src/utils/benchmark.js"(exports, module) {
      var { performance } = __require("node:perf_hooks");
      var { getMainMemorySnapshot } = require_memory();
      var pkg = require_package();
      var isBenchmarkEnabled2 = () => {
        if (pkg.brunoBuild?.benchmark === true) {
          return true;
        }
        return process.env.BRUNO_BENCHMARK === "true";
      };
      var aggregator = null;
      var setBenchmarkAggregator = (nextAggregator) => {
        aggregator = nextAggregator;
      };
      var pushEvent = (event) => {
        if (!aggregator) {
          return;
        }
        aggregator.push(event);
      };
      var checkpoint = (name, meta = {}) => {
        if (!isBenchmarkEnabled2()) {
          return;
        }
        pushEvent({
          v: 1,
          type: "checkpoint",
          process: "main",
          name,
          wallTs: (/* @__PURE__ */ new Date()).toISOString(),
          monoMs: performance.now(),
          memory: getMainMemorySnapshot(),
          meta
        });
      };
      var createSpan = (name, meta = {}) => {
        if (!isBenchmarkEnabled2()) {
          return { stop: () => {
          } };
        }
        const startMonoMs = performance.now();
        const memoryStart = getMainMemorySnapshot();
        return {
          stop: (endMeta = {}) => {
            const endMonoMs = performance.now();
            pushEvent({
              v: 1,
              type: "span",
              process: "main",
              name,
              wallTs: (/* @__PURE__ */ new Date()).toISOString(),
              startMonoMs,
              endMonoMs,
              durationMs: endMonoMs - startMonoMs,
              memoryStart,
              memoryEnd: getMainMemorySnapshot(),
              meta: { ...meta, ...endMeta }
            });
          }
        };
      };
      module.exports = {
        isBenchmarkEnabled: isBenchmarkEnabled2,
        checkpoint,
        createSpan,
        setBenchmarkAggregator
      };
    }
  });

  // ../../node_modules/nanoid/url-alphabet/index.cjs
  var require_url_alphabet = __commonJS({
    "../../node_modules/nanoid/url-alphabet/index.cjs"(exports, module) {
      var urlAlphabet = "useandom-26T198340PX75pxJACKVERYMINDBUSHWOLF_GQZbfghjklqvwyzrict";
      module.exports = { urlAlphabet };
    }
  });

  // ../../node_modules/nanoid/index.cjs
  var require_nanoid = __commonJS({
    "../../node_modules/nanoid/index.cjs"(exports, module) {
      var crypto = __require("crypto");
      var { urlAlphabet } = require_url_alphabet();
      var POOL_SIZE_MULTIPLIER = 128;
      var pool;
      var poolOffset;
      var fillPool = (bytes) => {
        if (bytes < 0 || bytes > 1024) throw new RangeError("Wrong ID size");
        if (!pool || pool.length < bytes) {
          pool = Buffer.allocUnsafe(bytes * POOL_SIZE_MULTIPLIER);
          crypto.randomFillSync(pool);
          poolOffset = 0;
        } else if (poolOffset + bytes > pool.length) {
          crypto.randomFillSync(pool);
          poolOffset = 0;
        }
        poolOffset += bytes;
      };
      var random = (bytes) => {
        fillPool(bytes |= 0);
        return pool.subarray(poolOffset - bytes, poolOffset);
      };
      var customRandom = (alphabet, defaultSize, getRandom) => {
        let mask = (2 << 31 - Math.clz32(alphabet.length - 1 | 1)) - 1;
        let step = Math.ceil(1.6 * mask * defaultSize / alphabet.length);
        return (size = defaultSize) => {
          if (size <= 0) return "";
          let id = "";
          while (true) {
            let bytes = getRandom(step);
            let i = step;
            while (i--) {
              id += alphabet[bytes[i] & mask] || "";
              if (id.length === size) return id;
            }
          }
        };
      };
      var customAlphabet = (alphabet, size = 21) => customRandom(alphabet, size, random);
      var nanoid = (size = 21) => {
        fillPool(size |= 0);
        let id = "";
        for (let i = poolOffset - size; i < poolOffset; i++) {
          id += urlAlphabet[pool[i] & 63];
        }
        return id;
      };
      module.exports = { nanoid, customAlphabet, customRandom, urlAlphabet, random };
    }
  });

  // src/benchmark/extract-context.js
  var require_extract_context = __commonJS({
    "src/benchmark/extract-context.js"(exports, module) {
      var isPlainObject = (value) => value !== null && typeof value === "object" && !Array.isArray(value);
      var mergeObjectFields = (acc, obj) => {
        if (!isPlainObject(obj)) {
          return;
        }
        if (typeof obj.collectionPathname === "string" && obj.collectionPathname) {
          acc.collectionPathname = obj.collectionPathname;
        }
        if (typeof obj.collectionPath === "string" && obj.collectionPath) {
          acc.collectionPathname = obj.collectionPath;
        }
        if (typeof obj.collectionUid === "string" && obj.collectionUid) {
          acc.collectionUid = obj.collectionUid;
        }
        if (typeof obj.itemUid === "string" && obj.itemUid) {
          acc.itemUid = obj.itemUid;
        }
        if (typeof obj.requestUid === "string" && obj.requestUid) {
          acc.requestUid = obj.requestUid;
        }
        if (typeof obj.requestId === "string" && obj.requestId) {
          acc.requestId = obj.requestId;
        }
        if (isPlainObject(obj.collection)) {
          mergeCollectionNested(acc, obj.collection);
        }
        if (isPlainObject(obj.request)) {
          mergeRequestNested(acc, obj.request);
        }
      };
      var mergeCollectionNested = (acc, collection) => {
        if (typeof collection.pathname === "string" && collection.pathname) {
          acc.collectionPathname = collection.pathname;
        }
        if (typeof collection.uid === "string" && collection.uid) {
          acc.collectionUid = collection.uid;
        }
      };
      var mergeRequestNested = (acc, request) => {
        if (typeof request.uid === "string" && request.uid) {
          acc.itemUid = request.uid;
        }
        if (typeof request.itemUid === "string" && request.itemUid) {
          acc.itemUid = request.itemUid;
        }
        if (typeof request.requestUid === "string" && request.requestUid) {
          acc.requestUid = request.requestUid;
        }
        if (typeof request.requestId === "string" && request.requestId) {
          acc.requestId = request.requestId;
        }
      };
      var extractBenchmarkContext = (args) => {
        const acc = {};
        for (const arg of args) {
          mergeObjectFields(acc, arg);
        }
        const meta = {};
        if (acc.collectionPathname) {
          meta.collectionPathname = acc.collectionPathname;
        } else if (acc.collectionUid) {
          meta.collectionUid = acc.collectionUid;
        }
        if (acc.itemUid) {
          meta.itemUid = acc.itemUid;
        }
        if (acc.requestUid) {
          meta.requestUid = acc.requestUid;
        }
        if (acc.requestId) {
          meta.requestId = acc.requestId;
        }
        return meta;
      };
      module.exports = { extractBenchmarkContext };
    }
  });

  // src/benchmark/preload.js
  var require_preload = __commonJS({
    "src/benchmark/preload.js"(exports, module) {
      var { performance } = __require("node:perf_hooks");
      var { nanoid } = require_nanoid();
      var { extractBenchmarkContext } = require_extract_context();
      var ipcEvents = [];
      var recordIpcInvokeStart2 = (channel, ...args) => {
        const id = nanoid(8);
        const monoMs = performance.now();
        const meta = extractBenchmarkContext(args);
        ipcEvents.push({
          v: 1,
          type: "ipc",
          id,
          channel,
          side: "renderer",
          phase: "invoke-start",
          monoMs,
          ...Object.keys(meta).length ? { meta } : {}
        });
        return { id, startMonoMs: monoMs, meta };
      };
      var recordIpcInvokeEnd2 = (channel, context) => {
        const endMonoMs = performance.now();
        const meta = context.meta || {};
        ipcEvents.push({
          v: 1,
          type: "ipc",
          id: context.id,
          channel,
          side: "renderer",
          phase: "invoke-end",
          monoMs: endMonoMs,
          durationMs: endMonoMs - context.startMonoMs,
          ...Object.keys(meta).length ? { meta } : {}
        });
      };
      var drainIpcEvents2 = () => {
        const drained = ipcEvents.splice(0, ipcEvents.length);
        return drained;
      };
      module.exports = {
        recordIpcInvokeStart: recordIpcInvokeStart2,
        recordIpcInvokeEnd: recordIpcInvokeEnd2,
        drainIpcEvents: drainIpcEvents2
      };
    }
  });

  // src/preload.js
  var { ipcRenderer, contextBridge, webUtils, shell } = __require("electron");
  var { isBenchmarkEnabled } = require_benchmark();
  var {
    recordIpcInvokeStart,
    recordIpcInvokeEnd,
    drainIpcEvents
  } = require_preload();
  var benchmarkEnabled = isBenchmarkEnabled();
  contextBridge.exposeInMainWorld("isPlaywright", process.env.PLAYWRIGHT === "true");
  contextBridge.exposeInMainWorld("isBenchmarkBuild", benchmarkEnabled);
  if (benchmarkEnabled) {
    contextBridge.exposeInMainWorld("benchmarkDrainIpcEvents", drainIpcEvents);
  }
  var invokeWithBenchmark = async (channel, ...args) => {
    if (!benchmarkEnabled || typeof channel === "string" && channel.startsWith("benchmark:")) {
      return ipcRenderer.invoke(channel, ...args);
    }
    const context = recordIpcInvokeStart(channel, ...args);
    try {
      return await ipcRenderer.invoke(channel, ...args);
    } finally {
      recordIpcInvokeEnd(channel, context);
    }
  };
  contextBridge.exposeInMainWorld("ipcRenderer", {
    invoke: (channel, ...args) => invokeWithBenchmark(channel, ...args),
    send: (channel, ...args) => ipcRenderer.send(channel, ...args),
    on: (channel, handler) => {
      const subscription = (event, ...args) => {
        const safeArgs = args && args.length ? args : [];
        handler(...safeArgs);
      };
      ipcRenderer.on(channel, subscription);
      return () => {
        ipcRenderer.removeListener(channel, subscription);
      };
    },
    getFilePath(file) {
      const path = webUtils.getPathForFile(file);
      return path;
    },
    openExternal: (url) => /^(https?|mailto):/i.test(url) ? shell.openExternal(url) : Promise.reject(new Error("Blocked URL scheme"))
  });
})();
})(function (m) { return Ract.require(m); }, Ract.require("process"));
