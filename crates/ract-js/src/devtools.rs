//! Built-in Ract DevTools inspector (zero external dependencies).
//!
//! Collects console logs, QuickJS heap statistics, and live DOM snapshots, and
//! optionally serves a lightweight local HTTP inspector & JS REPL (`RACT_DEVTOOLS=1`
//! or `JsEngine::start_devtools(port)`).

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{mpsc, Arc, Mutex};

use rquickjs::function::Func;
use rquickjs::{Ctx, Object, Runtime, Value};

use crate::qjs::{format_error, val_to_str};

const MAX_LOGS: usize = 200;

#[derive(Debug, Clone)]
pub struct DevToolsMemory {
    pub malloc_bytes: i64,
    pub used_bytes: i64,
    pub obj_count: i64,
    pub str_count: i64,
    pub atom_count: i64,
    pub func_count: i64,
}

#[derive(Debug, Clone)]
pub struct DevToolsSnapshot {
    pub memory: DevToolsMemory,
    pub logs: Vec<(String, String)>,
    pub dom_json: String,
}

struct EvalRequest {
    code: String,
    reply: mpsc::Sender<Result<String, String>>,
}

pub(crate) struct DevToolsState {
    logs: Mutex<VecDeque<(String, String)>>,
    latest_memory: Mutex<DevToolsMemory>,
    latest_dom_json: Mutex<String>,
    pending_evals: Mutex<Vec<EvalRequest>>,
    /// Wakes the engine's thread for an eval.
    waker: crate::wake::Waker,
    server_port: Mutex<Option<u16>>,
}

impl DevToolsState {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            logs: Mutex::new(VecDeque::with_capacity(64)),
            latest_memory: Mutex::new(DevToolsMemory {
                malloc_bytes: 0,
                used_bytes: 0,
                obj_count: 0,
                str_count: 0,
                atom_count: 0,
                func_count: 0,
            }),
            latest_dom_json: Mutex::new("null".to_string()),
            pending_evals: Mutex::new(Vec::new()),
            waker: crate::wake::Waker::here(),
            server_port: Mutex::new(None),
        })
    }

    pub(crate) fn push_log(&self, level: &str, msg: &str) {
        if let Ok(mut logs) = self.logs.lock() {
            if logs.len() >= MAX_LOGS {
                logs.pop_front();
            }
            logs.push_back((level.to_string(), msg.to_string()));
        }
    }

    pub(crate) fn update_memory(&self, rt: &Runtime) -> DevToolsMemory {
        let mu = rt.memory_usage();
        let mem = DevToolsMemory {
            malloc_bytes: mu.malloc_size,
            used_bytes: mu.memory_used_size,
            obj_count: mu.obj_count,
            str_count: mu.str_count,
            atom_count: mu.atom_count,
            func_count: mu.js_func_count,
        };
        if let Ok(mut guard) = self.latest_memory.lock() {
            *guard = mem.clone();
        }
        mem
    }

    pub(crate) fn update_dom_json(&self, dom_json: String) {
        if let Ok(mut guard) = self.latest_dom_json.lock() {
            *guard = dom_json;
        }
    }

    pub(crate) fn snapshot(&self, rt: &Runtime) -> DevToolsSnapshot {
        let memory = self.update_memory(rt);
        let logs = self
            .logs
            .lock()
            .map(|l| l.iter().cloned().collect())
            .unwrap_or_default();
        let dom_json = self
            .latest_dom_json
            .lock()
            .map(|d| d.clone())
            .unwrap_or_else(|_| "null".to_string());
        DevToolsSnapshot {
            memory,
            logs,
            dom_json,
        }
    }

    pub(crate) fn evals_waiting(&self) -> bool {
        self.pending_evals.lock().is_ok_and(|evals| !evals.is_empty())
    }

    pub(crate) fn poll_evals(&self, ctx: &Ctx<'_>) -> bool {
        let reqs: Vec<EvalRequest> = self
            .pending_evals
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default();
        if reqs.is_empty() {
            return false;
        }
        for req in reqs {
            if crate::limits::stopped(ctx) {
                break;
            }
            let res = ctx
                .eval::<Value<'_>, _>(req.code.as_str())
                .map(|v| {
                    ctx.json_stringify(v.clone())
                        .ok()
                        .flatten()
                        .and_then(|s| s.to_string().ok())
                        .or_else(|| val_to_str(&v))
                        .unwrap_or_else(|| "undefined".to_string())
                })
                .map_err(|e| format_error(ctx, e));
            crate::qjs::run_jobs(ctx);
            let _ = req.reply.send(res);
        }
        if crate::limits::stopped(ctx) {
            return true;
        }
        if let Ok(dom) = ctx.eval::<Value<'_>, _>("globalThis.__ract_devtools_tree ? globalThis.__ract_devtools_tree() : 'null'") {
            if let Some(s) = val_to_str(&dom) {
                self.update_dom_json(s);
            }
        }
        true
    }

    pub(crate) fn start_http_server(self: &Arc<Self>, port: u16) -> Result<u16, String> {
        {
            let guard = self.server_port.lock().unwrap();
            if let Some(p) = *guard {
                return Ok(p);
            }
        }
        let listener = TcpListener::bind(("127.0.0.1", port))
            .map_err(|e| format!("DevTools bind 127.0.0.1:{port} failed: {e}"))?;
        let actual_port = listener
            .local_addr()
            .map(|a| a.port())
            .unwrap_or(port);
        *self.server_port.lock().unwrap() = Some(actual_port);

        let state = Arc::clone(self);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let st = Arc::clone(&state);
                std::thread::spawn(move || handle_http_client(stream, st));
            }
        });
        eprintln!("[Ract DevTools] http://127.0.0.1:{actual_port}");
        Ok(actual_port)
    }
}

fn escape_json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn state_json(state: &DevToolsState) -> String {
    let mem = state.latest_memory.lock().unwrap().clone();
    let logs: Vec<(String, String)> = state.logs.lock().unwrap().iter().cloned().collect();
    let dom = state.latest_dom_json.lock().unwrap().clone();
    let logs_json: Vec<String> = logs
        .into_iter()
        .map(|(lvl, msg)| {
            format!(
                "{{\"level\":{},\"message\":{}}}",
                escape_json_str(&lvl),
                escape_json_str(&msg)
            )
        })
        .collect();
    format!(
        "{{\"memory\":{{\"mallocBytes\":{},\"usedBytes\":{},\"objCount\":{},\"strCount\":{},\"atomCount\":{},\"funcCount\":{}}},\"logs\":[{}],\"dom\":{}}}",
        mem.malloc_bytes,
        mem.used_bytes,
        mem.obj_count,
        mem.str_count,
        mem.atom_count,
        mem.func_count,
        logs_json.join(","),
        if dom.trim().is_empty() { "null" } else { dom.as_str() }
    )
}

fn write_http(mut stream: std::net::TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nAccess-Control-Allow-Origin: *\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
}

fn handle_http_client(mut stream: std::net::TcpStream, state: Arc<DevToolsState>) {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let mut buf = vec![0u8; 32 * 1024];
    let n = match stream.read(&mut buf) {
        Ok(n) if n > 0 => n,
        _ => return,
    };
    let req = String::from_utf8_lossy(&buf[..n]);
    let first_line = req.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let path = parts.next().unwrap_or("/");

    match (method, path) {
        ("GET", "/") | ("GET", "/index.html") => {
            write_http(stream, "200 OK", "text/html; charset=utf-8", DEVTOOLS_HTML.as_bytes());
        }
        ("GET", "/api/state") => {
            let json = state_json(&state);
            write_http(stream, "200 OK", "application/json; charset=utf-8", json.as_bytes());
        }
        ("POST", "/api/eval") => {
            let body = req.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
            let (tx, rx) = mpsc::channel();
            if let Ok(mut q) = state.pending_evals.lock() {
                q.push(EvalRequest {
                    code: body.to_string(),
                    reply: tx,
                });
            }
            state.waker.wake();
            let payload = match rx.recv_timeout(std::time::Duration::from_secs(5)) {
                Ok(Ok(val)) => format!("{{\"ok\":true,\"result\":{}}}", escape_json_str(&val)),
                Ok(Err(err)) => format!("{{\"ok\":false,\"error\":{}}}", escape_json_str(&err)),
                Err(_) => "{\"ok\":false,\"error\":\"Eval timed out (main loop idle)\"}".to_string(),
            };
            write_http(stream, "200 OK", "application/json; charset=utf-8", payload.as_bytes());
        }
        _ => {
            write_http(stream, "404 Not Found", "text/plain", b"Not Found");
        }
    }
}

pub(crate) fn install<'js>(ctx: &Ctx<'js>, state: &Arc<DevToolsState>) -> Result<(), String> {
    let st_log = Arc::clone(state);
    let log_fn = Func::from(move |level: String, msg: String| {
        st_log.push_log(&level, &msg);
    });
    let st_mem = Arc::clone(state);
    let mem_fn = Func::from(move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
        let mem = st_mem.latest_memory.lock().unwrap().clone();
        let obj = Object::new(ctx)?;
        obj.set("mallocBytes", mem.malloc_bytes as f64)?;
        obj.set("usedBytes", mem.used_bytes as f64)?;
        obj.set("objCount", mem.obj_count as f64)?;
        obj.set("strCount", mem.str_count as f64)?;
        obj.set("atomCount", mem.atom_count as f64)?;
        obj.set("funcCount", mem.func_count as f64)?;
        Ok(obj.into_value())
    });
    let st_logs = Arc::clone(state);
    let logs_fn = Func::from(move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
        let logs: Vec<(String, String)> = st_logs.logs.lock().unwrap().iter().cloned().collect();
        let arr = rquickjs::Array::new(ctx.clone())?;
        for (i, (lvl, msg)) in logs.into_iter().enumerate() {
            let item = Object::new(ctx.clone())?;
            item.set("level", lvl)?;
            item.set("message", msg)?;
            arr.set(i, item)?;
        }
        Ok(arr.into_value())
    });

    let g = ctx.globals();
    g.set("__ract_devtools_log", log_fn)
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_devtools_memory", mem_fn)
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_devtools_logs", logs_fn)
        .map_err(|e| format_error(ctx, e))?;

    ctx.eval::<(), _>(
        r##"(function (global) {
            if (typeof global.__ract_console === "function" && !global.__ract_console_wrapped) {
                const orig = global.__ract_console;
                global.__ract_console_wrapped = true;
                global.__ract_console = function (level, msg) {
                    try { global.__ract_devtools_log(String(level), String(msg)); } catch {}
                    return orig(level, msg);
                };
            }
            global.__ract_devtools_tree = function () {
                try {
                    function snap(n, depth) {
                        if (!n || depth > 12) return null;
                        if (typeof n === "string" || typeof n === "number") return String(n);
                        return {
                            tag: n.tagName || n.type || "#node",
                            id: n.id || undefined,
                            className: n.className || undefined,
                            children: Array.isArray(n.childNodes) ? n.childNodes.slice(0, 64).map(c => snap(c, depth + 1)) : []
                        };
                    }
                    const root = global.document && (global.document.body || global.document.documentElement);
                    return JSON.stringify(root ? snap(root, 0) : null);
                } catch {
                    return "null";
                }
            };
            if (global.Ract) {
                global.Ract.devtools = {
                    memory: () => global.__ract_devtools_memory(),
                    logs: () => global.__ract_devtools_logs(),
                    tree: () => JSON.parse(global.__ract_devtools_tree()),
                };
            }
        })(globalThis);"##,
    )
    .map_err(|e| format_error(ctx, e))?;

    Ok(())
}

const DEVTOOLS_HTML: &str = r#"<!doctype html>
<html><head><meta charset="utf-8"><title>Ract DevTools</title>
<style>
body{margin:0;font-family:system-ui,sans-serif;background:#0f172a;color:#e2e8f0;display:grid;grid-template-columns:1fr 1fr;height:100vh}
section{padding:14px;overflow:auto;border-right:1px solid #1e293b;display:flex;flex-direction:column;gap:10px}
h2{margin:0;font-size:14px;text-transform:uppercase;letter-spacing:.08em;color:#38bdf8}
pre{margin:0;background:#020617;padding:10px;border-radius:8px;font-size:12px;overflow:auto;white-space:pre-wrap}
.row{display:flex;gap:8px}
input{flex:1;background:#020617;color:#f8fafc;border:1px solid #334155;border-radius:6px;padding:8px;font-family:monospace}
button{background:#2563eb;color:#fff;border:0;border-radius:6px;padding:8px 14px;cursor:pointer}
</style></head><body>
<section>
  <h2>QuickJS Memory &amp; Console</h2>
  <pre id="mem">Loading...</pre>
  <pre id="logs" style="flex:1"></pre>
  <div class="row"><input id="expr" placeholder="Evaluate JS in live Ract runtime..."/><button onclick="runEval()">Eval</button></div>
  <pre id="evalOut"></pre>
</section>
<section>
  <h2>DOM Tree Snapshot</h2>
  <pre id="dom" style="flex:1"></pre>
</section>
<script>
async function refresh(){
  const r = await fetch('/api/state').then(x=>x.json());
  const mb = b => (b/1048576).toFixed(2)+' MB';
  document.getElementById('mem').textContent =
    `malloc: ${mb(r.memory.mallocBytes)} | used: ${mb(r.memory.usedBytes)} | objs: ${r.memory.objCount} | funcs: ${r.memory.funcCount} | strs: ${r.memory.strCount}`;
  document.getElementById('logs').textContent = r.logs.map(l=>`[${l.level}] ${l.message}`).join('\n');
  document.getElementById('dom').textContent = JSON.stringify(r.dom, null, 2);
}
async function runEval(){
  const code = document.getElementById('expr').value;
  const r = await fetch('/api/eval',{method:'POST',body:code}).then(x=>x.json());
  document.getElementById('evalOut').textContent = r.ok ? r.result : ('Error: '+r.error);
  refresh();
}
setInterval(refresh, 1000); refresh();
</script></body></html>"#;
