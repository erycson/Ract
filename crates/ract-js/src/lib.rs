//! Phase 2: Pure-Rust JS runtime (`rquickjs`) calling native Ract widgets without WebView.

mod audio;
pub mod bridge;
mod bridge_arena;
mod bridge_controls;
mod bridge_elements;
mod bridge_media;
pub mod canvas2d;
pub mod devtools;
mod limits;
pub mod native_bridge;
pub mod node_compat;
mod qjs;
mod segmenter;
mod service_worker;
mod subtle;
mod wake;
pub mod web_apis;
mod wasm;
mod worker;

use std::cell::RefCell;
use std::rc::Rc;

use aura_core::{runner::run_app_with_viewport, WindowConfig};
pub use bridge::JsEngine;
pub use bridge_media::decode_base64;
pub use devtools::{DevToolsMemory, DevToolsSnapshot};
pub use limits::{on_turn, stop_with, Fault, JsLimits};
pub use native_bridge::NativeValue;
pub use ract_css::fnv1a64;
pub use wake::on_work;

pub fn run_js_app(config: WindowConfig, css_source: &str, js_source: &str) -> Result<(), String> {
    run_tsx_app(config, css_source, js_source, "app.js")
}

pub fn run_tsx_app(
    config: WindowConfig,
    css_source: &str,
    source: &str,
    filename: &str,
) -> Result<(), String> {
    // The sheet's media queries are evaluated at the window's size from the start.
    let (mut engine, _) =
        JsEngine::new_with_css_cache(css_source, None, (f64::from(config.width), f64::from(config.height)))?;
    engine.set_layout_viewport(f64::from(config.width), f64::from(config.height));
    engine.eval_source(source, filename)?;
    let engine_rc = Rc::new(RefCell::new(engine));
    let tick_eng = Rc::clone(&engine_rc);
    let stale_eng = Rc::clone(&engine_rc);
    let measure_eng = Rc::clone(&engine_rc);

    run_app_with_viewport(
        config,
        move || tick_eng.borrow_mut().tick(),
        move || stale_eng.borrow_mut().is_dirty(),
        move |_cx, width, height, _scale| {
            let eng = Rc::clone(&engine_rc);
            let mut borrowed = eng.borrow_mut();
            borrowed.set_layout_viewport(width, height);
            borrowed
                .render_element(&engine_rc)
                .unwrap_or_else(|err| {
                    eprintln!("Ract JS render error: {err}");
                    aura_core::Element::Fragment(Vec::new())
                })
        },
        move |measure, scroll, _fonts| {
            let mut eng = measure_eng.borrow_mut();
            eng.set_text_measurer(measure);
            eng.set_scroll_offsets(scroll);
        },
    )
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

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

    /// The style of the first box in `el` that holds text or children, whatever its element kind.
    fn box_style(el: &Element) -> Option<&aura_core::Style> {
        match el {
            Element::Span { style, .. } | Element::Paragraph { style, .. } | Element::Div { style, .. } => Some(style),
            Element::Button { style, .. } => Some(style),
            Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) | Element::Background(inner, _) => box_style(inner),
            _ => None,
        }
    }

    /// The text of a subtree, in order, with the markers that are part of it.
    fn text_of(el: &Element) -> String {
        match el {
            Element::Span { text, .. } => text.clone(),
            Element::Paragraph { runs, .. } => runs.iter().map(|run| run.text.as_str()).collect(),
            Element::Div { children, .. } | Element::Button { children, .. } | Element::Fragment(children) => {
                children.iter().map(text_of).collect()
            }
            Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) | Element::Background(inner, _) => text_of(inner),
            _ => String::new(),
        }
    }

    #[test]
    fn list_items_draw_their_markers_and_lists_their_indent() {
        let js = r#"
            function App() {
                return Ract.createElement(Ract.View, null,
                    Ract.createElement("ul", null,
                        Ract.createElement("li", null, "one"),
                        Ract.createElement("li", null, "two"),
                        Ract.createElement("li", null, "outer",
                            Ract.createElement("ul", null, Ract.createElement("li", null, "inner")))),
                    Ract.createElement("ol", { start: 3 },
                        Ract.createElement("li", null, "three"),
                        Ract.createElement("li", { value: 9 }, "nine")),
                    Ract.createElement("ul", { style: { listStyle: "none" } },
                        Ract.createElement("li", null, "plain")),
                    Ract.createElement("ul", null,
                        Ract.createElement("li", { style: { display: "flex" } }, "boxed")));
            }
            __ract_set_root(App);
        "#;
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine.borrow_mut().eval_script(js).unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let Element::Div { children, .. } = el else {
            panic!("expected the view as a Div");
        };
        let items = |list: &Element| -> Vec<String> {
            let Element::Div { children, .. } = list else {
                panic!("expected a list box");
            };
            children.iter().map(text_of).collect()
        };
        let bulleted = items(&children[0]);
        // A marker's gap is padding, so its text has no space after it.
        assert_eq!(bulleted[..2], ["•one", "•two"]);
        assert_eq!(bulleted[2], "•outer◦inner", "a nested list draws circles");
        assert_eq!(items(&children[1]), ["3.three", "9.nine"], "start and value set the numbers");
        assert_eq!(items(&children[2]), ["plain"], "list-style none draws no marker");
        assert_eq!(items(&children[3]), ["boxed"], "an item with its own display draws no marker");
        let list = box_style(&children[0]).expect("ul box");
        assert_eq!(list.padding.left, aura_core::Val::Px(40.0), "a list is indented 40px");
    }

    #[test]
    fn an_outside_marker_hangs_beside_every_line_of_its_item() {
        let js = r#"
            function App() {
                return Ract.createElement(Ract.View, null,
                    Ract.createElement("ul", null,
                        Ract.createElement("li", null, "alpha beta gamma delta epsilon zeta eta theta")),
                    Ract.createElement("ul", { style: { listStyle: "square inside" } },
                        Ract.createElement("li", null, "inline marker")));
            }
            __ract_set_root(App);
        "#;
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine.borrow_mut().eval_script(js).unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let mut measure = crate::bridge::fallback_measure;
        let boxes = aura_core::runner::layout_text_boxes(&el, 200.0, 400.0, &mut measure);
        // The item's text is one box of wrapped lines, and the renderer draws each of its lines from the box's left edge.
        let text = boxes.iter().find(|(t, _)| t.starts_with("alpha")).expect("the item's text").1;
        let bullet = boxes.iter().find(|(t, _)| t.starts_with('•')).expect("a bullet").1;
        assert!(text.height > bullet.height * 1.5, "the item wraps onto several lines");
        assert!(bullet.x + bullet.width <= text.x + 0.01, "an outside bullet sits left of every line's start");
        assert!(text.x - (bullet.x + bullet.width) >= 3.0, "a space's width separates the bullet from the text");
        let square = boxes.iter().find(|(t, _)| t.starts_with('▪')).expect("a square").1;
        assert!((square.x - text.x).abs() < 0.01, "an inside marker starts where the text does");
    }

    #[test]
    fn heading_and_paragraph_take_their_sizes_and_spacing_from_the_ua_sheet() {
        let js = r#"
            function App() {
                return Ract.createElement(
                    Ract.View, null,
                    Ract.createElement("h1", null, "Title"),
                    Ract.createElement("p", null, "Body")
                );
            }
            __ract_set_root(App);
        "#;
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine.borrow_mut().eval_script(js).unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let Element::Div { children, .. } = el else {
            panic!("expected the view as a Div");
        };
        let heading = box_style(&children[0]).expect("h1 box");
        assert_eq!((heading.font_size, heading.font_weight), (32.0, 700), "h1 is 2em, bold");
        let para = box_style(&children[1]).expect("p box");
        assert_eq!(para.font_size, 16.0, "p inherits the 16px root size");
        assert_eq!(para.margin.top, aura_core::Val::Px(16.0), "p has a 1em top margin");
        assert_eq!(para.margin.bottom, aura_core::Val::Px(16.0), "p has a 1em bottom margin");
    }

    #[test]
    fn links_are_underlined_in_a_paragraph_and_as_a_block_unless_the_author_sets_none() {
        let js = r#"
            function App() {
                return Ract.createElement(
                    Ract.View, null,
                    Ract.createElement("p", null,
                        "Read ",
                        Ract.createElement("a", { href: "https://example.com/" }, "the docs"),
                        " or ",
                        Ract.createElement("a", { href: "https://example.com/", style: { textDecoration: "none" } }, "skip")
                    ),
                    Ract.createElement("a", { href: "https://example.com/", style: { display: "block" } }, "block link")
                );
            }
            __ract_set_root(App);
        "#;
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine.borrow_mut().eval_script(js).unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let Element::Div { children, .. } = el else {
            panic!("expected the view as a Div");
        };
        let Element::Paragraph { runs, .. } = &children[0] else {
            panic!("expected the paragraph");
        };
        // Runs with the same style merge, so the un-underlined link shares the run of the text after "or".
        let underlined = |text: &str| {
            runs.iter().find(|r| r.text.contains(text)).unwrap_or_else(|| panic!("no run holds {text:?}")).style.text_underline
        };
        assert!(underlined("the docs"), "a link's text in a paragraph is underlined");
        assert!(!underlined("Read "), "text around a link is not underlined");
        assert!(!underlined("skip"), "an author text-decoration none reaches the link's run");
        let Element::Button { children: kids, .. } = &children[1] else {
            panic!("expected the block link as a button");
        };
        let text = kids.iter().find_map(|k| match k {
            Element::Span { style, text } => Some((style.text_underline, text.as_str())),
            _ => None,
        });
        assert_eq!(text, Some((true, "block link")), "a block link's text is underlined");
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
    fn timers_fire_only_in_the_engine_that_set_them() {
        // Both engines register the same callback ids. Each must run only its own timeout, so its
        // `hit` stays at 1 whichever engine is ticked.
        let setup = r#"
            globalThis.hit = 0;
            globalThis.ticks = 0;
            setTimeout(() => { globalThis.hit = (globalThis.hit || 0) + 1; }, 0);
            setInterval(() => { globalThis.ticks = (globalThis.ticks || 0) + 1; }, 0);
        "#;
        let mut first = JsEngine::new("").unwrap();
        let mut second = JsEngine::new("").unwrap();
        first.eval_script(setup).unwrap();
        second.eval_script(setup).unwrap();
        let counts = |engine: &mut JsEngine| {
            engine.ctx.with(|qctx| {
                let globals = qctx.globals();
                (globals.get::<_, i32>("hit").unwrap(), globals.get::<_, i32>("ticks").unwrap())
            })
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            first.tick();
            second.tick();
            let (first_hit, first_ticks) = counts(&mut first);
            let (second_hit, second_ticks) = counts(&mut second);
            assert_eq!((first_hit, second_hit), (1, 1), "a timeout ran in the other engine");
            if first_ticks >= 1 && second_ticks >= 1 {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "intervals never fired");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn timers_of_a_dropped_engine_never_run_in_the_next_one() {
        // Both engines run the same setup, so their callback ids overlap. A stale interval of the
        // dropped engine would run the next engine's `__leaked` assignment.
        {
            let mut dropped = JsEngine::new("").unwrap();
            dropped
                .eval_script(r#"
                    for (let i = 0; i < 50; i++) {
                        setInterval(() => { globalThis.__from_a = true; }, 16);
                    }
                "#)
                .unwrap();
        }
        let mut next = JsEngine::new("").unwrap();
        next.eval_script(r#"
            for (let i = 0; i < 50; i++) {
                setTimeout(() => { globalThis.__leaked = true; }, 1e9);
            }
            setTimeout(() => { globalThis.__own = true; }, 0);
        "#)
        .unwrap();
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            next.tick();
        }
        next.eval_script(r#"
            if (globalThis.__own !== true) throw new Error("own timer did not run");
            if (typeof globalThis.__from_a !== "undefined") throw new Error("dropped engine's callback ran");
            if (typeof globalThis.__leaked !== "undefined") throw new Error("dropped engine's timer reached a callback");
        "#)
        .unwrap();
    }

    /// Runs `script` in a fresh engine on its own thread, bound to `profile` (in memory when None). A new
    /// thread starts with empty storage, so anything the script reads back came from the profile file.
    fn run_storage_script(profile: Option<std::path::PathBuf>, script: &'static str) -> Result<(), String> {
        std::thread::spawn(move || {
            let rt = rquickjs::Runtime::new().map_err(|e| e.to_string())?;
            let ctx = rquickjs::Context::full(&rt).map_err(|e| e.to_string())?;
            ctx.with(|qctx| {
                crate::web_apis::install(&qctx)?;
                crate::web_apis::bind_local_storage(profile.as_deref());
                qctx.eval::<(), _>(script).map_err(|e| crate::qjs::format_error(&qctx, e))
            })
        })
        .join()
        .unwrap()
    }

    #[test]
    fn local_storage_persists_in_the_profile_directory() {
        let dir = std::env::temp_dir().join(format!(
            "ract-localstorage-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        // Engine A writes two keys, removes one, and its thread ends.
        run_storage_script(Some(dir.clone()), r#"
            localStorage.setItem("theme", "dark");
            localStorage.setItem("gone", "x");
            localStorage.removeItem("gone");
        "#)
        .unwrap();
        assert!(dir.join("localStorage.bin").is_file(), "nothing was written to the profile");
        // Engine B reads them back, clears the store and writes one key.
        run_storage_script(Some(dir.clone()), r#"
            if (localStorage.getItem("theme") !== "dark") throw new Error("theme was not loaded");
            if (localStorage.getItem("gone") !== null) throw new Error("removed key came back");
            localStorage.clear();
            localStorage.setItem("after", "1");
        "#)
        .unwrap();
        // Engine C sees the clear and the later write, and a value over the quota throws.
        run_storage_script(Some(dir.clone()), r#"
            if (localStorage.getItem("theme") !== null) throw new Error("clear did not persist");
            if (localStorage.getItem("after") !== "1") throw new Error("later write did not persist");
            let caught = null;
            try { localStorage.setItem("big", "x".repeat(10 * 1024 * 1024)); } catch (e) { caught = e; }
            if (!caught || caught.name !== "QuotaExceededError") throw new Error("quota not enforced");
        "#)
        .unwrap();
        // Engine D: the rejected value was never persisted.
        run_storage_script(Some(dir.clone()), r#"
            if (localStorage.getItem("big") !== null) throw new Error("rejected value was persisted");
            if (localStorage.getItem("after") !== "1") throw new Error("later write lost");
        "#)
        .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_storage_rejects_values_over_the_quota() {
        // The limit counts UTF-8 bytes of keys plus values: 10 MiB.
        run_storage_script(None, r#"
            localStorage.setItem("small", "x".repeat(1024));
            // "small" (5 + 1024) and "edge" (4 + 10484727) total exactly the limit, which is allowed.
            localStorage.setItem("edge", "y".repeat(10 * 1024 * 1024 - 1029 - 4));
            let caught = null;
            try { localStorage.setItem("more", "z"); } catch (e) { caught = e; }
            if (!caught || caught.name !== "QuotaExceededError") throw new Error("quota not enforced at the limit");
            if (localStorage.getItem("more") !== null) throw new Error("rejected value was stored");
            // Replacing "edge" frees its bytes, so "more" now fits.
            localStorage.setItem("edge", "w");
            localStorage.setItem("more", "z");
        "#)
        .unwrap();
    }

    #[test]
    fn local_storage_failed_write_throws_and_leaves_memory_as_on_disk() {
        let dir = std::env::temp_dir().join(format!(
            "ract-localstorage-fail-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let thread_dir = dir.clone();
        std::thread::spawn(move || {
            let rt = rquickjs::Runtime::new().unwrap();
            let ctx = rquickjs::Context::full(&rt).unwrap();
            ctx.with(|qctx| {
                crate::web_apis::install(&qctx).unwrap();
                crate::web_apis::bind_local_storage(Some(&thread_dir));
                qctx.eval::<(), _>(r#"localStorage.setItem("kept", "1");"#)
                    .map_err(|e| crate::qjs::format_error(&qctx, e))
                    .unwrap();
                // Put a directory where the store file goes, so the next write cannot be renamed into place.
                std::fs::remove_file(thread_dir.join("localStorage.bin")).unwrap();
                std::fs::create_dir(thread_dir.join("localStorage.bin")).unwrap();
                qctx.eval::<(), _>(r#"
                    let caught = null;
                    try { localStorage.setItem("lost", "2"); } catch (e) { caught = e; }
                    if (!caught) throw new Error("failed write did not throw");
                    if (localStorage.getItem("lost") !== null) throw new Error("failed write stayed in memory");
                    if (localStorage.getItem("kept") !== "1") throw new Error("earlier value lost");
                "#)
                .map_err(|e| crate::qjs::format_error(&qctx, e))
                .unwrap();
            });
        })
        .join()
        .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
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

    /// Ticks the engine until the worker script sets `globalThis.__done`, panicking on a worker error.
    fn pump_worker_until_done(engine: &mut JsEngine) {
        for _ in 0..1000 {
            engine.tick();
            let (done, error) = engine.ctx.with(|qctx| {
                let globals = qctx.globals();
                (
                    globals.get::<_, bool>("__done").unwrap_or(false),
                    globals.get::<_, Option<String>>("__error").unwrap_or(None),
                )
            });
            if let Some(error) = error {
                panic!("Worker failed: {error}");
            }
            if done {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("Worker test timed out");
    }

    #[test]
    fn worker_structured_clone_round_trips_rich_values() {
        let mut engine = JsEngine::new("").unwrap();
        engine.eval_script(r#"
            globalThis.__done = false;
            const worker = new Worker("/tests/fixtures/clone-worker.js");
            worker.onerror = event => { globalThis.__error = event.message; };
            worker.onmessage = event => { globalThis.__reply = event.data; globalThis.__done = true; worker.terminate(); };
            const cyc = { label: "loop" };
            cyc.self = cyc;
            const base = Uint8Array.of(1, 2, 3, 255);
            worker.postMessage({
                d: new Date(5), r: /x/gi, m: new Map([[1, { a: 2 }]]), s: new Set([3]),
                u8: base, sub: new Uint8Array(base.buffer, 1, 2), view: new DataView(base.buffer, 2, 2),
                p: [undefined, NaN, -0, 10n], cyc, e: new RangeError("bad"),
                boxed: [new Number(7), new String("s"), new Boolean(false)], holes: [1, , 3],
                ab: Uint8Array.of(5).buffer,
            });
        "#).unwrap();
        pump_worker_until_done(&mut engine);
        engine.eval_script(r#"
            const got = globalThis.__reply;
            const fail = what => { throw new Error("Structured clone lost: " + what); };
            if (!(got.d instanceof Date) || got.d.getTime() !== 5) fail("Date");
            if (!(got.r instanceof RegExp) || got.r.source !== "x" || got.r.flags !== "gi") fail("RegExp");
            if (!(got.m instanceof Map) || got.m.get(1).a !== 2) fail("Map");
            if (!(got.s instanceof Set) || !got.s.has(3)) fail("Set");
            if (!(got.u8 instanceof Uint8Array) || got.u8.join(",") !== "1,2,3,255") fail("Uint8Array");
            if (got.sub.byteOffset !== 1 || got.sub.length !== 2 || got.sub.buffer !== got.u8.buffer) fail("typed array view");
            if (!(got.view instanceof DataView) || got.view.byteOffset !== 2 || got.view.byteLength !== 2 || got.view.buffer !== got.u8.buffer) fail("DataView view");
            if (got.p.length !== 4 || got.p[0] !== undefined || !Number.isNaN(got.p[1]) || !Object.is(got.p[2], -0) || got.p[3] !== 10n) fail("primitives");
            if (got.cyc.self !== got.cyc || got.cyc.label !== "loop") fail("cycle");
            if (!(got.e instanceof RangeError) || got.e.message !== "bad") fail("Error");
            if (!(got.boxed[0] instanceof Number) || got.boxed[0].valueOf() !== 7 || !(got.boxed[1] instanceof String) || got.boxed[1].valueOf() !== "s" || got.boxed[2].valueOf() !== false) fail("wrappers");
            if (got.holes.length !== 3 || 1 in got.holes || got.holes[2] !== 3) fail("array holes");
            if (!(got.ab instanceof ArrayBuffer) || new Uint8Array(got.ab)[0] !== 5) fail("ArrayBuffer copy");
        "#).unwrap();
    }

    #[test]
    fn worker_transfer_list_detaches_sender_buffer() {
        let mut engine = JsEngine::new("").unwrap();
        engine.eval_script(r#"
            globalThis.__done = false;
            const worker = new Worker("/tests/fixtures/clone-worker.js");
            worker.onerror = event => { globalThis.__error = event.message; };
            worker.onmessage = event => { globalThis.__reply = event.data; globalThis.__done = true; worker.terminate(); };
            const buf = Uint8Array.of(7, 8, 9).buffer;
            worker.postMessage({ buf }, [buf]);
            globalThis.__detached = buf.byteLength;
            const kept = new ArrayBuffer(4);
            try { worker.postMessage({ kept }, [kept, kept]); globalThis.__dup = "sent"; }
            catch (error) { globalThis.__dup = error.name; }
            try { worker.postMessage({}, [new Uint8Array(1)]); globalThis.__view = "sent"; }
            catch (error) { globalThis.__view = error.name; }
            globalThis.__keptLength = kept.byteLength;
        "#).unwrap();
        pump_worker_until_done(&mut engine);
        engine.eval_script(r#"
            if (globalThis.__detached !== 0) throw new Error("Transferred buffer was not detached");
            if (globalThis.__dup !== "DataCloneError" || globalThis.__keptLength !== 4) throw new Error("Duplicate transfer was not rejected");
            if (globalThis.__view !== "DataCloneError") throw new Error("Non-transferable entry was not rejected");
            if (new Uint8Array(globalThis.__reply.buf).join(",") !== "7,8,9") throw new Error("Worker did not receive the transferred bytes");
        "#).unwrap();
    }

    #[test]
    fn worker_transfer_round_trip_detaches_buffers_received_from_the_host() {
        let mut engine = JsEngine::new("").unwrap();
        engine.eval_script(r#"
            globalThis.__done = false;
            const worker = new Worker("/tests/fixtures/clone-worker.js");
            worker.onerror = event => { globalThis.__error = event.message; };
            const replies = [];
            worker.onmessage = event => {
                replies.push(event.data);
                if (replies.length === 2) {
                    globalThis.__replies = replies;
                    globalThis.__done = true;
                    worker.terminate();
                }
            };
            const first = Uint8Array.of(4, 5, 6).buffer;
            worker.postMessage({ op: "bounce", buf: first }, { transfer: [first] });
            globalThis.__mainLength = first.byteLength;
        "#).unwrap();
        pump_worker_until_done(&mut engine);
        engine.eval_script(r#"
            const [bounced, after] = globalThis.__replies;
            if (globalThis.__mainLength !== 0) throw new Error("Options-form transfer did not detach the host buffer");
            if (bounced.op !== "bounced" || new Uint8Array(bounced.buf).join(",") !== "4,5,6") throw new Error("Worker lost the bytes of a transferred buffer");
            if (after.op !== "after" || after.len !== 0) throw new Error("Worker-side transfer did not detach the received buffer");
        "#).unwrap();
    }

    #[test]
    fn worker_shared_array_buffer_shares_memory_and_wakes_atomics_wait() {
        let mut engine = JsEngine::new("").unwrap();
        engine.eval_script(r#"
            globalThis.__done = false;
            const sab = new SharedArrayBuffer(8);
            const cells = new Int32Array(sab);
            const worker = new Worker("/tests/fixtures/clone-worker.js");
            worker.onerror = event => { globalThis.__error = event.message; };
            worker.onmessage = event => {
                const op = event.data.op;
                if (op === "stored") {
                    globalThis.__stored = Atomics.load(cells, 0);
                    worker.postMessage({ op: "wait", sab });
                } else if (op === "waiting") {
                    // Leave the worker time to reach Atomics.wait before waking it.
                    setTimeout(() => {
                        Atomics.store(cells, 1, 1);
                        globalThis.__notified = Atomics.notify(cells, 1);
                    }, 100);
                } else if (op === "woke") {
                    globalThis.__woke = event.data.result;
                    globalThis.__done = true;
                    worker.terminate();
                }
            };
            worker.postMessage({ op: "store", sab });
            let threw = false;
            try { Atomics.wait(cells, 0, 0, 0); } catch (error) { threw = error instanceof TypeError; }
            globalThis.__mainWaitThrew = threw;
        "#).unwrap();
        pump_worker_until_done(&mut engine);
        engine.eval_script(r#"
            if (typeof SharedArrayBuffer !== "function" || globalThis.crossOriginIsolated !== true) throw new Error("SharedArrayBuffer is not enabled");
            if (globalThis.__stored !== 42) throw new Error("Worker store was not visible on the main thread");
            if (globalThis.__notified !== 1) throw new Error("Atomics.notify did not wake the blocked worker");
            if (globalThis.__woke !== "ok") throw new Error("Atomics.wait returned " + globalThis.__woke);
            if (!globalThis.__mainWaitThrew) throw new Error("Atomics.wait must throw on the main thread");
        "#).unwrap();
    }

    #[test]
    fn worker_rejects_functions_and_symbols_with_data_clone_error() {
        let mut engine = JsEngine::new("").unwrap();
        engine.eval_script(r#"
            globalThis.__done = true;
            const worker = new Worker("/tests/fixtures/clone-worker.js");
            const names = [];
            for (const bad of [() => {}, { run() {} }, Symbol("s")]) {
                try { worker.postMessage(bad); names.push("sent"); } catch (error) { names.push(error.name); }
            }
            worker.terminate();
            globalThis.__names = names.join(",");
        "#).unwrap();
        pump_worker_until_done(&mut engine);
        engine.eval_script(r#"
            if (globalThis.__names !== "DataCloneError,DataCloneError,DataCloneError") throw new Error("Unexpected clone result: " + globalThis.__names);
        "#).unwrap();
    }

    #[test]
    fn worker_scripts_run_in_sloppy_mode() {
        let mut engine = JsEngine::new("").unwrap();
        engine.eval_script(r#"
            globalThis.__done = false;
            const worker = new Worker("/tests/fixtures/clone-worker.js");
            worker.onerror = event => { globalThis.__error = event.message; };
            worker.onmessage = event => { globalThis.__sloppy = event.data.value; globalThis.__done = true; worker.terminate(); };
            worker.postMessage({ op: "sloppy" });
        "#).unwrap();
        pump_worker_until_done(&mut engine);
        engine.eval_script(r#"
            if (globalThis.__sloppy !== true) throw new Error("Worker script ran in strict mode");
        "#).unwrap();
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

    /// Writes one HTTP/1.1 reply that closes the connection, the way the fetch fixture answers.
    fn write_fetch_reply(stream: &mut std::net::TcpStream, status: &str, headers: &[(&str, String)], payload: &[u8]) {
        use std::io::Write;
        let mut head = format!("HTTP/1.1 {status}\r\n");
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str(&format!("Content-Length: {}\r\nConnection: close\r\n\r\n", payload.len()));
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(payload);
    }

    /// Tiny HTTP/1.1 server on 127.0.0.1 for the fetch test. It accepts exactly `connections` connections
    /// (one thread each), then its accept thread ends. The returned base URL has no trailing slash.
    fn start_fetch_fixture(connections: usize) -> String {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let base = origin.clone();
        std::thread::spawn(move || {
            for accepted in listener.incoming().take(connections) {
                let Ok(mut stream) = accepted else { continue };
                let origin = origin.clone();
                std::thread::spawn(move || {
                    let mut raw = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let head_end = loop {
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => raw.extend_from_slice(&chunk[..n]),
                        }
                    };
                    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
                    let mut lines = head.split("\r\n");
                    let path = lines
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();
                    let mut length = 0usize;
                    let mut content_type = String::new();
                    let mut seen_a = String::new();
                    let mut seen_authorization = String::new();
                    for line in lines {
                        if let Some((name, value)) = line.split_once(':') {
                            if name.eq_ignore_ascii_case("content-length") {
                                length = value.trim().parse().unwrap_or(0);
                            } else if name.eq_ignore_ascii_case("content-type") {
                                content_type = value.trim().to_string();
                            } else if name.eq_ignore_ascii_case("x-a") {
                                seen_a = value.trim().to_string();
                            } else if name.eq_ignore_ascii_case("authorization") {
                                seen_authorization = value.trim().to_string();
                            }
                        }
                    }
                    let mut body = raw[head_end..].to_vec();
                    while body.len() < length {
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => body.extend_from_slice(&chunk[..n]),
                        }
                    }
                    match path.as_str() {
                        "/bin" => write_fetch_reply(
                            &mut stream,
                            "200 OK",
                            &[("X-Test", "a".to_string()), ("Content-Type", "application/octet-stream".to_string())],
                            &[0, 1, 2, 255, 254],
                        ),
                        "/echo" => write_fetch_reply(
                            &mut stream,
                            "200 OK",
                            &[("X-Echo-Content-Type", content_type), ("X-Seen-A", seen_a)],
                            &body,
                        ),
                        "/redirect" => write_fetch_reply(&mut stream, "302 Found", &[("Location", format!("{origin}/bin"))], b""),
                        "/missing" => write_fetch_reply(&mut stream, "404 Not Found", &[], b"nope"),
                        "/net" => write_fetch_reply(&mut stream, "200 OK", &[], b"net"),
                        // Echoes the Authorization header it received, so a worker's rewrite is visible to the test.
                        "/auth" => write_fetch_reply(&mut stream, "200 OK", &[], seen_authorization.as_bytes()),
                        // Holds its reply past the end of the test, so only an abort can settle this request.
                        "/slow" => {
                            std::thread::sleep(std::time::Duration::from_secs(120));
                            write_fetch_reply(&mut stream, "200 OK", &[], b"slow");
                        }
                        _ => write_fetch_reply(&mut stream, "404 Not Found", &[], b""),
                    }
                });
            }
        });
        base
    }

    #[test]
    fn fetch_and_xhr_move_exact_bytes_over_http() {
        // Connections the script opens: /bin, four /echo (bytes, string, Request, Request with init override),
        // /redirect plus its /bin hop, /missing, /slow, XHR /bin, XHR /bin as a blob.
        let base = start_fetch_fixture(11);
        let closed_port = {
            let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap().port()
        };
        let script = r#"
            const problems = [];
            const check = (condition, message) => { if (!condition) problems.push(message); };
            const base = "__BASE__";
            const bytesOf = buffer => Array.from(new Uint8Array(buffer)).join(",");
            (async () => {
                // Blob and FormData bodies are checked locally, without a server.
                check(bytesOf(await new Blob([new Uint8Array([0, 255]), "é"]).arrayBuffer()) === "0,255,195,169", "Blob bytes");
                const form = new FormData();
                form.append("f", new File([new Uint8Array([1, 2])], "a.bin", { type: "application/octet-stream" }));
                const formResponse = new Response(form);
                const formType = formResponse.headers.get("content-type");
                check(formType.indexOf("multipart/form-data; boundary=") === 0, "FormData content-type was " + formType);
                const formText = await formResponse.text();
                check(formText.indexOf('name="f"; filename="a.bin"') !== -1, "FormData part headers were lost");
                const named = new FormData();
                named.append("file", new Blob([new Uint8Array([1])], { type: "image/png" }), "photo.png");
                const namedText = await new Response(named).text();
                check(namedText.indexOf('name="file"; filename="photo.png"') !== -1, "FormData filename argument was dropped");
                const once = new Response("x");
                await once.text();
                let secondRead = null;
                try { await once.text(); } catch (error) { secondRead = error; }
                check(secondRead instanceof TypeError && once.bodyUsed === true, "second body read was not rejected");
                check(new Headers([["a", "1"], ["a", "2"]]).get("a") === "1, 2", "repeated headers were not combined");
                check(Response.json({ n: 7 }).headers.get("content-type") === "application/json" &&
                    (await Response.json({ n: 7 }).json()).n === 7, "Response.json did not encode JSON");
                check(Response.error().type === "error" && Response.error().status === 0, "Response.error is wrong");

                const bin = await fetch(base + "/bin");
                check(bin.status === 200 && bin.ok === true, "bin status was " + bin.status);
                check(bin.headers.get("x-test") === "a", "bin x-test header was " + bin.headers.get("x-test"));
                const binBytes = bytesOf(await bin.arrayBuffer());
                check(binBytes === "0,1,2,255,254", "bin bytes were " + binBytes);

                const echoed = await fetch(base + "/echo", { method: "POST", body: new Uint8Array([0, 128, 255, 10]) });
                check(bytesOf(await echoed.arrayBuffer()) === "0,128,255,10", "Uint8Array body was not echoed exactly");

                const typed = await fetch(base + "/echo", { method: "POST", body: "héllo" });
                check(typed.headers.get("x-echo-content-type") === "text/plain;charset=UTF-8",
                    "string body content-type was " + typed.headers.get("x-echo-content-type"));
                check(await typed.text() === "héllo", "string body was not echoed");

                // A Request supplies its headers and body; an init member, when given, wins over it.
                const requested = await fetch(new Request(base + "/echo", { method: "POST", headers: { "x-a": "1" }, body: "hi" }));
                check(requested.headers.get("x-seen-a") === "1", "Request header x-a was not sent: " + requested.headers.get("x-seen-a"));
                check(requested.headers.get("x-echo-content-type") === "text/plain;charset=UTF-8", "Request body content-type was not kept");
                check(await requested.text() === "hi", "Request body was not echoed");
                const overridden = await fetch(new Request(base + "/echo", { method: "POST", headers: { "x-a": "1" }, body: "hi" }), { headers: { "x-a": "3" } });
                check(overridden.headers.get("x-seen-a") === "3", "init headers did not win: " + overridden.headers.get("x-seen-a"));
                check(await overridden.text() === "hi", "Request body was lost when init overrode headers");

                const moved = await fetch(base + "/redirect");
                check(moved.redirected === true && moved.url.endsWith("/bin"), "redirect: redirected=" + moved.redirected + " url=" + moved.url);

                const missing = await fetch(base + "/missing");
                check(missing.ok === false && missing.status === 404, "missing status was " + missing.status);

                const controller = new AbortController();
                const slow = fetch(base + "/slow", { signal: controller.signal });
                setTimeout(() => controller.abort(), 50);
                try {
                    await slow;
                    check(false, "aborted fetch resolved");
                } catch (error) {
                    check(error.name === "AbortError", "abort rejected with " + error.name);
                }

                try {
                    await fetch("http://127.0.0.1:__CLOSED_PORT__/");
                    check(false, "closed port resolved");
                } catch (error) {
                    check(error instanceof TypeError, "closed port rejected with " + error);
                }

                const xhr = await new Promise((resolve, reject) => {
                    const request = new XMLHttpRequest();
                    request.responseType = "arraybuffer";
                    request.onload = () => resolve(request);
                    request.onerror = () => reject(new Error("XHR network error"));
                    request.open("GET", base + "/bin");
                    request.send();
                });
                check(bytesOf(xhr.response) === "0,1,2,255,254", "XHR arraybuffer bytes were " + bytesOf(xhr.response));
                check(xhr.getResponseHeader("X-Test") === "a", "XHR header was " + xhr.getResponseHeader("X-Test"));
                check(xhr.responseURL === base + "/bin", "XHR responseURL was " + xhr.responseURL);

                const blobXhr = await new Promise((resolve, reject) => {
                    const request = new XMLHttpRequest();
                    request.responseType = "blob";
                    request.onload = () => resolve(request);
                    request.onerror = () => reject(new Error("XHR network error"));
                    request.open("GET", base + "/bin");
                    request.send();
                });
                const blobBin = bytesOf(await blobXhr.response.arrayBuffer());
                check(blobBin === "0,1,2,255,254", "XHR blob bytes were " + blobBin);
            })().catch(error => problems.push("threw: " + error)).then(() => { globalThis.__net_report = problems; });
        "#
        .replace("__BASE__", &base)
        .replace("__CLOSED_PORT__", &closed_port.to_string());

        let mut engine = JsEngine::new("").unwrap();
        engine.eval_script(&script).unwrap();
        for _ in 0..2000 {
            engine.tick();
            if engine
                .eval_script("if (globalThis.__net_report === undefined) throw Error('pending');")
                .is_ok()
            {
                return engine
                    .eval_script("if (globalThis.__net_report.length) throw Error(globalThis.__net_report.join('; '));")
                    .unwrap();
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("fetch checks timed out");
    }

    /// Real TLS round trip through the ring provider. It needs network access, so it runs only with `--ignored`.
    #[test]
    #[ignore = "needs network access to https://example.com; run with --ignored"]
    fn fetch_https_example_com_over_ring_tls() {
        let mut engine = JsEngine::new("").unwrap();
        engine.eval_script(r#"
            globalThis.__https_report = null;
            fetch("https://example.com/").then(
                response => response.text().then(text => {
                    globalThis.__https_report = { status: response.status, ok: response.ok, bytes: text.length };
                }),
                error => { globalThis.__https_report = { error: String(error) }; }
            );
        "#).unwrap();
        for _ in 0..6000 {
            engine.tick();
            if engine
                .eval_script("if (!globalThis.__https_report) throw Error('pending');")
                .is_ok()
            {
                return engine
                    .eval_script("const r = globalThis.__https_report; if (r.error !== undefined || r.status !== 200 || r.ok !== true || r.bytes === 0) throw Error(JSON.stringify(r));")
                    .unwrap();
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("HTTPS fetch timed out");
    }

    /// Ticks the engine until a service worker test stores its problem list in `globalThis.__sw_report`,
    /// then fails with the problems it recorded.
    fn pump_service_worker_report(engine: &mut JsEngine) {
        for _ in 0..3000 {
            engine.tick();
            if engine
                .eval_script("if (globalThis.__sw_report === undefined) throw Error('pending');")
                .is_ok()
            {
                return engine
                    .eval_script("if (globalThis.__sw_report.length) throw Error(globalThis.__sw_report.join('; '));")
                    .unwrap_or_else(|error| panic!("{error}"));
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("service worker checks timed out");
    }

    #[test]
    fn service_worker_registers_activates_claims_and_unregisters() {
        let mut engine = JsEngine::new("").unwrap();
        // ract-dom's shim supplies navigator in apps; the bare engine needs one to hang serviceWorker from.
        engine.eval_script(r#"
            globalThis.navigator = {};
            const problems = [];
            const check = (condition, message) => { if (!condition) problems.push(message); };
            (async () => {
                const container = navigator.serviceWorker;
                check(container !== undefined, "navigator.serviceWorker is missing");
                let controllerChanges = 0;
                container.addEventListener("controllerchange", () => { controllerChanges++; });
                const reg = await container.register("/tests/fixtures/sw-main.js", { scope: "/" });
                check(reg.scope === "http://localhost/", "scope was " + reg.scope);
                const again = await container.register("/tests/fixtures/sw-main.js", { scope: "/" });
                check(again === reg, "the same script returned another registration");
                check(await container.ready === reg, "ready did not resolve to the registration");
                check(reg.active !== null && reg.active.state === "activated", "active state was " + (reg.active && reg.active.state));
                check(container.controller === null, "a controller was set before clients.claim()");
                const claimed = new Promise(resolve => container.addEventListener("message", event => {
                    if (event.data.op === "claimed") resolve(event.source);
                }));
                reg.active.postMessage({ op: "claim" });
                const source = await claimed;
                check(container.controller === reg.active && source === reg.active, "clients.claim() did not set the controller");
                check(controllerChanges === 1, "controllerchange fired " + controllerChanges + " times");
                await reg.update();
                check(reg.installing === null && reg.active.state === "activated", "update() with the same bytes reinstalled");
                check(await reg.unregister() === true, "unregister() was not true");
                check(await container.getRegistration() === undefined, "the registration survived unregister()");
            })().catch(error => problems.push("threw: " + error)).then(() => { globalThis.__sw_report = problems; });
        "#).unwrap();
        pump_service_worker_report(&mut engine);
    }

    #[test]
    fn service_worker_controls_page_fetches_with_pass_through_and_errors() {
        // Each page fetch that reaches the network is one connection: /net, /auth, and the fetch the worker makes.
        let base = start_fetch_fixture(8);
        let mut engine = JsEngine::new("").unwrap();
        engine.eval_script(&r#"
            globalThis.navigator = {};
            const problems = [];
            const check = (condition, message) => { if (!condition) problems.push(message); };
            const base = "__BASE__";
            (async () => {
                const container = navigator.serviceWorker;
                const reg = await container.register("/tests/fixtures/sw-main.js", { scope: "/" });
                await container.ready;
                const claimed = new Promise(resolve => container.addEventListener("message", event => {
                    if (event.data.op === "claimed") resolve();
                }));
                reg.active.postMessage({ op: "claim" });
                await claimed;

                const hello = await fetch("/sw-hello");
                check(await hello.text() === "from-sw", "sw-hello body was not served by the worker");
                check(hello.headers.get("x-sw") === "1", "sw-hello header was " + hello.headers.get("x-sw"));

                // Cross-origin requests are controlled too: the page is in scope, so its subresources go to the worker.
                const net = await fetch(base + "/net");
                check(await net.text() === "net", "pass-through did not reach the test server");
                const auth = await fetch(base + "/auth");
                check(await auth.text() === "Bearer t", "the worker did not add the Authorization header");

                for (const path of ["/reject", "/throw"]) {
                    try {
                        await fetch(path);
                        problems.push(path + " resolved");
                    } catch (error) {
                        check(error instanceof TypeError, path + " rejected with " + error);
                    }
                }

                const xhrText = await new Promise((resolve, reject) => {
                    const xhr = new XMLHttpRequest();
                    xhr.onload = () => resolve(xhr.responseText);
                    xhr.onerror = () => reject(new Error("XHR failed"));
                    xhr.open("GET", "/sw-hello");
                    xhr.send();
                });
                check(xhrText === "from-sw", "XHR was not served by the worker");
            })().catch(error => problems.push("threw: " + error)).then(() => { globalThis.__sw_report = problems; });
        "#.replace("__BASE__", &base)).unwrap();
        pump_service_worker_report(&mut engine);
    }

    #[test]
    fn service_worker_pending_fetches_settle_on_abort_and_unregister() {
        let mut engine = JsEngine::new("").unwrap();
        engine.eval_script(r#"
            globalThis.navigator = {};
            const problems = [];
            const check = (condition, message) => { if (!condition) problems.push(message); };
            (async () => {
                const container = navigator.serviceWorker;
                const reg = await container.register("/tests/fixtures/sw-main.js", { scope: "/" });
                await container.ready;
                const claimed = new Promise(resolve => container.addEventListener("message", event => {
                    if (event.data.op === "claimed") resolve();
                }));
                reg.active.postMessage({ op: "claim" });
                await claimed;

                // The worker never answers /hang, so only the abort or the unregister can settle these.
                const controller = new AbortController();
                const aborted = fetch("/hang", { signal: controller.signal });
                controller.abort();
                try {
                    await aborted;
                    problems.push("aborted fetch resolved");
                } catch (error) {
                    check(error.name === "AbortError", "abort rejected with " + error.name);
                }

                const pending = fetch("/hang");
                check(await reg.unregister() === true, "unregister() was not true");
                try {
                    await pending;
                    problems.push("a fetch pending on the stopped worker resolved");
                } catch (error) {
                    check(error instanceof TypeError, "pending fetch rejected with " + error);
                }
            })().catch(error => problems.push("threw: " + error)).then(() => { globalThis.__sw_report = problems; });
        "#).unwrap();
        pump_service_worker_report(&mut engine);
    }

    #[test]
    fn service_worker_messages_flow_both_ways_with_transfer_and_clients() {
        let mut engine = JsEngine::new("").unwrap();
        engine.eval_script(r#"
            globalThis.navigator = {};
            const problems = [];
            const check = (condition, message) => { if (!condition) problems.push(message); };
            (async () => {
                const container = navigator.serviceWorker;
                const reg = await container.register("/tests/fixtures/sw-main.js", { scope: "/" });
                await container.ready;
                const next = op => new Promise(resolve => {
                    const listener = event => {
                        if (event.data.op !== op) return;
                        container.removeEventListener("message", listener);
                        resolve(event);
                    };
                    container.addEventListener("message", listener);
                });

                const pong = next("pong");
                reg.active.postMessage({ op: "ping", value: 7 });
                const pongEvent = await pong;
                check(pongEvent.data.value === 7 && pongEvent.source === reg.active, "pong lost its payload or its source");

                // The buffer is transferred: the worker gets its bytes and the sender's buffer is detached.
                const buffer = Uint8Array.of(9, 8).buffer;
                const echoed = next("pong");
                reg.active.postMessage({ op: "ping", value: 2, bytes: new Uint8Array(buffer) }, [buffer]);
                check(buffer.byteLength === 0, "the transferred buffer was not detached");
                const echoedEvent = await echoed;
                check(new Uint8Array(echoedEvent.data.bytes).join(",") === "9,8", "transferred bytes arrived as " + new Uint8Array(echoedEvent.data.bytes).join(","));

                const listed = next("listed");
                reg.active.postMessage({ op: "list" });
                const listedEvent = await listed;
                const data = listedEvent.data;
                check(data.count === 1 && data.type === "window" && data.url === "http://localhost/",
                    "clients.matchAll returned " + JSON.stringify(data));
            })().catch(error => problems.push("threw: " + error)).then(() => { globalThis.__sw_report = problems; });
        "#).unwrap();
        pump_service_worker_report(&mut engine);
    }

    #[test]
    fn cache_api_matches_deletes_and_shares_entries_with_the_worker() {
        let mut engine = JsEngine::new("").unwrap();
        engine.eval_script(r#"
            globalThis.navigator = {};
            const problems = [];
            const check = (condition, message) => { if (!condition) problems.push(message); };
            (async () => {
                const cache = await caches.open("lib-test-page");
                await cache.put("https://example.test/a?x=1#frag", new Response(Uint8Array.of(0, 255, 10)));
                const hit = await cache.match("https://example.test/a?x=1");
                check(new Uint8Array(await hit.arrayBuffer()).join(",") === "0,255,10", "match lost the body bytes");
                check(await cache.match("https://example.test/a?x=2") === undefined, "match found another query");
                check(await cache.match("https://example.test/a?x=2", { ignoreSearch: true }) !== undefined, "ignoreSearch did not match");
                const keys = await cache.keys();
                check(keys.length === 1 && keys[0].url === "https://example.test/a?x=1", "keys were " + keys.map(request => request.url).join(","));
                check(await caches.has("lib-test-page") === true, "caches.has was false");
                try {
                    await cache.put(new Request("https://example.test/p", { method: "POST", body: "x" }), new Response("y"));
                    problems.push("a POST put resolved");
                } catch (error) {
                    check(error instanceof TypeError, "a POST put rejected with " + error);
                }
                check(await cache.delete("https://example.test/a?x=1") === true, "delete removed nothing");
                check(await cache.match("https://example.test/a?x=1") === undefined, "delete left the entry behind");

                const container = navigator.serviceWorker;
                const reg = await container.register("/tests/fixtures/sw-main.js", { scope: "/" });
                await container.ready;
                const cached = new Promise(resolve => container.addEventListener("message", event => {
                    if (event.data.op === "cached") resolve();
                }));
                reg.active.postMessage({ op: "cache" });
                await cached;
                const shared = await caches.match("http://localhost/shared");
                check(shared !== undefined && await shared.text() === "shared-body", "the worker's cache entry was not visible to the page");
                check(await caches.delete("lib-test-page") === true, "caches.delete was not true");
                check(await caches.has("lib-test-page") === false, "caches.has still sees the deleted cache");
            })().catch(error => problems.push("threw: " + error)).then(() => { globalThis.__sw_report = problems; });
        "#).unwrap();
        pump_service_worker_report(&mut engine);
    }

    #[test]
    fn cache_store_round_trips_through_its_file_format_and_disk() {
        use crate::service_worker::{decode_bucket, encode_bucket, CacheBucket, CacheEntry, CacheStore};

        let entry = |url: &str, body: Vec<u8>| CacheEntry {
            url: url.to_string(),
            status: 201,
            status_text: "Created".to_string(),
            headers: vec![("content-type".to_string(), "text/plain".to_string()), ("x-empty".to_string(), String::new())],
            body,
        };
        let bucket = CacheBucket {
            name: "codec".to_string(),
            entries: vec![entry("http://localhost/a", vec![0, 255, 10]), entry("http://localhost/b", Vec::new())],
        };
        let bytes = encode_bucket(&bucket);
        assert_eq!(decode_bucket(&bytes), Some(bucket));
        assert!(decode_bucket(&bytes[..bytes.len() - 1]).is_none(), "a truncated file must not decode");
        let mut padded = bytes.clone();
        padded.push(0);
        assert!(decode_bucket(&padded).is_none(), "trailing bytes must not decode");
        assert!(decode_bucket(b"RCS0junk").is_none(), "a wrong magic must not decode");

        // Persisted writes survive a reopen, and a deletion removes the file as well.
        let dir = std::env::temp_dir().join(format!("ract_cache_store_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cache_dir = dir.join("cache-storage");
        {
            let mut store = CacheStore::open(Some(cache_dir.clone()));
            store.put("app", entry("http://localhost/a", vec![1, 2, 3])).unwrap();
            store.put("app", entry("http://localhost/a", vec![4, 5])).unwrap();
            store.put("other", entry("http://localhost/z", vec![9])).unwrap();
        }
        {
            let reopened = CacheStore::open(Some(cache_dir.clone()));
            let found = reopened.find(Some("app"), Some("http://localhost/a"), false, false);
            assert_eq!(found.len(), 1, "a PUT for the same URL must replace the entry");
            assert_eq!(found[0].body, vec![4, 5]);
            assert_eq!(reopened.keys("other", None, false), vec!["http://localhost/z".to_string()]);
        }
        {
            let mut store = CacheStore::open(Some(cache_dir.clone()));
            assert!(store.drop_bucket("other").unwrap());
            assert!(store.remove("app", "http://localhost/a", false).unwrap());
        }
        let reopened = CacheStore::open(Some(cache_dir.clone()));
        assert_eq!(reopened.names(), vec!["app".to_string()]);
        assert!(reopened.find(Some("app"), None, false, true).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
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
    fn an_app_reads_who_its_user_is_and_cannot_change_it() {
        let mut engine = JsEngine::new("").unwrap();
        engine.eval_script(r#"if (ract.user !== "") { throw Error(ract.user); }"#).unwrap();
        engine.set_user(r#"Ana "the \ first" é"#).unwrap();
        let read = r#"try { ract.user = "bia"; } catch {} if (ract.user !== 'Ana "the \\ first" é') { throw Error(ract.user); }"#;
        engine.eval_script(read).unwrap();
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
    fn structured_clone_keeps_rich_types_and_copies_buffers() {
        let mut engine = JsEngine::new("").unwrap();
        engine
            .eval_script(
                r#"
                const src = { d: new Date(5), m: new Map([[1, { a: 2 }]]), s: new Set([3]), u8: Uint8Array.of(1, 2, 255) };
                src.self = src;
                const out = structuredClone(src);
                if (!(out.d instanceof Date) || out.d.getTime() !== 5) throw Error("Date lost");
                if (!(out.m instanceof Map) || out.m.get(1).a !== 2 || !(out.s instanceof Set) || !out.s.has(3)) throw Error("Map/Set lost");
                if (out.self !== out || out.u8.join() !== "1,2,255") throw Error("cycle or bytes lost");
                out.u8[0] = 9;
                if (src.u8[0] !== 1) throw Error("buffer was shared instead of copied");
                let threw = false;
                try { structuredClone(() => 1); } catch (e) { threw = e.name === "DataCloneError"; }
                if (!threw) throw Error("function was cloned");
                "#,
            )
            .unwrap();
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

    #[test]
    fn intl_display_names_labels_languages_in_english_and_in_themselves() {
        let mut engine = JsEngine::new("").unwrap();
        engine
            .eval_script(
                r#"
                const en = new Intl.DisplayNames(["en"], { type: "language", style: "short" });
                if (en.of("de") !== "German" || en.of("pt_BR") !== "Brazilian Portuguese") throw Error("english names");
                if (new Intl.DisplayNames(["de"], { type: "language" }).of("de") !== "Deutsch") throw Error("own name");
                if (en.of("xx") !== "xx") throw Error("code fallback");
                if (new Intl.DisplayNames(["en"], { type: "region" }).of("BR") !== "BR") throw Error("region fallback");
            "#,
            )
            .unwrap();
    }

    #[test]
    fn subtle_known_answer_vectors_round_trips_and_errors() {
        let mut engine = JsEngine::new("").unwrap();
        engine.eval_script(SUBTLE_TESTS_JS).unwrap();
        engine
            .eval_script("if (globalThis.__subtle_res !== 'ok') throw Error(String(globalThis.__subtle_res));")
            .unwrap();
    }

    const SUBTLE_TESTS_JS: &str = r##"
    (async () => {
      const hex = (b) => Array.from(new Uint8Array(b), (x) => x.toString(16).padStart(2, "0")).join("");
      const unhex = (h) => {
        const a = new Uint8Array(h.length / 2);
        for (let i = 0; i < a.length; i++) a[i] = parseInt(h.substr(i * 2, 2), 16);
        return a;
      };
      const ascii = (t) => Uint8Array.from(t, (c) => c.charCodeAt(0));
      const eq = (label, got, want) => {
        if (got !== want) throw new Error(`${label}: got ${got}, want ${want}`);
      };
      const rejects = async (label, name, p) => {
        try {
          await p;
        } catch (e) {
          return eq(label, e.name, name);
        }
        throw new Error(`${label}: expected ${name}`);
      };
      const s = crypto.subtle;
      const KEY128 = "2b7e151628aed2a6abf7158809cf4f3c";

      // digest, including a view with a non-zero byteOffset (only its own bytes are hashed)
      eq("sha256", hex(await s.digest("SHA-256", ascii("abc"))), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
      eq("sha1", hex(await s.digest({ name: "sha-1" }, ascii("abc"))), "a9993e364706816aba3e25717850c26c9cd0d89d");
      const buf = ascii("xabcx").buffer;
      eq("view", hex(await s.digest("SHA-256", new Uint8Array(buf, 1, 3))), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");

      // HMAC-SHA-256, RFC 4231 test case 2, plus constant-time verify
      const hk = await s.importKey("raw", ascii("Jefe"), { name: "HMAC", hash: "SHA-256" }, false, ["sign", "verify"]);
      const mac = await s.sign("HMAC", hk, ascii("what do ya want for nothing?"));
      eq("hmac", hex(mac), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
      eq("hmac verify", await s.verify("HMAC", hk, mac, ascii("what do ya want for nothing?")), true);
      eq("hmac verify short", await s.verify("HMAC", hk, mac.slice(0, 31), ascii("what do ya want for nothing?")), false);

      // PBKDF2-HMAC-SHA-256 and HKDF-SHA-256 (RFC 5869 test case 1)
      const pb = await s.importKey("raw", ascii("password"), "PBKDF2", false, ["deriveBits"]);
      eq("pbkdf2", hex(await s.deriveBits({ name: "PBKDF2", salt: ascii("salt"), iterations: 1, hash: "SHA-256" }, pb, 256)),
        "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b");
      const hkb = await s.importKey("raw", new Uint8Array(22).fill(0x0b), "HKDF", false, ["deriveBits"]);
      eq("hkdf", hex(await s.deriveBits({ name: "HKDF", hash: "SHA-256", salt: unhex("000102030405060708090a0b0c"), info: unhex("f0f1f2f3f4f5f6f7f8f9") }, hkb, 42 * 8)),
        "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865");

      // AES-128-CTR, NIST SP 800-38A F.5.1
      const ctrKey = await s.importKey("raw", unhex(KEY128), "AES-CTR", false, ["encrypt", "decrypt"]);
      eq("ctr", hex(await s.encrypt({ name: "AES-CTR", counter: unhex("f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff"), length: 128 }, ctrKey, unhex("6bc1bee22e409f96e93d7e117393172a"))),
        "874d6191b620e3261bef6864990db6ce");
      // length=64: only the low 64 bits advance and wrap; the high bits stay fixed (Node reference)
      eq("ctr64 wrap", hex(await s.encrypt({ name: "AES-CTR", counter: unhex("0000000000000000ffffffffffffffff"), length: 64 }, ctrKey, new Uint8Array(48))),
        "ef8737b783c4fa88e687ee9467073f6e7df76b0c1ab899b33e42f047b91b546f57127d4034b1bebfaef466b9c7726fc6");

      // AES-128-CBC, NIST SP 800-38A F.2.1 first block; PKCS#7 pads the output to 32 bytes
      const cbcKey = await s.importKey("raw", unhex(KEY128), "AES-CBC", false, ["encrypt", "decrypt"]);
      const cbcIv = unhex("000102030405060708090a0b0c0d0e0f");
      const cbcCt = new Uint8Array(await s.encrypt({ name: "AES-CBC", iv: cbcIv }, cbcKey, unhex("6bc1bee22e409f96e93d7e117393172a")));
      eq("cbc len", cbcCt.length, 32);
      eq("cbc block", hex(cbcCt.slice(0, 16)), "7649abac8119b246cee98e9b12e9197d");
      eq("cbc round trip", hex(await s.decrypt({ name: "AES-CBC", iv: cbcIv }, cbcKey, cbcCt)), "6bc1bee22e409f96e93d7e117393172a");
      eq("cbc multi block", hex(await s.encrypt({ name: "AES-CBC", iv: cbcIv }, cbcKey,
        unhex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51"))),
        "7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b255e21d7100b988ffec32feeafaf23538");

      // AES-256-GCM: empty plaintext gives the tag only; tampered tag is an OperationError
      const gcmKey = await s.importKey("raw", new Uint8Array(32), "AES-GCM", false, ["encrypt", "decrypt"]);
      const gcmIv = new Uint8Array(12);
      const tagOnly = new Uint8Array(await s.encrypt({ name: "AES-GCM", iv: gcmIv }, gcmKey, new Uint8Array(0)));
      eq("gcm tag", hex(tagOnly), "530f8afbc74536b9a963b4f1c4cb738b");
      eq("gcm empty decrypt", (await s.decrypt({ name: "AES-GCM", iv: gcmIv }, gcmKey, tagOnly)).byteLength, 0);
      const tampered = tagOnly.slice();
      tampered[0] ^= 1;
      await rejects("gcm tampered tag", "OperationError", s.decrypt({ name: "AES-GCM", iv: gcmIv }, gcmKey, tampered));

      // AES-128-GCM with a 16-byte IV (non-96-bit path), AAD and a 96-bit tag (Node reference)
      const gcm16 = await s.importKey("raw", unhex(KEY128), "AES-GCM", false, ["encrypt", "decrypt"]);
      const g16 = { name: "AES-GCM", iv: unhex("cafebabefacedbaddecaf888cafebabe"), additionalData: unhex("feedfacedeadbeeffeedfacedeadbeefabaddad2"), tagLength: 96 };
      const g16pt = unhex("d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39");
      const g16ct = await s.encrypt(g16, gcm16, g16pt);
      eq("gcm16 vector", hex(g16ct), "23489246cfa6975df43e0f0504a9540a1edfc69375fd946b129a8b1965eec54bbc51e5df755e3b6e4936d427a2ac20b08f0ac6c92d47f57946b03e1f4a6fadc778ae2ec4b7e3a06b");
      eq("gcm16 round trip", hex(await s.decrypt(g16, gcm16, g16ct)), hex(g16pt));

      // generateKey + round trip, then JWK export/import
      const gen = await s.generateKey({ name: "AES-GCM", length: 256 }, true, ["encrypt", "decrypt"]);
      eq("gen type", gen.type, "secret");
      eq("gen length", gen.algorithm.length, 256);
      const iv = crypto.getRandomValues(new Uint8Array(12));
      const msg = ascii("secret storage backup");
      const boxed = await s.encrypt({ name: "AES-GCM", iv }, gen, msg);
      eq("gen round trip", hex(await s.decrypt({ name: "AES-GCM", iv }, gen, boxed)), hex(msg));
      const jwk = await s.exportKey("jwk", gen);
      eq("jwk kty", jwk.kty, "oct");
      eq("jwk alg", jwk.alg, "A256GCM");
      const back = await s.importKey("jwk", jwk, { name: "AES-GCM" }, true, ["encrypt", "decrypt"]);
      eq("jwk round trip", hex(await s.decrypt({ name: "AES-GCM", iv }, back, boxed)), hex(msg));
      const hmacGen = await s.generateKey({ name: "HMAC", hash: "SHA-256" }, true, ["sign", "verify"]);
      eq("hmac default length", hmacGen.algorithm.length, 512);
      const hmacJwk = await s.exportKey("jwk", hmacGen);
      eq("hmac jwk alg", hmacJwk.alg, "HS256");
      const hmacBack = await s.importKey("jwk", hmacJwk, { name: "HMAC", hash: "SHA-256" }, true, ["sign", "verify"]);
      const hmacSig = await s.sign("HMAC", hmacGen, msg);
      eq("hmac jwk round trip", await s.verify("HMAC", hmacBack, hmacSig, msg), true);

      // Usage, extractability and algorithm errors
      const decryptOnly = await s.importKey("raw", new Uint8Array(16), "AES-GCM", false, ["decrypt"]);
      await rejects("encrypt without usage", "InvalidAccessError", s.encrypt({ name: "AES-GCM", iv }, decryptOnly, msg));
      const nonExtractable = await s.importKey("raw", new Uint8Array(16), "AES-GCM", false, ["encrypt"]);
      await rejects("export non-extractable", "InvalidAccessError", s.exportKey("raw", nonExtractable));
      await rejects("cross-algorithm key", "InvalidAccessError", s.encrypt({ name: "AES-CBC", iv: cbcIv }, nonExtractable, msg));
      await rejects("sign with AES key", "NotSupportedError", s.sign("AES-GCM", nonExtractable, msg));
      await rejects("sha usages on AES", "SyntaxError", s.importKey("raw", new Uint8Array(16), "AES-GCM", true, ["sign"]));
      await rejects("empty usages", "SyntaxError", s.importKey("raw", new Uint8Array(16), "AES-GCM", true, []));
      await rejects("bad usage string", "TypeError", s.importKey("raw", new Uint8Array(16), "AES-GCM", true, ["bogus"]));
      await rejects("bad AES length", "DataError", s.importKey("raw", new Uint8Array(5), "AES-GCM", true, ["encrypt"]));
      await rejects("pbkdf2 extractable", "SyntaxError", s.importKey("raw", ascii("pw"), "PBKDF2", true, ["deriveBits"]));
      await rejects("rsa-oaep generate", "NotSupportedError", s.generateKey({ name: "RSA-OAEP", modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: "SHA-256" }, true, ["encrypt", "decrypt"]));
      await rejects("ecdsa", "NotSupportedError", s.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"]));
      await rejects("unknown hash", "NotSupportedError", s.digest("MD5", ascii("x")));
      await rejects("wrapKey", "NotSupportedError", s.wrapKey("raw", gen, gen, { name: "AES-KW" }));

      globalThis.__subtle_res = "ok";
    })().catch((e) => {
      globalThis.__subtle_res = `${e && e.name}: ${e && e.message}`;
    });
    "##;

    /// Runs `js` once, then pumps the engine until `check` stops throwing a PENDING error.
    /// Any other error from `check` fails the test at once.
    fn run_audio_js(js: &str, check: &str) {
        run_audio_js_for(js, check, 800);
    }

    /// `run_audio_js` with a budget of `iterations` ticks (5 ms apart), for checks that wait on the
    /// realtime clock across many play cycles.
    fn run_audio_js_for(js: &str, check: &str, iterations: usize) {
        let mut engine = JsEngine::new("").unwrap();
        engine.eval_script(js).unwrap();
        // Wrapped in a function so `const` declarations do not collide across retries.
        let check = format!("(() => {{\n{check}\n}})()");
        let mut last = String::new();
        for _ in 0..iterations {
            engine.tick();
            match engine.eval_script(&check) {
                Ok(()) => return,
                Err(err) if err.contains("PENDING") => last = err,
                Err(err) => panic!("{err}"),
            }
            // About the 5 ms of the sleep below, for a test on the manual audio clock.
            crate::audio::advance_manual_clock_for_test(256);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("audio check timed out; last state: {last}");
    }

    #[test]
    fn audio_realtime_context_constructs_and_closes() {
        run_audio_js(
            r##"
            if (typeof AudioContext !== "function") throw Error("AudioContext missing");
            if (globalThis.webkitAudioContext !== AudioContext) throw Error("webkitAudioContext alias missing");
            // ract-dom's shim sets window = globalThis, so Element's window.AudioContext resolves here.
            if (typeof window !== "undefined" && (window.AudioContext !== AudioContext || window.webkitAudioContext !== AudioContext)) throw Error("window does not expose AudioContext");
            const ctx = new AudioContext();
            if (ctx.state !== "running" && ctx.state !== "suspended") throw Error("bad state " + ctx.state);
            if (!(ctx.sampleRate > 0) || !(ctx.destination instanceof AudioNode)) throw Error("bad context shape");
            ctx.close().then(() => { globalThis.__audio_closed = ctx.state; });
            "##,
            r##"
            if (globalThis.__audio_closed === undefined) throw Error("PENDING");
            if (globalThis.__audio_closed !== "closed") throw Error("state after close: " + globalThis.__audio_closed);
            "##,
        );
    }

    #[test]
    fn audio_offline_gain_scales_constant_buffer() {
        run_audio_js(
            r##"
            const ctx = new OfflineAudioContext(1, 4410, 44100);
            const buffer = ctx.createBuffer(1, 4410, 44100);
            buffer.getChannelData(0).fill(1.0);
            const src = ctx.createBufferSource();
            src.buffer = buffer;
            const gain = ctx.createGain();
            gain.gain.value = 0.5;
            src.connect(gain).connect(ctx.destination);
            src.start(0);
            ctx.startRendering().then((out) => {
                const d = out.getChannelData(0);
                let min = Infinity, max = -Infinity;
                for (let i = 0; i < d.length; i++) {
                    if (d[i] < min) min = d[i];
                    if (d[i] > max) max = d[i];
                }
                globalThis.__gain = { min, max, length: out.length };
            });
            "##,
            r##"
            const g = globalThis.__gain;
            if (!g) throw Error("PENDING");
            if (g.length !== 4410) throw Error("rendered length " + g.length);
            if (Math.abs(g.min - 0.5) > 1e-6 || Math.abs(g.max - 0.5) > 1e-6) {
                throw Error("gain output " + g.min + ".." + g.max);
            }
            "##,
        );
    }

    #[test]
    fn audio_oscillator_sine_period_is_100_samples_at_441hz() {
        run_audio_js(
            r##"
            const ctx = new OfflineAudioContext(1, 200, 44100);
            const osc = ctx.createOscillator();
            osc.frequency.value = 441;
            osc.connect(ctx.destination);
            osc.start(0);
            ctx.startRendering().then((out) => { globalThis.__osc = Array.from(out.getChannelData(0)); });
            "##,
            r##"
            const s = globalThis.__osc;
            if (!s) throw Error("PENDING");
            if (Math.abs(s[25] - 1) > 1e-3) throw Error("sample[25] = " + s[25]);
            if (Math.abs(s[50]) > 1e-3) throw Error("sample[50] = " + s[50]);
            "##,
        );
    }

    #[test]
    fn audio_linear_ramp_increases_over_render() {
        run_audio_js(
            r##"
            const ctx = new OfflineAudioContext(1, 4410, 44100);
            const buffer = ctx.createBuffer(1, 4410, 44100);
            buffer.getChannelData(0).fill(1.0);
            const src = ctx.createBufferSource();
            src.buffer = buffer;
            const gain = ctx.createGain();
            gain.gain.setValueAtTime(0, 0);
            gain.gain.linearRampToValueAtTime(1, 0.1);
            src.connect(gain).connect(ctx.destination);
            src.start(0);
            ctx.startRendering().then((out) => { globalThis.__ramp = Array.from(out.getChannelData(0)); });
            "##,
            r##"
            const s = globalThis.__ramp;
            if (!s) throw Error("PENDING");
            if (Math.abs(s[0]) > 1e-6) throw Error("ramp starts at " + s[0]);
            if (Math.abs(s[2205] - 0.5) > 1e-3) throw Error("ramp midpoint " + s[2205]);
            for (let i = 1; i < s.length; i++) {
                if (s[i] < s[i - 1]) throw Error("ramp decreased at " + i);
            }
            if (s[s.length - 1] < 0.99) throw Error("ramp ends at " + s[s.length - 1]);
            "##,
        );
    }

    #[test]
    fn audio_start_offset_is_silent_before_start_time() {
        run_audio_js(
            r##"
            const ctx = new OfflineAudioContext(1, 8820, 44100);
            const osc = ctx.createOscillator();
            osc.frequency.value = 441;
            osc.connect(ctx.destination);
            osc.start(0.05);
            ctx.startRendering().then((out) => { globalThis.__delayed = Array.from(out.getChannelData(0)); });
            "##,
            r##"
            const s = globalThis.__delayed;
            if (!s) throw Error("PENDING");
            for (let i = 0; i < 2205; i++) {
                if (s[i] !== 0) throw Error("sound before start at " + i + ": " + s[i]);
            }
            let peak = 0;
            for (let i = 2206; i < s.length; i++) peak = Math.max(peak, Math.abs(s[i]));
            if (peak < 0.5) throw Error("no sound after start, peak " + peak);
            "##,
        );
    }

    #[test]
    fn audio_source_ended_event_fires() {
        run_audio_js(
            r##"
            const ctx = new OfflineAudioContext(1, 4410, 44100);
            const buffer = ctx.createBuffer(1, 441, 44100);
            buffer.getChannelData(0).fill(0.25);
            const src = ctx.createBufferSource();
            src.buffer = buffer;
            src.connect(ctx.destination);
            let viaHandler = false, viaListener = false;
            src.onended = () => { viaHandler = true; };
            src.addEventListener("ended", () => { viaListener = true; });
            src.start(0);
            ctx.startRendering().then(() => { globalThis.__ended = { viaHandler, viaListener }; });
            "##,
            r##"
            const e = globalThis.__ended;
            if (!e) throw Error("PENDING");
            if (!e.viaHandler || !e.viaListener) throw Error("ended handler " + JSON.stringify(e));
            "##,
        );
    }

    #[test]
    fn audio_decode_wav_samples() {
        run_audio_js(
            r##"
            function wav(samples) {
                const n = samples.length;
                const bytes = new ArrayBuffer(44 + n * 2);
                const v = new DataView(bytes);
                const str = (o, s) => { for (let i = 0; i < s.length; i++) v.setUint8(o + i, s.charCodeAt(i)); };
                str(0, "RIFF"); v.setUint32(4, 36 + n * 2, true); str(8, "WAVE");
                str(12, "fmt "); v.setUint32(16, 16, true); v.setUint16(20, 1, true); v.setUint16(22, 1, true);
                v.setUint32(24, 44100, true); v.setUint32(28, 88200, true); v.setUint16(32, 2, true); v.setUint16(34, 16, true);
                str(36, "data"); v.setUint32(40, n * 2, true);
                for (let i = 0; i < n; i++) v.setInt16(44 + i * 2, samples[i], true);
                return bytes;
            }
            const ctx = new OfflineAudioContext(1, 1, 44100);
            ctx.decodeAudioData(wav([0, 16384, -16384, 32767])).then((buf) => {
                globalThis.__wav = { length: buf.length, rate: buf.sampleRate, channels: buf.numberOfChannels, data: Array.from(buf.getChannelData(0)) };
            });
            "##,
            r##"
            const w = globalThis.__wav;
            if (!w) throw Error("PENDING");
            if (w.length !== 4 || w.rate !== 44100 || w.channels !== 1) throw Error("shape " + JSON.stringify(w));
            if (Math.abs(w.data[0]) > 1e-6) throw Error("sample 0 = " + w.data[0]);
            if (Math.abs(w.data[1] - 0.5) > 1e-4) throw Error("sample 1 = " + w.data[1]);
            if (Math.abs(w.data[2] + 0.5) > 1e-4) throw Error("sample 2 = " + w.data[2]);
            if (Math.abs(w.data[3] - 32767 / 32768) > 1e-4) throw Error("sample 3 = " + w.data[3]);
            "##,
        );
    }

    #[test]
    fn audio_decode_garbage_rejects_with_encoding_error() {
        run_audio_js(
            r##"
            const ctx = new OfflineAudioContext(1, 1, 44100);
            ctx.decodeAudioData(new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]).buffer).then(
                () => { globalThis.__garbage = "resolved"; },
                (e) => { globalThis.__garbage = e.name; },
            );
            "##,
            r##"
            if (!globalThis.__garbage) throw Error("PENDING");
            if (globalThis.__garbage !== "EncodingError") throw Error("rejected with " + globalThis.__garbage);
            "##,
        );
    }

    #[test]
    fn audio_automation_stop_loop_rate_and_routing() {
        run_audio_js(
            r##"
            const results = {};
            const renders = [];
            const render = (name, channels, frames, build) => {
                const ctx = new OfflineAudioContext(channels, frames, 44100);
                build(ctx);
                renders.push(ctx.startRendering().then((out) => {
                    results[name] = Array.from(out.getChannelData(0));
                    if (channels === 2) results[name + ".right"] = Array.from(out.getChannelData(1));
                }));
            };
            const constant = (ctx, frames, value) => {
                const b = ctx.createBuffer(1, frames, 44100);
                b.getChannelData(0).fill(value);
                const s = ctx.createBufferSource();
                s.buffer = b;
                return s;
            };
            render("stop", 1, 4410, (ctx) => {
                const osc = ctx.createOscillator();
                osc.frequency.value = 441;
                osc.connect(ctx.destination);
                osc.start(0);
                osc.stop(0.01);
            });
            render("loop", 1, 100, (ctx) => {
                const s = constant(ctx, 10, 1);
                s.loop = true;
                s.connect(ctx.destination);
                s.start(0);
            });
            render("target", 1, 4410, (ctx) => {
                const s = constant(ctx, 4410, 1);
                const g = ctx.createGain();
                g.gain.setValueAtTime(1, 0);
                g.gain.setTargetAtTime(0, 0, 0.01);
                s.connect(g).connect(ctx.destination);
                s.start(0);
            });
            render("exp", 1, 4410, (ctx) => {
                const s = constant(ctx, 4410, 1);
                const g = ctx.createGain();
                g.gain.setValueAtTime(1, 0);
                g.gain.exponentialRampToValueAtTime(0.1, 0.1);
                s.connect(g).connect(ctx.destination);
                s.start(0);
            });
            render("rate", 1, 20, (ctx) => {
                const b = ctx.createBuffer(1, 100, 44100);
                const d = b.getChannelData(0);
                for (let i = 0; i < d.length; i++) d[i] = i;
                const s = ctx.createBufferSource();
                s.buffer = b;
                s.playbackRate.value = 2;
                s.connect(ctx.destination);
                s.start(0);
            });
            render("disc", 1, 100, (ctx) => {
                const osc = ctx.createOscillator();
                osc.connect(ctx.destination);
                osc.disconnect(ctx.destination);
                osc.start(0);
            });
            render("stereo", 2, 100, (ctx) => {
                const s = constant(ctx, 100, 0.5);
                s.connect(ctx.destination);
                s.start(0);
            });
            Promise.all(renders).then(() => { globalThis.__auto = results; });
            "##,
            r##"
            const r = globalThis.__auto;
            if (!r) throw Error("PENDING");
            const near = (a, b, tol) => Math.abs(a - b) <= tol;
            if (!near(r.stop[25], 1, 1e-3)) throw Error("stop: osc silent before stop, sample[25] = " + r.stop[25]);
            for (let i = 441; i < r.stop.length; i++) {
                if (r.stop[i] !== 0) throw Error("stop: sound after stop at " + i);
            }
            for (let i = 0; i < 100; i++) {
                if (!near(r.loop[i], 1, 1e-6)) throw Error("loop: dropped out at " + i);
            }
            if (!near(r.target[0], 1, 1e-6)) throw Error("target: start value " + r.target[0]);
            if (!near(r.target[441], Math.exp(-1), 1e-3)) throw Error("target: value at tau " + r.target[441]);
            if (!near(r.exp[2205], Math.sqrt(0.1), 1e-3)) throw Error("exp: midpoint " + r.exp[2205]);
            if (!near(r.rate[5], 10, 1e-4) || !near(r.rate[10], 20, 1e-4)) {
                throw Error("rate: " + r.rate[5] + ", " + r.rate[10]);
            }
            for (let i = 0; i < r.disc.length; i++) {
                if (r.disc[i] !== 0) throw Error("disconnect: still audible at " + i);
            }
            if (!near(r.stereo[50], 0.5, 1e-6) || !near(r["stereo.right"][50], 0.5, 1e-6)) {
                throw Error("mono to stereo upmix: " + r.stereo[50] + ", " + r["stereo.right"][50]);
            }
            "##,
        );
    }

    #[test]
    fn audio_value_setter_overrides_earlier_scheduled_events() {
        run_audio_js(
            r##"
            const ctx = new OfflineAudioContext(1, 256, 48000);
            const buffer = ctx.createBuffer(1, 256, 48000);
            buffer.getChannelData(0).fill(1.0);
            const src = ctx.createBufferSource();
            src.buffer = buffer;
            const gain = ctx.createGain();
            gain.gain.setValueAtTime(0, 0);
            gain.gain.value = 1;
            src.connect(gain).connect(ctx.destination);
            src.start(0);
            ctx.startRendering().then((out) => {
                globalThis.__value_out = out.getChannelData(0);
            });
            "##,
            r##"
            const d = globalThis.__value_out;
            if (!d) throw Error("PENDING");
            if (Math.abs(d[0] - 1) > 1e-6 || Math.abs(d[255] - 1) > 1e-6) {
                throw Error("value setter ignored: " + d[0] + ", " + d[255]);
            }
            "##,
        );
    }

    /// True once `check` passes; false while it still reports PENDING.
    fn audio_settled(engine: &mut JsEngine, check: &str) -> bool {
        match engine.eval_script(check) {
            Ok(()) => true,
            Err(err) if err.contains("PENDING") => false,
            Err(err) => panic!("{err}"),
        }
    }

    #[test]
    fn audio_engines_on_one_thread_keep_their_own_decode_results() {
        // Reads the raw native queue, so no timers run. Both engines share this thread's queue;
        // the first must never receive the second's result, and the second must receive its own.
        let mut first = JsEngine::new("").unwrap();
        let mut second = JsEngine::new("").unwrap();
        second
            .eval_script(
                r##"
                globalThis.__second_events = 0;
                new OfflineAudioContext(1, 128, 44100)
                    .decodeAudioData(new Uint8Array(64).fill(7).buffer)
                    .catch(() => {});
                "##,
            )
            .unwrap();
        for _ in 0..800 {
            first
                .eval_script(
                    r##"if (__ract_audio_drain().length !== 0) throw Error("received another engine's event");"##,
                )
                .unwrap();
            second
                .eval_script("globalThis.__second_events += __ract_audio_drain().length;")
                .unwrap();
            if audio_settled(&mut second, r##"if (globalThis.__second_events === 0) throw Error("PENDING");"##) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("second engine never received its decode result");
    }

    #[test]
    fn audio_dropping_an_engine_closes_its_realtime_contexts() {
        assert_eq!(crate::audio::live_contexts_for_test(), 0);
        {
            let mut engine = JsEngine::new("").unwrap();
            engine
                .eval_script("globalThis.__open = [new AudioContext(), new AudioContext()];")
                .unwrap();
            assert_eq!(crate::audio::live_contexts_for_test(), 2);
        }
        assert_eq!(crate::audio::live_contexts_for_test(), 0);
    }

    #[test]
    fn audio_offline_render_sees_writes_made_after_start() {
        run_audio_js(
            r##"
            const ctx = new OfflineAudioContext(1, 128, 44100);
            const buf = ctx.createBuffer(1, 128, 44100);
            const src = ctx.createBufferSource();
            src.buffer = buf;
            src.connect(ctx.destination);
            src.start(0);
            buf.getChannelData(0).fill(0.25);
            ctx.startRendering().then((out) => {
                globalThis.__late = out.getChannelData(0)[64];
            });
            "##,
            r##"
            const v = globalThis.__late;
            if (v === undefined) throw Error("PENDING");
            if (Math.abs(v - 0.25) > 1e-6) throw Error("write after start() lost: " + v);
            "##,
        );
    }

    #[test]
    fn audio_decoded_buffers_are_freed_once_collected() {
        let mut engine = JsEngine::new("").unwrap();
        engine
            .eval_script(
                r##"
                function wav(samples) {
                    const n = samples.length;
                    const bytes = new ArrayBuffer(44 + n * 2);
                    const v = new DataView(bytes);
                    const str = (o, s) => { for (let i = 0; i < s.length; i++) v.setUint8(o + i, s.charCodeAt(i)); };
                    str(0, "RIFF"); v.setUint32(4, 36 + n * 2, true); str(8, "WAVE");
                    str(12, "fmt "); v.setUint32(16, 16, true); v.setUint16(20, 1, true); v.setUint16(22, 1, true);
                    v.setUint32(24, 44100, true); v.setUint32(28, 88200, true); v.setUint16(32, 2, true); v.setUint16(34, 16, true);
                    str(36, "data"); v.setUint32(40, n * 2, true);
                    for (let i = 0; i < n; i++) v.setInt16(44 + i * 2, samples[i], true);
                    return bytes;
                }
                const bytes = wav([0, 16384, -16384, 32767]);
                globalThis.__bufs = [];
                for (let i = 0; i < 100; i++) {
                    new OfflineAudioContext(1, 1, 44100)
                        .decodeAudioData(bytes.slice(0))
                        .then((b) => __bufs.push(b));
                }
                "##,
            )
            .unwrap();
        for _ in 0..800 {
            engine.tick();
            if audio_settled(&mut engine, r##"if (globalThis.__bufs.length < 100) throw Error("PENDING");"##) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        engine
            .eval_script(r##"if (__ract_audio_live_buffers() !== 100) throw Error("live " + __ract_audio_live_buffers());"##)
            .unwrap();
        engine.eval_script("globalThis.__bufs = null;").unwrap();
        // Each eval_script ends with a GC; the finalizer for a collected AudioBuffer frees its
        // buffer on the next eval, so the count reaches zero after a few evals.
        let freed = (0..50).any(|_| {
            audio_settled(&mut engine, r##"if (__ract_audio_live_buffers() !== 0) throw Error("PENDING");"##)
        });
        assert!(freed, "collected decoded buffers were not freed");
    }

    #[test]
    fn audio_device_stream_pulls_frames_when_device_present() {
        // Skips on machines without an output device, such as CI runners.
        if let Some(frames) = crate::audio::device_stream_pulls_for_test(1000) {
            assert!(frames > 1000, "device callback pulled only {frames} frames");
        }
    }

    #[test]
    fn audio_clock_driver_advances_without_device() {
        // 16 ticks of 1/128 s are 5512.5 frames: the driver owes 5512, rendered as 44 blocks of 128.
        assert_eq!(crate::audio::clock_driver_frames_for_test(16, 1.0 / 128.0), 44 * 128);
        // The clock a context really runs on reports at least the period it waited.
        let ticks = crate::audio::wall_clock_ticks_for_test();
        assert!(ticks.iter().all(|&seconds| seconds >= 0.005), "wall clock ticks: {ticks:?}");
    }

    /// A mono 16-bit WAV of `seconds` of silence at 44.1 kHz. It is the Rust twin of the JS `wav()`
    /// helper above, which builds the same header; the HTTP fixture needs the bytes in Rust. Silence
    /// keeps the test quiet on a machine with speakers.
    fn silent_wav(seconds: f64) -> Vec<u8> {
        let rate = 44_100u32;
        let data_len = (seconds * f64::from(rate)).round() as u32 * 2;
        let mut out = Vec::with_capacity(44 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 2).to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        out.resize(44 + data_len as usize, 0);
        out
    }

    /// Tiny 127.0.0.1 server for the audio element tests, in the style of the fetch fixture. It
    /// answers exactly `connections` connections: `/tone.wav` gets `wav`, anything else a 404.
    fn start_media_fixture(connections: usize, wav: Vec<u8>) -> String {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for accepted in listener.incoming().take(connections) {
                let Ok(mut stream) = accepted else { continue };
                let wav = wav.clone();
                std::thread::spawn(move || {
                    let mut raw = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => raw.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let head = String::from_utf8_lossy(&raw);
                    let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                    if path == "/tone.wav" {
                        let headers = [("Content-Type", "audio/wav".to_string())];
                        write_fetch_reply(&mut stream, "200 OK", &headers, &wav);
                    } else {
                        write_fetch_reply(&mut stream, "404 Not Found", &[], b"");
                    }
                });
            }
        });
        base
    }

    /// Runs `js` with `__BASE__` replaced by the fixture URL, then `check` as in `run_audio_js`.
    fn run_media_js(base: &str, js: &str, check: &str) {
        run_audio_js(&js.replace("__BASE__", base), check);
    }

    #[test]
    fn audio_element_loads_metadata_then_plays_to_the_end() {
        let base = start_media_fixture(1, silent_wav(0.2));
        run_media_js(
            &base,
            r##"
            const a = new Audio("__BASE__/tone.wav");
            const rec = { events: [], duration: NaN, readyAtThrough: 0, pausedAfterPlay: null, resolved: false, pausedAtEnd: null, endedFlag: false, currentAtEnd: NaN };
            globalThis.__rec = rec;
            for (const type of ["loadstart", "durationchange", "loadedmetadata", "canplay", "canplaythrough", "play", "playing", "timeupdate", "pause", "ended"]) {
                a.addEventListener(type, () => rec.events.push(type));
            }
            a.addEventListener("loadedmetadata", () => { rec.duration = a.duration; });
            a.addEventListener("canplaythrough", () => {
                rec.readyAtThrough = a.readyState;
                a.play().then(() => { rec.resolved = true; });
                rec.pausedAfterPlay = a.paused;
            });
            a.addEventListener("ended", () => {
                rec.pausedAtEnd = a.paused;
                rec.endedFlag = a.ended;
                rec.currentAtEnd = a.currentTime;
            });
            "##,
            r##"
            const r = globalThis.__rec;
            if (!r.events.includes("ended")) throw Error("PENDING");
            const at = (type) => r.events.indexOf(type);
            if (!(at("loadstart") < at("loadedmetadata") && at("loadedmetadata") < at("canplaythrough"))) {
                throw Error("event order " + r.events.join(","));
            }
            if (Math.abs(r.duration - 0.2) > 0.005) throw Error("duration " + r.duration);
            if (r.readyAtThrough !== 4) throw Error("readyState at canplaythrough " + r.readyAtThrough);
            if (r.pausedAfterPlay !== false) throw Error("paused right after play()");
            if (!r.resolved) throw Error("play() did not resolve");
            for (const type of ["play", "playing", "timeupdate", "pause"]) {
                if (at(type) < 0) throw Error("missing " + type + ": " + r.events.join(","));
            }
            if (r.pausedAtEnd !== true || !r.endedFlag) throw Error("state at end");
            if (Math.abs(r.currentAtEnd - r.duration) > 1e-9) throw Error("currentTime at end " + r.currentAtEnd);
            "##,
        );
    }

    #[test]
    fn audio_element_seek_fires_seeked_and_volume_out_of_range_throws() {
        let base = start_media_fixture(1, silent_wav(0.2));
        run_media_js(
            &base,
            r##"
            const a = new Audio("__BASE__/tone.wav");
            const rec = { seeking: false, seeked: false, at: NaN, volumeError: null, volume: NaN };
            globalThis.__seek = rec;
            a.addEventListener("seeking", () => { rec.seeking = true; });
            a.addEventListener("seeked", () => { rec.seeked = true; rec.at = a.currentTime; });
            a.addEventListener("canplaythrough", () => { a.currentTime = 0.1; });
            try {
                a.volume = 2;
            } catch (error) {
                rec.volumeError = error.name;
            }
            rec.volume = a.volume;
            "##,
            r##"
            const r = globalThis.__seek;
            if (!r.seeked) throw Error("PENDING");
            if (!r.seeking) throw Error("seeking event missing");
            if (Math.abs(r.at - 0.1) > 1e-9) throw Error("currentTime after seek " + r.at);
            if (r.volumeError !== "IndexSizeError") throw Error("volume = 2 threw " + r.volumeError);
            if (r.volume !== 1) throw Error("volume changed to " + r.volume);
            "##,
        );
    }

    #[test]
    fn audio_element_pause_and_resume_keep_the_playhead() {
        // On the realtime clock the playhead runs on while a loaded machine delays the script, past the
        // end of the file before the script could pause it.
        crate::audio::use_manual_clock_for_test();
        let base = start_media_fixture(1, silent_wav(0.6));
        run_media_js(
            &base,
            r##"
            const a = new Audio("__BASE__/tone.wav");
            const rec = { ended: 0, pausedAt: NaN, beforeResume: NaN, afterResume: NaN, endedWhilePaused: null, restartAt: NaN };
            globalThis.__pr = rec;
            a.addEventListener("ended", () => {
                rec.ended++;
                if (rec.ended === 1) {
                    // Play after the end restarts from zero; the pause that follows stops the replay silently.
                    a.play();
                    rec.restartAt = a.currentTime;
                    a.pause();
                }
            });
            a.addEventListener("canplaythrough", () => {
                a.play();
                // The playhead follows the audio clock, so wait for it to move.
                const pauseWhenMoving = () => {
                    if (a.currentTime < 0.03) {
                        setTimeout(pauseWhenMoving, 10);
                        return;
                    }
                    a.pause();
                    rec.pausedAt = a.currentTime;
                    setTimeout(() => {
                        rec.endedWhilePaused = rec.ended;
                        rec.beforeResume = a.currentTime;
                        a.play();
                        rec.afterResume = a.currentTime;
                    }, 120);
                };
                pauseWhenMoving();
            });
            "##,
            r##"
            const r = globalThis.__pr;
            if (r.ended < 1) throw Error("PENDING");
            if (!(r.pausedAt >= 0.03 && r.pausedAt < 0.5)) throw Error("paused at " + r.pausedAt);
            if (r.endedWhilePaused !== 0) throw Error("ended fired while paused: " + r.endedWhilePaused);
            if (r.beforeResume !== r.pausedAt) throw Error("playhead moved while paused: " + r.beforeResume);
            if (Math.abs(r.afterResume - r.pausedAt) > 0.02) throw Error("resume jumped to " + r.afterResume);
            if (!(r.restartAt < 0.02)) throw Error("play after end started at " + r.restartAt);
            if (r.ended !== 1) throw Error("ended fired " + r.ended + " times");
            "##,
        );
    }

    #[test]
    fn audio_element_preload_none_waits_for_play() {
        let base = start_media_fixture(1, silent_wav(0.2));
        run_media_js(
            &base,
            r##"
            const a = new Audio();
            a.preload = "none";
            a.src = "__BASE__/tone.wav";
            const rec = { loadstart: 0, idle: null, resolved: false, duration: NaN };
            globalThis.__pre = rec;
            a.addEventListener("loadstart", () => rec.loadstart++);
            a.addEventListener("loadedmetadata", () => { rec.duration = a.duration; });
            setTimeout(() => {
                rec.idle = { loadstart: rec.loadstart, networkState: a.networkState, readyState: a.readyState };
                a.play().then(() => { rec.resolved = true; });
            }, 100);
            "##,
            r##"
            const r = globalThis.__pre;
            if (!r.resolved || Number.isNaN(r.duration)) throw Error("PENDING");
            const i = r.idle;
            if (i === null) throw Error("PENDING");
            if (i.loadstart !== 0 || i.networkState !== 1 || i.readyState !== 0) throw Error("loaded before play(): " + JSON.stringify(i));
            if (Math.abs(r.duration - 0.2) > 0.005) throw Error("duration " + r.duration);
            "##,
        );
    }

    #[test]
    fn audio_element_404_fires_error_and_play_rejects() {
        let base = start_media_fixture(1, silent_wav(0.2));
        run_media_js(
            &base,
            r##"
            const a = new Audio("__BASE__/missing.wav");
            const rec = { error: null, rejected: null };
            globalThis.__missing = rec;
            a.addEventListener("error", () => { rec.error = a.error ? a.error.code : -1; });
            a.play().then(() => {}, (error) => { rec.rejected = error.name; });
            "##,
            r##"
            const r = globalThis.__missing;
            if (r.error === null || r.rejected === null) throw Error("PENDING");
            if (r.error !== 4) throw Error("error code " + r.error);
            if (r.rejected !== "NotSupportedError") throw Error("play() rejected with " + r.rejected);
            "##,
        );
    }

    #[test]
    fn audio_element_can_play_type_answers() {
        run_audio_js(
            r##"
            const a = new Audio();
            globalThis.__types = [
                a.canPlayType("audio/mpeg"), a.canPlayType("audio/wav"), a.canPlayType("audio/flac"),
                a.canPlayType("audio/mp4"), a.canPlayType("audio/aac"), a.canPlayType('audio/ogg; codecs="vorbis"'),
                a.canPlayType("audio/ogg; codecs=opus"), a.canPlayType("audio/opus"), a.canPlayType("audio/webm"),
            ];
            "##,
            r##"
            const want = ["probably", "probably", "probably", "probably", "probably", "maybe", "", "", ""];
            const got = globalThis.__types;
            if (JSON.stringify(got) !== JSON.stringify(want)) throw Error("canPlayType " + JSON.stringify(got));
            "##,
        );
    }

    /// Standard base64 with padding, for the data: URL tests.
    fn base64_encode(bytes: &[u8]) -> String {
        const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b0 = u32::from(chunk[0]);
            let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
            let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
            let n = (b0 << 16) | (b1 << 8) | b2;
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(char::from(DIGITS[((n >> (18 - 6 * i)) & 63) as usize]));
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    /// Every byte as %XX, which a non-base64 data: URL may carry.
    fn percent_encode(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("%{b:02X}")).collect()
    }

    /// A file in the temp directory, removed when the guard drops.
    struct TempFile(std::path::PathBuf);

    impl TempFile {
        fn with_bytes(name: &str, bytes: &[u8]) -> TempFile {
            TempFile::in_dir(&std::env::temp_dir(), name, bytes)
        }

        fn in_dir(dir: &std::path::Path, name: &str, bytes: &[u8]) -> TempFile {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = dir.join(format!("ract-audio-{}-{stamp}-{name}", std::process::id()));
            std::fs::write(&path, bytes).unwrap();
            TempFile(path)
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn audio_clone_copies_settings_and_plays_alongside_the_original() {
        let base = start_media_fixture(1, silent_wav(0.2));
        let js = r##"
            const a = new Audio("__BASE__/tone.wav");
            a.loop = true;
            a.volume = 0.5;
            a.defaultPlaybackRate = 1.25;
            a.playbackRate = 1.5;
            globalThis.__clone = { made: false, original: a, copies: [], playing: 0 };
            a.addEventListener("canplaythrough", () => {
                const rec = globalThis.__clone;
                if (rec.made) return;
                rec.made = true;
                rec.copies = [a.cloneNode(false), a.cloneNode(true)];
                for (const copy of rec.copies) {
                    copy.addEventListener("playing", () => { rec.playing++; });
                    copy.play();
                }
            });
        "##;
        let check = r##"
            const rec = globalThis.__clone;
            if (rec.playing < 2) throw Error("PENDING");
            const a = rec.original;
            const [b, c] = rec.copies;
            if (b.currentTime < 0.03 || c.currentTime < 0.03) throw Error("PENDING");
            if (a.src !== b.src || b.src !== c.src) throw Error("clone src " + b.src);
            if (!b.loop || !c.loop) throw Error("clone loop");
            if (b.volume !== 0.5 || c.volume !== 0.5) throw Error("clone volume " + b.volume);
            if (b.playbackRate !== 1.5 || c.playbackRate !== 1.5) throw Error("clone playbackRate " + b.playbackRate);
            if (b.defaultPlaybackRate !== 1.25 || c.defaultPlaybackRate !== 1.25) throw Error("clone defaultPlaybackRate");
            if (b._buffer === null || b._buffer !== a._buffer || c._buffer !== a._buffer) {
                throw Error("clones did not share the decoded buffer");
            }
            if (a.paused !== true) throw Error("original is playing");
            if (b.paused || c.paused) throw Error("a clone is paused while the other plays");
            b.pause();
            c.pause();
            if (!b.paused || !c.paused) throw Error("pause() did not stop the clones");
        "##;
        run_audio_js_for(&js.replace("__BASE__", &base), check, 2400);
    }

    #[test]
    fn audio_source_cache_fetches_once_and_shares_one_buffer() {
        // One connection only: a second fetch would never be answered and the check would time out.
        let base = start_media_fixture(1, silent_wav(0.1));
        let js = r##"
            const url = "__BASE__/tone.wav";
            const a = new Audio(url);
            const b = new Audio(url);
            globalThis.__cache = { ready: 0, same: false, late: null, lateReady: false, lateSame: false };
            const rec = globalThis.__cache;
            const onReady = () => {
                rec.ready++;
                if (rec.ready !== 2) return;
                rec.same = a._buffer !== null && a._buffer === b._buffer;
                rec.late = new Audio(url);
                rec.late.addEventListener("canplaythrough", () => {
                    rec.lateReady = true;
                    rec.lateSame = rec.late._buffer === a._buffer;
                });
            };
            a.addEventListener("canplaythrough", onReady);
            b.addEventListener("canplaythrough", onReady);
        "##;
        let check = r##"
            const rec = globalThis.__cache;
            if (!rec.lateReady) throw Error("PENDING");
            if (!rec.same) throw Error("in-flight loads did not share one decode");
            if (!rec.lateSame) throw Error("a later load did not use the cached buffer");
        "##;
        run_audio_js(&js.replace("__BASE__", &base), check);
    }

    #[test]
    fn audio_gain_nodes_are_released_on_each_segment_end() {
        let base = start_media_fixture(1, silent_wav(0.01));
        let js = r##"
            const a = new Audio("__BASE__/tone.wav");
            globalThis.__cycles = { done: 0, max: 0 };
            a.addEventListener("canplaythrough", () => { a.play(); });
            a.addEventListener("ended", () => {
                const rec = globalThis.__cycles;
                rec.done++;
                rec.max = Math.max(rec.max, globalThis.__ract_audio_node_count());
                if (rec.done < 50) a.play();
            });
        "##;
        // Only the destination should remain between segments. Without the release, one gain per
        // play would leave 51 nodes.
        let check = r##"
            const rec = globalThis.__cycles;
            if (rec.done < 50) throw Error("PENDING");
            if (rec.max > 2) throw Error("node count reached " + rec.max + " over 50 plays");
            if (globalThis.__ract_audio_node_count() > 2) throw Error("nodes left after 50 plays");
        "##;
        run_audio_js_for(&js.replace("__BASE__", &base), check, 4000);
    }

    #[test]
    fn audio_data_urls_decode_base64_and_percent_encoded_wav() {
        let wav = silent_wav(0.1);
        let base64_url = format!("data:audio/wav;base64,{}", base64_encode(&wav));
        let percent_url = format!("data:audio/wav,{}", percent_encode(&wav));
        let js = r##"
            const b64 = new Audio("__B64__");
            const pct = new Audio("__PCT__");
            const bad = new Audio("data:audio/wav;base64,!!!");
            const noComma = new Audio("data:audio/wav");
            globalThis.__data = { b64: null, pct: null, badCode: null, commaCode: null };
            const rec = globalThis.__data;
            b64.addEventListener("canplaythrough", () => { rec.b64 = b64.duration; });
            pct.addEventListener("canplaythrough", () => { rec.pct = pct.duration; });
            bad.addEventListener("error", () => { rec.badCode = bad.error.code; });
            noComma.addEventListener("error", () => { rec.commaCode = noComma.error.code; });
        "##;
        let check = r##"
            const rec = globalThis.__data;
            if (rec.b64 === null || rec.pct === null || rec.badCode === null || rec.commaCode === null) {
                throw Error("PENDING " + JSON.stringify(rec));
            }
            if (Math.abs(rec.b64 - 0.1) > 0.005) throw Error("base64 duration " + rec.b64);
            if (Math.abs(rec.pct - 0.1) > 0.005) throw Error("percent duration " + rec.pct);
            if (rec.badCode !== 3) throw Error("bad base64 error code " + rec.badCode);
            if (rec.commaCode !== 3) throw Error("data URL without a comma error code " + rec.commaCode);
        "##;
        run_audio_js(
            &js.replace("__B64__", &base64_url).replace("__PCT__", &percent_url),
            check,
        );
    }

    #[test]
    fn audio_absolute_paths_and_file_urls_read_from_disk() {
        let file = TempFile::with_bytes("tone.wav", &silent_wav(0.1));
        let plain = file.0.to_string_lossy().to_string();
        let forward = plain.replace('\\', "/");
        let file_url = if forward.starts_with('/') {
            format!("file://{forward}")
        } else {
            format!("file:///{forward}")
        };
        let missing = std::env::temp_dir().join("ract-audio-no-such-file.wav");
        let missing = missing.to_string_lossy().to_string();
        let js = r##"
            const plain = new Audio(__PLAIN__);
            const url = new Audio(__URL__);
            const missing = new Audio(__MISSING__);
            globalThis.__files = { plain: null, url: null, missing: null };
            const rec = globalThis.__files;
            plain.addEventListener("canplaythrough", () => { rec.plain = plain.duration; });
            url.addEventListener("canplaythrough", () => { rec.url = url.duration; });
            missing.addEventListener("error", () => { rec.missing = missing.error.code; });
        "##
        .replace("__PLAIN__", &format!("{plain:?}"))
        .replace("__URL__", &format!("{file_url:?}"))
        .replace("__MISSING__", &format!("{missing:?}"));
        let check = r##"
            const rec = globalThis.__files;
            if (rec.plain === null || rec.url === null || rec.missing === null) {
                throw Error("PENDING " + JSON.stringify(rec));
            }
            if (Math.abs(rec.plain - 0.1) > 0.005) throw Error("plain path duration " + rec.plain);
            if (Math.abs(rec.url - 0.1) > 0.005) throw Error("file URL duration " + rec.url);
            if (rec.missing !== 4) throw Error("missing file error code " + rec.missing);
        "##;
        run_audio_js(&js, check);
    }

    #[test]
    fn audio_element_autoplay_and_time_ranges() {
        let url = format!("data:audio/wav;base64,{}", base64_encode(&silent_wav(0.1)));
        let js = r##"
            const a = new Audio();
            a.preload = "none";
            a.autoplay = true;
            a.src = "__DATA__";
            globalThis.__auto = { playing: false, ended: false, buffered: null, seekable: null, played: null };
            const rec = globalThis.__auto;
            a.addEventListener("playing", () => { rec.playing = true; });
            a.addEventListener("ended", () => {
                rec.ended = true;
                rec.buffered = [a.buffered.length, a.buffered.start(0), a.buffered.end(0)];
                rec.seekable = [a.seekable.length, a.seekable.end(0)];
                rec.played = [a.played.length, a.played.start(0), a.played.end(0)];
            });
        "##
        .replace("__DATA__", &url);
        let check = r##"
            const rec = globalThis.__auto;
            if (!rec.ended) throw Error("PENDING");
            if (!rec.playing) throw Error("autoplay did not start without play()");
            if (rec.buffered[0] !== 1 || rec.buffered[1] !== 0 || Math.abs(rec.buffered[2] - 0.1) > 0.005) {
                throw Error("buffered " + JSON.stringify(rec.buffered));
            }
            if (rec.seekable[0] !== 1 || Math.abs(rec.seekable[1] - 0.1) > 0.005) {
                throw Error("seekable " + JSON.stringify(rec.seekable));
            }
            if (rec.played[0] !== 1 || rec.played[1] !== 0 || Math.abs(rec.played[2] - 0.1) > 0.005) {
                throw Error("played " + JSON.stringify(rec.played));
            }
        "##;
        run_audio_js(&js, check);
    }

    #[test]
    fn audio_media_element_surface_matches_browsers() {
        run_audio_js(
            r##"
            const a = new Audio();
            if (!(a instanceof HTMLAudioElement) || !(a instanceof HTMLMediaElement)) throw Error("prototype chain");
            if (Object.getPrototypeOf(Audio) !== HTMLAudioElement) throw Error("Audio does not extend HTMLAudioElement");
            if (Object.getPrototypeOf(HTMLAudioElement) !== HTMLMediaElement) throw Error("HTMLAudioElement does not extend HTMLMediaElement");
            if (HTMLMediaElement.NETWORK_NO_SOURCE !== 3 || HTMLMediaElement.HAVE_ENOUGH_DATA !== 4) throw Error("media constants");
            if (a.HAVE_METADATA !== 1 || Audio.NETWORK_IDLE !== 1) throw Error("inherited media constants");
            let direct = false;
            try { new HTMLMediaElement(); } catch (e) { direct = e instanceof TypeError; }
            if (!direct) throw Error("HTMLMediaElement can be constructed directly");
            let rateError = null;
            try { a.playbackRate = -1; } catch (e) { rateError = e.name; }
            if (rateError !== "NotSupportedError") throw Error("negative playbackRate: " + rateError);
            a.defaultPlaybackRate = 1.25;
            if (a.defaultPlaybackRate !== 1.25) throw Error("defaultPlaybackRate did not stick");
            if (a.autoplay !== false) throw Error("autoplay should default to false");
            if (a.buffered.length !== 0 || a.seekable.length !== 0 || a.played.length !== 0) throw Error("ranges before load");
            let indexError = null;
            try { a.buffered.start(0); } catch (e) { indexError = e.name; }
            if (indexError !== "IndexSizeError") throw Error("TimeRanges index: " + indexError);
            if (a.error !== null) throw Error("error before any load");
            if (typeof WeakRef !== "function") throw Error("WeakRef is missing, so the source cache would hold buffers strongly");
            if (typeof globalThis.__ract_audio_read_file !== "undefined") throw Error("the file read is visible to page scripts");
            const blobA = new Audio();
            blobA.preload = "none";
            blobA.src = "blob:http://localhost/a";
            const blobB = new Audio();
            blobB.preload = "none";
            blobB.src = "blob:http://localhost/b";
            if (blobA.currentSrc !== "blob:http://localhost/a" || blobB.currentSrc !== "blob:http://localhost/b") {
                throw Error("blob currentSrc " + blobA.currentSrc + " " + blobB.currentSrc);
            }
            const bad = new Audio("data:audio/wav,not-audio");
            globalThis.__surface = { error: null };
            bad.addEventListener("error", () => { globalThis.__surface.error = bad.error; });
            "##,
            r##"
            const err = globalThis.__surface.error;
            if (err === null) throw Error("PENDING");
            if (!(err instanceof MediaError)) throw Error("error is not a MediaError");
            if (err.code !== 3 || err.MEDIA_ERR_DECODE !== 3) throw Error("decode error code " + err.code);
            if (MediaError.MEDIA_ERR_ABORTED !== 1 || MediaError.MEDIA_ERR_NETWORK !== 2) throw Error("MediaError constants");
            if (MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED !== 4) throw Error("MediaError source constant");
            "##,
        );
    }

    #[test]
    fn audio_gain_nodes_are_released_on_each_pause() {
        let base = start_media_fixture(1, silent_wav(0.2));
        let js = r##"
            const a = new Audio("__BASE__/tone.wav");
            globalThis.__pauses = { done: 0, max: 0 };
            const rec = globalThis.__pauses;
            a.addEventListener("canplaythrough", () => { a.play(); });
            a.addEventListener("playing", () => {
                a.pause();
                rec.done++;
                rec.max = Math.max(rec.max, globalThis.__ract_audio_node_count());
                if (rec.done < 50) a.play();
            });
        "##;
        // A pause releases its source and gain at once; only the destination should remain. Without
        // the releases the count would reach 51.
        let check = r##"
            const rec = globalThis.__pauses;
            if (rec.done < 50) throw Error("PENDING");
            if (rec.max > 2) throw Error("node count reached " + rec.max + " over 50 pauses");
            if (globalThis.__ract_audio_node_count() > 2) throw Error("nodes left after 50 pauses");
        "##;
        run_audio_js_for(&js.replace("__BASE__", &base), check, 4000);
    }

    #[cfg(windows)]
    #[test]
    fn audio_rooted_path_falls_back_to_the_disk_after_fetch() {
        // A rooted path names the current drive, so the file is written there and the path is taken
        // without its drive letter. fetch cannot serve it, so the element reads the disk.
        let dir = std::env::current_dir().unwrap();
        let file = TempFile::in_dir(&dir, "rooted.wav", &silent_wav(0.1));
        let full = file.0.to_string_lossy().to_string();
        assert_eq!(full.as_bytes()[1], b':', "expected a drive letter in {full}");
        let rooted = full[2..].replace('\\', "/");
        let js = r##"
            const a = new Audio(__ROOTED__);
            globalThis.__rooted = { duration: null, code: null };
            const rec = globalThis.__rooted;
            a.addEventListener("canplaythrough", () => { rec.duration = a.duration; });
            a.addEventListener("error", () => { rec.code = a.error.code; });
        "##
        .replace("__ROOTED__", &format!("{rooted:?}"));
        let check = r##"
            const rec = globalThis.__rooted;
            if (rec.duration === null && rec.code === null) throw Error("PENDING " + JSON.stringify(rec));
            if (rec.code !== null) throw Error("rooted path error code " + rec.code);
            if (Math.abs(rec.duration - 0.1) > 0.005) throw Error("rooted path duration " + rec.duration);
        "##;
        run_audio_js_for(&js, check, 1200);
    }

    /// A 2x2 PNG, the bitmap the remote image tests load.
    const SVG_FIXTURE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2" viewBox="0 0 2 2"><rect width="2" height="2" fill="#c81e1e"/></svg>"##;

    fn test_png() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([200, 30, 30, 255]));
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    /// 127.0.0.1 server for the image tests: `/a.png` and `/b.png` are PNGs, anything else is a 404. Every
    /// request path is appended to `log`, so a test can count its fetches.
    fn start_image_fixture(log: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> String {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let png = test_png();
        std::thread::spawn(move || {
            for accepted in listener.incoming() {
                let Ok(mut stream) = accepted else { continue };
                let log = std::sync::Arc::clone(&log);
                let png = png.clone();
                std::thread::spawn(move || {
                    let mut raw = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => raw.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let path = String::from_utf8_lossy(&raw).split_whitespace().nth(1).unwrap_or("/").to_string();
                    log.lock().unwrap().push(path.clone());
                    match path.as_str() {
                        "/a.svg" => write_fetch_reply(&mut stream, "200 OK", &[("Content-Type", "image/svg+xml".to_string())], SVG_FIXTURE.as_bytes()),
                        "/a.png" | "/b.png" => {
                            write_fetch_reply(&mut stream, "200 OK", &[("Content-Type", "image/png".to_string())], &png)
                        }
                        _ => write_fetch_reply(&mut stream, "404 Not Found", &[], b"nope"),
                    }
                });
            }
        });
        base
    }

    fn fetches_of(log: &std::sync::Mutex<Vec<String>>, path: &str) -> usize {
        log.lock().unwrap().iter().filter(|p| p.as_str() == path).count()
    }

    /// The first decoded image in a render tree: an `<img>`, or a CSS background wrapping its element.
    fn find_image(el: &Element) -> Option<aura_core::ImageProps> {
        match el {
            Element::Image(img) | Element::Background(_, img) => Some(img.clone()),
            Element::Div { children, .. } | Element::Button { children, .. } | Element::Fragment(children) => {
                children.iter().find_map(find_image)
            }
            _ => None,
        }
    }

    /// Renders and ticks until `done` accepts the tree. Fails the test after a bounded wait.
    fn render_until(engine: &Rc<RefCell<JsEngine>>, what: &str, mut done: impl FnMut(&Element) -> bool) {
        for _ in 0..800 {
            let el = engine.borrow_mut().render_element(engine).unwrap();
            if done(&el) {
                return;
            }
            engine.borrow_mut().tick();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("timed out waiting for {what}");
    }

    /// Ticks until the JS condition holds. Fails the test after a bounded wait. `render` also re-renders each pass,
    /// for conditions that only a render can reach, such as an element mounting again.
    fn tick_until_js_with(engine: &Rc<RefCell<JsEngine>>, cond: &str, render: bool) {
        let check = format!("if (!({cond})) throw Error('waiting')");
        for _ in 0..800 {
            if render {
                engine.borrow_mut().render_element(engine).unwrap();
            }
            engine.borrow_mut().tick();
            if engine.borrow_mut().eval_script(&check).is_ok() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("timed out waiting for `{cond}`");
    }

    fn tick_until_js(engine: &Rc<RefCell<JsEngine>>, cond: &str) {
        tick_until_js_with(engine, cond, false);
    }

    #[test]
    fn remote_img_loads_fires_onload_and_fetches_each_url_once() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"
                globalThis.__loads = 0;
                __ract_set_root(function Pic() {{
                    return Ract.createElement("img", {{
                        src: "{base}/a.png",
                        style: {{ width: 16, height: 16 }},
                        onLoad: () => {{ globalThis.__loads++; }},
                    }});
                }});
                "#
            ))
            .unwrap();
        render_until(&engine, "the decoded image", |el| find_image(el).is_some());
        tick_until_js(&engine, "globalThis.__loads === 1");
        // Renders after the load reuse the cached bitmap and must not fetch again.
        for _ in 0..20 {
            engine.borrow_mut().render_element(&engine).unwrap();
            engine.borrow_mut().tick();
        }
        engine.borrow_mut().eval_script("if (globalThis.__loads !== 1) throw Error('onLoad ran ' + globalThis.__loads)").unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let image = find_image(&el).unwrap();
        assert_eq!((image.width, image.height), (2, 2));
        assert_eq!(image.rgba.len(), 2 * 2 * 4);
        assert_eq!(fetches_of(&log, "/a.png"), 1);
    }

    #[test]
    fn remote_img_404_fires_onerror_and_stays_empty_without_refetching() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"
                globalThis.__errors = 0;
                globalThis.__loads = 0;
                __ract_set_root(function Pic() {{
                    return Ract.createElement("img", {{
                        src: "{base}/missing.png",
                        style: {{ width: 16, height: 16 }},
                        onLoad: () => {{ globalThis.__loads++; }},
                        onError: (e) => {{ e.currentTarget.onerror = null; e.stopPropagation(); globalThis.__errors++; }},
                    }});
                }});
                "#
            ))
            .unwrap();
        // The load starts on the first render, so the wait has to render too.
        tick_until_js_with(&engine, "globalThis.__errors === 1", true);
        for _ in 0..20 {
            let el = engine.borrow_mut().render_element(&engine).unwrap();
            assert!(find_image(&el).is_none(), "a failed image must stay empty");
            engine.borrow_mut().tick();
        }
        engine
            .borrow_mut()
            .eval_script("if (globalThis.__errors !== 1 || globalThis.__loads !== 0) throw Error('handlers ' + globalThis.__errors + ' ' + globalThis.__loads)")
            .unwrap();
        assert_eq!(fetches_of(&log, "/missing.png"), 1, "a failed URL is cached, not refetched");
    }

    #[test]
    fn blob_url_round_trips_through_fetch_and_revoke_unmaps_it() {
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(
                r#"
                globalThis.__blob = "pending";
                (async () => {
                    const url = URL.createObjectURL(new Blob([new Uint8Array([1, 2, 3, 250])], { type: "application/octet-stream" }));
                    if (!url.startsWith("blob:")) throw Error("not a blob url: " + url);
                    const response = await fetch(url);
                    const bytes = Array.from(new Uint8Array(await response.arrayBuffer())).join(",");
                    if (bytes !== "1,2,3,250") throw Error("bytes were " + bytes);
                    if (response.headers.get("content-type") !== "application/octet-stream") throw Error("content-type lost");
                    URL.revokeObjectURL(url);
                    let rejected = false;
                    try { await fetch(url); } catch (e) { rejected = true; }
                    if (!rejected) throw Error("a revoked blob url still fetched");
                    globalThis.__blob = "ok";
                })().catch(e => { globalThis.__blob = String(e); });
                "#,
            )
            .unwrap();
        tick_until_js(&engine, "globalThis.__blob !== 'pending'");
        engine.borrow_mut().eval_script("if (globalThis.__blob !== 'ok') throw Error(globalThis.__blob)").unwrap();
    }

    #[test]
    fn image_cache_evicts_the_least_recently_used_bitmap_and_reloads_it() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"
                globalThis.__src = "{base}/a.png";
                __ract_set_root(function Pic() {{
                    return Ract.createElement("img", {{ src: globalThis.__src, style: {{ width: 16, height: 16 }} }});
                }});
                "#
            ))
            .unwrap();
        // A 2x2 RGBA bitmap is 16 bytes, so this cap holds exactly one of them.
        engine.borrow().ctx.with(|q| crate::bridge_media::set_image_cache_cap(&q, 16));
        let cached = |engine: &Rc<RefCell<JsEngine>>| engine.borrow().ctx.with(|q| crate::bridge_media::image_cache_urls(&q));

        render_until(&engine, "a.png", |el| find_image(el).is_some());
        assert_eq!(cached(&engine), vec![format!("{base}/a.png")]);

        engine.borrow_mut().eval_script(r#"globalThis.__src = globalThis.__src.replace("a.png", "b.png");"#).unwrap();
        render_until(&engine, "b.png", |el| find_image(el).is_some());
        assert_eq!(cached(&engine), vec![format!("{base}/b.png")], "b.png should evict a.png under the cap");

        engine.borrow_mut().eval_script(r#"globalThis.__src = globalThis.__src.replace("b.png", "a.png");"#).unwrap();
        render_until(&engine, "a.png again", |el| find_image(el).is_some());
        assert_eq!(fetches_of(&log, "/a.png"), 2, "an evicted image reloads on next use");
        assert_eq!(fetches_of(&log, "/b.png"), 1);
    }

    #[test]
    fn remote_css_background_image_loads_through_the_shared_cache() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let css = format!(r#".bg {{ width: 16px; height: 16px; background-image: url("{base}/a.png"); }}"#);
        let engine = Rc::new(RefCell::new(JsEngine::new(&css).unwrap()));
        engine
            .borrow_mut()
            .eval_script(r#"__ract_set_root(function Box() { return Ract.createElement("div", { className: "bg" }); });"#)
            .unwrap();
        render_until(&engine, "the CSS background", |el| find_image(el).is_some());
        for _ in 0..10 {
            engine.borrow_mut().render_element(&engine).unwrap();
            engine.borrow_mut().tick();
        }
        assert_eq!(fetches_of(&log, "/a.png"), 1);
    }

    #[test]
    fn blob_url_img_decodes_its_blob_into_the_cache() {
        let png = test_png().iter().map(|b| b.to_string()).collect::<Vec<_>>().join(",");
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"
                globalThis.__src = URL.createObjectURL(new Blob([new Uint8Array([{png}])], {{ type: "image/png" }}));
                __ract_set_root(function Pic() {{
                    return Ract.createElement("img", {{ src: globalThis.__src, style: {{ width: 16, height: 16 }} }});
                }});
                "#
            ))
            .unwrap();
        render_until(&engine, "the blob image", |el| find_image(el).is_some());
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let image = find_image(&el).unwrap();
        assert_eq!((image.width, image.height), (2, 2));
    }

    #[test]
    fn remounted_img_fires_onload_again_asynchronously_from_the_cache() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"
                globalThis.__show = true;
                globalThis.__loads = 0;
                __ract_set_root(function Pic() {{
                    if (!globalThis.__show) return Ract.createElement("span", null, "gone");
                    return Ract.createElement("img", {{
                        src: "{base}/a.png",
                        style: {{ width: 16, height: 16 }},
                        onLoad: () => {{ globalThis.__loads++; }},
                    }});
                }});
                "#
            ))
            .unwrap();
        tick_until_js_with(&engine, "globalThis.__loads === 1", true);
        engine.borrow_mut().eval_script("globalThis.__show = false;").unwrap();
        engine.borrow_mut().render_element(&engine).unwrap();
        engine.borrow_mut().eval_script("globalThis.__show = true;").unwrap();
        // The render that mounts the img again queues the event, and must not fire it inside the render.
        engine.borrow_mut().render_element(&engine).unwrap();
        engine
            .borrow_mut()
            .eval_script("if (globalThis.__loads !== 1) throw Error('onLoad ran during render: ' + globalThis.__loads)")
            .unwrap();
        tick_until_js_with(&engine, "globalThis.__loads === 2", true);
        assert_eq!(fetches_of(&log, "/a.png"), 1, "the remount is served from the cache");
    }

    #[test]
    fn img_onload_reports_natural_size_and_targets_the_host() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"
                globalThis.__info = "";
                __ract_set_root(function Pic() {{
                    return Ract.createElement("img", {{
                        src: "{base}/a.png",
                        style: {{ width: 16, height: 16 }},
                        onLoad: (e) => {{
                            globalThis.__info = e.currentTarget.naturalWidth + "x" + e.currentTarget.naturalHeight
                                + ":" + e.currentTarget.complete + ":" + (e.target === e.currentTarget);
                        }},
                    }});
                }});
                "#
            ))
            .unwrap();
        render_until(&engine, "the decoded image", |el| find_image(el).is_some());
        tick_until_js(&engine, "globalThis.__info !== ''");
        engine
            .borrow_mut()
            .eval_script("if (globalThis.__info !== '2x2:true:true') throw Error(globalThis.__info)")
            .unwrap();
    }

    #[test]
    fn long_idle_does_not_refire_onload() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"
                globalThis.__loads = 0;
                __ract_set_root(function Pic() {{
                    return Ract.createElement("img", {{
                        src: "{base}/a.png",
                        style: {{ width: 16, height: 16 }},
                        onLoad: () => {{ globalThis.__loads++; }},
                    }});
                }});
                "#
            ))
            .unwrap();
        tick_until_js_with(&engine, "globalThis.__loads === 1", true);
        // Idle, past the old 1 s stale window, with renders and ticks in between.
        for _ in 0..5 {
            engine.borrow_mut().render_element(&engine).unwrap();
            engine.borrow_mut().tick();
        }
        std::thread::sleep(std::time::Duration::from_millis(1100));
        for _ in 0..5 {
            engine.borrow_mut().render_element(&engine).unwrap();
            engine.borrow_mut().tick();
        }
        engine
            .borrow_mut()
            .eval_script("if (globalThis.__loads !== 1) throw Error('onLoad ran ' + globalThis.__loads)")
            .unwrap();
    }

    /// Runs the engine as a host that sleeps does: only when `next_due` says so or another thread woke it. Returns how many
    /// ticks it took until `done` was true.
    fn sleep_until(engine: &Rc<RefCell<JsEngine>>, signal: &crate::wake::Signal, done: &str) -> usize {
        let deadline = Instant::now() + std::time::Duration::from_secs(20);
        for ticks in 0.. {
            let mut eng = engine.borrow_mut();
            let is_done = eng.ctx.with(|q| q.eval::<bool, _>(done).unwrap());
            if is_done {
                return ticks;
            }
            assert!(Instant::now() < deadline, "asleep with work to do: {done}");
            while eng.next_due().map_or(true, |due| due > Instant::now()) && Instant::now() < deadline {
                let due = eng.next_due();
                signal.wait(Some(due.map_or(deadline, |due| due.min(deadline))));
            }
            eng.tick();
            drop(eng);
            engine.borrow_mut().render_element(engine).unwrap();
        }
        unreachable!()
    }

    #[test]
    fn a_host_that_sleeps_until_next_due_misses_nothing() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        let eval = |script: &str| engine.borrow_mut().eval_script(script).unwrap();
        eval("globalThis.seen = {}; __ract_set_root(() => Ract.createElement('p', null, 'at rest'));");
        engine.borrow_mut().render_element(&engine).unwrap();
        while engine.borrow_mut().tick() {
            engine.borrow_mut().render_element(&engine).unwrap();
        }
        assert_eq!(engine.borrow_mut().next_due(), None, "an app at rest has something to run");

        let cases = [
            ("setTimeout(() => { seen.timer = true; }, 60);".to_string(), "seen.timer === true"),
            ("requestAnimationFrame(() => { seen.frame = true; });".to_string(), "seen.frame === true"),
            ("Promise.resolve().then(() => { seen.job = true; });".to_string(), "seen.job === true"),
            (format!("fetch('{base}/a.png').then(r => r.arrayBuffer()).then(b => {{ seen.fetch = b.byteLength > 0; }});"), "seen.fetch === true"),
            (format!("const i = new Image(); i.onload = () => {{ seen.image = true; }}; i.src = '{base}/b.png';"), "seen.image === true"),
            (
                "const w = new Worker('/tests/fixtures/echo-worker.js'); w.onmessage = () => { seen.worker = true; }; w.postMessage({ value: 1 });"
                    .to_string(),
                "seen.worker === true",
            ),
        ];
        // The hook that counts is set before the work starts, as a server sets its own before the app does.
        for (script, done) in cases {
            let signal = std::sync::Arc::new(crate::wake::Signal::default());
            let woken = std::sync::Arc::clone(&signal);
            on_work(move || woken.raise());
            eval(&format!("{{ {script} }}"));
            let ticks = sleep_until(&engine, &signal, done);
            assert!(ticks < 30, "{ticks} ticks for {done}");
        }
    }

    #[test]
    fn settled_images_leave_the_engine_idle() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"
                globalThis.__loads = 0;
                __ract_set_root(function Pic() {{
                    return Ract.createElement("img", {{
                        src: "{base}/a.png",
                        style: {{ width: 16, height: 16 }},
                        onLoad: () => {{ globalThis.__loads++; }},
                    }});
                }});
                "#
            ))
            .unwrap();
        // A load starts on the commit of a render, so the wait renders too.
        tick_until_js_with(&engine, "globalThis.__loads === 1", true);
        // The settle marked the frame dirty. One render clears it, and then nothing is pending.
        engine.borrow_mut().render_element(&engine).unwrap();
        for _ in 0..5 {
            assert!(!engine.borrow_mut().tick(), "an idle tick reported work");
            assert!(!engine.borrow_mut().is_dirty(), "an idle tick left the frame dirty");
        }
    }

    #[test]
    fn failed_img_retries_after_a_remount_and_not_while_mounted() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"
                globalThis.__show = true;
                globalThis.__errors = 0;
                __ract_set_root(function Pic() {{
                    if (!globalThis.__show) return Ract.createElement("span", null, "gone");
                    return Ract.createElement("img", {{
                        src: "{base}/missing.png",
                        style: {{ width: 16, height: 16 }},
                        onError: () => {{ globalThis.__errors++; }},
                    }});
                }});
                "#
            ))
            .unwrap();
        tick_until_js_with(&engine, "globalThis.__errors === 1", true);
        // Still mounted: renders must not refetch.
        for _ in 0..10 {
            engine.borrow_mut().render_element(&engine).unwrap();
            engine.borrow_mut().tick();
        }
        assert_eq!(fetches_of(&log, "/missing.png"), 1, "a failed img is not refetched while mounted");
        engine.borrow_mut().eval_script("globalThis.__show = false;").unwrap();
        engine.borrow_mut().render_element(&engine).unwrap();
        engine.borrow_mut().eval_script("globalThis.__show = true;").unwrap();
        tick_until_js_with(&engine, "globalThis.__errors === 2", true);
        assert_eq!(fetches_of(&log, "/missing.png"), 2, "a new mount retries the failed URL");
    }

    #[test]
    fn new_image_loads_fires_load_or_error_and_retries_when_its_src_is_set_again() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"
                globalThis.__events = [];
                globalThis.__img = new Image();
                __img.onload = () => __events.push("load:" + __img.naturalWidth + "x" + __img.naturalHeight + ":" + __img.complete);
                __img.onerror = () => __events.push("error:" + __img.complete);
                __img.src = "{base}/a.png";
                globalThis.__pending = __img.complete;
                "#
            ))
            .unwrap();
        engine.borrow_mut().eval_script("if (globalThis.__pending !== false) throw Error('complete before load')").unwrap();
        tick_until_js(&engine, "__events.length === 1");
        engine.borrow_mut().eval_script("if (__events[0] !== 'load:2x2:true') throw Error(__events[0])").unwrap();
        engine.borrow_mut().eval_script(&format!(r#"__img.src = "{base}/missing.png";"#)).unwrap();
        tick_until_js(&engine, "__events.length === 2");
        engine.borrow_mut().eval_script("if (__events[1] !== 'error:true') throw Error(__events[1])").unwrap();
        // Setting the same failing src again starts a new load, as a browser does.
        engine.borrow_mut().eval_script(&format!(r#"__img.src = "{base}/missing.png";"#)).unwrap();
        tick_until_js(&engine, "__events.length === 3");
        assert_eq!(fetches_of(&log, "/missing.png"), 2);
    }

    #[test]
    fn remote_video_poster_draws_its_image() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"
                __ract_set_root(function Clip() {{
                    return Ract.createElement("video", {{ poster: "{base}/a.png", style: {{ width: 16, height: 16 }} }});
                }});
                "#
            ))
            .unwrap();
        render_until(&engine, "the poster", |el| find_image(el).is_some());
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let image = find_image(&el).unwrap();
        assert_eq!((image.width, image.height), (2, 2));
    }

    #[test]
    fn click_on_a_loaded_remote_img_fires_its_onclick() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"
                globalThis.__clicks = 0;
                __ract_set_root(function Pic() {{
                    return Ract.createElement("img", {{
                        src: "{base}/a.png",
                        style: {{ width: 16, height: 16 }},
                        onClick: () => {{ globalThis.__clicks++; }},
                    }});
                }});
                "#
            ))
            .unwrap();
        render_until(&engine, "the decoded image", |el| find_image(el).is_some());
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let on_click = find_image(&el).unwrap().on_click.expect("a loaded img keeps its onClick");
        on_click();
        engine
            .borrow_mut()
            .eval_script("if (globalThis.__clicks !== 1) throw Error('clicks ' + globalThis.__clicks)")
            .unwrap();
    }

    #[test]
    fn remote_svg_rasterizes_at_its_drawn_size() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"
                __ract_set_root(function Icon() {{
                    return Ract.createElement("img", {{ src: "{base}/a.svg", style: {{ width: 40, height: 20 }} }});
                }});
                "#
            ))
            .unwrap();
        render_until(&engine, "the svg", |el| find_image(el).is_some());
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let image = find_image(&el).unwrap();
        // A 40x20 box draws at twice its pixel size, as the data-URI SVG path does.
        assert_eq!((image.width, image.height), (80, 40));
    }

    #[test]
    fn filled_svg_icon_draws_in_its_text_colour_without_an_outline() {
        // Element's dropdown chevron: a path with no fill of its own, under fill="currentColor" and no stroke.
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(
                r#"
                __ract_set_root(function Chevron() {
                    return Ract.createElement("svg", { viewBox: "0 0 24 24", width: 18, height: 18, fill: "currentColor",
                        style: { color: "rgb(101, 109, 119)" } },
                        Ract.createElement("path", { d: "M12 14.95q-.2 0-.375-.062a.9.9 0 0 1-.325-.213l-4.6-4.6a.95.95 0 0 1-.275-.7q0-.425.275-.7a.95.95 0 0 1 .7-.275q.425 0 .7.275l3.9 3.9 3.9-3.9a.95.95 0 0 1 .7-.275q.425 0 .7.275a.95.95 0 0 1 .275.7.95.95 0 0 1-.275.7l-4.6 4.6q-.15.15-.325.212a1.1 1.1 0 0 1-.375.063" }));
                });
                "#,
            )
            .unwrap();
        render_until(&engine, "the chevron", |el| find_image(el).is_some());
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let image = find_image(&el).unwrap();
        let opaque: Vec<[u8; 3]> = image.rgba.chunks_exact(4).filter(|p| p[3] == 255).map(|p| [p[0], p[1], p[2]]).collect();
        assert!(!opaque.is_empty(), "the chevron has solid ink");
        assert!(opaque.iter().all(|p| *p == [101, 109, 119]), "solid ink is the text colour, not black or an outline");
        let inked = image.rgba.chunks_exact(4).filter(|p| p[3] > 0).count();
        assert!(inked * 10 < (image.width * image.height) as usize, "a chevron covers under a tenth of its box: {inked} pixels");
    }

    #[test]
    fn a_percentage_sized_svg_takes_its_box_and_does_not_size_it() {
        // Bruno's button icon: a 14px span whose 14px svg is set to fill it.
        let css = ".icon { display: flex; width: 14px; height: 14px; } .icon svg { width: 100%; height: 100%; }";
        let engine = Rc::new(RefCell::new(JsEngine::new(css).unwrap()));
        engine
            .borrow_mut()
            .eval_script(
                r#"
                __ract_set_root(function Icon() {
                    return Ract.createElement("span", { className: "icon" },
                        Ract.createElement("svg", { viewBox: "0 0 24 24", width: 14, height: 14 },
                            Ract.createElement("path", { d: "M4 12h16M12 4v16" })));
                });
                "#,
            )
            .unwrap();
        render_until(&engine, "the icon", |el| find_image(el).is_some());
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        fn find_box(el: &Element) -> Option<&aura_core::Style> {
            match el {
                Element::Div { style, children, .. } if matches!(children.as_slice(), [Element::Image(_)]) => Some(style),
                Element::Div { children, .. } | Element::Fragment(children) => children.iter().find_map(find_box),
                _ => None,
            }
        }
        let style = find_box(&el).expect("the span holds the image");
        assert_eq!((style.width, style.min_width), (aura_core::Val::Px(14.0), aura_core::Val::Auto));
        let image = find_image(&el).unwrap();
        assert_eq!(image.width, image.height, "the bitmap has the icon's shape, not the viewport's");
    }

    /// The style of the first text run that reads `text` in a render tree.
    fn text_style(el: &Element, text: &str) -> Option<aura_core::Style> {
        match el {
            Element::Span { style, text: t } if t == text => Some(style.clone()),
            Element::Div { children, .. } | Element::Button { children, .. } | Element::Fragment(children) => {
                children.iter().find_map(|c| text_style(c, text))
            }
            Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) | Element::Background(inner, _) => text_style(inner, text),
            _ => None,
        }
    }

    #[test]
    fn text_takes_its_ancestors_font_weight_unless_its_own_is_set() {
        // Element's language menu: an option's text has no weight of its own, so it reads the select's semibold.
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(
                r#"
                __ract_set_root(function Menu() {
                    return Ract.createElement("div", { style: { fontWeight: 600 } },
                        Ract.createElement("div", null, "Cymraeg"),
                        Ract.createElement("div", { style: { fontWeight: 400 } }, "Deutsch"));
                });
                "#,
            )
            .unwrap();
        render_until(&engine, "the menu", |el| text_style(el, "Cymraeg").is_some());
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        assert_eq!(text_style(&el, "Cymraeg").unwrap().font_weight, 600);
        assert_eq!(text_style(&el, "Deutsch").unwrap().font_weight, 400);
    }

    #[test]
    fn data_uri_img_decodes_once_across_renders() {
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(
                r##"
                __ract_set_root(function Pic() {
                    const svg = '<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2"><rect width="2" height="2" fill="#c81e1e"/></svg>';
                    return Ract.createElement("img", { src: "data:image/svg+xml," + encodeURIComponent(svg), style: { width: 16, height: 16 } });
                });
                "##,
            )
            .unwrap();
        // Other tests may share this thread, so the count is read before the first render, not assumed to start at 0.
        let before = crate::bridge_media::DECODES.with(|count| count.get());
        for _ in 0..5 {
            let el = engine.borrow_mut().render_element(&engine).unwrap();
            assert!(find_image(&el).is_some(), "the data image draws on every render");
            engine.borrow_mut().tick();
        }
        assert_eq!(crate::bridge_media::DECODES.with(|count| count.get()) - before, 1);
    }

    #[test]
    fn public_background_decodes_once_and_is_never_fetched() {
        let dir = public_test_dir("public_background");
        std::fs::write(dir.join("pic.png"), test_png()).unwrap();
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine.borrow_mut().state.borrow_mut().public_dir = Some(dir.clone());
        engine
            .borrow_mut()
            .eval_script(
                r#"
                globalThis.__misses = 0;
                const miss = globalThis.__ract_image_miss;
                globalThis.__ract_image_miss = (...args) => { globalThis.__misses++; return miss(...args); };
                __ract_set_root(function Box() {
                    return Ract.createElement("div", { style: { width: 16, height: 16, backgroundImage: "url(/pic.png)" } });
                });
                "#,
            )
            .unwrap();
        let before = crate::bridge_media::DECODES.with(|count| count.get());
        for _ in 0..5 {
            let el = engine.borrow_mut().render_element(&engine).unwrap();
            let image = find_image(&el).expect("the public background draws on every render");
            assert_eq!((image.width, image.height), (2, 2));
            engine.borrow_mut().tick();
        }
        assert_eq!(crate::bridge_media::DECODES.with(|count| count.get()) - before, 1);
        engine
            .borrow_mut()
            .eval_script(r#"if (globalThis.__misses !== 0) throw Error("the public background asked the loader " + globalThis.__misses + " times");"#)
            .unwrap();
    }

    /// A unique directory for a test's public files. A test points its engine at it through `public_dir`, not the process
    /// environment, so tests that run in parallel do not see each other's directory.
    fn public_test_dir(name: &str) -> PublicTestDir {
        let dir = std::env::temp_dir().join(format!("ract_{name}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        PublicTestDir(dir)
    }

    /// The directory, deleted when its test is done with it, a panic included.
    struct PublicTestDir(std::path::PathBuf);

    impl std::ops::Deref for PublicTestDir {
        type Target = std::path::PathBuf;

        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl Drop for PublicTestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn public_img_decodes_once_and_shows_its_edits() {
        let dir = public_test_dir("public_img");
        std::fs::write(dir.join("pic.png"), test_png()).unwrap();
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine.borrow_mut().state.borrow_mut().public_dir = Some(dir.clone());
        engine
            .borrow_mut()
            .eval_script(r#"globalThis.__src = "/pic.png"; __ract_set_root(function Pic() { return Ract.createElement("img", { src: globalThis.__src, style: { width: 16, height: 16 } }); });"#)
            .unwrap();
        let before = crate::bridge_media::DECODES.with(|count| count.get());
        for _ in 0..5 {
            let el = engine.borrow_mut().render_element(&engine).unwrap();
            let image = find_image(&el).expect("the public image draws on every render");
            assert_eq!((image.width, image.height), (2, 2));
            engine.borrow_mut().tick();
        }
        assert_eq!(crate::bridge_media::DECODES.with(|count| count.get()) - before, 1);
        // An edit that keeps the file's length and changes only its fill, with a later mtime, must show on the next
        // render. Only the mtime in the key tells the two versions apart.
        let tint = dir.join("tint.svg");
        let red = r##"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2"><rect width="2" height="2" fill="#c81e1e"/></svg>"##;
        let green = r##"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2"><rect width="2" height="2" fill="#1ec81e"/></svg>"##;
        let tint_before = crate::bridge_media::DECODES.with(|count| count.get());
        std::fs::write(&tint, red).unwrap();
        engine.borrow_mut().eval_script(r#"globalThis.__src = "/tint.svg";"#).unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let first = find_image(&el).expect("the tinted image draws");
        assert_eq!(&first.rgba[..3], &[200, 30, 30]);
        std::fs::write(&tint, green).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&tint)
            .unwrap()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3600))
            .unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let second = find_image(&el).expect("the edited image draws");
        assert_eq!(&second.rgba[..3], &[30, 200, 30], "a same-length edit shows, because its mtime is in the key");
        assert_eq!(crate::bridge_media::DECODES.with(|count| count.get()) - tint_before, 2);
    }

    #[test]
    fn public_img_decodes_once_and_never_fetches() {
        let dir = public_test_dir("public_img_fetch");
        std::fs::write(dir.join("pic.png"), test_png()).unwrap();
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine.borrow_mut().state.borrow_mut().public_dir = Some(dir.clone());
        // The loader calls global fetch for each source it does not hold, so the wrapper counts those calls.
        engine
            .borrow_mut()
            .eval_script(
                r#"
                globalThis.__fetches = 0;
                globalThis.__loads = 0;
                globalThis.__errors = 0;
                const realFetch = globalThis.fetch;
                globalThis.fetch = function (...args) { globalThis.__fetches++; return realFetch.apply(this, args); };
                __ract_set_root(function Pic() {
                    return Ract.createElement("img", {
                        src: "/pic.png",
                        style: { width: 16, height: 16 },
                        onLoad: () => { globalThis.__loads++; },
                        onError: () => { globalThis.__errors++; },
                    });
                });
                "#,
            )
            .unwrap();
        let before = crate::bridge_media::DECODES.with(|count| count.get());
        render_until(&engine, "the public image", |el| find_image(el).is_some());
        tick_until_js(&engine, "globalThis.__loads + globalThis.__errors > 0");
        for _ in 0..5 {
            let el = engine.borrow_mut().render_element(&engine).unwrap();
            let image = find_image(&el).expect("the public image draws on every render");
            assert_eq!((image.width, image.height), (2, 2));
            engine.borrow_mut().tick();
        }
        engine
            .borrow_mut()
            .eval_script("if (globalThis.__fetches !== 0 || globalThis.__loads !== 1 || globalThis.__errors !== 0) throw Error('fetches ' + globalThis.__fetches + ' loads ' + globalThis.__loads + ' errors ' + globalThis.__errors)")
            .unwrap();
        assert_eq!(crate::bridge_media::DECODES.with(|count| count.get()) - before, 1);
    }

    #[test]
    fn broken_public_img_fires_onerror_without_fetching() {
        let dir = public_test_dir("public_img_broken");
        std::fs::write(dir.join("broken.png"), b"not an image").unwrap();
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine.borrow_mut().state.borrow_mut().public_dir = Some(dir.clone());
        engine
            .borrow_mut()
            .eval_script(
                r#"
                globalThis.__fetches = 0;
                globalThis.__loads = 0;
                globalThis.__errors = 0;
                const realFetch = globalThis.fetch;
                globalThis.fetch = function (...args) { globalThis.__fetches++; return realFetch.apply(this, args); };
                __ract_set_root(function Pic() {
                    return Ract.createElement("img", {
                        src: "/broken.png",
                        style: { width: 16, height: 16 },
                        onLoad: () => { globalThis.__loads++; },
                        onError: () => { globalThis.__errors++; },
                    });
                });
                "#,
            )
            .unwrap();
        let before = crate::bridge_media::DECODES.with(|count| count.get());
        engine.borrow_mut().render_element(&engine).unwrap();
        tick_until_js(&engine, "globalThis.__errors > 0");
        for _ in 0..5 {
            let el = engine.borrow_mut().render_element(&engine).unwrap();
            assert!(find_image(&el).is_none(), "a broken public image stays empty");
            engine.borrow_mut().tick();
        }
        engine
            .borrow_mut()
            .eval_script("if (globalThis.__fetches !== 0 || globalThis.__loads !== 0 || globalThis.__errors !== 1) throw Error('fetches ' + globalThis.__fetches + ' loads ' + globalThis.__loads + ' errors ' + globalThis.__errors)")
            .unwrap();
        assert_eq!(crate::bridge_media::DECODES.with(|count| count.get()) - before, 1);
    }

    #[test]
    fn css_background_data_uri_decodes_once_across_renders() {
        let css = r#".bg { width: 16px; height: 16px; background-image: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='2' height='2'%3E%3Crect width='2' height='2' fill='%23c81e1e'/%3E%3C/svg%3E"); }"#;
        let engine = Rc::new(RefCell::new(JsEngine::new(css).unwrap()));
        engine
            .borrow_mut()
            .eval_script(r#"__ract_set_root(function Box() { return Ract.createElement("div", { className: "bg" }); });"#)
            .unwrap();
        let before = crate::bridge_media::DECODES.with(|count| count.get());
        for _ in 0..5 {
            let el = engine.borrow_mut().render_element(&engine).unwrap();
            assert!(find_image(&el).is_some(), "the background draws on every render");
            engine.borrow_mut().tick();
        }
        assert_eq!(crate::bridge_media::DECODES.with(|count| count.get()) - before, 1);
    }

    #[test]
    fn broken_data_uri_decodes_once_across_renders() {
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(r##"__ract_set_root(function Pic() { return Ract.createElement("img", { src: "data:image/png;base64,!!not base64", style: { width: 16, height: 16 } }); });"##)
            .unwrap();
        let before = crate::bridge_media::DECODES.with(|count| count.get());
        for _ in 0..5 {
            let el = engine.borrow_mut().render_element(&engine).unwrap();
            assert!(find_image(&el).is_none(), "a broken data: image draws nothing");
            engine.borrow_mut().tick();
        }
        assert_eq!(crate::bridge_media::DECODES.with(|count| count.get()) - before, 1);
    }

    #[test]
    fn onerror_src_write_loads_the_fallback() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"
                globalThis.__loads = 0;
                globalThis.__errors = 0;
                __ract_set_root(function Avatar() {{
                    return Ract.createElement("img", {{
                        src: "{base}/missing.png",
                        style: {{ width: 16, height: 16 }},
                        onLoad: () => {{ globalThis.__loads++; }},
                        onError: (e) => {{
                            globalThis.__errors++;
                            // The avatar fallback: the first failure swaps in a good image.
                            e.currentTarget.src = "{base}/a.png";
                        }},
                    }});
                }});
                "#
            ))
            .unwrap();
        tick_until_js_with(&engine, "globalThis.__loads === 1", true);
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        assert!(find_image(&el).is_some(), "the fallback is drawn");
        engine
            .borrow_mut()
            .eval_script("if (globalThis.__errors !== 1 || globalThis.__loads !== 1) throw Error('errors ' + globalThis.__errors + ' loads ' + globalThis.__loads)")
            .unwrap();
    }

    #[test]
    fn a_fallback_that_also_fails_stops_after_two_errors() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"
                globalThis.__errors = 0;
                __ract_set_root(function Avatar() {{
                    return Ract.createElement("img", {{
                        src: "{base}/missing.png",
                        style: {{ width: 16, height: 16 }},
                        // No guard: every failure sets the same fallback, which is a no-op after the first swap.
                        onError: (e) => {{ globalThis.__errors++; e.currentTarget.src = "{base}/missing2.png"; }},
                    }});
                }});
                "#
            ))
            .unwrap();
        tick_until_js_with(&engine, "globalThis.__errors === 2", true);
        for _ in 0..20 {
            engine.borrow_mut().render_element(&engine).unwrap();
            engine.borrow_mut().tick();
        }
        engine
            .borrow_mut()
            .eval_script("if (globalThis.__errors !== 2) throw Error('errors ' + globalThis.__errors)")
            .unwrap();
        assert_eq!(fetches_of(&log, "/missing.png"), 1);
        assert_eq!(fetches_of(&log, "/missing2.png"), 1);
    }

    #[test]
    fn remote_svg_background_draws_at_its_intrinsic_size() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let css = format!(r#".bg {{ width: 40px; height: 20px; background-image: url("{base}/a.svg"); }}"#);
        let engine = Rc::new(RefCell::new(JsEngine::new(&css).unwrap()));
        engine
            .borrow_mut()
            .eval_script(r#"__ract_set_root(function Box() { return Ract.createElement("div", { className: "bg" }); });"#)
            .unwrap();
        render_until(&engine, "the svg background", |el| find_image(el).is_some());
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let image = find_image(&el).unwrap();
        // A background paints the bitmap at its own size, so the 2x2 SVG stays 2x2 inside the 40x20 box.
        assert_eq!((image.width, image.height), (2, 2));
    }

    #[test]
    fn error_handler_reads_the_failed_src_from_its_target() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"
                globalThis.__seen = null;
                __ract_set_root(function Pic() {{
                    return Ract.createElement("img", {{
                        src: "{base}/missing.png",
                        style: {{ width: 16, height: 16 }},
                        onError: (e) => {{ globalThis.__seen = e.currentTarget.src; }},
                    }});
                }});
                "#
            ))
            .unwrap();
        tick_until_js_with(&engine, "globalThis.__seen !== null", true);
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"if (globalThis.__seen !== "{base}/missing.png") throw Error('src ' + globalThis.__seen)"#
            ))
            .unwrap();
    }

    #[test]
    fn click_on_a_data_uri_img_fires_its_onclick() {
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(
                r##"
                globalThis.__clicks = 0;
                __ract_set_root(function Pic() {
                    const svg = '<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2"><rect width="2" height="2" fill="#c81e1e"/></svg>';
                    return Ract.createElement("img", {
                        src: "data:image/svg+xml," + encodeURIComponent(svg),
                        style: { width: 16, height: 16 },
                        onClick: () => { globalThis.__clicks++; },
                    });
                });
                "##,
            )
            .unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let on_click = find_image(&el).unwrap().on_click.expect("a data-URI img keeps its onClick");
        on_click();
        engine
            .borrow_mut()
            .eval_script("if (globalThis.__clicks !== 1) throw Error('clicks ' + globalThis.__clicks)")
            .unwrap();
    }

    #[test]
    fn images_drawn_together_stay_cached_over_the_cap() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let base = start_image_fixture(std::sync::Arc::clone(&log));
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine
            .borrow_mut()
            .eval_script(&format!(
                r#"
                __ract_set_root(function Pair() {{
                    return Ract.createElement("div", null,
                        Ract.createElement("img", {{ src: "{base}/a.png", style: {{ width: 16, height: 16 }} }}),
                        Ract.createElement("img", {{ src: "{base}/b.png", style: {{ width: 16, height: 16 }} }}));
                }});
                "#
            ))
            .unwrap();
        // A 2x2 RGBA bitmap is 16 bytes, so this cap holds one of the two images.
        engine.borrow().ctx.with(|q| crate::bridge_media::set_image_cache_cap(&q, 16));
        let cached = |engine: &Rc<RefCell<JsEngine>>| engine.borrow().ctx.with(|q| crate::bridge_media::image_cache_urls(&q).len());
        for _ in 0..800 {
            engine.borrow_mut().render_element(&engine).unwrap();
            engine.borrow_mut().tick();
            if cached(&engine) == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(cached(&engine), 2, "both images load");
        // Drawn every frame, so neither is an eviction candidate, even though the total is over the cap.
        for _ in 0..30 {
            engine.borrow_mut().render_element(&engine).unwrap();
            engine.borrow_mut().tick();
        }
        assert_eq!(fetches_of(&log, "/a.png"), 1, "a drawn image is never evicted and refetched");
        assert_eq!(fetches_of(&log, "/b.png"), 1, "a drawn image is never evicted and refetched");
        assert_eq!(cached(&engine), 2);
    }

    #[test]
    fn an_empty_string_child_makes_no_text_node() {
        // `cond && x` renders "" when cond is "", and React makes no text node for it, so it takes no line.
        let js = r#"
            function App() {
                return Ract.createElement(Ract.View, null, "",
                    Ract.createElement("div", null, "Be in your element"));
            }
            __ract_set_root(App);
        "#;
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine.borrow_mut().eval_script(js).unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let Element::Div { children, .. } = el else {
            panic!("expected the view as a Div");
        };
        let empty = children.iter().filter(|c| matches!(c, Element::Span { text, .. } if text.is_empty())).count();
        assert_eq!(empty, 0, "an empty string is no text node, so it lays out no line");
        assert!(children.iter().any(|c| matches!(c, Element::Div { .. })), "the element after it still renders");
    }

    #[test]
    fn an_empty_string_between_text_and_a_link_keeps_one_paragraph() {
        // `cond && x` renders "" when cond is "": it adds no run, so the paragraph reads as it does without it.
        let js = r#"
            function App() {
                return Ract.createElement(
                    Ract.View, null,
                    Ract.createElement("p", null,
                        "Read ", "",
                        Ract.createElement("a", { href: "https://example.com/" }, "the docs"),
                        " now")
                );
            }
            __ract_set_root(App);
        "#;
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine.borrow_mut().eval_script(js).unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let Element::Div { children, .. } = el else {
            panic!("expected the view as a Div");
        };
        let Element::Paragraph { runs, .. } = &children[0] else {
            panic!("expected the paragraph");
        };
        let text: String = runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(text, "Read the docs now", "the empty string adds no run and splits no paragraph");
    }

    #[test]
    fn an_inline_font_size_scales_the_em_margin_of_its_own_box() {
        // The user-agent sheet gives h1 a 0.67em margin; the inline 40px is the size that margin scales by.
        let js = r#"
            function App() {
                return Ract.createElement(Ract.View, null,
                    Ract.createElement("h1", { style: { fontSize: 40 } }, "Connect to a server"));
            }
            __ract_set_root(App);
        "#;
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine.borrow_mut().eval_script(js).unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let Element::Div { children, .. } = el else {
            panic!("expected the view as a Div");
        };
        // A text-only heading is a span or a paragraph, a heading with other children a div, and any may sit in a fragment.
        fn box_style(el: &Element) -> Option<&aura_layout::Style> {
            match el {
                Element::Div { style, .. } | Element::Paragraph { style, .. } | Element::Span { style, .. } => Some(style),
                Element::Fragment(items) => items.iter().find_map(box_style),
                Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) => box_style(inner),
                _ => None,
            }
        }
        let style = box_style(&children[0]).expect("the heading is a box");
        assert_eq!(style.font_size, 40.0);
        assert_eq!(style.margin.top, aura_layout::Val::Px(0.67 * 40.0), "0.67em of the inline 40px, not of the sheet's 26px");
    }

    #[test]
    fn a_text_node_takes_the_line_height_of_its_block() {
        let js = r#"
            function App() {
                return Ract.createElement(Ract.View, null,
                    Ract.createElement("div", { style: { fontSize: 24, lineHeight: 1.25 } }, "Be in your element"));
            }
            __ract_set_root(App);
        "#;
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine.borrow_mut().eval_script(js).unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let Element::Div { children, .. } = el else {
            panic!("expected the view as a Div");
        };
        let Element::Div { children: block, .. } = &children[0] else {
            panic!("expected the block as a Div");
        };
        let Element::Span { style, .. } = &block[0] else {
            panic!("expected the text as a span");
        };
        assert_eq!(style.line_height, 1.25, "a text node inherits its block's line height, as a browser does");
    }

    #[test]
    fn a_nested_box_inherits_the_line_height_of_its_ancestor() {
        let js = r#"
            function App() {
                return Ract.createElement(Ract.View, null,
                    Ract.createElement("div", { style: { fontSize: 24, lineHeight: 1.25 } },
                        Ract.createElement("div", null, "Be in your element")));
            }
            __ract_set_root(App);
        "#;
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine.borrow_mut().eval_script(js).unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let Element::Div { children, .. } = el else {
            panic!("expected the view as a Div");
        };
        let Element::Div { children: block, .. } = &children[0] else {
            panic!("expected the block as a Div");
        };
        let Element::Div { style, children: inner, .. } = &block[0] else {
            panic!("expected the nested box as a Div");
        };
        assert_eq!(style.line_height, 1.25, "a box inherits its ancestor's line height, as a browser does");
        let Element::Span { style, .. } = &inner[0] else {
            panic!("expected the text as a span");
        };
        assert_eq!(style.line_height, 1.25, "the text under a nested box keeps the line height too");
    }

    #[test]
    fn a_normal_line_height_is_inherited_as_normal_so_a_smaller_box_takes_its_own_leading() {
        let js = r#"
            function App() {
                return Ract.createElement(Ract.View, null,
                    Ract.createElement("div", { style: { fontSize: 24, lineHeight: "normal" } },
                        Ract.createElement("div", { style: { fontSize: 13 } }, "Be in your element")));
            }
            __ract_set_root(App);
        "#;
        let engine = Rc::new(RefCell::new(JsEngine::new("").unwrap()));
        engine.borrow_mut().eval_script(js).unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let Element::Div { children, .. } = el else {
            panic!("expected the view as a Div");
        };
        let Element::Div { children: block, .. } = &children[0] else {
            panic!("expected the block as a Div");
        };
        let Element::Div { style, .. } = &block[0] else {
            panic!("expected the nested box as a Div");
        };
        assert_eq!(style.font_size, 13.0);
        assert_eq!(style.line_height, aura_layout::LINE_HEIGHT_NORMAL, "normal is inherited as normal, resolved against the box's own font");
    }
}
