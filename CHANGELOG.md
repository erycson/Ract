# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- The bytecode (`.qbc`) and stylesheet (`.rcss`) caches are capped: each cache directory keeps at most
  `RACT_CACHE_MAX_MB` (512 MB by default), evicting the least recently used entries.
- **Real CSS selector engine** in `ract-css`: selector AST with specificity, `:is` / `:where` /
  `:not` / `:has`, `:nth-child(An+B)` and siblings, all attribute operators and combinators,
  `@layer` ordering and an `!important` pass, matched over a per-frame node arena.
  `querySelectorAll` / `querySelector` / `matches` / `closest` use the same engine.
- Media queries are evaluated at the real viewport and re-evaluated on resize; unknown features
  (`prefers-reduced-motion`, `hover: none`, `print`, ...) do not match.
- CSS logical properties (`padding-block`/`-inline`, `margin-block`/`-inline`, `inline-size`,
  `block-size`, their min/max forms, `inset-inline`/`-block`, `border-inline`/`-block`), the `font`
  shorthand (also through `var()`), and `overflow-x` / `overflow-y`.
- **Opt-in Electron renderer compatibility** (`RACT_ELECTRON_COMPAT=1` or
  `JsEngine::enable_electron_compat()`), so an app's own Electron preload runs unchanged:
  `Ract.require("electron")` provides `ipcRenderer` (`invoke`, `send`, `sendSync`, `on`, `once`,
  `removeListener`, ...), `contextBridge.exposeInMainWorld`, `shell.openExternal` (system browser),
  `webUtils.getPathForFile` and `webFrame`. Channels route to native commands of the same name;
  `Ract.electron.handle(channel, fn)` answers one in JS (the `ipcMain.handle` equivalent) and
  `__ract_electron_emit(channel, ...args)` pushes main-to-renderer messages. Unregistered channels
  resolve to `Ract.electron.config.fallback` while `config.lenient` is on (default), or reject as in
  Electron when it is off. The global `require` is left alone on purpose.
- Node compat: `util` (`format`, `inspect`, `promisify`, `callbackify`, `inherits`, `deprecate`,
  `isDeepStrictEqual`, `types`), `assert` / `assert/strict`, `perf_hooks`; `process` is an
  `EventEmitter`; fs gains file descriptors (`openSync`, `writeSync`, `fsyncSync`, `closeSync`),
  `renameSync`, `realpathSync`, `chmodSync`, `chownSync`, plus callback and `fs.promises` forms of
  every sync function; fs errors carry Node's `code` / `syscall` / `path` (`ENOENT`, `EEXIST`, ...).
- Class components: `getDerivedStateFromProps`, `componentDidMount` / `componentDidUpdate` /
  `componentWillUnmount`, `shouldComponentUpdate`, a real `PureComponent`, `contextType`, the
  `setState` / `forceUpdate` callback, error boundaries (`getDerivedStateFromError`,
  `componentDidCatch`) and class refs that receive the instance.
- `defaultProps`, `ReactDOM.findDOMNode`, `DocumentFragment` / `document.createDocumentFragment()`,
  `CSS.escape`, `getAttributeNames()`, `parentNode`, `lastChild`, `firstElementChild`,
  `lastElementChild`, `childElementCount`, `next/previousSibling`, `next/previousElementSibling`,
  `getPropertyPriority()`, element `scrollTo` / `scrollBy` / `scrollIntoView` (no-ops, see below)
  and `document.documentElement.getBoundingClientRect()`.
- Real `crypto.subtle` on RustCrypto: `digest` (SHA-1/256/384/512), `importKey` / `exportKey`
  (`raw`, `jwk`), `generateKey`, HMAC `sign` / `verify`, AES-CTR / AES-CBC / AES-GCM
  `encrypt` / `decrypt`, PBKDF2 and HKDF `deriveBits` / `deriveKey`. RSA, EC, Ed25519/X25519,
  AES-KW and `wrapKey` reject with `NotSupportedError`.
- `Intl.Segmenter` (grapheme, word, sentence) on Unicode UAX #29, with UTF-16 indices.
- `XMLHttpRequest` built on the native `fetch` (async only; ready states, events, timeouts,
  `abort`, `json` / `arraybuffer` / `blob` responses).
- CSS property names answer `in` on `element.style` and read `""` when unset; SVG roots get
  `createSVGRect` / `createSVGPoint` / `createSVGMatrix`; `<iframe>.sandbox` is a live token list;
  `<link rel=stylesheet>` elements in `<head>` are queryable and listed in `document.styleSheets`.

- Workers: structured clone of rich values (Map, Set, Date, RegExp, typed arrays, Blob, errors,
  cycles), transfer lists that detach `ArrayBuffer`s, a real shared `SharedArrayBuffer`,
  `Atomics.wait` inside workers and `crossOriginIsolated`. The global `structuredClone` uses the
  same codec.
- Native HTTP client (ureq + rustls on ring) behind `fetch` and `XMLHttpRequest`: binary request and
  response bodies, every response header, redirects, `AbortSignal` cancellation and `fetch(Request)`.
- Web Audio on cpal and symphonia: `AudioContext`, `OfflineAudioContext`, `GainNode`,
  `AudioBufferSourceNode`, `OscillatorNode`, `AudioParam` automation and `decodeAudioData`
  (mp3, flac, vorbis, wav, aac/mp4).
- `new Audio()` / `HTMLAudioElement` on that audio engine instead of Windows MCI, so it works on every
  platform: sources load through `fetch` (service workers apply; `data:` and file paths also work),
  media events, `currentTime` seeking, `loop`, `volume`, `playbackRate`, `autoplay`, `buffered` /
  `seekable` / `played`, `cloneNode()`, `MediaError`, and a decoded-buffer cache per URL.
- Service workers and the Cache API: `navigator.serviceWorker.register`, `fetch` events with
  `respondWith`, `caches` persisted under `RACT_PROFILE_DIR/cache-storage`.
- Remote images: `<img>`, CSS `background-image` and video posters with `http(s):` or `blob:`
  sources load through `fetch` (so the service worker and its auth apply), decode off the UI thread
  and fire `onLoad` / `onError` once per mount. `e.currentTarget.src = fallback` in `onError` loads
  the fallback. `new Image()` preloads; `naturalWidth` / `naturalHeight` / `complete` are set.
  Decoded images (remote, `data:` and public files) share one LRU capped by `RACT_IMAGE_CACHE_MB`
  (default 64). `URL.createObjectURL` / `revokeObjectURL` and `fetch("blob:...")` work.
- `localStorage` persists to `RACT_PROFILE_DIR/localStorage.bin` (atomic writes, 10 MiB quota with
  `QuotaExceededError`).
- Removable CSS: injected sheets can be removed again (`__ract_remove_css`, `<style>` removal), and
  add-only frames merge into the stylesheet without a full rebuild.
- Inline formatting: text and inline links in a block lay out as one wrapping paragraph, and children
  of flex and grid containers are blockified as in CSS.
- Synchronous layout: reading `offsetLeft` / `offsetTop` / `offsetWidth` / `offsetHeight` or
  `getBoundingClientRect()` on stale geometry lays the tree out at once with the window's text
  measurer and scroll offsets; repeated reads without a mutation reuse one layout.
- CSS tables: `display: table` and every table role, `<table>` markup with shared column widths,
  `colspan` / `rowspan`, captions, `border-spacing`, `vertical-align`, `table-layout: fixed`,
  `<col>` widths, row and row-group backgrounds and click handlers, and shrink-to-fit width.
- `#id` selectors match.
- Real `Location` and `History`: a session stack, `pushState` / `replaceState` / `back` / `forward`
  / `go`, `location.assign` / `replace` and setters, `popstate` and `hashchange` events.

### Fixed
- `border-bottom-color` and the other side colours, and the colour in `border-bottom` and its siblings, paint their own
  side only. They used to recolour the whole border, so Bruno's active tab, white along the bottom, lost its outline.
- An `<svg>` sized in percentages takes the size of its box. In a `<span>` or another text element it used to force that
  box to the viewport's width, which pushed its siblings and squeezed the rest of the page (Bruno's sidebar and Quick
  Actions buttons), and an icon without a pixel size was rasterized in the viewport's shape and stretched into its box.
- Escapes in CSS strings (`content`, `url()`, font family names) are decoded; `'\2022'` showed as text.
- The GDI backend draws a shrunk image the way Chromium does: the mip level not below the destination, sampled
  bilinearly at the exact geometry. A cover background was resampled twice and came out blurred.
- `background-color` no longer clears a background gradient; only `background` resets it.
- An unclosed quote in stray stylesheet text ends at its line instead of swallowing later rules.
- Single-line inputs never wrap their value or placeholder.
- App bundles now run as classic sloppy-mode scripts, like a browser `<script>`. They ran strict on
  the uncached path, so feature probes such as `window.undefined = 1` threw. The bytecode cache
  version is bumped.
- Element Web's benchmark loaded a webpack chunk instead of the `bundle.js` entry, so the app never
  booted; it now starts and the numbers were re-measured.
- `ref` no longer leaks into component props (React 18 rules): `forwardRef` receives it as the second
  argument, it is exposed as `element.ref`, and `cloneElement` keeps or replaces it. A leaked ref
  used to override refs set by `cloneElement` (MUI transitions never saw their node).
- The automatic JSX runtime dropped keys: `jsx(type, props, key)` ignored `key`.
- A `cond && <A/>` hole no longer shifts its siblings onto new paths, which remounted them and lost
  their state; children keep their React position, including inside nested arrays.
- `<input ref>` objects are real hosts, so `querySelector`, `getElementById`, `addEventListener`
  and attribute reads work on them.
- `navigator` was defined twice and the live copy lacked `getGamepads`.
- `Object.prototype.toString` on a host now reports an element (`[object HTMLElement]`), which
  libraries such as Tippy use to accept a target.
- `document.currentScript` is a complete stand-in element (Prism-style libraries read its
  attributes).

- Long inline text inside a flex column measured as one line and overlapped the next item; inline
  spans no longer default to `nowrap`.
- An extra space showed after a link inside a paragraph (each segment's width was summed from rounded
  pieces).
- `props.children` follows React: a single array child stays an array (Element's language dropdown
  crashed).

### Known limitations
- Hover styles apply to the hovered element only: `.row:hover .btn` (descendant hover) does not
  restyle the descendant.
- `:hover` / `:focus` in JS selector queries always report false.
- No WebRTC.
- Programmatic scrolling (`scrollTo`, `scrollTop` writes) is not wired to native scroll views yet.
- `<video>` sources are not played; only the poster is shown.
- `<link rel=stylesheet>` added at runtime is not loaded.

## [0.2.4] - 2026-12-26

### Added
- `padding`, `border`, `border-radius` and `background` of an inline element in a text (`<span>`, `<code>`, `<kbd>`, `<a>`),
  as in CSS: they take room at the start and the end of the element and leave the line as tall, an element that wraps
  is cut at the line break, and its box takes the click and the pointer. A `:hover` rule may add or change them. In a
  `<p>` or a heading they were not drawn, and elsewhere the element did not wrap with the text around it. It works in a
  window and in every remote mode. The remote protocol is now version 9: update the server and the clients together.

### Changed
- The windows of `RACT_OFFSCREEN=1` (tests and the visual check, Windows) are cloaked, so a remote desktop does not show them.
- The tests that listen on the local network are ignored unless asked for, so that Windows' firewall does not ask about
  every new build.

## [0.2.3] - 2026-12-25

### Added
- `onLayout` on boxes and on the inline elements of a paragraph, called with React Native's event,
  `{ nativeEvent: { layout: { x, y, width, height } } }`, `x` and `y` from the parent's box. It runs after the first layout
  of the element and again when that box changes, in a window and in every remote mode, and what it sets is rendered before
  the frame is shown, up to four renders a frame.

### Fixed
- A layout effect, a ref callback or `componentDidMount` / `componentDidUpdate` that reads the box of an element (`getBoundingClientRect`,
  `offset*`, `scrollHeight`) gets the box of the frame that is being made. It used to get 0 in the first render and the last
  frame's box after that, in a window and in every remote mode. The state such an effect sets is rendered before the frame is
  shown, up to four renders a frame, so a tooltip or menu placed by a measure is not shown out of its place first.
- A `:hover` rule that changes `text-transform` changes the text of an inline element, and `text-transform: none` in one
  clears an `uppercase` rule of the same element.
- A `:hover` rule applies to an inline element beside an image or an input. One with padding, a border or an image inside
  keeps its hover style as any box does.
- Linux and macOS build and pass the tests in CI again, and a screen deeper than the stack of its thread ends the app there
  too, as on Windows, instead of the process.

### Known limitations
- An inline element of a paragraph takes no padding or border, with the pointer on it or not.
- A `:hover` colour on a box does not reach the text written directly in it; that of an inline element does.
- A client of 0.2.2 in the tree mode shows as written an uppercase inline element whose `:hover` rule removes the uppercase.

## [0.2.2] - 2026-12-07

### Added
- **Imperative DOM compatibility layer** (jQuery-style code on top of the React runtime):
  - Imperative writes survive re-renders: `className`, `classList`, `setAttribute`/`removeAttribute`
    and `style` (property access, `cssText`, `setProperty`, `removeProperty`, `getPropertyValue`)
    are stored as per-node overrides and merged into the tree at commit time. Each override
    remembers the React value it was created against and is dropped as soon as React changes it.
  - Real selector engine behind `querySelector`/`querySelectorAll`/`matches`/`closest` on both
    `document` and elements: type, `.class`, `#id`, `*`, `[attr]` with `=`, `^=`, `$=`, `*=`, `~=`
    (quoted or unquoted), the `>`, `+`, `~` and descendant combinators, comma lists, and
    `:first-child`, `:last-child`, `:only-child`, `:not(simple)`.
  - Full event propagation: capture, target and bubble phases through hosts, the root container,
    `body`, `html`, `document` and `window`, honouring `stopPropagation` and
    `stopImmediatePropagation`. Event delegation works, and a click id is wired to every node only
    while an imperative click listener exists.
  - Imperative nodes: `document.createElement`, `appendChild`, `insertBefore`, `removeChild`,
    `replaceChild`, `textContent` and `innerHTML` (with a small built-in HTML parser). Imperative
    children render after the React children and never replace them.
  - DOM properties reflected into the native tree: `title`, `alt`, `src`, `href`, `disabled`,
    `value` and `checked`, reusing the controlled/uncontrolled input paths.
  - Geometry on demand: reading `getBoundingClientRect` or `offset*` on a host found by a selector
    schedules its measurement, so jQuery's `.width()` / `.offset()` return real values.

### Fixed
- Reordering a keyed list no longer resets component state or host identity; child slots are keyed
  by `key` when present and fall back to the index on duplicates.
- Effect cleanup now runs when a component unmounts, not only when its type or key changes.
- Text-only elements (`span`, `p`, `label`, `h1`-`h6`, `strong`, `em`, `code`, ...) keep their click
  handler instead of collapsing into a non-clickable `Span`.
- Hover targets are tracked separately from click targets, so a hoverable container no longer loses
  its hover state to a clickable descendant.

### Changed
- A React `onClick` on an ancestor now fires when a descendant is clicked, matching DOM bubbling.
- Host elements share a prototype and allocate their override maps lazily, removing the per-node
  closures the previous host objects carried.

### Known limitations
- `ract-css` still does not resolve `:hover`, so `hover_style` is never populated and the new hover
  tracking has no visible effect yet.
- Native hit-testing still reports the nearest clickable ancestor as the event target for a child
  that has no handler of its own.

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
