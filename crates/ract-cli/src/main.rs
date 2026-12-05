use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProjectSpec {
    name: String,
    title: String,
    css: PathBuf,
    entry: PathBuf,
    public_dir: PathBuf,
    preload: Option<PathBuf>,
    backend: String,
}

fn ract_core_dir() -> Option<PathBuf> {
    if let Ok(home) = env::var("RACT_HOME") {
        let p = PathBuf::from(home);
        if p.join("Cargo.toml").exists() {
            return Some(p);
        }
    }
    if let Some(manifest) = option_env!("CARGO_MANIFEST_DIR") {
        let p = PathBuf::from(manifest);
        if let Some(core) = p.parent().and_then(|c| c.parent()) {
            if core.join("Cargo.toml").exists() {
                return Some(core.to_path_buf());
            }
        }
    }
    let mut cur = env::current_dir().ok()?;
    loop {
        if cur.join("crates").join("ract-dom").join("Cargo.toml").exists() {
            return Some(cur);
        }
        if cur.join("core").join("crates").join("ract-dom").join("Cargo.toml").exists() {
            return Some(cur.join("core"));
        }
        if !cur.pop() {
            return None;
        }
    }
}

fn runner_manifest(core_dir: &Path) -> Option<PathBuf> {
    let sibling = core_dir.parent().map(|p| p.join("apps").join("ract-runner").join("Cargo.toml"));
    if let Some(ref s) = sibling {
        if s.exists() {
            return Some(s.clone());
        }
    }
    None
}

fn detect_project(dir: &Path, backend_override: Option<&str>) -> Result<ProjectSpec, String> {
    let root = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let default_name = root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ract-app")
        .to_string();

    let cfg_path = root.join("ract.json");
    if cfg_path.exists() {
        let raw = fs::read_to_string(&cfg_path)
            .map_err(|e| format!("Failed to read {}: {e}", cfg_path.display()))?;
        let json: serde_json::Value = serde_json::from_str(&raw)
            .map_err(|e| format!("Invalid {}: {e}", cfg_path.display()))?;
        let name = json.get("name").and_then(|v| v.as_str()).unwrap_or(&default_name).to_string();
        let title = json.get("title").and_then(|v| v.as_str()).unwrap_or(&name).to_string();
        let entry_rel = json.get("entry").and_then(|v| v.as_str()).ok_or("ract.json missing 'entry'")?;
        let css_rel = json.get("css").and_then(|v| v.as_str()).unwrap_or("");
        let pub_rel = json.get("publicDir").and_then(|v| v.as_str()).unwrap_or(".");
        let preload = json.get("preload").and_then(|v| v.as_str()).map(|s| root.join(s));
        let backend = backend_override
            .map(str::to_string)
            .or_else(|| json.get("backend").and_then(|v| v.as_str()).map(str::to_string))
            .unwrap_or_else(|| "gdi".to_string());

        let css = if css_rel.is_empty() {
            let empty = env::temp_dir().join("ract_empty.css");
            let _ = fs::write(&empty, "");
            empty
        } else {
            root.join(css_rel)
        };
        return Ok(ProjectSpec {
            name,
            title,
            css,
            entry: root.join(entry_rel),
            public_dir: root.join(pub_rel),
            preload,
            backend,
        });
    }

    let candidates = [
        ("dist-ract/bundle.css", "dist-ract/bundle.js", "dist-ract"),
        ("dist/bundle.css", "dist/bundle.js", "dist"),
        ("app.css", "app.tsx", "."),
        ("styles.css", "app.tsx", "."),
        ("styles.css", "app.js", "."),
        ("bundle.css", "bundle.js", "."),
    ];
    for (css_rel, js_rel, pub_rel) in candidates {
        let entry = root.join(js_rel);
        if entry.exists() {
            let css_p = root.join(css_rel);
            let css = if css_p.exists() {
                css_p
            } else {
                let empty = env::temp_dir().join("ract_empty.css");
                let _ = fs::write(&empty, "");
                empty
            };
            return Ok(ProjectSpec {
                name: default_name.clone(),
                title: default_name,
                css,
                entry,
                public_dir: root.join(pub_rel),
                preload: None,
                backend: backend_override.unwrap_or("gdi").to_string(),
            });
        }
    }

    Err(format!(
        "No Ract project found in {} (expected ract.json, dist-ract/bundle.js, app.tsx, or app.js)",
        root.display()
    ))
}

fn ensure_runner_exe(core_dir: &Path, backend: &str, release: bool) -> Result<PathBuf, String> {
    let manifest = runner_manifest(core_dir)
        .ok_or_else(|| "Could not find apps/ract-runner/Cargo.toml".to_string())?;
    let target_dir = if backend == "gpu" {
        core_dir.join("target-cmp")
    } else {
        core_dir.join("target-gdi")
    };
    let mut cmd = Command::new("cargo");
    cmd.arg("build")
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--target-dir")
        .arg(&target_dir);
    if release {
        cmd.arg("--release");
    }
    if backend != "gpu" {
        cmd.arg("--no-default-features")
            .arg("--features")
            .arg("backend-win32-gdi");
    }
    let existing_flags = env::var("RUSTFLAGS").unwrap_or_default();
    if !existing_flags.contains("/STACK:") {
        let combined = if existing_flags.is_empty() {
            "-C link-arg=/STACK:16777216".to_string()
        } else {
            format!("{existing_flags} -C link-arg=/STACK:16777216")
        };
        cmd.env("RUSTFLAGS", combined);
    }

    let status = cmd.status().map_err(|e| format!("Failed to invoke cargo: {e}"))?;
    if !status.success() {
        return Err(format!("cargo build failed with status {status}"));
    }
    let profile = if release { "release" } else { "debug" };
    let exe_name = if cfg!(windows) { "ract-runner.exe" } else { "ract-runner" };
    Ok(target_dir.join(profile).join(exe_name))
}

fn cmd_init(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let name = dir
        .canonicalize()
        .ok()
        .and_then(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_string))
        .unwrap_or_else(|| "my-ract-app".to_string());
    let cfg = serde_json::json!({
        "name": name,
        "title": format!("{name} — Ract App"),
        "entry": "app.tsx",
        "css": "styles.css",
        "publicDir": ".",
        "backend": "gdi"
    });
    fs::write(dir.join("ract.json"), serde_json::to_string_pretty(&cfg).unwrap())
        .map_err(|e| e.to_string())?;
    fs::write(
        dir.join("styles.css"),
        ".shell { padding: 32px; background-color: #0b0f14; color: #f8fafc; gap: 16px; }\n.btn { padding: 10px 18px; border-radius: 8px; background-color: #ff5a1f; color: #ffffff; }\n",
    )
    .map_err(|e| e.to_string())?;
    fs::write(
        dir.join("app.tsx"),
        "import React from 'react';\n\nfunction App() {\n  const [count, setCount] = React.useState(0);\n  return (\n    <div className=\"shell\">\n      <h1>Hello from Ract</h1>\n      <button className=\"btn\" onClick={() => setCount(c => c + 1)}>Clicks: {count}</button>\n    </div>\n  );\n}\n\nReactDOM.createRoot(document.getElementById('root')).render(<App />);\n",
    )
    .map_err(|e| e.to_string())?;
    println!("Initialized Ract project in {}", dir.display());
    println!("Run: ract dev .   or   ract build .");
    Ok(())
}

fn cmd_dev(dir: &Path, backend: Option<&str>) -> Result<(), String> {
    let spec = detect_project(dir, backend)?;
    let core_dir = ract_core_dir().ok_or("Ract core workspace not found (set RACT_HOME)")?;
    let exe = ensure_runner_exe(&core_dir, &spec.backend, true)?;
    let mut cmd = Command::new(exe);
    cmd.arg(&spec.css)
        .arg(&spec.entry)
        .arg(&spec.title)
        .env("RACT_PUBLIC_DIR", &spec.public_dir);
    if let Some(ref pre) = spec.preload {
        cmd.env("RACT_PRELOAD", pre);
    }
    let status = cmd.status().map_err(|e| format!("Failed to launch app: {e}"))?;
    if !status.success() {
        return Err(format!("App exited with {status}"));
    }
    Ok(())
}

fn cmd_build(dir: &Path, backend: Option<&str>, out_override: Option<&Path>) -> Result<(), String> {
    let spec = detect_project(dir, backend)?;
    let core_dir = ract_core_dir().ok_or("Ract core workspace not found (set RACT_HOME)")?;
    let exe = ensure_runner_exe(&core_dir, &spec.backend, true)?;

    let out_dir = out_override
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.join("dist-ract-build"));
    fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;

    let out_exe_name = if cfg!(windows) {
        format!("{}.exe", spec.name)
    } else {
        spec.name.clone()
    };
    let dest_exe = out_dir.join(&out_exe_name);
    fs::copy(&exe, &dest_exe).map_err(|e| format!("Copy exe failed: {e}"))?;

    let css_name = spec.css.file_name().and_then(|s| s.to_str()).unwrap_or("bundle.css");
    let entry_name = spec.entry.file_name().and_then(|s| s.to_str()).unwrap_or("bundle.js");
    fs::copy(&spec.css, out_dir.join(css_name)).map_err(|e| format!("Copy CSS failed: {e}"))?;
    fs::copy(&spec.entry, out_dir.join(entry_name)).map_err(|e| format!("Copy entry failed: {e}"))?;

    if cfg!(windows) {
        let launcher = format!(
            "@echo off\r\nset \"RACT_PUBLIC_DIR=%~dp0\"\r\n\"%~dp0{out_exe_name}\" \"%~dp0{css_name}\" \"%~dp0{entry_name}\" \"{}\"\r\n",
            spec.title
        );
        fs::write(out_dir.join(format!("run-{}.cmd", spec.name)), launcher)
            .map_err(|e| e.to_string())?;
    }

    println!("Built {} ({}) -> {}", spec.name, spec.backend, out_dir.display());
    Ok(())
}

fn cmd_doctor() -> Result<(), String> {
    let rustc = Command::new("rustc").arg("--version").output();
    let cargo = Command::new("cargo").arg("--version").output();
    println!("rustc: {}", rustc.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_else(|_| "not found".into()));
    println!("cargo: {}", cargo.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_else(|_| "not found".into()));
    match ract_core_dir() {
        Some(dir) => println!("RACT_HOME: {}", dir.display()),
        None => println!("RACT_HOME: not found (set RACT_HOME to Ract core directory)"),
    }
    if let Ok(local) = env::var("LOCALAPPDATA") {
        println!("Cache dir: {}", PathBuf::from(local).join("ract").display());
    }
    Ok(())
}

fn print_help() {
    println!("ract {} — Native React Desktop Runtime CLI", env!("CARGO_PKG_VERSION"));
    println!("\nUSAGE:");
    println!("  ract init [dir]                              Create a starter Ract project");
    println!("  ract dev [dir] [--backend gdi|gpu]           Run project in native window");
    println!("  ract build [dir] [--backend gdi|gpu] [--out] Build release binary + bundle");
    println!("  ract doctor                                  Check Rust toolchain and paths");
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_help();
        return ExitCode::SUCCESS;
    }
    if matches!(args[0].as_str(), "-V" | "--version") {
        println!("ract {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }

    let mut dir = PathBuf::from(".");
    let mut backend: Option<String> = None;
    let mut out: Option<PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--backend" if i + 1 < args.len() => {
                backend = Some(args[i + 1].clone());
                i += 2;
            }
            "--out" if i + 1 < args.len() => {
                out = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            arg if !arg.starts_with('-') => {
                dir = PathBuf::from(arg);
                i += 1;
            }
            other => {
                eprintln!("Unknown option: {other}");
                return ExitCode::FAILURE;
            }
        }
    }

    let res = match args[0].as_str() {
        "init" => cmd_init(&dir),
        "dev" => cmd_dev(&dir, backend.as_deref()),
        "build" => cmd_build(&dir, backend.as_deref(), out.as_deref()),
        "doctor" => cmd_doctor(),
        other => Err(format!("Unknown command '{other}'. Run 'ract --help'.")),
    };

    if let Err(e) = res {
        eprintln!("error: {e}");
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_and_detect_project_round_trip() {
        let dir = env::temp_dir().join(format!("ract_cli_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        cmd_init(&dir).unwrap();
        let spec = detect_project(&dir, None).unwrap();
        assert_eq!(spec.backend, "gdi");
        assert!(spec.entry.ends_with("app.tsx"));
        assert!(spec.css.ends_with("styles.css"));
        let _ = fs::remove_dir_all(&dir);
    }
}
