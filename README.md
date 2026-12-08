<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ract-logo-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/ract-logo-light.svg">
    <img src="docs/assets/ract-logo-light.svg" alt="Ract Logo" height="76">
  </picture>
</p>

<p align="center">
  <a href="https://erycson.github.io/ract/">Website</a> |
  <a href="https://erycson.github.io/ract/#benchmarks">Benchmarks</a> |
  <a href="https://erycson.github.io/ract/docs.html">Documentation</a> |
  <a href="https://erycson.github.io/ract/#architecture">Architecture</a>
</p>

<p align="center">
  <a href="https://deps.rs/repo/github/erycson/ract"><img src="https://deps.rs/repo/github/erycson/ract/status.svg" alt="dependency status"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="License: MIT"></a>
  <a href="https://github.com/erycson/ract/pulls"><img src="https://img.shields.io/badge/Merge%20Queues-enabled-brightgreen?logo=github" alt="Merge Queues: enabled"></a>
</p>

---

**Native React Desktop Runtime in Rust — Without Chromium or WebView.**

Ract executes standard Web apps (React, HTML, CSS/Tailwind, JS/TSX, Canvas 2D, WebAssembly) directly on **Windows, Linux, and macOS** using **QuickJS**, **Wasmtime**, **Taffy (Flexbox + Grid)**, **tiny-skia**, native **WinAPI GDI** / **wgpu (DX12 / Metal / Vulkan)** rendering, built-in **DevTools**, **Rust↔JS bridge (`Ract.invoke`)**, and optional **Node.js core modules (`fs`, `path`, `os`, `crypto`, `Buffer`, `EventEmitter`)** implemented in Rust.

- **Site & Docs (GitHub Pages):** https://erycson.github.io/ract/
- **Full Build & Configuration Guide:** [docs/GUIDE.md](docs/GUIDE.md)

## Real-World Benchmarks (Windows x64 Release)

Measured with full production bundles and automatic binary caches (`.qbc` QuickJS bytecode + `.rcss` binary CSS):

| App | Original (Electron / Browser typ.) | Ract WinAPI GDI (`WS` / `Priv`) | Ract GPU `wgpu` DX12 (`WS` / `Priv`) | Savings (GDI) |
| :--- | :--- | :--- | :--- | :--- |
| **Heroic Games Launcher** | ~300–450 MB | **92.5 MB** / 79.2 MB | 163.0 MB / 203.8 MB | **~69–79% less** |
| **Element Web** | ~400–800 MB | **117.8 MB** / 101.1 MB | 190.1 MB / 232.5 MB | **~71–85% less** |
| **Bruno** | ~300–450 MB | **199.0 MB** / 183.9 MB | 245.4 MB / 287.9 MB | **~34–56% less** |
| **Actual Budget** | ~300–500 MB | **206.8 MB** / 186.3 MB | 289.2 MB / 327.1 MB | **~31–59% less** |

All GDI numbers were re-measured on 2026-12-08 (warm caches, mean of three runs). Heroic and Bruno run their own, unmodified Electron preload through `RACT_ELECTRON_COMPAT=1` and render the real UI. Element Web now passes its browser feature check and boots into the real app, which is why its number rose from the earlier "unsupported browser" screen. Actual reaches its real "Connect to a server" screen. Part of the small rise elsewhere is the decoded-image cache (about 2 MB on Heroic, capped by `RACT_IMAGE_CACHE_MB`). Cinny (63.7 / 45.7 MB) and Notely (41.7 / 24.7 MB) were measured the same way. The `wgpu` column is from an earlier measurement.

## Quick Build (Windows x64)

```powershell
$env:RUSTFLAGS = '-C link-arg=/STACK:16777216'

# WinAPI GDI (lowest RAM)
cargo build --manifest-path ..\apps\ract-runner\Cargo.toml --release --no-default-features --features backend-win32-gdi --target-dir .\target-gdi

# GPU (wgpu DX12)
cargo build --manifest-path ..\apps\ract-runner\Cargo.toml --release --target-dir .\target-cmp

# Run workspace tests
cargo test --workspace --target-dir .\target-cmp
```

## License

[MIT](LICENSE)
