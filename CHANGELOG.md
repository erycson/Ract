# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.2.1] - 2026-12-06

### Changed
- **Workspace cleanup & refactoring**:
  - Removed unused `boa_engine` workspace dependency and updated stale `Boa` doc comments in `ract-js`.
  - Modularized `ract-css` by extracting `selector.rs` (selector parsing, media queries, unescaping) and `cache.rs` (`.rcss` binary cache and shared `fnv1a64` helper) out of `stylesheet.rs`.
  - Deduplicated `fnv1a64` across `ract-css`, `ract-js`, and `ract-dom`.
  - Consolidated `ract-dom` engine initialization (`create_engine_with_setup`, `compact_heap`) and moved unit tests to `crates/ract-dom/src/tests.rs`.

## [0.2.0] - 2026-12-06

### Added
- **Cross-Platform Desktop Support (Windows, Linux, macOS)**:
  - Added `aura-pal-desktop` (`winit 0.30`) used automatically on Linux (X11/Wayland) and macOS (Cocoa), while keeping `aura-pal-win32` zero-`winit` on Windows.
  - Per-OS `wgpu` backend selection (DX12 on Windows, Metal on macOS, Vulkan/GLES via `wgc` on Linux) and multi-OS CI & Release workflows.
- **Built-in Ract DevTools (`RACT_DEVTOOLS=1`)**:
  - Lightweight local HTTP inspector (`http://127.0.0.1:9229`) with live QuickJS heap metrics, console log stream, DOM tree snapshot, and live JS REPL (`POST /api/eval`), plus JS APIs `Ract.devtools.{memory,logs,tree}()`.
- **Rust-Backed Node.js Core Compatibility Layer**:
  - `node:fs` (and `fs/promises`), `node:path`, `node:os`, `node:crypto` (pure-Rust SHA-256, `randomBytes`, `randomUUID`), `Buffer`, `EventEmitter`, and `process` available via `Ract.require(...)` or globally with `RACT_NODE_COMPAT=1` / `JsEngine::enable_node_compat()`.
- **Advanced CSS & HTML5 Canvas 2D**:
  - Added `>` (child) and `~` (general sibling) combinators, `:first-child`, `:last-child`, `:disabled`, `:not(...)`, `transform` (`translate`/`translateX`/`translateY`/`scale`/`scaleX`/`scaleY`/`rotate`), `transition`, and `@keyframes` parsing in `ract-css` + `aura-layout` (`.rcss` cache bumped to v2).
  - Real HTML5 `<canvas>` 2D context backed by `tiny-skia` (`fillRect`, `strokeRect`, `clearRect`, paths/arcs, transforms, `getImageData`, PNG `toDataURL()`).

## [0.1.0] - 2026-12-06

### Added
- **QuickJS Runtime (`rquickjs 0.15`)**: Replaced Boa with QuickJS, cutting JS heap usage dramatically while preserving full ES2023, React DOM, Web APIs, `Worker`, `IndexedDB`, and `Wasmtime` WebAssembly support.
- **Native Rust <-> JS Command Bridge (`Ract.invoke` / `Ract.invokeSync`)**:
  - `JsEngine::register_command` (synchronous, zero-IPC in-process call) and `JsEngine::register_async_command` (runs on a worker thread and resolves a JS `Promise`).
  - `NativeValue` supporting primitives, JSON objects/arrays, and raw binary `Uint8Array` / `ArrayBuffer` (`NativeValue::Bytes`).
  - `run_react_app_with_setup` and `run_react_tsx_app_with_setup` in `ract-dom`, documented in `docs/GUIDE.md`.
- **Automatic Binary Caches**:
  - `.qbc` QuickJS bytecode cache (`RACT_BYTECODE_CACHE`) for faster startup and lower parse RAM peak.
  - `.rcss` binary CSS cache via `serde` + `postcard` (`RACT_CSS_CACHE`).
- **CSS Grid & Tailwind CSS v3 Support**:
  - CSS Grid tracks (`repeat`, `fr`, `px`, `auto`, `minmax`), spans, and gaps in `ract-css` + `aura-layout`.
  - Unescaping of CSS class selectors (e.g. `.bg-\[\#1c2128\]`, `.w-\[804px\]`, `.py-2\.5`).
  - CSS Color 4 `rgb(r g b / var(--tw-*-opacity, ...))` fallback parsing and separate `border-width` / `border-color` / `border-*-width` merging.
- **Low-RAM Rendering & Win32 High-DPI**:
  - `backend-win32-gdi` native GDI renderer and trimmed `wgpu` DX12-only backend (`1024x1024` glyph atlas, minimal system font loading).
  - `aura-pal-win32` high-DPI window sizing (`GetDpiForWindow` + `AdjustWindowRectExForDpi` + `SetWindowPos`) and `WM_SIZE` DPI synchronization.
- **`ract` CLI (`ract-cli`)**: Project scaffolding (`ract init`), detection, and build/run helpers.
