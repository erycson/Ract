//! Phase 2: Pure-Rust JS runtime (`rquickjs`) calling native Ract widgets without WebView.

pub mod bridge;
mod bridge_controls;
mod bridge_elements;
mod bridge_media;
pub mod canvas2d;
pub mod devtools;
pub mod native_bridge;
pub mod node_compat;
mod qjs;
mod segmenter;
pub mod web_apis;
mod wasm;
mod worker;

use std::cell::RefCell;
use std::rc::Rc;

use aura_core::{run_app_with_tick, WindowConfig};
pub use bridge::JsEngine;
pub use devtools::{DevToolsMemory, DevToolsSnapshot};
pub use native_bridge::NativeValue;
pub use ract_css::fnv1a64;

pub fn run_js_app(config: WindowConfig, css_source: &str, js_source: &str) -> Result<(), String> {
    run_tsx_app(config, css_source, js_source, "app.js")
}

pub fn run_tsx_app(
    config: WindowConfig,
    css_source: &str,
    source: &str,
    filename: &str,
) -> Result<(), String> {
    let mut engine = JsEngine::new(css_source)?;
    engine.eval_source(source, filename)?;
    let engine_rc = Rc::new(RefCell::new(engine));
    let tick_eng = Rc::clone(&engine_rc);

    run_app_with_tick(
        config,
        move || tick_eng.borrow_mut().tick(),
        move |_cx| {
            let eng = Rc::clone(&engine_rc);
            let mut borrowed = eng.borrow_mut();
            borrowed
                .render_element(&engine_rc)
                .unwrap_or_else(|err| {
                    eprintln!("Ract JS render error: {err}");
                    aura_core::Element::Fragment(Vec::new())
                })
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use aura_core::Element;

    #[test]
    fn js_runtime_renders_native_elements_and_handles_state() {
        let js = r#"
            function Counter() {
                const [count, setCount] = Ract.useState(0);
                return Ract.createElement(
                    Ract.View,
                    { style: { padding: 16 } },
                    Ract.createElement(Ract.Text, null, "Count: " + count),
                    Ract.createElement(Ract.Pressable, {
                        onPress: () => setCount(c => c + 1)
                    }, "Inc")
                );
            }
            __ract_set_root(Counter);
        "#;

        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine.borrow_mut().eval_script(js).unwrap();

        let el = engine.borrow_mut().render_element(&engine).unwrap();
        match el {
            Element::Div { children, .. } => {
                assert_eq!(children.len(), 2);
                if let Element::Button { on_click: Some(cb), .. } = &children[1] {
                    cb();
                } else {
                    panic!("Expected Button with on_click callback");
                }
            }
            _ => panic!("Expected root Div"),
        }

        let el2 = engine.borrow_mut().render_element(&engine).unwrap();
        if let Element::Div { children, .. } = el2 {
            if let Element::Span { text, .. } = &children[0] {
                assert_eq!(text, "Count: 1");
            } else {
                panic!("Expected Span text");
            }
        }
    }

    #[test]
    fn browser_apis_local_storage_and_timers_work() {
        let js = r#"
            const params = new URLSearchParams("?q=one+two&q=a%3Db");
            const found = [];
            params.forEach((value, key) => found.push([key, value]));
            if (params.getAll("q").join("|") !== "one two|a=b" ||
                new URLSearchParams(found).toString() !== "q=one+two&q=a%3Db") {
                throw new Error("Search parameters lost order or duplicate names");
            }
            const storage = new Uint8Array(18).fill(255);
            const binary = new Response(new Uint8Array([0, 97, 115, 109, 255]));
            let binaryResult;
            binary.arrayBuffer().then(value => { binaryResult = new Uint8Array(value).join(","); });
            const entropy = storage.subarray(1, 17);
            if (crypto.getRandomValues(entropy) !== entropy || storage[0] !== 255 ||
                storage[17] !== 255 ||
                !/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(crypto.randomUUID())) {
                throw new Error("Unexpected random values API behavior");
            }
            localStorage.setItem("theme", "dark");
            let fired = false;
            const channel = new MessageChannel();
            let portValue;
            channel.port1.postMessage("queued");
            channel.port2.onmessage = event => { portValue = event.data; };
            setTimeout(value => {
                fired = value;
            }, 0, true);
            clearTimeout(setTimeout(() => { fired = false; }, 0));
            function App() {
                const t = localStorage.getItem("theme");
                const now = performance.now();
                return Ract.createElement(Ract.Text, null, t + ":" + (now >= 0) + ":" + fired);
            }
            __ract_set_root(App);
        "#;
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine.borrow_mut().eval_script(js).unwrap();
        assert!(engine.borrow_mut().tick());
        engine.borrow_mut()
            .eval_script("if (portValue !== 'queued' || binaryResult !== '0,97,115,109,255') throw new Error('Message or binary body changed');")
            .unwrap();

        let el = engine.borrow_mut().render_element(&engine).unwrap();
        if let Element::Span { text, .. } = el {
            assert_eq!(text, "dark:true:true");
        } else {
            panic!("Expected Span");
        }
    }

    #[test]
    fn classic_worker_exchanges_messages_in_isolated_scope() {
        let mut engine = JsEngine::new("").unwrap();
        engine.eval_script(r#"
            const worker = new Worker("/tests/fixtures/echo-worker.js");
            let reply;
            worker.onmessage = event => { reply = event.data; worker.terminate(); };
            worker.postMessage({ value: "Olá" });
            globalThis.__ract_dirty = false;
        "#).unwrap();
        for _ in 0..500 {
            if engine.tick() {
                engine.eval_script(r#"
                    if (reply?.value !== "Olá" || reply.fromWindow !== false ||
                        reply.script !== "/tests/fixtures/echo-worker.js") {
                        throw new Error("Unexpected Worker reply");
                    }
                "#).unwrap();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("Worker reply timed out");
    }
    #[test]
    fn indexed_db_enumerates_inline_keys_and_cursor_values() {
        let mut engine = JsEngine::new("").unwrap();
        engine.eval_script(r#"
            let observed;
            const open = indexedDB.open("files-test");
            open.onupgradeneeded = () => open.result.createObjectStore("files", {keyPath: "path"});
            open.onsuccess = () => {
                const files = open.result.transaction(["files"], "readwrite").objectStore("files");
                files.put({path: "/b", value: 2});
                files.put({path: "/a", value: 1});
                const keys = files.getAllKeys();
                const keysAndValues = [];
                const request = files.openCursor(IDBKeyRange.lowerBound("/a"));
                request.onsuccess = () => {
                    const cursor = request.result;
                    if (cursor) {
                        keysAndValues.push(cursor.key + "=" + cursor.value.value);
                        cursor.continue();
                    } else {
                        observed = [keys.result.join(","), keysAndValues.join(",")].join("|");
                    }
                };
            };
        "#).unwrap();
        engine.eval_script("if (observed !== '/a,/b|/a=1,/b=2') throw Error('IndexedDB dropped path keys');")
            .unwrap();
    }

    #[test]
    #[ignore = "requires a disposable RACT_PROFILE_DIR"]
    fn indexed_db_persists_binary_values_across_contexts() {
        assert!(std::env::var_os("RACT_PROFILE_DIR").is_some());
        let mut writer = JsEngine::new("").unwrap();
        writer.eval_script(r#"
            const open = indexedDB.open("ract-persistence-test");
            open.onupgradeneeded = () => open.result.createObjectStore("values");
            open.onsuccess = () => {
                const tx = open.result.transaction("values", "readwrite");
                tx.objectStore("values").put(new Uint8Array([0, 42, 255]), 7);
                tx.commit();
            };
        "#).unwrap();
        writer.tick();
        drop(writer);
        let mut reader = JsEngine::new("").unwrap();
        reader.eval_script(r#"
            let observed;
            const open = indexedDB.open("ract-persistence-test");
            open.onsuccess = () => {
                const req = open.result.transaction("values").objectStore("values").get(7);
                req.onsuccess = () => { observed = req.result; };
            };
        "#).unwrap();
        reader.eval_script("if (!(observed instanceof Uint8Array) || observed.join(',') !== '0,42,255') throw Error('IndexedDB did not persist bytes');").unwrap();
    }

    #[test]
    fn bytecode_cache_hits_and_invalidates_on_source_change() {
        let dir = std::env::temp_dir().join(format!("ract_qbc_test_{}", std::process::id()));
        let path = dir.join("app.qbc");
        let _ = std::fs::remove_dir_all(&dir);

        let src1 = "globalThis.__qbc_val = 40 + 2;";
        let mut e1 = JsEngine::new("").unwrap();
        let hit1 = e1.eval_source_cached(src1, "app.js", Some(&path)).unwrap();
        assert!(!hit1);
        assert!(path.exists());
        e1.eval_script("if (globalThis.__qbc_val !== 42) throw Error('Miss value mismatch');").unwrap();

        let mut e2 = JsEngine::new("").unwrap();
        let hit2 = e2.eval_source_cached(src1, "app.js", Some(&path)).unwrap();
        assert!(hit2);
        e2.eval_script("if (globalThis.__qbc_val !== 42) throw Error('Hit value mismatch');").unwrap();

        let src2 = "globalThis.__qbc_val = 99;";
        let mut e3 = JsEngine::new("").unwrap();
        let hit3 = e3.eval_source_cached(src2, "app.js", Some(&path)).unwrap();
        assert!(!hit3);
        e3.eval_script("if (globalThis.__qbc_val !== 99) throw Error('Invalidated value mismatch');").unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_scripts_are_sloppy_with_and_without_bytecode_cache() {
        let dir = std::env::temp_dir().join(format!("ract_sloppy_qbc_test_{}", std::process::id()));
        let path = dir.join("app.qbc");
        let _ = std::fs::remove_dir_all(&dir);

        let src = r#"
            globalThis.__sloppy_this = (function () { return this; })() === globalThis;
            globalThis.__sloppy_undefined = (function () {
                try { globalThis.undefined = 1; return true; } catch (e) { return false; }
            })();
        "#;
        let check = "if (globalThis.__sloppy_this !== true || globalThis.__sloppy_undefined !== true) throw Error('App script is strict');";

        let mut miss = JsEngine::new("").unwrap();
        assert!(!miss.eval_source_cached(src, "app.js", Some(&path)).unwrap());
        miss.eval_script(check).unwrap();

        let mut hit = JsEngine::new("").unwrap();
        assert!(hit.eval_source_cached(src, "app.js", Some(&path)).unwrap());
        hit.eval_script(check).unwrap();

        // A cache written by the previous format (version 1) must be ignored.
        let mut data = std::fs::read(&path).unwrap();
        data[4..8].copy_from_slice(&1u32.to_le_bytes());
        std::fs::write(&path, data).unwrap();
        let mut stale = JsEngine::new("").unwrap();
        assert!(!stale.eval_source_cached(src, "app.js", Some(&path)).unwrap());
        stale.eval_script(check).unwrap();

        let mut plain = JsEngine::new("").unwrap();
        plain.eval_source(src, "app.js").unwrap();
        plain.eval_script(check).unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn xhr_runs_over_fetch_with_ready_states_events_and_response_types() {
        // fetch serves local files from the working directory (the crate dir under cargo test).
        // The JSON fixture is pid-named and removed after the run.
        let json_name = format!("ract_xhr_test_{}.json", std::process::id());
        let json_path = std::path::Path::new(".").join(&json_name);
        std::fs::write(&json_path, r#"{"ok":true,"n":7}"#).unwrap();
        let script = r#"
            const problems = [];
            const check = (condition, message) => { if (!condition) problems.push(message); };
            const run = setup => new Promise(resolve => {
                const xhr = new XMLHttpRequest();
                const states = [];
                const events = [];
                const record = name => () => events.push(name);
                xhr.onreadystatechange = () => states.push(xhr.readyState);
                xhr.onloadstart = record("loadstart");
                xhr.onprogress = record("progress");
                xhr.onload = record("load");
                xhr.onerror = record("error");
                xhr.onabort = record("abort");
                xhr.ontimeout = record("timeout");
                xhr.onloadend = () => {
                    events.push("loadend");
                    resolve({ xhr, states, events });
                };
                setup(xhr);
            });

            check("withCredentials" in new XMLHttpRequest(), "withCredentials is missing");
            check(XMLHttpRequest.DONE === 4 && new XMLHttpRequest().OPENED === 1, "readyState constants are wrong");
            let syncError = null;
            try {
                new XMLHttpRequest().open("GET", "/tests/fixtures/echo-worker.js", false);
            } catch (error) {
                syncError = error;
            }
            check(syncError !== null && syncError.name === "InvalidAccessError", "synchronous open did not throw InvalidAccessError");

            (async () => {
                const text = await run(xhr => { xhr.open("GET", "/tests/fixtures/echo-worker.js"); xhr.send(); });
                check(text.xhr.status === 200, "fixture status was " + text.xhr.status);
                check(text.xhr.responseText.indexOf("addEventListener") !== -1, "fixture responseText is missing");
                check(text.states.join(",") === "1,2,3,4", "readyState sequence was " + text.states.join(","));
                check(text.events.join(",") === "loadstart,progress,load,loadend", "event order was " + text.events.join(","));
                check(typeof text.xhr.upload.addEventListener === "function", "upload has no addEventListener");
                check(text.xhr.getResponseHeader("x-missing") === null, "missing response header should be null");

                const missing = await run(xhr => { xhr.open("GET", "/tests/fixtures/does-not-exist.json"); xhr.send(); });
                check(missing.xhr.status === 404 && missing.events.indexOf("load") !== -1 && missing.events.indexOf("error") === -1,
                    "missing local file: " + missing.events.join(","));

                const json = await run(xhr => { xhr.responseType = "json"; xhr.open("GET", "__JSON_URL__"); xhr.send(); });
                check(json.xhr.response !== null && json.xhr.response.ok === true && json.xhr.response.n === 7,
                    "responseType json did not parse");

                const aborted = await run(xhr => { xhr.open("GET", "/tests/fixtures/echo-worker.js"); xhr.send(); xhr.abort(); });
                check(aborted.xhr.readyState === 4 && aborted.xhr.status === 0 && aborted.events.join(",") === "loadstart,abort,loadend",
                    "abort: " + aborted.events.join(","));

                const realFetch = globalThis.fetch;
                globalThis.fetch = () => new Promise(() => {});
                const timed = run(xhr => { xhr.timeout = 5; xhr.open("GET", "/never.json"); xhr.send(); });
                globalThis.fetch = realFetch;
                const timedOut = await timed;
                check(timedOut.xhr.status === 0 && timedOut.events.join(",") === "loadstart,timeout,loadend",
                    "timeout: " + timedOut.events.join(","));

                const failed = await run(xhr => { xhr.open("GET", "http://127.0.0.1:9/"); xhr.send(); });
                check(failed.xhr.status === 0 && failed.events.join(",") === "loadstart,error,loadend",
                    "network error: " + failed.events.join(","));
            })().catch(error => problems.push("threw: " + error)).then(() => { globalThis.__xhr_report = problems; });
        "#
        .replace("__JSON_URL__", &format!("/{json_name}"));

        let outcome = (|| -> Result<(), String> {
            let mut engine = JsEngine::new("")?;
            engine.eval_script(&script)?;
            for _ in 0..2000 {
                engine.tick();
                if engine
                    .eval_script("if (globalThis.__xhr_report === undefined) throw Error('pending');")
                    .is_ok()
                {
                    return engine.eval_script(
                        "if (globalThis.__xhr_report.length) throw Error(globalThis.__xhr_report.join('; '));",
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err("XHR checks timed out".to_string())
        })();
        let _ = std::fs::remove_file(&json_path);
        outcome.unwrap();
    }

    #[test]
    fn native_command_bridge_supports_sync_async_and_bytes() {
        let mut engine = JsEngine::new("").unwrap();
        engine.register_command("double_num", |arg| match arg {
            NativeValue::Number(n) => Ok((n * 2.0).into()),
            _ => Err("Expected number".into()),
        });
        engine.register_command("xor_bytes", |arg| match arg {
            NativeValue::Bytes(mut b) => {
                for x in &mut b {
                    *x ^= 0xFF;
                }
                Ok(NativeValue::Bytes(b))
            }
            _ => Err("Expected bytes".into()),
        });
        engine.register_async_command("async_echo_json", |arg| match arg {
            NativeValue::Json(raw) => Ok(NativeValue::Json(raw)),
            other => Err(format!("Unexpected payload: {other:?}")),
        });

        engine
            .eval_script(
                r#"
                if (Ract.invokeSync("double_num", 21) !== 42) {
                    throw Error("Sync number failed");
                }
                const out = Ract.invokeSync("xor_bytes", new Uint8Array([0, 255, 10]));
                if (!(out instanceof Uint8Array) || out.join(",") !== "255,0,245") {
                    throw Error("Sync bytes failed");
                }
                let threw = false;
                try { Ract.invokeSync("double_num", "bad"); } catch { threw = true; }
                if (!threw) throw Error("Expected error propagation");

                globalThis.__async_res = null;
                Ract.invoke("async_echo_json", { ok: true, count: 7 }).then(v => {
                    globalThis.__async_res = v;
                });
            "#,
            )
            .unwrap();

        for _ in 0..200 {
            if engine.tick() {
                let done = engine
                    .eval_script("if (!globalThis.__async_res || globalThis.__async_res.count !== 7 || globalThis.__async_res.ok !== true) throw Error('Async mismatch');")
                    .is_ok();
                if done {
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("Async native command timed out");
    }

    #[test]
    fn electron_compat_runs_a_preload_against_native_commands() {
        let mut engine = JsEngine::new("").unwrap();
        engine.register_command("get-version", |_| Ok(NativeValue::Json("\"1.2.3\"".into())));
        engine.register_async_command("sum", |arg| match arg {
            NativeValue::Json(raw) => {
                let total: i64 = raw
                    .trim_matches(|c| c == '[' || c == ']')
                    .split(',')
                    .map(|n| n.trim().parse::<i64>().unwrap_or(0))
                    .sum();
                Ok(NativeValue::Json(total.to_string()))
            }
            other => Err(format!("Unexpected payload: {other:?}")),
        });
        engine.enable_electron_compat().unwrap();
        engine
            .eval_script(
                r#"
                if (typeof globalThis.require === "function") throw Error("global require must stay untouched");
                const { contextBridge, ipcRenderer } = Ract.require("electron");
                contextBridge.exposeInMainWorld("api", {
                    version: () => ipcRenderer.sendSync("get-version"),
                    sum: (a, b, c) => ipcRenderer.invoke("sum", a, b, c),
                    missing: () => ipcRenderer.invoke("not-registered"),
                    onTick: (fn) => { ipcRenderer.on("tick", fn); return () => ipcRenderer.removeListener("tick", fn); },
                });
                if (api.version() !== "1.2.3") throw Error("sendSync failed");
                Ract.electron.handle("get-version", (e, suffix) => "js-" + suffix);
                if (ipcRenderer.sendSync("get-version", "x") !== "js-x") throw Error("JS handler failed");
                Ract.electron.removeHandler("get-version");

                const util = Ract.require("util");
                const assert = Ract.require("assert");
                assert.strictEqual(util.format("%s=%d", "n", 4), "n=4");
                assert.deepStrictEqual({ a: [1, { b: 2 }] }, { a: [1, { b: 2 }] });
                assert.throws(() => assert.deepStrictEqual([1], [2]));
                let exited = false;
                Ract.require("process").on("exit", () => { exited = true; });
                Ract.require("process").emit("exit");
                assert.ok(exited, "process should be an EventEmitter");

                let ticks = [];
                const off = api.onTick((e, n) => ticks.push(n));
                __ract_electron_emit("tick", 1);
                off();
                __ract_electron_emit("tick", 2);
                if (ticks.join() !== "1") throw Error("listener add/remove failed: " + ticks.join());

                globalThis.__sum = null;
                globalThis.__missing = "pending";
                api.sum(1, 2, 39).then(v => { globalThis.__sum = v; });
                api.missing().then(v => { globalThis.__missing = v; });

                Ract.electron.config.lenient = false;
                globalThis.__strict = "pending";
                ipcRenderer.invoke("not-registered").catch(() => { globalThis.__strict = "rejected"; });
            "#,
            )
            .unwrap();

        for _ in 0..200 {
            engine.tick();
            let done = engine
                .eval_script("if (__sum !== 42 || __missing !== undefined || __strict !== 'rejected') throw Error('pending');")
                .is_ok();
            if done {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        engine.eval_script("throw Error('sum=' + __sum + ' missing=' + __missing + ' strict=' + __strict)").unwrap();
    }

    #[test]
    fn node_compat_fs_path_os_crypto_buffer_and_events() {
        let mut engine = JsEngine::new("").unwrap();
        engine.enable_node_compat().unwrap();
        engine
            .eval_script(
                r#"
                const fs = require("node:fs");
                const path = require("node:path");
                const os = require("node:os");
                const crypto = require("node:crypto");
                const { EventEmitter } = require("node:events");

                const dir = path.join(os.tmpdir(), "ract_node_test_" + process.pid);
                fs.mkdirSync(dir, { recursive: true });
                const file = path.join(dir, "hello.txt");
                fs.writeFileSync(file, "Ract v0.2");
                if (!fs.existsSync(file) || fs.readFileSync(file, "utf8") !== "Ract v0.2") {
                    throw Error("fs read/write failed");
                }
                if (!fs.statSync(file).isFile() || fs.statSync(file).size !== 9) {
                    throw Error("fs stat failed");
                }
                const tmp = path.join(dir, "atomic.tmp");
                const fd = fs.openSync(tmp, "w");
                fs.writeSync(fd, "ab");
                fs.writeSync(fd, new Uint8Array([99, 100]), 0, 2);
                fs.fsyncSync(fd);
                fs.closeSync(fd);
                fs.renameSync(tmp, file);
                if (fs.readFileSync(file, "utf8") !== "abcd") throw Error("fd write/rename failed");
                fs.chmodSync(file, 0o644);
                if (!fs.realpathSync(file).endsWith("hello.txt")) throw Error("realpath failed");
                if (typeof fs.stat !== "function" || typeof fs.promises.rename !== "function") {
                    throw Error("callback/promise forms missing");
                }
                fs.rmSync(dir, { recursive: true, force: true });
                try { fs.readFileSync(file, "utf8"); throw Error("expected ENOENT"); }
                catch (e) { if (e.code !== "ENOENT" || e.syscall !== "open") throw Error("fs error code missing: " + e.message); }

                const hash = crypto.createHash("sha256").update("abc").digest("hex");
                if (hash !== "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad") {
                    throw Error("sha256 mismatch: " + hash);
                }
                if (crypto.randomBytes(16).length !== 16) throw Error("randomBytes failed");

                const b = Buffer.from("hello", "utf8");
                if (b.toString("hex") !== "68656c6c6f" || Buffer.from("68656c6c6f", "hex").toString("utf8") !== "hello") {
                    throw Error("Buffer hex failed");
                }
                const ee = new EventEmitter();
                let seen = 0;
                ee.once("ping", n => { seen += n; });
                ee.emit("ping", 5);
                ee.emit("ping", 10);
                if (seen !== 5) throw Error("EventEmitter once failed");
            "#,
            )
            .unwrap();
    }

    #[test]
    fn devtools_captures_logs_memory_and_http_eval() {
        use std::io::{Read, Write};
        use std::net::TcpStream;

        let mut engine = JsEngine::new("").unwrap();
        let port = engine.start_devtools(0).unwrap();
        engine
            .eval_script(
                r#"
                console.log("hello devtools");
                globalThis.__dt_x = 123;
                if (Ract.devtools.logs().length === 0) throw Error("Missing captured log");
                if (Ract.devtools.memory().mallocBytes <= 0) throw Error("Missing memory stats");
            "#,
            )
            .unwrap();

        let snap = engine.devtools_snapshot();
        assert!(snap.memory.malloc_bytes > 0);
        assert!(snap.logs.iter().any(|(_, m)| m.contains("hello devtools")));

        let handle = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let body = "globalThis.__dt_x + 7";
            let req = format!(
                "POST /api/eval HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(req.as_bytes()).unwrap();
            let mut resp = String::new();
            stream.read_to_string(&mut resp).unwrap();
            resp
        });

        for _ in 0..400 {
            engine.tick();
            if handle.is_finished() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let resp = handle.join().unwrap();
        assert!(resp.contains("\"ok\":true") && resp.contains("130"), "resp={resp}");
    }

    #[test]
    fn intl_segmenter_follows_uax29_boundaries() {
        let mut engine = JsEngine::new("").unwrap();
        engine
            .eval_script(
                r#"
                if (typeof Intl.Segmenter !== "function") throw Error("Missing Intl.Segmenter");
                const input = "a\u{1F44D}\u{1F3FD}é";
                if (input.length !== 7) throw Error("Bad test input");
                const graphemes = [...new Intl.Segmenter("en", { granularity: "grapheme" }).segment(input)];
                if (graphemes.length !== 3 || graphemes.map(s => s.index).join() !== "0,1,5") {
                    throw Error("Grapheme boundaries mismatch: " + graphemes.map(s => s.index).join());
                }
                if (graphemes[1].segment !== "\u{1F44D}\u{1F3FD}" || graphemes[2].segment.length !== 2) {
                    throw Error("Grapheme contents mismatch");
                }
                if (graphemes[2].input !== input || "isWordLike" in graphemes[2]) {
                    throw Error("Grapheme data shape mismatch");
                }
                const wordSegmenter = new Intl.Segmenter("en", { granularity: "word" });
                const words = [...wordSegmenter.segment("Hello, world!")];
                if (words.map(s => s.segment).join("|") !== "Hello|,| |world|!") {
                    throw Error("Word segments mismatch");
                }
                if (words.map(s => s.isWordLike).join() !== "true,false,false,true,false") {
                    throw Error("isWordLike mismatch");
                }
                const sentences = [...new Intl.Segmenter("en", { granularity: "sentence" }).segment("One. Two.")];
                if (sentences.length !== 2) throw Error("Sentence count mismatch: " + sentences.length);
                const lone = [...new Intl.Segmenter("en").segment("\uD800x")];
                if (lone.map(s => s.index).join() !== "0,1") throw Error("Lone surrogate segmentation mismatch");
                const found = wordSegmenter.segment("Hello, world!");
                if (found.containing(7).segment !== "world" || found.containing(7).index !== 7) {
                    throw Error("containing(7) mismatch");
                }
                if (found.containing().segment !== "Hello" || found.containing(-1) !== undefined ||
                    found.containing(13) !== undefined) {
                    throw Error("containing range mismatch");
                }
                const en = new Intl.Segmenter("fr-FR");
                const opts = en.resolvedOptions();
                if (opts.locale !== "fr-FR" || opts.granularity !== "grapheme") throw Error("resolvedOptions mismatch");
                if (Object.prototype.toString.call(en) !== "[object Intl.Segmenter]") throw Error("toStringTag mismatch");
                if (Intl.Segmenter.supportedLocalesOf("en-US")[0] !== "en-US") throw Error("supportedLocalesOf mismatch");
                let needsNew = false;
                try { Intl.Segmenter("en"); } catch (e) { needsNew = e instanceof TypeError; }
                if (!needsNew) throw Error("Segmenter callable without new");
            "#,
            )
            .unwrap();

        let err = engine
            .eval_script(r#"new Intl.Segmenter("en", { granularity: "line" });"#)
            .unwrap_err();
        assert!(err.contains("RangeError"), "err={err}");
    }
}
