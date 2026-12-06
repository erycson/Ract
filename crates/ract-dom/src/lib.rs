//! Phase 3: Pure React DOM compatibility layer for migrating React/Tauri apps to Ract without WebView.

use std::cell::RefCell;
use std::rc::Rc;

use aura_core::{runner::run_app_with_viewport, Element, WindowConfig};
pub use ract_js::{JsEngine, NativeValue};

pub fn create_react_engine(css_source: &str, js_source: &str) -> Result<Rc<RefCell<JsEngine>>, String> {
    create_react_engine_with_filename(css_source, js_source, "app.js")
}

pub fn create_react_engine_with_filename(
    css_source: &str,
    source: &str,
    filename: &str,
) -> Result<Rc<RefCell<JsEngine>>, String> {
    let config = WindowConfig::default();
    create_engine(css_source, source, filename, &config)
}

fn bytecode_cache_path(source: &str, filename: &str) -> Option<std::path::PathBuf> {
    if source.len() < 64 * 1024 {
        return None;
    }
    if std::env::var_os("RACT_BYTECODE_CACHE").is_some_and(|v| v == "0") {
        return None;
    }
    let dir = std::env::var_os("RACT_CACHE_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(|p| std::path::PathBuf::from(p).join("ract").join("bytecode-cache"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("ract-bytecode-cache"));
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in source.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    let stem: String = filename
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    Some(dir.join(format!("{h:016x}_{stem}.qbc")))
}

fn css_cache_path(css_source: &str) -> Option<std::path::PathBuf> {
    if css_source.len() < 16 * 1024 {
        return None;
    }
    if std::env::var_os("RACT_CSS_CACHE").is_some_and(|v| v == "0") {
        return None;
    }
    let dir = std::env::var_os("RACT_CACHE_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(|p| std::path::PathBuf::from(p).join("ract").join("css-cache"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("ract-css-cache"));
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in css_source.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    Some(dir.join(format!("{h:016x}.rcss")))
}

fn create_engine(
    css_source: &str,
    source: &str,
    filename: &str,
    config: &WindowConfig,
) -> Result<Rc<RefCell<JsEngine>>, String> {
    let css_cache = css_cache_path(css_source);
    let (mut engine, css_hit) = JsEngine::new_with_css_cache(css_source, css_cache.as_deref())?;
    engine.eval_script(include_str!("dom_shim.js"))?;
    set_viewport(&mut engine, f64::from(config.width), f64::from(config.height), 1.0)?;
    let debug = std::env::var_os("RACT_DEBUG").is_some();
    if debug {
        eprintln!(
            "[RACT_DEBUG][SCRIPT_START] {filename} ({} bytes, css_cache={})",
            source.len(),
            if css_hit { "HIT" } else { "MISS" }
        );
    }
    let cache_path = bytecode_cache_path(source, filename);
    let hit = engine.eval_source_cached(source, filename, cache_path.as_deref())?;
    if debug {
        eprintln!("[RACT_DEBUG][SCRIPT_READY] {filename} (bytecode_cache={})", if hit { "HIT" } else { "MISS" });
    }
    Ok(Rc::new(RefCell::new(engine)))
}

fn set_viewport(engine: &mut JsEngine, width: f64, height: f64, scale: f64) -> Result<(), String> {
    engine.eval_script(&format!("__ract_set_viewport({width}, {height}, {scale})"))
}

fn load_font_face_bytes(src: &str) -> Option<Vec<u8>> {
    if src.starts_with("http://") || src.starts_with("https://") || src.starts_with("data:") {
        return None;
    }
    let rel = src.split(['?', '#']).next().unwrap_or("").trim_start_matches('/');
    if rel.is_empty() {
        return None;
    }
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(base) = std::env::var("RACT_PUBLIC_DIR") {
        let bp = std::path::PathBuf::from(base);
        if let Some(parent) = bp.parent() {
            roots.push(parent.join("dist-ract"));
            roots.push(parent.join("dist"));
            roots.push(parent.join("public"));
        }
        roots.push(bp.join("dist-ract"));
        roots.push(bp.join("dist"));
        roots.push(bp.join("public"));
        roots.push(bp);
    }
    for arg in std::env::args().skip(1).take(2) {
        if let Ok(canon) = std::fs::canonicalize(arg) {
            if let Some(dir) = canon.parent() {
                roots.push(dir.to_path_buf());
            }
        }
    }
    for root in roots {
        let p = root.join(rel);
        if let Ok(bytes) = std::fs::read(&p) {
            return Some(bytes);
        }
    }
    None
}

pub fn run_react_app(config: WindowConfig, css_source: &str, js_source: &str) -> Result<(), String> {
    run_react_tsx_app(config, css_source, js_source, "app.js")
}

pub fn run_react_app_owned(
    config: WindowConfig,
    css_source: String,
    js_source: String,
) -> Result<(), String> {
    run_react_tsx_app_owned(config, css_source, js_source, "app.js")
}

pub fn run_react_app_with_setup(
    config: WindowConfig,
    css_source: String,
    js_source: String,
    setup: impl FnOnce(&mut JsEngine) -> Result<(), String>,
) -> Result<(), String> {
    run_react_tsx_app_with_setup(config, css_source, js_source, "app.js", setup)
}

pub fn run_react_tsx_app(
    config: WindowConfig,
    css_source: &str,
    source: &str,
    filename: &str,
) -> Result<(), String> {
    let engine_rc = create_engine(css_source, source, filename, &config)?;
    run_engine_loop(config, engine_rc)
}

pub fn run_react_tsx_app_owned(
    config: WindowConfig,
    css_source: String,
    source: String,
    filename: &str,
) -> Result<(), String> {
    let engine_rc = create_engine(&css_source, &source, filename, &config)?;
    drop(css_source);
    drop(source);
    #[cfg(windows)]
    {
        extern "C" {
            fn _heapmin() -> i32;
        }
        unsafe {
            _heapmin();
        }
    }
    run_engine_loop(config, engine_rc)
}

pub fn run_react_tsx_app_with_setup(
    config: WindowConfig,
    css_source: String,
    source: String,
    filename: &str,
    setup: impl FnOnce(&mut JsEngine) -> Result<(), String>,
) -> Result<(), String> {
    let css_cache = css_cache_path(&css_source);
    let (mut engine, _css_hit) = JsEngine::new_with_css_cache(&css_source, css_cache.as_deref())?;
    engine.eval_script(include_str!("dom_shim.js"))?;
    set_viewport(&mut engine, f64::from(config.width), f64::from(config.height), 1.0)?;
    setup(&mut engine)?;
    let cache_path = bytecode_cache_path(&source, filename);
    engine.eval_source_cached(&source, filename, cache_path.as_deref())?;
    drop(css_source);
    drop(source);
    #[cfg(windows)]
    {
        extern "C" {
            fn _heapmin() -> i32;
        }
        unsafe {
            _heapmin();
        }
    }
    run_engine_loop(config, Rc::new(RefCell::new(engine)))
}

fn run_engine_loop(
    mut config: WindowConfig,
    engine_rc: Rc<RefCell<JsEngine>>,
) -> Result<(), String> {
    {
        let eng = engine_rc.borrow();
        let mut seen_fonts = std::collections::HashSet::new();
        let mut seen_faces = std::collections::HashSet::new();
        for ff in &eng.stylesheet.font_faces {
            if !seen_fonts.insert(ff.src.clone()) {
                continue;
            }
            let stem = ff.src.rsplit_once('.').map(|(s, _)| s).unwrap_or(&ff.src);
            let face_key = (ff.family.to_lowercase(), stem.to_string());
            if seen_faces.contains(&face_key) && !ff.src.ends_with(".woff2") {
                continue;
            }
            if let Some(bytes) = load_font_face_bytes(&ff.src) {
                seen_faces.insert(face_key);
                if std::env::var_os("RACT_DEBUG").is_some() {
                    eprintln!("[RACT_DEBUG][FONT] @font-face '{}' loaded {} bytes from {}", ff.family, bytes.len(), ff.src);
                }
                config.custom_fonts.push(bytes);
            } else if std::env::var_os("RACT_DEBUG").is_some() {
                eprintln!("[RACT_DEBUG][FONT] @font-face '{}' NOT found: {}", ff.family, ff.src);
            }
        }
        if config.sans_serif_family.is_none() {
            config.sans_serif_family = eng.stylesheet.primary_font_family.clone();
        }
    }
    let tick_eng = Rc::clone(&engine_rc);

    let mut viewport = (f64::from(config.width), f64::from(config.height), 1.0);
    let mut cached_element: Option<Element> = None;
    run_app_with_viewport(
        config,
        move || tick_eng.borrow_mut().tick(),
        move |_cx, width, height, scale| {
            let eng = Rc::clone(&engine_rc);
            let mut borrowed = eng.borrow_mut();
            let vp_changed = viewport != (width, height, scale);
            if vp_changed {
                viewport = (width, height, scale);
                if let Err(err) = set_viewport(&mut borrowed, width, height, scale) {
                    eprintln!("Ract viewport error: {err}");
                }
            }
            if !vp_changed && !borrowed.is_dirty() {
                if let Some(ref cached) = cached_element {
                    return cached.clone();
                }
            }
            let el = borrowed
                .render_element(&engine_rc)
                .unwrap_or_else(|err| {
                    eprintln!("Ract DOM render error: {err}");
                    Element::Fragment(Vec::new())
                });
            cached_element = Some(el.clone());
            el
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn application_callbacks_keep_their_lexical_receiver() {
        let engine = create_react_engine("", r#"
            class Receiver {
                read() {
                    return [1].map(x => [x].map(y => this === receiver && y))[0][0];
                }
                readBlock() {
                    return (() => { "use strict"; return (() => this)(); })();
                }
            }
            const receiver = new Receiver();
            if (receiver.read() !== 1 || receiver.readBlock() !== receiver) {
                throw Error("A nested arrow lost its lexical receiver");
            }
            if (!(document instanceof Document) || !(window instanceof Window)) {
                throw Error("Browser globals failed their interface checks");
            }
        "#);
        assert!(engine.is_ok(), "{}", engine.err().unwrap_or_default());
    }

    #[test]
    fn host_refs_observe_native_parent_geometry() {
        let engine = create_react_engine("", r#"
            const child = React.createRef();
            let measured;
            function App() {
                React.useLayoutEffect(() => {
                    const observer = new ResizeObserver(([entry]) => {
                        measured = [entry.target === child.current.parentElement,
                            entry.target.getBoundingClientRect().width, entry.contentRect.height];
                    });
                    observer.observe(child.current.parentElement);
                    return () => observer.disconnect();
                }, []);
                return React.createElement("div", null, React.createElement("div", { ref: child }));
            }
            ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
        "#).unwrap();
        let Element::Measured(_, on_layout) = engine.borrow_mut().render_element(&engine).unwrap()
        else {
            panic!("Expected a measured parent");
        };
        let layout = aura_core::element::LayoutBox {
            rect: aura_core::ComputedRect { x: 12.0, y: 18.0, width: 420.0, height: 90.0 },
            padding: [5.0, 0.0, 8.0, 0.0],
            border: [1.0; 4],
        };
        on_layout(layout);
        let mut js = engine.borrow_mut();
        js.tick();
        js.eval_script(r#"
            if (String(measured) !== "true,420,75") throw Error("Incorrect resize notification");
            globalThis.__ract_dirty = false;
        "#).unwrap();
        drop(js);
        on_layout(layout);
        assert!(!engine.borrow_mut().tick());
    }

    #[test]
    fn fragment_links_navigate_and_respect_prevent_default() {
        let engine = create_react_engine("", r##"
            let changed;
            addEventListener("hashchange", event => changed = event.newURL);
            const link = React.createElement("a", { href: "#/active" }, "Active");
            const blocked = React.createElement("a", {
                href: "#/completed", onClick: event => event.preventDefault()
            }, "Completed");
            ReactDOM.createRoot(document.getElementById("root")).render(
                React.createElement(React.Fragment, null, link, blocked));
        "##).unwrap();
        let Element::Fragment(links) = engine.borrow_mut().render_element(&engine).unwrap() else {
            panic!("Expected two links");
        };
        for link in links {
            let Element::Button { on_click: Some(click), .. } = link else {
                panic!("Expected a clickable link");
            };
            click();
        }
        engine.borrow_mut().eval_script(r##"
            if (location.hash !== "#/active" || !changed.endsWith("#/active")) {
                throw Error("Unexpected fragment navigation: " + location.hash + " / " + changed);
            }
        "##).unwrap();
    }

    #[test]
    fn configured_mount_participates_in_document_css() {
        let engine = create_react_engine(
            "body { max-width: 550px } section.host { margin-top: 80px } .host h1 { font-size: 42px }",
            r#"
                const mount = document.getElementById("mount");
                mount.tagName = "SECTION";
                mount.classList.add("host");
                ReactDOM.createRoot(document.getElementById("mount")).render(
                    React.createElement("h1", null, "Title"));
            "#,
        ).unwrap();
        let viewport = engine.borrow_mut().render_element(&engine).unwrap();
        let Element::Div { children, .. } = &viewport else { panic!("Expected viewport") };
        let Element::Div { style, children, .. } = &children[0] else { panic!("Expected body") };
        assert_eq!(style.max_width, aura_core::Val::Px(550.0));
        let Element::Div { style, children, .. } = &children[0] else { panic!("Expected mount") };
        assert_eq!(style.margin.top, aura_core::Val::Px(80.0));
        let Element::Span { style, .. } = &children[0] else { panic!("Expected title") };
        assert_eq!(style.font_size, 42.0);
    }

    #[test]
    fn document_body_preserves_static_content_around_the_mount() {
        let engine = create_react_engine("body { max-width: 550px } footer { margin-top: 20px }", r#"
            __ract_install_document({class: "page"}, [
                ["section", {id: "app"}, ["Initial content"]],
                ["footer", {}, ["Static footer"]]
            ]);
            ReactDOM.createRoot(document.getElementById("app")).render("App content");
            const page = JSON.stringify(__ract_render_frame());
            if (page.includes("Initial content") || !page.includes("Static footer") ||
                !page.includes("App content")) throw Error("Document tree was not preserved");
        "#).unwrap();
        let viewport = engine.borrow_mut().render_element(&engine).unwrap();
        let Element::Div { children, .. } = &viewport else { panic!("Expected viewport") };
        let Element::Div { style, .. } = &children[0] else { panic!("Expected body") };
        assert_eq!(style.max_width, aura_core::Val::Px(550.0));
    }

    #[test]
    fn rendered_style_elements_update_css_without_painting_the_source() {
        let source = r#"
            let enabled = true;
            function App() {
                return React.createElement("div", { className: "demo" },
                    enabled && React.createElement("style", null, ".demo { padding: 18px }"));
            }
            ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
        "#;
        let engine = create_react_engine("", source).unwrap();
        let mut js = engine.borrow_mut();
        let Element::Div { style, children, .. } = js.render_element(&engine).unwrap() else {
            panic!("Expected div");
        };
        assert!(children.is_empty());
        assert_eq!(style.padding.top, aura_core::Val::Px(18.0));
        js.eval_script("enabled = false").unwrap();
        let Element::Div { style, .. } = js.render_element(&engine).unwrap() else {
            panic!("Expected div");
        };
        assert_eq!(style.padding.top, aura_core::Style::default().padding.top);
    }

    #[test]
    fn inline_svg_background_keeps_its_intrinsic_size() {
        let css = r#"label { background-image: url("data:image/svg+xml;utf8,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%20width='40'%20height='24'%3E%3Crect%20width='40'%20height='24'/%3E%3C/svg%3E"); background-position: 0; background-repeat: no-repeat; }"#;
        let engine = create_react_engine(css, r#"ReactDOM.createRoot(document.getElementById("root"))
            .render(React.createElement("label", null, "Label"));"#).unwrap();
        let Element::Background(_, image) = engine.borrow_mut().render_element(&engine).unwrap()
        else { panic!("Expected a decoded CSS background") };
        assert_eq!((image.width, image.height), (40, 24));
        assert_eq!(image.style.background_position,
            Some((aura_core::Val::Px(0.0), aura_core::Val::Percent(50.0))));
    }

    #[test]
    fn adjacent_selectors_apply_to_the_next_element_and_see_checked_state() {
        let engine = create_react_engine(
            ".toggle + label { font-size: 0 } .toggle:checked+label { color: red }",
            r#"const h = React.createElement;
            ReactDOM.createRoot(document.getElementById("root")).render(h("div", null,
                h("input", {type: "checkbox", className: "toggle", checked: true}),
                " ",
                h("label", null, "Matched"),
                h("label", null, "Unmatched")));"#,
        ).unwrap();
        let Element::Div { children, .. } = engine.borrow_mut().render_element(&engine).unwrap() else {
            panic!("Expected controls");
        };
        let Element::Span { style: next, .. } = &children[2] else { panic!("Expected label") };
        let Element::Span { style: later, .. } = &children[3] else { panic!("Expected second label") };
        assert_eq!(next.font_size, 0.0);
        assert_eq!(next.color, aura_core::Color::hex("#ff0000"));
        assert!(later.font_size > 0.0);
    }

    #[test]
    fn inline_children_share_a_row_without_overriding_explicit_flex() {
        let engine = create_react_engine(
            ".menu { text-align: center } .menu li { display: inline } .flex { display: flex; flex-direction: column }",
            r#"const h = React.createElement;
            ReactDOM.createRoot(document.getElementById("root")).render(
                h(React.Fragment, null, ...["menu", "menu flex"].map(className =>
                    h("ul", { className }, h("li", null, "A"), h("li", null, "B"))))); "#,
        ).unwrap();
        let Element::Fragment(children) = engine.borrow_mut().render_element(&engine).unwrap() else {
            panic!("Expected two menus");
        };
        let Element::Div { style: inline, .. } = &children[0] else { panic!("Expected inline menu") };
        let Element::Div { style: flex, .. } = &children[1] else { panic!("Expected flex menu") };
        assert_eq!(inline.flex_direction, aura_core::FlexDir::Row);
        assert_eq!(inline.justify_content, aura_core::Justify::Center);
        assert_eq!(flex.flex_direction, aura_core::FlexDir::Column);
    }

    #[test]
    fn input_placeholder_uses_ancestor_css_without_changing_entered_text() {
        let engine = create_react_engine(
            ".form input::-webkit-input-placeholder { color: rgba(0, 0, 0, .4); font-style: italic; }",
            r#"ReactDOM.createRoot(document.getElementById("root")).render(
                React.createElement("div", { className: "form" },
                    React.createElement("input", { placeholder: "Example" }))); "#,
        ).unwrap();
        let Element::Div { children, .. } = engine.borrow_mut().render_element(&engine).unwrap() else {
            panic!("Expected form container");
        };
        let Element::TextInput(props) = &children[0] else { panic!("Expected input") };
        assert!(props.placeholder_style.font_italic);
        assert!(!props.style.font_italic);
        assert_eq!(props.placeholder_style.color.a, 0.4);
    }

    #[test]
    fn input_focus_uses_author_style_and_keeps_normal_style() {
        let engine = create_react_engine(
            "input:focus { box-shadow: 0 0 2px 2px #cf7d7d; }",
            r#"ReactDOM.createRoot(document.getElementById("root")).render(
                React.createElement("input", { autoFocus: true }));"#,
        ).unwrap();
        let Element::TextInput(props) = engine.borrow_mut().render_element(&engine).unwrap() else {
            panic!("Expected input");
        };
        assert!(props.auto_focus);
        assert!(props.style.box_shadow.is_none());
        let shadow = props.focused_style.box_shadow.expect("Expected a focus shadow");
        assert_eq!(shadow.spread_radius, 2.0);
        assert_eq!(shadow.color, aura_core::Color::hex("#cf7d7d"));
    }

    #[test]
    fn uncontrolled_input_keeps_text_and_can_clear_it_on_enter() {
        let source = r#"
            let submitted;
            function App() {
                return React.createElement("input", {
                    defaultValue: "first",
                    onKeyDown: event => {
                        if (event.key === "Enter") {
                            submitted = event.target.value;
                            event.target.value = "";
                        }
                    }
                });
            }
            ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
        "#;
        let engine = create_react_engine("", source).unwrap();
        let render = || engine.borrow_mut().render_element(&engine).unwrap();
        let Element::TextInput(input) = render() else { panic!("Expected input"); };
        assert_eq!(input.value, "first");
        input.on_change.unwrap()("second".into());
        let Element::TextInput(input) = render() else { panic!("Expected input"); };
        assert_eq!(input.value, "second");
        input.on_key_down.unwrap()("Enter".into());
        let Element::TextInput(input) = render() else { panic!("Expected input"); };
        assert!(input.value.is_empty());
        engine.borrow_mut().eval_script(
            "if (submitted !== 'second') throw new Error('Enter saw stale input text');"
        ).unwrap();
    }

    #[test]
    fn suspense_commits_effects_only_after_content_resolves() {
        let source = r#"
            let resolve;
            const resource = new Promise(done => { resolve = done; });
            let committed = 0;
            let snapshot = "Before";
            const subscribe = () => () => {};
            function Content() {
                const value = React.useSyncExternalStore(subscribe, () => snapshot);
                React.useEffect(() => { committed++; }, []);
                React.use(resource);
                return React.createElement("span", null, value);
            }
            ReactDOM.createRoot(document.getElementById("root")).render(
                React.createElement(React.Suspense, {
                    fallback: React.createElement("span", null, "Loading")
                }, React.createElement(Content))
            );
        "#;
        let engine = create_react_engine("", source).unwrap();
        let mut js = engine.borrow_mut();
        let fallback = js.render_element(&engine).unwrap();
        assert!(matches!(fallback, Element::Span { text, .. } if text == "Loading"));
        js.eval_script("if (committed !== 0) throw new Error('Suspended effect ran'); snapshot = 'Ready'; resolve();")
            .unwrap();
        assert!(js.tick());
        let content = js.render_element(&engine).unwrap();
        assert!(matches!(content, Element::Span { text, .. } if text == "Ready"));
        js.eval_script("if (committed !== 1) throw new Error('Expected one committed effect');")
            .unwrap();
    }

    #[test]
    fn viewport_is_available_at_startup_and_updates_on_resize() {
        let config = WindowConfig { width: 640, height: 480, ..WindowConfig::default() };
        let source = r#"
            const wide = matchMedia("(min-width: 700px)");
            if (innerWidth !== 640 || document.documentElement.clientHeight !== 480 || wide.matches)
                throw new Error("Unexpected initial viewport");
            let resizeCount = 0;
            addEventListener("resize", () => resizeCount++);
        "#;
        let engine = create_engine("", source, "app.js", &config).unwrap();
        let mut engine = engine.borrow_mut();
        set_viewport(&mut engine, 800.0, 600.0, 1.5).unwrap();
        set_viewport(&mut engine, 800.0, 600.0, 1.5).unwrap();
        engine.eval_script(r#"
            if (resizeCount !== 1 || !wide.matches || visualViewport.width !== 800 ||
                document.documentElement.clientHeight !== 600 || devicePixelRatio !== 1.5)
                throw new Error("Unexpected resized viewport");
        "#).unwrap();
    }

    #[test]
    fn react_dom_app_renders_html_tags_and_css_classes() {
        let css = r#"
            .container { padding: 24px; background-color: #0f172a; gap: 12px; }
            .title { color: #f8fafc; font-size: 24px; }
            .btn { background-color: #6366f1; border-radius: 8px; padding: 12px; }
        "#;

        let js = r#"
            function App() {
                const [name, setName] = React.useState("Tauri");
                return React.createElement(
                    "div",
                    { className: "container" },
                    React.createElement("h1", { className: "title" }, "Olá " + name),
                    React.createElement("input", {
                        id: "name-input",
                        value: name,
                        onChange: (e) => setName(e.target.value)
                    }),
                    React.createElement("button", {
                        className: "btn",
                        onClick: () => setName("Ract Nativo")
                    }, "Migrar")
                );
            }
            ReactDOM.createRoot(document.getElementById("root")).render(
                React.createElement(App, null)
            );
        "#;

        let engine = create_react_engine(css, js).unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        match el {
            Element::Div { style, children, .. } => {
                assert_eq!(style.gap, 12.0);
                assert_eq!(children.len(), 3);
                if let Element::Span { text, .. } = &children[0] {
                    assert_eq!(text, "Olá Tauri");
                } else {
                    panic!("Expected h1 -> Span");
                }
                if let Element::Button { on_click: Some(cb), .. } = &children[2] {
                    cb();
                } else {
                    panic!("Expected button with onClick");
                }
            }
            _ => panic!("Expected root div"),
        }

        let el2 = engine.borrow_mut().render_element(&engine).unwrap();
        if let Element::Div { children, .. } = el2 {
            if let Element::Span { text, .. } = &children[0] {
                assert_eq!(text, "Olá Ract Nativo");
            } else {
                panic!("Expected updated h1 text");
            }
        }
    }

    #[test]
    fn react_dom_executes_real_tsx_end_to_end() {
        let tsx = r#"
            interface AppProps { initial: number }
            function Counter({ initial }: AppProps) {
                const [count, setCount] = React.useState<number>(initial);
                return (
                    <div className="box">
                        <h1>Total: {count}</h1>
                        <button onClick={() => setCount(count + 1)}>+1</button>
                    </div>
                );
            }
            ReactDOM.createRoot(document.getElementById("root")).render(
                <Counter initial={5} />
            );
        "#;
        let engine = create_react_engine_with_filename("", tsx, "App.tsx").unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        if let Element::Div { children, .. } = el {
            if let Element::Span { text, .. } = &children[0] {
                assert_eq!(text, "Total: 5");
            } else {
                panic!("Expected h1 span");
            }
            if let Element::Button { on_click: Some(cb), .. } = &children[1] {
                cb();
            } else {
                panic!("Expected button");
            }
        } else {
            panic!("Expected root div");
        }
        let el2 = engine.borrow_mut().render_element(&engine).unwrap();
        if let Element::Div { children, .. } = el2 {
            if let Element::Span { text, .. } = &children[0] {
                assert_eq!(text, "Total: 6");
            }
        }
    }

    #[test]
    fn canvas_2d_renders_pixels_and_exports_png_data_url() {
        let js = r##"
            const c = document.createElement("canvas");
            c.width = 16;
            c.height = 16;
            const ctx = c.getContext("2d");
            ctx.fillStyle = "#ff0000";
            ctx.fillRect(0, 0, 16, 16);
            const img = ctx.getImageData(4, 4, 1, 1);
            if (img.data[0] !== 255 || img.data[1] !== 0 || img.data[2] !== 0 || img.data[3] !== 255) {
                throw Error("Unexpected canvas pixel: " + Array.from(img.data).join(","));
            }
            const url = c.toDataURL();
            if (!url.startsWith("data:image/png;base64,iVBOR")) {
                throw Error("Unexpected PNG data URL: " + url.slice(0, 40));
            }
        "##;
        let res = create_react_engine("", js);
        assert!(res.is_ok(), "{}", res.err().unwrap_or_default());
    }
}
