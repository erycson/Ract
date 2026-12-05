use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use rquickjs::{Context, Ctx, Function, Result as QjsResult, Runtime, Value};
use crate::qjs::{format_error, throw_err};

struct Worker {
    input: Sender<String>,
    output: Receiver<Result<String, String>>,
}

#[derive(Default)]
struct Workers {
    next_id: Cell<u32>,
    active: RefCell<HashMap<u32, Worker>>,
}

struct WorkerScope {
    root: PathBuf,
    script: PathBuf,
    output: Sender<Result<String, String>>,
}

thread_local! {
    static SCOPE: RefCell<Option<WorkerScope>> = const { RefCell::new(None) };
    static WORKERS: RefCell<Workers> = RefCell::new(Workers::default());
}

fn script_error(ctx: &Ctx<'_>, message: impl AsRef<str>) -> rquickjs::Error {
    throw_err(ctx, message)
}

fn local_script(ctx: &Ctx<'_>, root: &Path, directory: &Path, url_path: &str) -> QjsResult<PathBuf> {
    let path = url_path.split(['?', '#']).next().unwrap_or("");
    let relative = Path::new(path.trim_start_matches('/'));
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return Err(script_error(ctx, "Invalid local Worker script path"));
    }
    let base = if path.starts_with('/') {
        root
    } else {
        directory
    };
    let file = base
        .join(relative)
        .canonicalize()
        .map_err(|error| script_error(ctx, format!("Cannot open Worker script {path}: {error}")))?;
    if !file.starts_with(root) {
        return Err(script_error(
            ctx,
            "Worker script is outside the application root",
        ));
    }
    Ok(file)
}

fn call_global<'js>(ctx: &Ctx<'js>, name: &str, args: impl rquickjs::function::IntoArgs<'js>) -> QjsResult<Value<'js>> {
    let func: Function<'js> = ctx
        .globals()
        .get(name)
        .map_err(|_| script_error(ctx, "Missing Worker callback"))?;
    func.call(args)
}

fn worker_main(
    root: PathBuf,
    script: PathBuf,
    url: String,
    input: Receiver<String>,
    output: Sender<Result<String, String>>,
) {
    let result = (|| -> Result<(), String> {
        SCOPE.with(|state| {
            *state.borrow_mut() = Some(WorkerScope {
                root,
                script: script.clone(),
                output: output.clone(),
            });
        });
        let rt = Runtime::new().map_err(|e| e.to_string())?;
        rt.set_max_stack_size(8 * 1024 * 1024);
        let ctx = Context::full(&rt).map_err(|e| e.to_string())?;
        ctx.with(|qctx| -> Result<(), String> {
            let debug = std::env::var_os("RACT_DEBUG").is_some();
            if debug {
                qctx.eval::<(), _>("globalThis.__ract_debug = true;")
                    .map_err(|e| format_error(&qctx, e))?;
            }
            crate::web_apis::install(&qctx)?;
            call_global(&qctx, "__ract_enter_worker", (url,))
                .map_err(|e| format_error(&qctx, e))?;
            let bytes = std::fs::read(&script).map_err(|e| e.to_string())?;
            qctx.eval::<(), _>(bytes)
                .map_err(|e| format_error(&qctx, e))?;
            if debug {
                eprintln!("[RACT_DEBUG][WORKER_READY] {}", script.display());
            }
            loop {
                crate::qjs::run_jobs(&qctx);
                crate::web_apis::tick_timers(&qctx);
                poll(&qctx);
                match input.recv_timeout(Duration::from_millis(10)) {
                    Ok(message) => {
                        call_global(&qctx, "__ract_worker_receive", (message,))
                            .map_err(|e| format_error(&qctx, e))?;
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break Ok(()),
                }
            }
        })
    })();
    if let Err(error) = result {
        let _ = output.send(Err(error));
    }
}

fn native_worker_main(
    entry: PathBuf,
    input: Receiver<String>,
    output: Sender<Result<String, String>>,
) {
    let result = (|| -> std::io::Result<()> {
        let mut command = Command::new("node");
        command
            .arg(&entry)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = command.spawn()?;
        let mut stdin = child.stdin.take().expect("Worker stdin is piped");
        let stdout = child.stdout.take().expect("Worker stdout is piped");
        let response = output.clone();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(line) if response.send(Ok(line.clone())).is_ok() => {}
                    _ => break,
                }
            }
        });
        loop {
            match input.recv_timeout(Duration::from_millis(25)) {
                Ok(message) => {
                    if writeln!(stdin, "{message}").is_err() {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if child.try_wait()?.is_some() {
                        break;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        drop(stdin);
        // Give the native host a chance to flush its database on stdin EOF.
        for _ in 0..40 {
            if child.try_wait()?.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if child.try_wait()?.is_none() {
            child.kill()?;
            child.wait()?;
        }
        let _ = reader.join();
        Ok(())
    })();
    match result {
        Ok(()) => {
            let _ = output.send(Err("Native Worker host exited".into()));
        }
        Err(error) => {
            let _ = output.send(Err(format!("Native Worker host failed: {error}")));
        }
    }
}

fn spawn<'js>(ctx: Ctx<'js>, path: String, url: String) -> QjsResult<u32> {
    let root = std::env::var_os("RACT_PUBLIC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .canonicalize()
        .map_err(|error| script_error(&ctx, error.to_string()))?;
    let script = local_script(&ctx, &root, &root, &path)?;
    let host = if std::env::var("RACT_NATIVE_WORKER_SCRIPT").as_deref() == Ok(path.as_str()) {
        std::env::var_os("RACT_NATIVE_WORKER_ENTRY").map(PathBuf::from)
    } else {
        None
    };
    let (send, input) = mpsc::channel();
    let (output, receive) = mpsc::channel();
    std::thread::Builder::new()
        .name("ract-worker".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || match host {
            Some(entry) => native_worker_main(entry, input, output),
            None => worker_main(root, script, url, input, output),
        })
        .map_err(|error| script_error(&ctx, error.to_string()))?;
    let id = WORKERS.with(|w| {
        let workers = w.borrow();
        let id = workers.next_id.get();
        workers.next_id.set(id + 1);
        workers.active.borrow_mut().insert(
            id,
            Worker {
                input: send,
                output: receive,
            },
        );
        id
    });
    Ok(id)
}

fn send(id: u32, message: String) {
    WORKERS.with(|w| {
        if let Some(worker) = w.borrow().active.borrow().get(&id) {
            let _ = worker.input.send(message);
        }
    });
}

fn terminate(id: u32) {
    WORKERS.with(|w| {
        w.borrow().active.borrow_mut().remove(&id);
    });
}

fn reply(message: String) {
    SCOPE.with(|scope| {
        if let Some(scope) = scope.borrow().as_ref() {
            let _ = scope.output.send(Ok(message));
        }
    });
}

fn import_script<'js>(ctx: Ctx<'js>, request: String) -> QjsResult<()> {
    let path = SCOPE.with(|scope| {
        let scope = scope.borrow();
        let scope = scope
            .as_ref()
            .ok_or_else(|| script_error(&ctx, "Expected a Worker scope"))?;
        local_script(
            &ctx,
            &scope.root,
            scope.script.parent().unwrap_or(&scope.root),
            &request,
        )
    })?;
    let bytes = std::fs::read(&path).map_err(|error| script_error(&ctx, error.to_string()))?;
    let debug = std::env::var_os("RACT_DEBUG").is_some();
    if debug {
        eprintln!("[RACT_DEBUG][WORKER_IMPORT] {}", path.display());
    }
    ctx.eval::<(), _>(bytes)?;
    if debug {
        eprintln!("[RACT_DEBUG][WORKER_IMPORT_READY] {}", path.display());
    }
    Ok(())
}

pub(crate) fn install<'js>(ctx: &Ctx<'js>) -> Result<(), String> {
    let globals = ctx.globals();
    let reg = |name: &str, f: rquickjs::Result<Function<'js>>| -> Result<(), String> {
        let func = f.map_err(|e| format_error(ctx, e))?;
        globals.set(name, func).map_err(|e| format_error(ctx, e))
    };
    reg("__ract_worker_start", Function::new(ctx.clone(), spawn))?;
    reg("__ract_worker_send", Function::new(ctx.clone(), send))?;
    reg("__ract_worker_terminate", Function::new(ctx.clone(), terminate))?;
    reg("__ract_worker_reply", Function::new(ctx.clone(), reply))?;
    reg("__ract_worker_import", Function::new(ctx.clone(), import_script))?;
    ctx.eval::<(), _>(include_str!("worker.js"))
        .map_err(|error| format_error(ctx, error))?;
    Ok(())
}

pub(crate) fn poll(ctx: &Ctx<'_>) -> bool {
    let messages: Vec<_> = WORKERS.with(|w| {
        w.borrow()
            .active
            .borrow()
            .iter()
            .flat_map(|(&id, worker)| worker.output.try_iter().map(move |message| (id, message)))
            .collect()
    });
    let fired = !messages.is_empty();
    for (id, message) in messages {
        let (message, is_error) = match message {
            Ok(message) => (message, false),
            Err(message) => (message, true),
        };
        if let Err(error) = call_global(ctx, "__ract_worker_dispatch", (id, message, is_error)) {
            eprintln!("Ract Worker callback error: {}", format_error(ctx, error));
        }
    }
    fired
}
