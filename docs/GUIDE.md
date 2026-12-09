# Ract — Guia Completo de Compilação, Configuração e Otimização

Ract é um runtime desktop em **Rust** que executa aplicações Web (**React, HTML, CSS, JS/TSX, WebAssembly**) diretamente no sistema operacional, sem Chromium e sem WebView.

---

## 1. Pré-requisitos (Windows x64)
- **Rust toolchain** (`stable-x86_64-pc-windows-msvc`)
- **Visual Studio Build Tools** (MSVC linker + Windows SDK)
- **Stack do linker de 16 MB** (necessário no Windows para compilação/testes de árvores profundas):
  ```powershell
  $env:RUSTFLAGS = '-C link-arg=/STACK:16777216'
  ```

---

## 2. Como Compilar

### Backend WinAPI GDI (menor consumo de RAM)
Ideal para apps utilitários e consumo mínimo de memória (~42–207 MB em apps reais):
```powershell
$env:RUSTFLAGS = '-C link-arg=/STACK:16777216'
cargo build --manifest-path ..\apps\ract-runner\Cargo.toml --release --no-default-features --features backend-win32-gdi --target-dir .\target-gdi
```

### Backend GPU (`wgpu` DX12)
Usa apenas DirectX 12 + WGSL no Windows (`Backends::DX12`), com atlas `1024×1024` e `desired_maximum_frame_latency: 1`:
```powershell
$env:RUSTFLAGS = '-C link-arg=/STACK:16777216'
cargo build --manifest-path ..\apps\ract-runner\Cargo.toml --release --target-dir .\target-cmp
```

### Rodar os testes do workspace
```powershell
$env:RUSTFLAGS = '-C link-arg=/STACK:16777216'
cargo test --workspace --target-dir .\target-cmp
```

---

## 3. Como Executar um App

Via `ract-runner.exe`:
```powershell
$env:RACT_PUBLIC_DIR = "C:\caminho\para\dist-ract"
$env:RACT_PRELOAD    = "C:\caminho\para\preload.js" # opcional
.\target-gdi\release\ract-runner.exe .\dist-ract\bundle.css .\dist-ract\bundle.js "Titulo do App"
```

Via Rust diretamente (`ract_dom`):
```rust
use aura_core::{Backdrop, WindowConfig};
use ract_dom::run_react_app_owned;

fn main() {
    let config = WindowConfig {
        title: "Meu App".to_string(),
        width: 1280,
        height: 800,
        dark_titlebar: false,
        backdrop: Backdrop::None,
        ..Default::default()
    };
    let css = std::fs::read_to_string("bundle.css").unwrap();
    let js = std::fs::read_to_string("bundle.js").unwrap();
    run_react_app_owned(config, css, js).unwrap();
}
```
> Use `run_react_app_owned` / `run_react_tsx_app_owned` em vez de `run_react_app` quando quiser liberar as `String`s de entrada logo após o boot do engine.

---

## 3.1. Ponte Nativa Rust <-> JS (`Ract.invoke` / `Ract.invokeSync`)

Como o QuickJS roda **no mesmo processo** do Rust, você pode expor funções de baixo nível ou alto desempenho em Rust para o JavaScript sem IPC entre processos:

- **Síncrono (`register_command` -> `Ract.invokeSync`)**: execução direta na hora (ideal para cálculos rápidos, estado nativo, hash).
- **Assíncrono (`register_async_command` -> `await Ract.invoke`)**: roda em thread separada e resolve uma `Promise` no JS sem travar a UI (ideal para I/O, SQLite, rede, processamento pesado).
- **Binário sem JSON (`NativeValue::Bytes`)**: `Uint8Array` / `ArrayBuffer` vão e voltam direto como `Vec<u8>`.

### Exemplo em Rust (`ract_dom`)

```rust
use aura_core::{Backdrop, WindowConfig};
use ract_dom::{run_react_app_with_setup, NativeValue};

fn main() {
    let config = WindowConfig { title: "Meu App".into(), width: 1280, height: 800, ..Default::default() };
    let css = std::fs::read_to_string("bundle.css").unwrap();
    let js = std::fs::read_to_string("bundle.js").unwrap();

    run_react_app_with_setup(config, css, js, |engine| {
        // Chamada síncrona direta
        engine.register_command("dobrar", |arg| match arg {
            NativeValue::Number(n) => Ok((n * 2.0).into()),
            _ => Err("Esperado número".into()),
        });

        // Chamada assíncrona em thread separada (retorna Promise no JS)
        engine.register_async_command("processar_bytes", |arg| match arg {
            NativeValue::Bytes(mut buf) => {
                for b in &mut buf { *b ^= 0xFF; }
                Ok(NativeValue::Bytes(buf))
            }
            _ => Err("Esperado Uint8Array".into()),
        });
        Ok(())
    }).unwrap();
}
```

### Exemplo em JavaScript / React

```js
// Síncrono (microssegundos)
const n = Ract.invokeSync("dobrar", 21); // 42

// Assíncrono (retorna Promise, não trava a interface)
const out = await Ract.invoke("processar_bytes", new Uint8Array([1, 2, 3]));
```

> Objetos e arrays JS chegam ao Rust como `NativeValue::Json(String)`, e `Ok(NativeValue::Json(...))` volta automaticamente parseado como objeto JS.

---

## 3.2. Camada Node.js Core em Rust (`Ract.require` / `RACT_NODE_COMPAT=1`)

Para facilitar a migração de apps Electron sem embutir o Node.js, o Ract inclui módulos core escritos em Rust: `fs` (e `fs/promises`, com descritores de arquivo, `rename`, `realpath` e erros com `code` no padrão do Node), `path`, `os`, `crypto` (`sha256`, `randomBytes`, `randomUUID`), `util`, `assert`, `perf_hooks`, `Buffer`, `EventEmitter` e `process`.

- **Sempre disponível sem poluir globais Web:** `const fs = Ract.require("node:fs");`
- **Globais compatíveis (`require`, `Buffer`, `process`):** ative via `engine.enable_node_compat()` no Rust ou `RACT_NODE_COMPAT=1`.

## 3.3. Compatibilidade com o preload do Electron (`RACT_ELECTRON_COMPAT=1`)

Roda o preload original de um app Electron sem alterações. Ative com `RACT_ELECTRON_COMPAT=1` ou `engine.enable_electron_compat()`; `Ract.require("electron")` passa a fornecer `ipcRenderer`, `contextBridge`, `shell.openExternal`, `webUtils` e `webFrame`.

- `ipcRenderer.invoke("canal", ...)` / `sendSync` chamam o comando nativo de mesmo nome (`engine.register_async_command` / `register_command`).
- `Ract.electron.handle("canal", fn)` responde um canal em JS (equivalente ao `ipcMain.handle`).
- `__ract_electron_emit("canal", ...args)` envia eventos do "main" para os `ipcRenderer.on(...)`.
- Canal sem handler resolve com `Ract.electron.config.fallback` enquanto `config.lenient` estiver ligado (padrão); desligado, rejeita como no Electron.

Empacote o preload para o Ract (o `require` do bundle vai para `Ract.require`):

```powershell
npx esbuild src/preload.ts --bundle --format=iife --platform=node --external:electron --outfile=preload.raw.js
```

Depois envolva a saída em `(function (require, process) { ... })(function (m) { return Ract.require(m); }, Ract.require("process"));` e aponte `RACT_PRELOAD` para o arquivo.

---

## 3.4. DevTools Embutido (`RACT_DEVTOOLS=1`)

O Ract inclui um servidor HTTP local leve (zero dependências externas) para inspecionar o app em tempo real:

- Ative com `RACT_DEVTOOLS=1` (porta padrão `9229`, ou `RACT_DEVTOOLS=9333`) ou `engine.start_devtools(9229)`.
- Acesse `http://127.0.0.1:9229` para ver **heap do QuickJS** (`malloc`, objetos, funções, strings), **logs de console**, **snapshot da árvore DOM** e **REPL JS ao vivo** (`POST /api/eval`).
- No JS, também há `Ract.devtools.memory()`, `Ract.devtools.logs()` e `Ract.devtools.tree()`.

---

## 3.5. CSS Avançado, Canvas 2D e Multiplataforma

- **CSS:** Flexbox, CSS Grid, Tailwind v3 (seletores escapados como `.bg-\[\#1c2128\]`, `.py-2\.5`, `rgb(r g b / var(--..., 1))`), seletores completos (combinadores, `:is`/`:where`/`:not`/`:has`, `:nth-child(An+B)`, atributos, especificidade, `@layer`), propriedades lógicas, media queries no viewport real, `transform` (`translate`, `scale`, `rotate`), `transition` e `@keyframes`.
- **Canvas 2D:** `document.createElement("canvas").getContext("2d")` rasterizado via `tiny-skia` (`fillRect`, `strokeRect`, `clearRect`, paths/arcs, `save`/`restore`/transforms, `getImageData`, `toDataURL("image/png")`).
- **Multiplataforma:** no Windows usa `aura-pal-win32` (zero `winit`, WinAPI GDI ou `wgpu` DX12); no Linux e macOS usa `aura-pal-desktop` (`winit`) + `wgpu` (Vulkan/Metal).

---

## 4. Opções e Variáveis de Ambiente

| Variável | Padrão | Descrição |
| :--- | :--- | :--- |
| `RACT_PUBLIC_DIR` | Pasta do `bundle.js` | Raiz usada para resolver assets locais, `@font-face` e scripts de `Worker` |
| `RACT_PRELOAD` | *(nenhum)* | Caminho de um JS executado antes do bundle (ex.: polyfill de `ipcRenderer`) |
| `RACT_BYTECODE_CACHE` | Ativo (`!= "0"`) | Cache automático `.qbc` (bytecode QuickJS) para scripts `>= 64 KB` |
| `RACT_CSS_CACHE` | Ativo (`!= "0"`) | Cache automático `.rcss` (`postcard` binário) para CSS `>= 16 KB` |
| `RACT_CACHE_MAX_MB` | `512` | Limite de cada diretório de cache; remove as entradas usadas há mais tempo |
| `RACT_CACHE_DIR` | `%LOCALAPPDATA%\ract\{bytecode,css}-cache` | Diretório personalizado para armazenar os caches `.qbc` e `.rcss` |
| `RACT_PROFILE_DIR` | Temporário / memória | Pasta persistente para `localStorage` e `IndexedDB` |
| `RACT_NODE_COMPAT` | Desativado (`0`) | Quando `1`, expõe `require`, `Buffer` e `process` globalmente (módulos Rust) |
| `RACT_ELECTRON_COMPAT` | Desativado (`0`) | Quando `1`, carrega o shim de `electron` (`ipcRenderer`, `contextBridge`, ...) para rodar o preload do app |
| `RACT_DEVTOOLS` | Desativado (`0`) | Quando `1` (ou número da porta), abre o DevTools HTTP em `127.0.0.1:<porta>` |
| `RACT_DEBUG` | Desativado | Quando definido, imprime logs de cache (`HIT`/`MISS`), fontes, HTTP e `Worker` |
| `RACT_PERF` | Desativado | Quando definido, imprime em stderr uma linha `[perf] frame` por quadro (motivo, tempo de JS, layout, pintura, raster, blit, medidas de texto) e as marcas `[perf] milestone` de inicialização |

---

## 5. Configurações (`WindowConfig`)

- `title: String` — título da janela nativa.
- `width: u32`, `height: u32` — dimensões iniciais em pixels lógicos.
- `dark_titlebar: bool` — aplica barra de título escura no DWM do Windows.
- `backdrop: Backdrop` — `Backdrop::None`, `Backdrop::Mica`, `Backdrop::Acrylic`, `Backdrop::Tabbed`.
- `custom_fonts: Vec<Vec<u8>>` — preenchido automaticamente a partir de `@font-face` (suporta `.woff2`, `.woff`, `.ttf`, `.otf`).
- `sans_serif_family: Option<String>` — família fallback inferida do CSS ou definida manualmente.

---

## 6. Dicas de Performance e Consumo de RAM

1. **Prefira `backend-win32-gdi` para apps focados em leveza:** economiza ~90–130 MB de runtime/driver DX12 em comparação ao `wgpu`.
2. **Mantenha os caches `.qbc` e `.rcss` ativos:** no Bruno (`15,47 MB` JS), o cache reduziu o boot de `3.066 ms` para **`822 ms`** e cortou ~50 MB de pico/fragmentação de parse.
3. **Use code-splitting no bundler (Webpack/Vite):** evitar avaliar editores pesados ou importers não usados no boot reduz diretamente a quantidade de funções vivas no heap do QuickJS.
4. **Deduplicação de fontes:** mantenha `.woff2` primeiro nos `@font-face`; o Ract ignora fallbacks `.woff`/`.ttf` duplicados da mesma família/arquivo.

---

## 7. Benchmarks Reais Medidos (Windows x64 Release)

| App | Original (Electron / Browser típ.) | Ract WinAPI GDI (`WS` / `Priv`) | Ract GPU `wgpu` DX12 (`WS` / `Priv`) | Economia (GDI) |
| :--- | :--- | :--- | :--- | :--- |
| **Heroic Games Launcher** | ~300–450 MB | **92,5 MB** / 79,2 MB | 163,0 MB / 203,8 MB | **~69–79% menor** |
| **Element Web** | ~400–800 MB | **117,8 MB** / 101,1 MB | 190,1 MB / 232,5 MB | **~71–85% menor** |
| **Bruno** | ~300–450 MB | **199,0 MB** / 183,9 MB | 245,4 MB / 287,9 MB | **~34–56% menor** |
| **Actual Budget** | ~300–500 MB | **206,8 MB** / 186,3 MB | 289,2 MB / 327,1 MB | **~31–59% menor** |

Todos os números GDI foram medidos de novo em 07/12/2026 (caches quentes, segunda execução). Heroic e Bruno rodam o preload Electron original de cada app via `RACT_ELECTRON_COMPAT=1` e renderizam a UI real. O Element Web agora inicia pelo entry real (`bundle.js`; as medições anteriores carregavam um chunk do webpack) e para na tela "navegador não suportado", porque o Ract ainda não tem layout síncrono (teste de `display: table`) nem Web Audio. O Actual para na tela de carregamento, porque mensagens de worker ainda não compartilham `SharedArrayBuffer`. A coluna `wgpu` é da medição anterior.

---

## 8. Licença

O runtime base do Ract é distribuído sob a **[Licença MIT](../LICENSE)**. Módulos comerciais futuros (como DRM, LiveUpdate e suporte empresarial) podem ser mantidos como pacotes/serviços proprietários separados.
