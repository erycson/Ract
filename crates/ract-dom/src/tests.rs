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

/// Holds every delayed timer of the page, so what `tick()` answers never depends on how long the test took. A box that
/// moved and that nothing had read asks for its frame 100 to 500 ms later on the wall clock (`deferFeedback` in
/// runtime.js), which a loaded machine outlasts between two lines of a test. Timers with no delay, such as the
/// ResizeObserver notification, run as ever.
const HOLD_DELAYED_TIMERS: &str = r#"
    const realSetTimeout = globalThis.setTimeout;
    globalThis.setTimeout = (fn, delay, ...args) => delay > 0 ? 0 : realSetTimeout(fn, delay, ...args);
"#;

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
    engine.borrow_mut().eval_script(HOLD_DELAYED_TIMERS).unwrap();
    let Element::Measured(_, on_layout) = engine.borrow_mut().render_element(&engine).unwrap()
    else {
        panic!("Expected a measured parent");
    };
    let layout = aura_core::element::LayoutBox {
        rect: aura_core::ComputedRect { x: 12.0, y: 18.0, width: 420.0, height: 90.0 },
        padding: [5.0, 0.0, 8.0, 0.0],
        border: [1.0; 4],
        scroll: Default::default(),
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
fn a_moved_box_renders_only_the_component_that_read_it() {
    let engine = create_react_engine("", r#"
        globalThis.renders = { app: 0, reader: 0, plain: 0 };
        globalThis.seen = null;
        const probe = React.createRef();
        function Reader() {
            renders.reader++;
            if (probe.current) seen = probe.current.offsetWidth;
            return React.createElement("span", null, "reader");
        }
        function Plain() {
            renders.plain++;
            return React.createElement("i", null, "plain");
        }
        function App() {
            renders.app++;
            return React.createElement("div", { ref: probe }, React.createElement(Reader), React.createElement(Plain));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    let layout = |width: f32| aura_core::element::LayoutBox {
        rect: aura_core::ComputedRect { x: 0.0, y: 0.0, width, height: 30.0 },
        padding: [0.0; 4],
        border: [0.0; 4],
        scroll: Default::default(),
    };
    engine.borrow_mut().eval_script(HOLD_DELAYED_TIMERS).unwrap();
    let Element::Measured(_, on_layout) = engine.borrow_mut().render_element(&engine).unwrap() else {
        panic!("Expected the probe to be measured");
    };
    on_layout(layout(300.0));
    // This frame reads the box, which asks for the frame that measures it: the next render is a full one.
    engine.borrow_mut().eval_script("__ract_dirty = true").unwrap();
    engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Measured(_, on_layout) = engine.borrow_mut().render_element(&engine).unwrap() else {
        panic!("Expected the probe to be measured");
    };
    on_layout(layout(420.0));
    assert!(engine.borrow_mut().tick(), "a box that moved must ask for the frame its reader needs");
    let Element::Measured(_, on_layout) = engine.borrow_mut().render_element(&engine).unwrap() else {
        panic!("Expected the probe to be measured");
    };
    engine.borrow_mut().eval_script(r#"
        if (renders.app !== 3 || renders.reader !== 4 || renders.plain !== 3) throw Error("re-rendered " + JSON.stringify(renders));
        if (seen !== 420) throw Error("the reader saw " + seen);
    "#).unwrap();
    on_layout(layout(420.0));
    assert!(!engine.borrow_mut().tick(), "a box that did not move asks for no frame");
}

#[test]
fn dom_writes_made_while_a_frame_renders_do_not_request_another_frame() {
    let engine = create_react_engine("", r#"
        let renders = 0;
        function App() {
            renders++;
            React.useEffect(() => {
                document.body.setAttribute("data-rendered", String(renders));
            });
            return React.createElement("div", null, "app");
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    engine.borrow_mut().render_element(&engine).unwrap();
    assert!(!engine.borrow_mut().tick(), "An effect's DOM write asked for another frame");
    engine.borrow_mut().eval_script(r#"
        if (renders !== 1 || document.body.getAttribute("data-rendered") !== "1") throw Error("Unexpected renders " + renders);
    "#).unwrap();
}

#[test]
fn dom_writes_made_by_an_effect_show_in_the_frame_that_made_them() {
    let engine = create_react_engine(".a { gap: 5px; } .b { gap: 9px; }", r#"
        const box = React.createRef();
        let rerender;
        function App() {
            const [version, setVersion] = React.useState(0);
            rerender = () => setVersion(version + 1);
            React.useLayoutEffect(() => {
                if (version === 1) box.current.classList.add("b");
            });
            return React.createElement("div", { className: "a" },
                React.createElement("div", { ref: box, className: "a" }, "x"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script("rerender()").unwrap();
    assert!(engine.borrow_mut().tick());
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected the root") };
    let Element::Div { style, .. } = unwrap_measured(&children[0]) else { panic!("Expected the box") };
    assert_eq!(style.gap, 9.0, "A class added by a layout effect must show in the frame that added it");
    assert!(!engine.borrow_mut().tick(), "A frame that only wrote the DOM must not ask for another frame");
}

#[test]
fn a_style_written_by_an_effect_survives_a_later_frame_that_writes_again() {
    let engine = create_react_engine("", r#"
        const box = React.createRef();
        let rerender;
        function App() {
            const [version, setVersion] = React.useState(0);
            rerender = () => setVersion(version + 1);
            React.useLayoutEffect(() => {
                if (version === 1) box.current.style.gap = "9px";
                if (version === 2) box.current.style.margin = "3px";
            });
            return React.createElement("div", null,
                React.createElement("div", { ref: box }, "x"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script("rerender()").unwrap();
    assert!(engine.borrow_mut().tick());
    engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script("rerender()").unwrap();
    assert!(engine.borrow_mut().tick());
    engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script("rerender()").unwrap();
    assert!(engine.borrow_mut().tick());
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected the root") };
    let Element::Div { style, .. } = unwrap_measured(&children[0]) else { panic!("Expected the box") };
    assert_eq!(style.gap, 9.0, "A style written by an effect must survive the frame after the one that wrote the DOM again");
}
#[test]
fn a_css_animation_repaints_without_rendering_react_again() {
    let engine = create_react_engine(
        "@keyframes spin { from { transform: rotate(0deg); } to { transform: rotate(360deg); } } .spin { animation: spin 1s linear infinite; }",
        r#"
        let renders = 0;
        function App() {
            renders++;
            return React.createElement("div", { className: "spin" }, "x");
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    engine.borrow_mut().render_element(&engine).unwrap();
    for _ in 0..3 {
        assert!(!engine.borrow_mut().tick(), "A CSS animation asked React for another frame");
    }
    engine.borrow_mut().eval_script(r#"
        if (renders !== 1) throw Error("Expected one render, got " + renders);
    "#).unwrap();
}

#[test]
fn an_imperatively_appended_child_is_not_repeated_by_a_later_frame() {
    let engine = create_react_engine("", r#"
        const box = React.createRef();
        let rerender;
        function App() {
            const [version, setVersion] = React.useState(0);
            rerender = () => setVersion(version + 1);
            React.useLayoutEffect(() => {
                if (version === 1) box.current.appendChild(document.createElement("span"));
                if (version === 2) box.current.style.gap = "9px";
            });
            return React.createElement("div", { ref: box }, "x");
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script("rerender()").unwrap();
    assert!(engine.borrow_mut().tick());
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected the box") };
    let after_append = children.len();
    engine.borrow_mut().eval_script("rerender()").unwrap();
    assert!(engine.borrow_mut().tick());
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected the box") };
    assert_eq!(children.len(), after_append, "A later frame that commits twice must not repeat an appended child");
}
#[test]
fn state_set_by_an_effect_still_requests_another_frame() {
    let engine = create_react_engine("", r#"
        let renders = 0;
        function App() {
            const [label, setLabel] = React.useState("first");
            renders++;
            React.useEffect(() => { if (label === "first") setLabel("second"); });
            return React.createElement("div", null, label);
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    engine.borrow_mut().render_element(&engine).unwrap();
    assert!(engine.borrow_mut().tick(), "A state update from an effect did not ask for another frame");
    engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        if (renders !== 2) throw Error("Expected two renders, got " + renders);
    "#).unwrap();
}

#[test]
fn a_timer_that_changes_nothing_does_not_request_a_frame() {
    let engine = create_react_engine("", r#"
        let renders = 0;
        function App() {
            renders++;
            return React.createElement("div", null, "app");
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
        function spin() { requestAnimationFrame(spin); }
        requestAnimationFrame(spin);
    "#).unwrap();
    engine.borrow_mut().render_element(&engine).unwrap();
    for _ in 0..3 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(!engine.borrow_mut().tick(), "A callback that changed nothing asked for a frame");
    }
    engine.borrow_mut().eval_script(r#"
        if (renders !== 1) throw Error("A no-op animation frame rendered React " + renders + " times");
    "#).unwrap();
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
    // The click's events are queued, as location.assign's are.
    engine.borrow_mut().tick();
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
fn descendant_hover_reaches_a_button_through_its_hovered_row() {
    let engine = create_react_engine(
        ".row:hover .btn { background-color: #ff0000 } .btn:hover { color: #0000ff }",
        r#"const h = React.createElement;
        ReactDOM.createRoot(document.getElementById("root")).render(h("div", {className: "row"},
            h("button", {className: "btn"}, "Go")));"#,
    ).unwrap();
    let Element::Div { hover_anchor, children, .. } = engine.borrow_mut().render_element(&engine).unwrap() else {
        panic!("Expected the row");
    };
    assert!(hover_anchor, "the row is the anchor of .row:hover");
    let Element::Button { hover_style, ancestor_hover_style, .. } = &children[0] else { panic!("Expected the button") };
    let red = aura_core::Color::hex("#ff0000");
    let blue = aura_core::Color::hex("#0000ff");
    let within = ancestor_hover_style.as_ref().expect("the row reaches the button");
    assert_eq!(within.background_color, red);
    assert_ne!(within.color, blue, "the button is not hovered, so .btn:hover stays out");
    assert_eq!(hover_style.as_ref().map(|s| s.color), Some(blue), "the button's own hover names it alone");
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
fn disabled_pseudo_class_reads_the_disabled_prop_on_react_inputs() {
    let engine = create_react_engine(
        "input:disabled { font-style: italic }",
        r#"ReactDOM.createRoot(document.getElementById("root")).render(
            React.createElement("div", null,
                React.createElement("input", { disabled: true }),
                React.createElement("input", null))); "#,
    ).unwrap();
    let Element::Div { children, .. } = engine.borrow_mut().render_element(&engine).unwrap() else {
        panic!("Expected input container");
    };
    let Element::TextInput(off) = &children[0] else { panic!("Expected disabled input") };
    let Element::TextInput(on) = &children[1] else { panic!("Expected enabled input") };
    assert!(off.style.font_italic, ":disabled must match the disabled prop");
    assert!(!on.style.font_italic);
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
    engine.set_viewport(800.0, 600.0, 1.5).unwrap();
    engine.set_viewport(800.0, 600.0, 1.5).unwrap();
    engine.eval_script(r#"
        if (resizeCount !== 1 || !wide.matches || visualViewport.width !== 800 ||
            document.documentElement.clientHeight !== 600 || devicePixelRatio !== 1.5)
            throw new Error("Unexpected resized viewport");
    "#).unwrap();
}

#[test]
fn a_resize_leaves_the_frame_clean_and_only_reads_count() {
    let config = WindowConfig { width: 640, height: 480, ..WindowConfig::default() };
    let engine = create_engine("", "const sized = 1;", "app.js", &config).unwrap();
    let mut js = engine.borrow_mut();
    js.render_element(&engine).unwrap();
    let before = js.viewport_reads();
    js.set_viewport(800.0, 600.0, 1.0).unwrap();
    assert!(!js.is_dirty(), "a resize dirties no frame; a box that moved dirties it from its layout callback");
    assert_eq!(js.viewport_reads(), before, "setting the viewport is not a read");
    js.eval_script("void innerWidth; void visualViewport.height;").unwrap();
    assert_eq!(js.viewport_reads(), before + 2.0, "each viewport read counts once");
    // Media queries and element sizes are answered from innerWidth, so they count through it.
    js.eval_script("void matchMedia('(max-width: 900px)').matches; void document.documentElement.clientWidth;").unwrap();
    assert_eq!(js.viewport_reads(), before + 4.0, "matchMedia and clientWidth read the viewport too");
}

#[test]
fn a_size_only_resize_reuses_the_render_until_the_page_reads_the_viewport() {
    use super::resize_reuses_render;
    assert!(resize_reuses_render(true, false, 7.0, 7.0));
    assert!(!resize_reuses_render(true, false, 7.0, 8.0), "a read since the render began");
    assert!(!resize_reuses_render(true, true, 7.0, 7.0), "a media query changed its answer");
    assert!(!resize_reuses_render(false, false, 7.0, 7.0), "the scale changed");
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
                React.createElement("h1", { className: "title" }, "OlÃ¡ " + name),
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
                assert_eq!(text, "OlÃ¡ Tauri");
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
            assert_eq!(text, "OlÃ¡ Ract Nativo");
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


/// A `ref` makes Ract measure the node *and its parent*, so a subtree that holds one
/// comes back wrapped in `Element::Measured`.
fn unwrap_measured(el: &Element) -> &Element {
    match el {
        Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) => inner.as_ref(),
        other => other,
    }
}

#[test]
fn imperative_class_writes_survive_the_next_render() {
    let css = ".tall { gap: 7px; }";
    let js = r#"
        const box = React.createRef();
        function App() {
            React.useLayoutEffect(() => { box.current.classList.add("tall"); }, []);
            return React.createElement("div", null, React.createElement("div", { ref: box }));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine(css, js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected root div") };
    let Element::Div { style, .. } = unwrap_measured(&children[0]) else {
        panic!("Expected inner div")
    };
    assert_eq!(style.gap, 7.0, "classList.add must reach the native tree");
}

#[test]
fn react_reclaims_a_class_it_changes_itself() {
    let css = ".tall { gap: 7px; } .other { gap: 2px; }";
    let js = r#"
        const box = React.createRef();
        function App() {
            const [cls, setCls] = React.useState("base");
            React.useLayoutEffect(() => { box.current.classList.add("tall"); }, []);
            return React.createElement("div", null,
                React.createElement("div", { ref: box, className: cls }),
                React.createElement("button", { onClick: () => setCls("other") }, "x"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine(css, js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();

    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected root div") };
    let Element::Div { style, .. } = unwrap_measured(&children[0]) else {
        panic!("Expected inner div")
    };
    assert_eq!(style.gap, 7.0, "override applies while React keeps its own value");
    let Element::Button { on_click: Some(click), .. } = &children[1] else {
        panic!("Expected button")
    };
    click();

    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected root div") };
    let Element::Div { style, .. } = unwrap_measured(&children[0]) else {
        panic!("Expected inner div")
    };
    assert_eq!(style.gap, 2.0, "React changing className must drop the stale override");
}

#[test]
fn query_selector_all_reaches_every_matching_host() {
    let css = ".item { gap: 1px; } .lit { gap: 11px; }";
    let js = r#"
        function App() {
            return React.createElement("div", null,
                React.createElement("div", { className: "item" }),
                React.createElement("div", { className: "item" }),
                React.createElement("button", {
                    onClick: () => {
                        const hits = document.querySelectorAll(".item");
                        for (let i = 0; i < hits.length; i++) hits[i].classList.add("lit");
                    },
                }, "x"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine(css, js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected root div") };
    let Element::Button { on_click: Some(click), .. } = &children[2] else {
        panic!("Expected button")
    };
    click();

    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected root div") };
    for index in 0..2 {
        let Element::Div { style, .. } = unwrap_measured(&children[index]) else {
            panic!("Expected item div")
        };
        assert_eq!(style.gap, 11.0, "querySelectorAll must return host {index}");
    }
}

#[test]
fn native_clicks_bubble_to_ancestor_listeners() {
    let css = ".lit { gap: 11px; }";
    let js = r#"
        const panel = React.createRef();
        function App() {
            React.useLayoutEffect(() => {
                panel.current.addEventListener("click", (event) => {
                    if (event.target.tagName !== "BUTTON") throw Error("target must stay the origin");
                    panel.current.classList.add("lit");
                });
            }, []);
            return React.createElement("div", null,
                React.createElement("div", { ref: panel },
                    React.createElement("button", { onClick: () => {} }, "x")));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine(css, js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected root div") };
    let Element::Div { children: inner, .. } = unwrap_measured(&children[0]) else {
        panic!("Expected panel div")
    };
    let Element::Button { on_click: Some(click), .. } = &inner[0] else {
        panic!("Expected button")
    };
    click();

    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected root div") };
    let Element::Div { style, .. } = unwrap_measured(&children[0]) else {
        panic!("Expected panel div")
    };
    assert_eq!(style.gap, 11.0, "a native click must bubble to ancestor listeners");
}

#[test]
fn delegated_clicks_reach_document_listeners_without_react_handlers() {
    let js = r#"
        const picked = [];
        function App() {
            React.useLayoutEffect(() => {
                document.addEventListener("click", event => {
                    const item = event.target.closest(".item");
                    if (item) {
                        item.classList.add("picked");
                        picked.push(event.target.tagName);
                    }
                });
            }, []);
            return React.createElement("ul", null,
                React.createElement("li", { className: "item" }, "first"),
                React.createElement("li", { className: "item" }, "second"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let css = ".item { gap: 5px; } .picked { gap: 9px; }";
    let engine = create_react_engine(css, js).unwrap();
    // The effect registers the listener inside this frame, so the frame already commits the items as clickable.
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected list") };
    assert!(matches!(&children[1], Element::Div { on_click: Some(_), .. }), "A document listener must make the item natively clickable");
    assert!(!engine.borrow_mut().tick(), "A listener registered during a frame must not render React again");
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected list") };
    let Element::Div { on_click: Some(click), .. } = &children[1] else {
        panic!("A document listener must make the item natively clickable");
    };
    click();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected list") };
    let Element::Div { style: first, .. } = &children[0] else { panic!("Expected first item") };
    let Element::Div { style: second, .. } = &children[1] else { panic!("Expected second item") };
    assert_eq!(first.gap, 5.0, "only the clicked item is picked");
    assert_eq!(second.gap, 9.0, "the delegated handler must have run once");
    engine.borrow_mut().eval_script(r#"
        if (picked.join() !== "LI") throw Error("Unexpected delegated targets: " + picked.join());
    "#).unwrap();
}

#[test]
fn clicks_without_imperative_listeners_inject_no_native_handler() {
    let engine = create_react_engine("", r#"
        ReactDOM.createRoot(document.getElementById("root")).render(
            React.createElement("div", null, React.createElement("span", null, "x")));
    "#).unwrap();
    let Element::Div { on_click, .. } = engine.borrow_mut().render_element(&engine).unwrap() else {
        panic!("Expected div")
    };
    assert!(on_click.is_none(), "pages without imperative listeners must not gain click handlers");
}

/// The element under every wrapper the bridge puts around it (measured, pointer, background).
fn unwrap_wrappers(el: &Element) -> &Element {
    match el {
        Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) | Element::Background(inner, _) => unwrap_wrappers(inner),
        other => other,
    }
}

/// The pointer callback of an element, if the element has one.
fn pointer_of(el: &Element) -> Option<&aura_core::PointerSpec> {
    match el {
        Element::Pointer(_, spec) => Some(spec),
        Element::Measured(inner, _) | Element::Background(inner, _) => pointer_of(inner),
        _ => None,
    }
}

/// Calls a box's pointer callback for one kind, as native does, and returns whether the app's state changed.
fn fire(spec: &aura_core::PointerSpec, kind: aura_core::PointerKind, x: f32, y: f32, target: u64) -> bool {
    (spec.handler)(kind, x, y, target)
}

#[test]
fn pointer_handlers_inject_no_native_callback_without_react_props_or_listeners() {
    let engine = create_react_engine("", r#"
        ReactDOM.createRoot(document.getElementById("root")).render(
            React.createElement("div", null, React.createElement("span", null, "x")));
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    assert!(pointer_of(&el).is_none(), "pages without pointer handlers must not gain pointer callbacks");
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected div") };
    assert!(children.iter().all(|child| pointer_of(child).is_none()));
}

#[test]
fn react_mouse_enter_and_leave_get_a_callback_for_just_those_kinds() {
    let engine = create_react_engine("", r#"
        const log = [];
        function App() {
            return React.createElement("div", {
                onMouseEnter: e => log.push("enter:" + e.clientX + "," + e.clientY + ":" + e.bubbles),
                onMouseLeave: () => log.push("leave"),
            }, "box");
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let spec = pointer_of(&el).expect("onMouseEnter must give the box a pointer callback");
    assert_eq!(
        spec.kinds,
        aura_core::PointerKind::Enter.bit() | aura_core::PointerKind::Leave.bit(),
        "a box that handles enter and leave asks native for those kinds only"
    );
    assert!(!fire(spec, aura_core::PointerKind::Enter, 12.0, 34.0, spec.key), "no state changed, so no redraw");
    fire(spec, aura_core::PointerKind::Leave, 0.0, 0.0, spec.key);
    engine.borrow_mut().eval_script(r#"
        if (log.join("|") !== "enter:12,34:false|leave") throw Error("Unexpected pointer events: " + log.join("|"));
    "#).unwrap();
}

#[test]
fn pointer_listeners_bubble_like_the_browser_except_enter_and_leave() {
    let js = r#"
        const log = [];
        const panel = React.createRef();
        const box = React.createRef();
        function App() {
            React.useLayoutEffect(() => {
                panel.current.addEventListener("mouseenter", e => {
                    log.push("panel-enter:" + (e.target === box.current ? "box" : "panel") + ":" + e.bubbles);
                });
                panel.current.addEventListener("mouseover", e => {
                    log.push("panel-over:" + (e.target === box.current ? "box" : "panel") + ":" + e.bubbles);
                });
                box.current.addEventListener("mouseenter", e => log.push("box-enter:" + e.clientY));
                box.current.addEventListener("mousemove", () => log.push("box-move"));
            }, []);
            return React.createElement("div", { ref: panel },
                React.createElement("div", { ref: box }, "x"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let panel = pointer_of(&el).expect("a panel with listeners must get a pointer callback");
    let Element::Div { children, .. } = unwrap_wrappers(&el) else { panic!("Expected panel") };
    let boxed = pointer_of(&children[0]).expect("a box with listeners must get a pointer callback");
    assert_eq!(
        panel.kinds,
        aura_core::PointerKind::Enter.bit() | aura_core::PointerKind::Over.bit(),
        "the panel asks for the kinds its listeners take, not every one"
    );

    // The pointer goes from outside into the box: native enters the panel, then the box, then over the box and up to the panel.
    let (x, y, target) = (5.0, 6.0, boxed.key);
    fire(panel, aura_core::PointerKind::Enter, x, y, panel.key);
    fire(boxed, aura_core::PointerKind::Enter, x, y, target);
    fire(boxed, aura_core::PointerKind::Over, x, y, target);
    fire(panel, aura_core::PointerKind::Over, x, y, target);
    fire(boxed, aura_core::PointerKind::Move, x, y, target);
    engine.borrow_mut().eval_script(r#"
        const want = ["panel-enter:panel:false", "box-enter:6", "panel-over:box:true", "box-move"];
        if (log.join("|") !== want.join("|")) throw Error("Unexpected pointer events: " + log.join("|"));
    "#).unwrap();
}

#[test]
fn capture_target_and_bubble_phases_run_in_dom_order() {
    let js = r#"
        const log = [];
        const panel = React.createRef();
        function App() {
            React.useLayoutEffect(() => {
                document.addEventListener("click", () => log.push("doc-capture"), true);
                document.addEventListener("click", () => log.push("doc-bubble"));
                panel.current.addEventListener("click", () => log.push("panel-bubble"));
                panel.current.addEventListener("click", () => log.push("panel-capture"), { capture: true });
                window.addEventListener("click", () => log.push("window-bubble"));
            }, []);
            return React.createElement("div", { ref: panel },
                React.createElement("button", { onClick: () => log.push("button") }, "x"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected panel") };
    let Element::Button { on_click: Some(click), .. } = &children[0] else { panic!("Expected button") };
    click();
    engine.borrow_mut().eval_script(r#"
        const expected = "doc-capture,panel-capture,panel-bubble,button,doc-bubble,window-bubble";
        if (log.join() !== expected) throw Error("Unexpected order: " + log.join());
    "#).unwrap();
}

#[test]
fn stop_immediate_propagation_halts_the_node_and_its_ancestors() {
    let js = r#"
        const log = [];
        const outer = React.createRef();
        const inner = React.createRef();
        function App() {
            React.useLayoutEffect(() => {
                document.addEventListener("click", () => log.push("document"));
                outer.current.addEventListener("click", () => log.push("outer"));
                inner.current.addEventListener("click", e => { log.push("stop-prop"); e.stopPropagation(); });
                inner.current.addEventListener("click", () => log.push("after-stop-prop"));
                inner.current.addEventListener("click", e => { log.push("immediate"); e.stopImmediatePropagation(); });
                inner.current.addEventListener("click", () => log.push("after-immediate"));
            }, []);
            return React.createElement("div", { ref: outer },
                React.createElement("div", { ref: inner }, "x"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        inner.current.dispatchEvent(new Event("click", { bubbles: true }));
        const expected = "stop-prop,after-stop-prop,immediate";
        if (log.join() !== expected) throw Error("Unexpected propagation: " + log.join());
    "#).unwrap();
}

#[test]
fn imperative_attributes_use_react_prop_names_and_style_text_round_trips() {
    let js = r#"
        const box = React.createRef();
        let tab = 1;
        function App() {
            return React.createElement("div", { ref: box, className: "plain", tabIndex: tab });
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        const el = box.current;
        el.setAttribute("tabindex", "3");
        if (el.getAttribute("tabindex") !== "3") throw Error("tabindex override not readable");
        el.setAttribute("style", "gap: 4px; background-image: url(data:image/png;base64,AAA;BBB); padding: 6px");
        if (el.getAttribute("style").indexOf("url(data:image/png;base64,AAA;BBB)") < 0)
            throw Error("style split inside url(): " + el.getAttribute("style"));
        if (el.style.gap !== "4px") throw Error("gap lost: " + el.getAttribute("style"));
        tab = 5;
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let el = unwrap_measured(&el);
    let Element::Div { style, .. } = el else { panic!("Expected box") };
    assert_eq!(style.gap, 4.0, "override must reach the native tree");
    assert_eq!(style.padding.top, aura_core::Val::Px(6.0));
    engine.borrow_mut().eval_script(r#"
        if (box.current.getAttribute("tabindex") !== "5")
            throw Error("React changing tabIndex must drop the stale override");
        box.current.style.cssText = "gap: 2px";
        if (box.current.getAttribute("style") !== "gap: 2px;")
            throw Error("cssText must replace all declarations: " + box.current.getAttribute("style"));
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { style, .. } = unwrap_measured(&el) else { panic!("Expected box") };
    assert_eq!(style.gap, 2.0);
    assert_eq!(style.padding.top, aura_core::Style::default().padding.top);
}

#[test]
fn selectors_support_combinators_attributes_and_structural_pseudo_classes() {
    let js = r#"
        function App() {
            React.useLayoutEffect(() => {
                document.querySelector(".a + .b").classList.add("hit");
            }, []);
            return React.createElement("section", { className: "root" },
                React.createElement("div", { className: "a" }),
                React.createElement("div", { className: "b" }),
                React.createElement("span", { className: "c" }, React.createElement("i", null)));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let css = ".hit { gap: 8px; }";
    let engine = create_react_engine(css, js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        const root = document.querySelector(".root");
        const checks = [
            ["section > div", 2], [".a + .b", 1], [".a ~ span", 1], ["div:first-child", 1],
            ["div:not(.a)", 1], ["[class^=a]", 1], ["[class$=hit]", 1], ["[class*=c]", 1],
            ["[class~=b]", 1], ['[class="a"]', 1], ["[class='a']", 1], ['[class^="a"]', 1], ["[class^='b']", 1], [".root > *", 3], ["span:last-child", 1], ["div:last-child", 0],
            ["i:only-child", 1], ["section span i", 1], ["div:hover", 0],
            // div.b is the second child of .root, so nth-child matches it; the old matcher lacked nth-child and said 0.
            ["div:nth-child(2)", 1], [".root .a", 1], [".root > div", 2], [":is(.a, .b)", 2], ["span:has(> i)", 1],
            ["div, span", 3],
        ];
        for (const [sel, want] of checks) {
            const got = root.querySelectorAll(sel).length;
            if (got !== want) throw Error("selector " + sel + " matched " + got + ", wanted " + want);
        }
        const i = root.querySelector("i");
        if (!i.matches("span > i") || i.matches("div > i")) throw Error("matches() ignored the parent");
        if (i.closest(".c") !== i.parentElement || i.closest(".root") !== root) throw Error("closest() missed an ancestor");
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected section") };
    let Element::Div { style: a, .. } = &children[0] else { panic!("Expected first div") };
    let Element::Div { style: b, .. } = &children[1] else { panic!("Expected second div") };
    assert_eq!(a.gap, 0.0, "only the selected sibling gets the class");
    assert_eq!(b.gap, 8.0, "the adjacent sibling selector must have matched");
}

#[test]
fn query_from_a_node_matches_ancestors_above_it() {
    let engine = create_react_engine("", r#"
        ReactDOM.createRoot(document.getElementById("root")).render(
            React.createElement("main", { className: "wrap" },
                React.createElement("section", { className: "root" },
                    React.createElement("div", { className: "a" }))));
    "#).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        const root = document.querySelector(".root");
        if (root.querySelectorAll(".wrap .a").length !== 1) throw Error("an ancestor above the query root was not seen");
        if (root.querySelectorAll(".wrap > .root > .a").length !== 1) throw Error("a child chain above the root was not seen");
        if (root.querySelectorAll(".wrap").length !== 0) throw Error("a query matched its own ancestor as a descendant");
    "#).unwrap();
}

#[test]
fn created_elements_join_the_react_tree_after_its_children() {
    let js = r#"
        const list = React.createRef();
        function App() {
            React.useLayoutEffect(() => {
                const row = document.createElement("div");
                row.textContent = "imperative";
                list.current.appendChild(row);
                window.row = row;
            }, []);
            return React.createElement("div", { ref: list }, React.createElement("span", null, "react"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected list") };
    assert_eq!(children.len(), 2, "React child first, then the imperative child");
    assert!(matches!(&children[0], Element::Span { text, .. } if text == "react"));
    let Element::Div { children: row, .. } = &children[1] else { panic!("Expected imperative div") };
    assert!(matches!(&row[0], Element::Span { text, .. } if text == "imperative"));
    engine.borrow_mut().eval_script(r#"
        if (list.current.children[1] !== window.row || window.row.parentElement !== list.current)
            throw Error("appendChild must link parentElement and children");
        list.current.removeChild(window.row);
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected list") };
    assert_eq!(children.len(), 1, "removeChild must take the node out of the native tree");
}

#[test]
fn inner_html_replaces_only_imperative_children() {
    let js = r#"
        const list = React.createRef();
        function App() {
            React.useLayoutEffect(() => {
                list.current.innerHTML = "<i>first</i><!-- hidden --><b>&amp;</b>";
            }, []);
            return React.createElement("div", { ref: list }, React.createElement("span", null, "react"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    assert_eq!(element_text(unwrap_measured(&el)), "reactfirst&", "React text, then <i> and <b>; the comment is dropped");
    engine.borrow_mut().eval_script(r#"
        list.current.innerHTML = "<i>second</i>";
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    assert_eq!(element_text(unwrap_measured(&el)), "reactsecond", "a second innerHTML replaces the imperative children only");
    engine.borrow_mut().eval_script(r#"list.current.textContent = "plain";"#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    assert_eq!(element_text(unwrap_measured(&el)), "reactplain");
}

#[test]
fn inner_html_parser_handles_quotes_voids_entities_and_skips_unknown_markup() {
    let engine = create_react_engine("", "").unwrap();
    engine.borrow_mut().eval_script(r#"
        const p = document.createElement("p");
        p.innerHTML = '<b class="x" tabindex=\'2\'>A &amp; B</b><br/><!-- note --><img src=pic.png>Tail &#65;&nbsp;<weird <<';
        if (p.children.length !== 3) throw Error("Expected b, br and img, got " + p.children.length);
        if (p.children[0].tagName !== "B" || p.children[0].parentElement !== p)
            throw Error("Unexpected first child or parent");
        if (p.children[0].getAttribute("tabindex") !== "2" || p.children[0].className !== "x")
            throw Error("Quoted attributes lost");
        if (p.children[0].textContent !== "A & B") throw Error("Entity not decoded: " + p.children[0].textContent);
        const html = p.innerHTML;
        const expected = '<b class="x" tabindex="2">A &amp; B</b><br><img src="pic.png">Tail A\u00a0';
        if (html !== expected) throw Error("Unexpected serialization: " + html);
    "#).unwrap();
}

#[test]
fn remove_event_listener_matches_the_capture_flag() {
    let js = r#"
        const box = React.createRef();
        const log = [];
        const onBubble = () => log.push("bubble");
        const onCapture = () => log.push("capture");
        function App() {
            React.useLayoutEffect(() => {
                box.current.addEventListener("click", onBubble);
                box.current.addEventListener("click", onCapture, true);
                box.current.removeEventListener("click", onCapture);
                box.current.removeEventListener("click", onBubble, true);
            }, []);
            return React.createElement("div", { ref: box }, "x");
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        box.current.dispatchEvent(new Event("click", { bubbles: true }));
        if (log.join() !== "capture,bubble") throw Error("mismatched remove touched a listener: " + log.join());
        log.length = 0;
        box.current.removeEventListener("click", onCapture, true);
        box.current.removeEventListener("click", onBubble);
        box.current.dispatchEvent(new Event("click", { bubbles: true }));
        if (log.length !== 0) throw Error("matching remove left a listener: " + log.join());
    "#).unwrap();
}

#[test]
fn removing_the_last_click_listener_drops_injected_handlers() {
    let js = r#"
        const box = React.createRef();
        const onDoc = () => {};
        function App() {
            React.useLayoutEffect(() => { document.addEventListener("click", onDoc); }, []);
            return React.createElement("div", { ref: box }, "x");
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { on_click, .. } = unwrap_measured(&el) else { panic!("Expected div") };
    assert!(on_click.is_some(), "a document click listener must inject a native handler");
    engine.borrow_mut().eval_script(r#"
        document.removeEventListener("click", onDoc);
        if (__ract_dirty !== true) throw Error("removing the last click listener must schedule a redraw");
    "#).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { on_click, .. } = unwrap_measured(&el) else { panic!("Expected div") };
    assert!(on_click.is_none(), "injected handlers must go away with the last click listener");
}

#[test]
fn discarded_hosts_release_their_click_listeners() {
    let js = r#"
        const box = React.createRef();
        let show = true;
        let listened = false;
        function App() {
            React.useLayoutEffect(() => {
                if (box.current && !listened) {
                    listened = true;
                    box.current.addEventListener("click", () => {});
                }
            });
            return show
                ? React.createElement("div", { key: "a", ref: box }, "x")
                : React.createElement("div", { key: "b" }, "y");
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { on_click, .. } = unwrap_measured(&el) else { panic!("Expected div") };
    assert!(on_click.is_some(), "the box listener must inject a native handler");
    engine.borrow_mut().eval_script("show = false;").unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { on_click, .. } = unwrap_measured(&el) else { panic!("Expected div") };
    assert!(on_click.is_none(), "a discarded host must stop counting toward injection");
}

#[test]
fn body_html_and_root_container_are_in_the_propagation_path() {
    let js = r#"
        const box = React.createRef();
        const log = [];
        function App() {
            React.useLayoutEffect(() => {
                document.getElementById("root").addEventListener("click", () => log.push("root"));
                document.body.addEventListener("click", () => log.push("body"));
                document.documentElement.addEventListener("click", () => log.push("html"));
            }, []);
            return React.createElement("div", { ref: box }, "x");
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        box.current.dispatchEvent(new Event("click", { bubbles: true }));
        if (log.join() !== "root,body,html") throw Error("unexpected path: " + log.join());
    "#).unwrap();
}

fn contains_button(el: &Element) -> bool {
    match el {
        Element::Button { .. } => true,
        Element::Div { children, .. } | Element::Fragment(children) => {
            children.iter().any(contains_button)
        }
        Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) => contains_button(inner),
        _ => false,
    }
}

/// Concatenated text of the rendered elements, in order.
fn element_text(el: &Element) -> String {
    match el {
        Element::Span { text, .. } => text.clone(),
        Element::Paragraph { runs, .. } => runs.iter().map(|run| run.text.as_str()).collect(),
        Element::Div { children, .. } | Element::Fragment(children) => children.iter().map(element_text).collect(),
        Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) => element_text(inner),
        _ => String::new(),
    }
}

#[test]
fn keyed_reorder_keeps_each_host_and_component_state() {
    let js = r#"
        const refs = { a: React.createRef(), b: React.createRef(), c: React.createRef() };
        const marks = {};
        let order = ["a", "b", "c"];
        let mounts = 0;
        function Item({ id }) {
            const [mark] = React.useState(() => ++mounts);
            marks[id] = mark;
            return React.createElement("li", { ref: refs[id] }, id);
        }
        function App() {
            return React.createElement("ul", null, order.map(id => React.createElement(Item, { key: id, id })));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script("var before = { a: refs.a.current, b: refs.b.current, c: refs.c.current };").unwrap();
    engine.borrow_mut().eval_script(r#"order = ["c", "a", "b"];"#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    // Each item's bullet is part of its rendered text, so the order shows as bullet-and-id pairs. The gap after a
    // bullet is padding, not text.
    assert_eq!(element_text(unwrap_measured(&el)), "•c•a•b", "the reordered list must render in key order");
    engine.borrow_mut().eval_script(r#"
        for (const id of ["a", "b", "c"]) {
            if (refs[id].current !== before[id]) throw Error("host of " + id + " was recreated");
        }
        if (mounts !== 3) throw Error("components remounted: " + mounts);
        if (JSON.stringify(marks) !== JSON.stringify({ a: 1, b: 2, c: 3 })) throw Error("state lost");
    "#).unwrap();
}

#[test]
fn duplicate_keys_fall_back_to_index_without_merging_hosts() {
    let js = r#"
        ReactDOM.createRoot(document.getElementById("root")).render(
            React.createElement("ul", null,
                React.createElement("li", { key: "x" }, "one"),
                React.createElement("li", { key: "x" }, "two")));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        const items = document.querySelectorAll("li");
        if (items.length !== 2 || items[0] === items[1]) throw Error("duplicate keys merged hosts");
    "#).unwrap();
}

#[test]
fn geometry_is_measured_only_for_hosts_that_were_read() {
    let js = r#"
        function App() {
            return React.createElement("div", null, React.createElement("p", null, "x"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = &el else { panic!("Expected root div without a measurement") };
    assert!(!matches!(children[0], Element::Measured(..)), "an unread host must not be measured");
    // A read lays out now, so the text is measured in the same turn.
    engine.borrow_mut().eval_script(r#"
        if (!(document.querySelector("p").offsetWidth > 0)) throw Error("a read must lay out synchronously");
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected the measured root div") };
    let Element::Measured(_, on_layout) = &children[0] else {
        panic!("A read must request measurement for the next frame")
    };
    let mut layout = aura_core::element::LayoutBox { rect: Default::default(), padding: [0.0; 4], border: [0.0; 4], scroll: Default::default() };
    layout.rect.width = 120.0;
    layout.rect.height = 30.0;
    on_layout(layout);
    engine.borrow_mut().eval_script(r#"
        if (document.querySelector("p").offsetWidth !== 120) throw Error("measured width did not reach the host");
    "#).unwrap();
}

#[test]
fn clickable_text_elements_keep_their_handler_and_stay_inline() {
    let js = r#"
        globalThis.log = [];
        function App() {
            return React.createElement("p", null,
                "Go ",
                React.createElement("span", { onClick: () => log.push("span") }, "here"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Paragraph { runs, .. } = &el else { panic!("Inline text with a clickable span must lay out as one paragraph") };
    assert_eq!(runs.len(), 2, "the span is its own run in the paragraph");
    let Some(click) = &runs[1].on_click else {
        panic!("The clickable span must keep its handler")
    };
    click();
    engine.borrow_mut().eval_script(r#"
        if (log.join() !== "span") throw Error("handler did not run: " + log.join());
    "#).unwrap();
}

#[test]
fn text_only_inline_content_flows_as_one_paragraph() {
    let js = r#"
        globalThis.log = [];
        function App() {
            return React.createElement("p", null,
                "If you run a server, enter its URL below. Otherwise you can ",
                React.createElement("a", { onClick: () => log.push("link") }, "learn how to set one up"),
                " and connect it.");
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Paragraph { runs, .. } = &el else { panic!("Text around a link must lay out as one paragraph") };
    let text: String = runs.iter().map(|run| run.text.as_str()).collect();
    assert_eq!(
        text,
        "If you run a server, enter its URL below. Otherwise you can learn how to set one up and connect it."
    );
    assert!(runs[0].on_click.is_none() && runs[2].on_click.is_none(), "plain text keeps no handler");
    let link = runs[1].on_click.clone().expect("the link run keeps its handler");
    link();
    engine.borrow_mut().eval_script(r#"
        if (log.join() !== "link") throw Error("link handler did not run: " + log.join());
    "#).unwrap();

    // Wrapped at 200px with 10px glyphs and 20px lines, the paragraph is exactly as tall as its lines.
    let layout = aura_core::inline::layout_paragraph(
        runs,
        aura_core::inline::WrapMode::Normal,
        Some(200.0),
        &mut |t: &str, _: f32, _: u16, _: f32, _: f32, _: Option<f32>| (t.chars().count() as f32 * 10.0, 20.0),
    );
    assert!(layout.lines.len() > 1, "the sentence wraps");
    assert_eq!(layout.height, layout.lines.len() as f32 * 20.0);
    assert!(layout.lines.iter().all(|line| line.width <= 200.0), "no line overflows the 200px box");
}

/// The painted text of a block whose inline children are text, a link and text, followed by a block: the text
/// boxes other than the block's own, as (y, top of the block), at the given width.
fn inline_line_and_block_at(el: &Element, width: f32) -> (Vec<f32>, f32) {
    let boxes = aura_core::runner::layout_text_boxes(el, width, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>| wrapped_text_size(t, max));
    let line: Vec<f32> = boxes.iter().filter(|(text, _)| text.trim() != "Block").map(|(_, rect)| rect.y).collect();
    let block = boxes.iter().find(|(text, _)| text.trim() == "Block").map(|(_, rect)| rect.y).expect("the block is painted");
    (line, block)
}

#[test]
fn a_link_between_text_spans_shares_one_line_and_wraps_as_one_paragraph() {
    // Heroic's empty-library line: text, a link and text, with a block after it. The three inline children are one
    // paragraph, so they share a line when it fits, wrap together when it does not, and the block starts below them.
    let js = r#"
        function App() {
            return React.createElement("div", { style: { fontSize: 16, lineHeight: 1.5 } },
                React.createElement("span", null, "Log in with your "),
                React.createElement("a", { onClick: () => {} }, "Epic"),
                React.createElement("span", null, " account."),
                React.createElement("div", { style: { marginTop: 10 } }, "Block"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected the block") };
    assert!(matches!(children[0], Element::Paragraph { .. }), "the inline children lay out as one paragraph");

    let (wide_line, _) = inline_line_and_block_at(&el, 600.0);
    assert_eq!(wide_line.len(), 3, "the text, link and text are painted");
    assert!(wide_line.iter().all(|y| *y == wide_line[0]), "a line that fits holds every segment: {wide_line:?}");

    let (narrow_line, block_y) = inline_line_and_block_at(&el, 150.0);
    assert!(narrow_line.iter().any(|y| *y != narrow_line[0]), "the paragraph wraps at 150px: {narrow_line:?}");
    let last_line = narrow_line.iter().cloned().fold(f32::MIN, f32::max);
    assert!(block_y >= last_line + 20.0, "the block starts below the paragraph's last line");
}

#[test]
fn a_link_run_beside_a_block_fires_its_handler_and_plain_text_does_not() {
    let js = r#"
        globalThis.log = [];
        function App() {
            return React.createElement("div", null,
                React.createElement("span", null, "Log in with your "),
                React.createElement("a", { onClick: () => log.push("link") }, "Epic"),
                React.createElement("span", null, " account."),
                React.createElement("div", null, "Block"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected the block") };
    let Element::Paragraph { runs, .. } = &children[0] else { panic!("Expected the inline children as one paragraph") };
    assert!(runs[0].on_click.is_none() && runs[2].on_click.is_none(), "plain text has no handler");
    let link = runs[1].on_click.clone().expect("the link run keeps its handler");
    link();
    engine.borrow_mut().eval_script(r#"
        if (log.join() !== "link") throw Error("link handler did not run: " + log.join());
    "#).unwrap();
}

#[test]
fn an_inline_block_link_beside_a_block_stays_an_atom() {
    // Padding makes the link an inline-block, which is laid out as its own box and does not join the paragraph.
    let js = r#"
        function App() {
            return React.createElement("div", null,
                React.createElement("span", null, "Log in "),
                React.createElement("a", { style: { display: "inline-block", padding: 4 }, onClick: () => {} }, "Epic"),
                React.createElement("span", null, " to continue."),
                React.createElement("div", null, "Block"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected the block") };
    assert!(matches!(children[1], Element::Button { .. }), "the inline-block link stays its own box between the text");
}

#[test]
fn a_block_with_a_top_border_and_a_link_keeps_the_border_on_its_paragraph() {
    let js = r#"
        function App() {
            return React.createElement("div", { style: { borderTop: "1px solid #ffffff", paddingTop: 16 } },
                "Have a backup? ",
                React.createElement("a", { onClick: () => {} }, "Restore"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Paragraph { style, runs, .. } = unwrap_measured(&el) else { panic!("Expected the text and link as one paragraph") };
    assert_eq!(style.border_widths[0], 1.0, "the paragraph keeps the block's top border");
    assert!(runs[1].on_click.is_some(), "the link run keeps its handler");
}

/// 10px glyphs and 20px lines, wrapped greedily at words, as the renderer wraps a single run.
fn wrapped_text_size(text: &str, max: Option<f32>) -> (f32, f32) {
    let Some(max) = max else { return (text.chars().count() as f32 * 10.0, 20.0) };
    let (mut lines, mut line) = (1, 0usize);
    for word in text.split_whitespace() {
        let len = word.chars().count();
        if line > 0 && (line + 1 + len) as f32 * 10.0 > max {
            lines += 1;
            line = len;
        } else {
            line = if line == 0 { len } else { line + 1 + len };
        }
    }
    (max, lines as f32 * 20.0)
}

#[test]
fn flex_column_span_wraps_and_the_next_span_starts_below_it() {
    let js = r#"
        function App() {
            const text = { fontSize: 16, lineHeight: 1.5 };
            return React.createElement("div", { style: { display: "flex", flexDirection: "column", width: 200 } },
                React.createElement("span", { style: text },
                    "A sync server keeps your budgets safe and lets you use the app on several devices at once."),
                React.createElement("span", { style: { ...text, marginTop: 10 } },
                    "If you already run a server you can ",
                    React.createElement("a", null, "learn how to set one up"),
                    " and connect it whenever you are ready."));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected the flex column") };
    assert!(matches!(children[0], Element::Span { .. }), "a text-only span is one flex item");
    assert!(matches!(children[1], Element::Paragraph { .. }), "a span with inline children lays out as a paragraph");

    let boxes = aura_core::runner::layout_text_boxes(&el, 400.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>| wrapped_text_size(t, max));
    let box_of = |prefix: &str| {
        boxes.iter().find(|(text, _)| text.starts_with(prefix)).map(|(_, rect)| *rect).expect("the text is painted")
    };
    let first = box_of("A sync server");
    let second = box_of("If you already");
    assert!(first.height > 20.0, "the first span wraps to several lines in its 200px item");
    assert!(
        second.y >= first.y + first.height,
        "the second span must start below the first span's last line ({} < {})",
        second.y,
        first.y + first.height
    );
}

#[test]
fn span_with_display_inline_flex_in_a_flex_column_behaves_as_flex() {
    let js = r#"
        function App() {
            return React.createElement("div", { style: { display: "flex", flexDirection: "column", width: 200 } },
                React.createElement("span", { style: { display: "inline-flex" } },
                    React.createElement("b", null, "one"),
                    React.createElement("i", null, "two")));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected the flex column") };
    let Element::Div { style, children: kids, .. } = unwrap_measured(&children[0]) else {
        panic!("An inline-flex span with two children is a flex box")
    };
    assert_eq!(style.display, aura_core::DisplayMode::Flex, "inline-flex keeps flex layout");
    assert!(!style.inline, "a flex item is blockified, so it is no longer inline");
    assert_eq!(kids.len(), 2, "both children stay in the flex box");
}

#[test]
fn a_link_in_a_paragraph_leaves_one_space_on_each_side() {
    let js = r#"
        globalThis.log = [];
        function App() {
            return React.createElement("div", { style: { width: 600 } },
                React.createElement("p", null,
                    "Otherwise you can ",
                    React.createElement("a", { onClick: () => log.push("link") }, "learn how to set one up"),
                    " and connect it"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let boxes = aura_core::runner::layout_text_boxes(&el, 600.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>| wrapped_text_size(t, max));
    let x_of = |text: &str| boxes.iter().find(|(painted, _)| painted == text).map(|(_, rect)| rect.x).expect("the segment is painted");
    // 10px glyphs: "Otherwise you can " is 180px wide, the link 230px, and the space before "and" 10px.
    let link = x_of("learn how to set one up");
    assert_eq!(link, 180.0);
    assert_eq!(x_of(" and connect it"), link + 230.0, "the text after the link starts with exactly one space");
}

#[test]
fn actual_style_text_with_a_link_in_a_fragment_is_one_paragraph() {
    // Actual's Text is a span with a className inside a fragment in a flex View. <Trans> returns a fragment,
    // and the link is an <a> with a handler and a color.
    let js = r#"
        globalThis.log = [];
        function Trans({ children }) {
            return React.createElement(React.Fragment, null, children);
        }
        function App() {
            return React.createElement("div", { style: { display: "flex", flexDirection: "column", width: 1400 } },
                React.createElement(React.Fragment, null,
                    React.createElement("span", { className: "css-text", style: { fontSize: 16, lineHeight: 1.5, marginTop: 10 } },
                        React.createElement(Trans, null,
                            "If you already run a server, enter its URL below. Otherwise you can",
                            " ",
                            React.createElement("a", { className: "css-link", style: { color: "purple" }, onClick: () => log.push("link") },
                                "learn how to set one up"),
                            " ",
                            React.createElement("span", null, "and connect it whenever you are ready.")))));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected the flex column") };
    let paragraph = match &children[0] {
        Element::Fragment(items) => &items[0],
        other => other,
    };
    let Element::Paragraph { runs, .. } = paragraph else {
        panic!("Text with a link inside a fragment must lay out as one paragraph")
    };
    let text: String = runs.iter().map(|run| run.text.as_str()).collect();
    assert_eq!(
        text,
        "If you already run a server, enter its URL below. Otherwise you can learn how to set one up and connect it whenever you are ready."
    );
    let link = runs.iter().find(|run| run.on_click.is_some()).expect("the link run keeps its handler");
    assert_eq!(link.text, "learn how to set one up");
    (link.on_click.clone().unwrap())();
    engine.borrow_mut().eval_script(r#"
        if (log.join() !== "link") throw Error("link handler did not run: " + log.join());
    "#).unwrap();

    // On one 1400px line, the text after the link starts exactly one 10px space after the link ends.
    let boxes = aura_core::runner::layout_text_boxes(&el, 1400.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>| wrapped_text_size(t, max));
    let rect_of = |painted: &str| boxes.iter().find(|(text, _)| text == painted).map(|(_, rect)| *rect).unwrap_or_else(|| panic!("{painted:?} is not painted; painted: {:?}", boxes.iter().map(|(t, _)| t).collect::<Vec<_>>()));
    let link_rect = rect_of("learn how to set one up");
    let tail = rect_of(" and connect it whenever you are ready.");
    assert_eq!(tail.y, link_rect.y, "the text after the link stays on the link's line");
    assert_eq!(tail.x, link_rect.x + 230.0, "the text after the link starts with exactly one space");
}

#[test]
fn actual_link_without_a_handler_or_color_stays_in_the_paragraph() {
    // An <a href> with no onClick and no color has the same style as the text around it, so its runs merge.
    let js = r#"
        function App() {
            return React.createElement("div", { style: { display: "flex", flexDirection: "column", width: 1400 } },
                React.createElement(React.Fragment, null,
                    React.createElement("span", { className: "css-text", style: { fontSize: 16, lineHeight: 1.5, marginTop: 10 } },
                        "If you already run a server, enter its URL below. Otherwise you can",
                        " ",
                        React.createElement("a", { href: "https://actualbudget.org/docs/install/", target: "_blank", rel: "noopener noreferrer" },
                            "learn how to set one up"),
                        " and connect it whenever you are ready.")));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = unwrap_measured(&el) else { panic!("Expected the flex column") };
    let paragraph = match &children[0] {
        Element::Fragment(items) => &items[0],
        other => other,
    };
    let Element::Paragraph { runs, .. } = paragraph else {
        panic!("A link with no handler must not split the text into rows")
    };
    let text: String = runs.iter().map(|run| run.text.as_str()).collect();
    assert_eq!(
        text,
        "If you already run a server, enter its URL below. Otherwise you can learn how to set one up and connect it whenever you are ready."
    );
}

#[test]
fn inline_span_wraps_unless_css_says_nowrap() {
    let js = r#"
        function App() {
            const text = "A sync server keeps your budgets safe and lets you use the app on several devices at once.";
            return React.createElement("div", null,
                React.createElement("div", { style: { width: 200 } },
                    React.createElement("span", { style: { fontSize: 16 } }, text)),
                React.createElement("div", { style: { width: 200 } },
                    React.createElement("span", { className: "nowrap", style: { fontSize: 16 } }, text)));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine(".nowrap { white-space: nowrap; }", js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let boxes = aura_core::runner::layout_text_boxes(&el, 400.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>| wrapped_text_size(t, max));
    let heights: Vec<f32> = boxes.iter().map(|(_, rect)| rect.height).collect();
    assert_eq!(heights.len(), 2, "each box paints its span");
    assert!(heights[0] > 20.0, "an inline span wraps inside its 200px box, got {}", heights[0]);
    assert_eq!(heights[1], 20.0, "white-space: nowrap from CSS keeps the span on one line");
}

#[test]
fn react_img_onload_and_onerror_fire_through_the_loader() {
    // 127.0.0.1 server: `/ok.svg` is a small SVG, anything else is a 404.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for accepted in listener.incoming() {
            let Ok(mut stream) = accepted else { continue };
            std::thread::spawn(move || {
                use std::io::{Read, Write};
                let mut raw = Vec::new();
                let mut chunk = [0u8; 1024];
                while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                }
                let path = String::from_utf8_lossy(&raw).split_whitespace().nth(1).unwrap_or("/").to_string();
                let reply = if path == "/ok.svg" {
                    let body = r#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2"><rect width="2" height="2" fill="red"/></svg>"#;
                    format!("HTTP/1.1 200 OK\r\nContent-Type: image/svg+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                };
                let _ = stream.write_all(reply.as_bytes());
            });
        }
    });
    let js = format!(r#"
        globalThis.__events = [];
        function App() {{
            return React.createElement("div", null,
                React.createElement("img", {{ src: "{base}/ok.svg", onLoad: () => __events.push("load") }}),
                React.createElement("img", {{ src: "{base}/missing.svg", onError: () => __events.push("error") }}));
        }}
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#);
    let engine = create_react_engine("", &js).unwrap();
    // Loads start on render, so each pass renders and then ticks until both handlers have fired.
    for _ in 0..800 {
        engine.borrow_mut().render_element(&engine).unwrap();
        engine.borrow_mut().tick();
        if engine.borrow_mut().eval_script(r#"if (__events.length !== 2) throw Error("waiting")"#).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    engine
        .borrow_mut()
        .eval_script(r#"if (!__events.includes("load") || !__events.includes("error") || __events.length !== 2) throw Error("events: " + __events.join(","));"#)
        .unwrap();
}

#[test]
fn dom_properties_reflect_into_the_native_tree() {
    let js = r#"
        function App() {
            return React.createElement("div", null,
                React.createElement("input", { defaultValue: "start" }),
                React.createElement("img", { src: "a.png", alt: "A" }),
                React.createElement("input", { type: "checkbox" }));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        document.querySelector("div").title = "Hello";
        document.querySelector("input").value = "typed";
        document.querySelector("img").src = "b.png";
        document.querySelector("img").alt = "B";
        document.querySelector("img").disabled = true;
        document.querySelectorAll("input")[1].checked = true;
        const tree = __ract_render_frame();
        if (tree.props.title !== "Hello") throw Error("title not reflected");
        if (tree.children[0].props.value !== "typed") throw Error("uncontrolled value not reflected");
        const img = tree.children[1].props;
        if (img.src !== "b.png" || img.alt !== "B" || img.disabled !== true) throw Error("img props: " + JSON.stringify(img));
        if (tree.children[2].props.checked !== true) throw Error("checked not reflected");
        if (document.querySelector("img").src !== "b.png") throw Error("getter disagrees with the native tree");
    "#).unwrap();
}

#[test]
fn controlled_input_takes_property_writes_until_react_changes_it() {
    let js = r#"
        function App() {
            const [text, setText] = React.useState("x");
            globalThis.setText = setText;
            return React.createElement("input", { value: text, onChange: e => setText(e.target.value) });
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        document.querySelector("input").value = "y";
        if (__ract_render_frame().props.value !== "y") throw Error("controlled write was dropped");
        setText("z");
        if (__ract_render_frame().props.value !== "z") throw Error("React value did not win after its change");
    "#).unwrap();
}

#[test]
fn text_input_property_value_reaches_the_native_field() {
    let js = r#"
        ReactDOM.createRoot(document.getElementById("root")).render(
            React.createElement("input", { defaultValue: "start" }));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"document.querySelector("input").value = "typed";"#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::TextInput(props) = &el else { panic!("Expected a text field") };
    assert_eq!(props.value, "typed");
}

#[test]
fn insert_before_places_imperative_children_before_their_react_anchor() {
    let js = r#"
        const list = React.createRef();
        function App() {
            return React.createElement("ul", { ref: list },
                React.createElement("li", { key: "a" }, "A"),
                React.createElement("li", { key: "b" }, "B"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        const x = document.createElement("li");
        x.textContent = "X";
        list.current.insertBefore(x, list.current.childNodes[1]);
        if (Array.from(list.current.childNodes).map(n => n.textContent).join() !== "A,X,B") {
            throw Error("order: " + Array.from(list.current.childNodes).map(n => n.textContent).join());
        }
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    assert_eq!(element_text(unwrap_measured(&el)), "•A•X•B", "the rendered order must match the DOM order");
}

#[test]
fn text_content_and_inner_html_read_react_children() {
    let js = r#"
        const box = React.createRef();
        function App() {
            return React.createElement("div", { ref: box }, "Hello ",
                React.createElement("span", null, "world"), " & more");
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        if (box.current.textContent !== "Hello world & more") throw Error("textContent: " + box.current.textContent);
        if (box.current.innerHTML !== "Hello <span>world</span> &amp; more") throw Error("innerHTML: " + box.current.innerHTML);
    "#).unwrap();
}

#[test]
fn imperative_children_of_body_and_head_render() {
    let js = r#"
        const box = document.createElement("div");
        box.className = "brand";
        box.textContent = "Footer text";
        document.body.appendChild(box);
        const style = document.createElement("style");
        style.textContent = ".brand { gap: 9px; }";
        document.head.appendChild(style);
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement("main", null, "Main"));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Fragment(children) = &el else { panic!("Body children must render after the React tree") };
    assert_eq!(element_text(&children[0]), "Main");
    let Element::Div { style, .. } = &children[1] else { panic!("Expected the appended div") };
    assert_eq!(style.gap, 9.0, "a stylesheet appended to head must apply to body children");
    assert!(element_text(&children[1]).contains("Footer text"));
}

#[test]
fn portal_events_follow_the_container_while_rendering_stays_inline() {
    let js = r#"
        globalThis.log = [];
        const target = document.createElement("section");
        document.body.appendChild(target);
        target.addEventListener("click", () => log.push("target"));
        document.body.addEventListener("click", () => log.push("body"));
        const button = React.createRef();
        function App() {
            return React.createElement("div", null,
                ReactDOM.createPortal(React.createElement("button", { ref: button }, "go"), target));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        button.current.dispatchEvent(new Event("click", { bubbles: true }));
        if (log.join() !== "target,body") throw Error("portal path: " + log.join());
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Fragment(parts) = &el else { panic!("Expected the app div next to the body items") };
    // The portal button has a ref, so its parent app div is measured too.
    let Element::Div { .. } = unwrap_measured(&parts[0]) else { panic!("Expected the app div") };
    assert!(contains_button(&parts[0]), "the portal renders where it is written");
}

#[test]
fn react_click_handlers_bubble_from_the_target_to_the_root() {
    let js = r#"
        globalThis.log = [];
        function App() {
            return React.createElement("div", { onClick: () => log.push("panel") },
                React.createElement("button", { onClick: () => log.push("button") }, "x"),
                React.createElement("button", { onClick: e => { e.stopPropagation(); log.push("stop"); } }, "y"));
        }
        document.addEventListener("click", () => log.push("document"));
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Element::Div { children, .. } = &el else { panic!("Expected the app div") };
    let Element::Button { on_click: Some(first), .. } = &children[0] else { panic!("Expected the first button") };
    first();
    engine.borrow_mut().eval_script(r#"
        if (log.join() !== "button,panel,document") throw Error("order: " + log.join());
        log.length = 0;
    "#).unwrap();
    let Element::Button { on_click: Some(second), .. } = &children[1] else { panic!("Expected the second button") };
    second();
    engine.borrow_mut().eval_script(r#"
        if (log.join() !== "stop") throw Error("stopPropagation must end the chain: " + log.join());
    "#).unwrap();
}

#[test]
fn react_hosts_own_no_closures_and_no_lazy_maps() {
    let js = r#"
        const box = React.createRef();
        function App() {
            return React.createElement("div", { ref: box, className: "a" }, React.createElement("span", null, "x"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        const fp = __ract_host_footprint(box.current);
        if (fp.ownFunctions !== 0 || fp.lazyMaps !== 0 || fp.imperativeChildren !== 0) {
            throw Error("host footprint: " + JSON.stringify(fp));
        }
    "#).unwrap();
}

#[test]
fn input_refs_are_real_hosts_for_dom_queries() {
    let js = r#"
        globalThis.field = React.createRef();
        function App() {
            return React.createElement("div", null,
                React.createElement("input", { ref: field, id: "q", name: "search", defaultValue: "hi" }));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        if (document.getElementById("q") !== field.current) throw Error("getElementById must find the input ref");
        if (document.querySelector("input[name=search]") !== field.current) throw Error("attribute query failed");
        if (field.current.getAttribute("name") !== "search" || field.current.value !== "hi") {
            throw Error("input host surface broken");
        }
    "#).unwrap();
}

#[test]
fn class_components_run_lifecycles_derived_state_and_error_boundaries() {
    let js = r#"
        globalThis.log = [];
        class Derived extends React.Component {
            static getDerivedStateFromProps(props, state) { return { doubled: props.n * 2 }; }
            componentDidMount() { log.push("mount:" + this.state.doubled); }
            componentDidUpdate(prevProps) { log.push("update:" + prevProps.n + "->" + this.props.n); }
            componentWillUnmount() { log.push("unmount"); }
            render() { return React.createElement("span", null, "d" + this.state.doubled); }
        }
        class Pure extends React.PureComponent {
            render() { log.push("pure-render"); return React.createElement("span", null, "p"); }
        }
        function Boom() { throw new Error("kaboom"); }
        class Boundary extends React.Component {
            constructor(props) { super(props); this.state = { failed: false }; }
            static getDerivedStateFromError() { return { failed: true }; }
            componentDidCatch(error) { log.push("caught:" + error.message); }
            render() { return this.state.failed ? React.createElement("span", null, "fallback") : React.createElement(Boom); }
        }
        globalThis.setN = null;
        function App() {
            const [n, set] = React.useState(1);
            setN = set;
            return React.createElement("div", null,
                n < 3 ? React.createElement(Derived, { n }) : null,
                React.createElement(Pure, { label: "same" }),
                React.createElement(Boundary));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let text = element_text(&el);
    assert!(text.contains("fallback"), "boundary must render its fallback: {text}");
    assert!(text.contains("d2"), "getDerivedStateFromProps must run before render: {text}");
    for step in ["setN(2);", "setN(3);"] {
        engine.borrow_mut().eval_script(step).unwrap();
        for _ in 0..5 {
            engine.borrow_mut().tick();
            let _ = engine.borrow_mut().render_element(&engine).unwrap();
        }
    }
    engine.borrow_mut().eval_script(r#"
        const got = log.join();
        if (!got.includes("mount:2")) throw Error("mount: " + got);
        if (log.filter(x => x.startsWith("update:")).length !== 1) throw Error("didUpdate must fire once per real change: " + got);
        if (log.filter(x => x.startsWith("caught:")).length !== 1) throw Error("a null sibling must not remount the boundary: " + got);
        if (!got.includes("update:1->2")) throw Error("didUpdate: " + got);
        if (!got.includes("unmount")) throw Error("willUnmount: " + got);
        if (!got.includes("caught:kaboom")) throw Error("componentDidCatch: " + got);
        if (log.filter(x => x === "pure-render").length !== 1) throw Error("PureComponent re-rendered: " + got);
    "#).unwrap();
}

#[test]
fn a_class_update_that_sets_state_settles_when_its_parent_passes_fresh_props() {
    // element-web's Dropdown: componentDidUpdate sets state while its props differ from the last render's, and its parent
    // passes a new array on every render. React re-renders the class alone for its own setState, so its props keep their
    // identity and the update ends. The frames must settle too.
    let js = r#"
        globalThis.appRenders = 0;
        globalThis.dropdownRenders = 0;
        globalThis.bump = null;
        class Dropdown extends React.Component {
            componentDidUpdate(prevProps) {
                if (prevProps.items !== this.props.items) this.setState({ top: this.props.items[0] });
            }
            render() { dropdownRenders++; return React.createElement("span", null, String(this.state.top)); }
        }
        function App() {
            const [n, setN] = React.useState(0);
            appRenders++;
            bump = () => setN(n + 1);
            return React.createElement("div", null, React.createElement(Dropdown, { items: ["a", "b"] }));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script("bump()").unwrap();
    // The window loop renders while the page asks for a frame. A frame that never settles keeps asking.
    let mut frames = 0;
    while engine.borrow_mut().tick() {
        let _ = engine.borrow_mut().render_element(&engine).unwrap();
        frames += 1;
        assert!(frames <= 5, "the page kept asking for frames");
    }
    engine.borrow_mut().eval_script(r#"
        if (appRenders !== 2) throw Error("only the parent's own update may render it: " + appRenders);
        if (dropdownRenders !== 3) throw Error("mount, parent update, own update: " + dropdownRenders);
    "#).unwrap();
}

#[test]
fn document_fragments_move_their_children_on_insert() {
    let js = r#"
        globalThis.box = React.createRef();
        function App() { return React.createElement("div", { ref: box }); }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        const frag = document.createDocumentFragment();
        if (!(frag instanceof DocumentFragment) || frag.nodeType !== 11) throw Error("not a fragment");
        if (box.current instanceof DocumentFragment) throw Error("a div is not a fragment");
        const a = document.createElement("span"); a.textContent = "one";
        const b = document.createElement("span"); b.textContent = "two";
        frag.appendChild(a); frag.appendChild(b);
        box.current.appendChild(frag);
        if (box.current.children.length !== 2 || frag.childNodes.length !== 0) {
            throw Error("fragment children must move: " + box.current.children.length + "/" + frag.childNodes.length);
        }
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let text = element_text(&el);
    assert!(text.contains("one") && text.contains("two"), "moved children must render: {text}");
}

#[test]
fn default_props_apply_and_find_dom_node_returns_the_first_host() {
    let js = r#"
        globalThis.found = null;
        class Box extends React.Component {
            componentDidMount() { found = ReactDOM.findDOMNode(this); }
            render() { return React.createElement("section", { className: this.props.tone }, this.props.label); }
        }
        Box.defaultProps = { tone: "calm", label: "fallback-label" };
        function App() { return React.createElement(Box, { label: undefined }); }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    assert!(element_text(&el).contains("fallback-label"), "defaultProps must fill undefined props");
    for _ in 0..3 {
        engine.borrow_mut().tick();
        let _ = engine.borrow_mut().render_element(&engine).unwrap();
    }
    engine.borrow_mut().eval_script(r#"
        if (!found || found.tagName !== "SECTION" || found.className !== "calm") {
            throw Error("findDOMNode: " + (found && found.tagName));
        }
    "#).unwrap();
}

#[test]
fn refs_follow_react_18_rules_and_jsx_keeps_keys() {
    let js = r#"
        globalThis.log = [];
        class Transition extends React.Component {
            render() {
                const { children, ...childProps } = this.props;
                if ("ref" in this.props) log.push("leak:class");
                return children(childProps);
            }
        }
        const Root = React.forwardRef(function Root(props, ref) {
            return React.createElement("div", { ref, className: "root" });
        });
        function Fade({ children }) {
            const own = React.useCallback(n => { if (n) log.push("fade:" + n.tagName); }, []);
            if (children.ref === undefined) log.push("no-element-ref");
            return jsx(Transition, { children: childProps => React.cloneElement(children, Object.assign({ ref: own }, childProps)) });
        }
        globalThis.outer = React.createRef();
        globalThis.inst = React.createRef();
        function Plain(props) { if ("ref" in props) log.push("leak:fn"); return null; }
        function App() {
            return jsx(React.Fragment, { children: [
                jsx(Fade, { children: jsx(Root, { ref: outer }) }, "a"),
                jsx(Transition, { ref: inst, children: () => null }, "b"),
                jsx(Plain, { ref: outer }, "c"),
            ] });
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
        const el = jsx("li", { id: "x" }, "k1");
        if (el.props.key !== "k1") throw Error("jsx dropped the key");
        if (el.key !== "k1" || React.createElement("b").key !== null) throw Error("element.key: " + el.key);
        const byKey = {};
        React.Children.forEach([React.createElement("div", { key: 7 }, "en")], c => { byKey[c.key] = c; });
        if (!byKey["7"]) throw Error("Children.forEach lost the key");
    "#;
    let engine = create_react_engine("", js).unwrap();
    for _ in 0..3 {
        let _ = engine.borrow_mut().render_element(&engine).unwrap();
        engine.borrow_mut().tick();
    }
    engine.borrow_mut().eval_script(r#"
        const got = log.join();
        if (got.includes("leak") || got.includes("no-element-ref")) throw Error(got);
        if (!got.includes("fade:DIV")) throw Error("clone ref must win over leaked props: " + got);
        if (!(inst.current instanceof React.Component)) throw Error("class ref must be the instance");
    "#).unwrap();
}

#[test]
fn hosts_list_attribute_names_and_report_an_element_tag() {
    let js = r#"
        globalThis.box = React.createRef();
        function App() {
            return React.createElement("div", { ref: box, className: "a", id: "x", tabIndex: 0, "data-tooltip-id": "t", onClick: () => {} });
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        box.current.setAttribute("aria-label", "hi");
        const names = box.current.getAttributeNames().sort().join();
        if (names !== "aria-label,class,data-tooltip-id,id,tabindex") throw Error("names: " + names);
        const tag = Object.prototype.toString.call(box.current);
        if (tag.indexOf("Element") < 0) throw Error("toString tag: " + tag);
    "#).unwrap();
}

#[test]
fn hosts_walk_first_last_and_sibling_elements() {
    let js = r#"
        globalThis.box = React.createRef();
        function App() { return React.createElement("div", { ref: box }); }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        const a = document.createElement("i"), b = document.createElement("b");
        box.current.appendChild(a); box.current.appendChild(b);
        const ok = box.current.firstElementChild === a && box.current.lastElementChild === b &&
            box.current.childElementCount === 2 && a.nextElementSibling === b && b.previousElementSibling === a &&
            a.previousElementSibling === null && b.nextSibling === null && box.current.lastChild === b &&
            a.parentNode === box.current;
        if (!ok) throw Error("element navigation broken");
    "#).unwrap();
}

#[test]
fn css_escape_follows_the_cssom_rules() {
    let engine = create_react_engine("", "").unwrap();
    engine.borrow_mut().eval_script(r#"
        const cases = [["a.b", "a\\.b"], ["1x", "\\31 x"], ["-", "\\-"], ["-2", "-\\32 "], ["ok_-z", "ok_-z"], ["a b", "a\\ b"]];
        for (const [input, want] of cases) {
            if (CSS.escape(input) !== want) throw Error(input + " => " + CSS.escape(input));
        }
    "#).unwrap();
}

#[test]
fn css_property_names_answer_in_and_unset_longhands_read_empty() {
    let engine = create_react_engine("", "").unwrap();
    engine.borrow_mut().eval_script(r#"
        const div = document.createElement("div");
        if (!("objectFit" in div.style) || !("objectPosition" in div.style) || !("gridTemplateColumns" in div.style))
            throw Error("standard CSS names are missing");
        if ("fooBar" in div.style) throw Error("a junk name answers in");
        if (div.style.objectFit !== "") throw Error("an unset longhand must read as empty");
        if (document.createElement("modernizr").style.objectFit === undefined) throw Error("Modernizr's probe fails");
        div.style.objectFit = "cover";
        if (div.style.objectFit !== "cover") throw Error("a set value was lost");
        if (!("objectFit" in document.documentElement.style)) throw Error("documentElement style misses CSS names");
        if (getComputedStyle(div).paddingTop !== "0px") throw Error("unset padding must stay 0px");
        if (document.createElement("div").createSVGRect !== undefined) throw Error("a div must not get SVG helpers");
    "#).unwrap();
}

#[test]
fn host_styles_answer_in_for_css_names_and_keep_their_values() {
    let js = r#"
        globalThis.box = React.createRef();
        function App() { return React.createElement("div", { ref: box, style: { gap: 4 } }); }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine("", js).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r#"
        if (!("objectFit" in box.current.style)) throw Error("a rendered host misses CSS names");
        if (box.current.style.gap !== 4) throw Error("React style value lost");
    "#).unwrap();
}

#[test]
fn svg_roots_expose_geometry_helpers_and_matrices_compose() {
    let engine = create_react_engine("", "").unwrap();
    engine.borrow_mut().eval_script(r#"
        const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
        if (svg.tagName !== "svg") throw Error("svg tagName is " + svg.tagName);
        const r1 = svg.createSVGRect(), r2 = svg.createSVGRect();
        if (r1 === r2 || JSON.stringify(r1) !== '{"x":0,"y":0,"width":0,"height":0}') throw Error("createSVGRect");
        const p = svg.createSVGPoint();
        p.x = 1;
        p.y = 2;
        const scaled = p.matrixTransform({ a: 2, b: 0, c: 0, d: 3, e: 10, f: 20 });
        if (scaled.x !== 12 || scaled.y !== 26 || scaled === p) throw Error("matrixTransform scale and translate");
        const turned = p.matrixTransform({ a: 0, b: 1, c: -1, d: 0, e: 0, f: 0 });
        if (turned.x !== -2 || turned.y !== 1) throw Error("matrixTransform must use b and c");
        const m = svg.createSVGMatrix().translate(10, 20).scale(2);
        if (m.a !== 2 || m.d !== 2 || m.e !== 10 || m.f !== 20) throw Error("translate then scale");
        const inv = m.inverse();
        if (inv.a !== 0.5 || inv.d !== 0.5 || inv.e !== -5 || inv.f !== -10) throw Error("inverse");
        const id = m.multiply(inv);
        if (id.a !== 1 || id.d !== 1 || id.e !== 0 || id.f !== 0) throw Error("multiply by the inverse");
        if (!Number.isNaN(svg.createSVGMatrix().scale(0).inverse().a)) throw Error("a singular inverse is NaN");
    "#).unwrap();
}

#[test]
fn iframe_sandbox_is_a_live_token_list_over_the_attribute() {
    let engine = create_react_engine("", "").unwrap();
    engine.borrow_mut().eval_script(r#"
        const frame = document.createElement("iframe");
        frame.sandbox = "allow-scripts allow-forms";
        if (frame.sandbox.length !== 2 || !frame.sandbox.contains("allow-forms")) throw Error("initial tokens");
        frame.sandbox.add("allow-same-origin");
        if (frame.getAttribute("sandbox") !== "allow-scripts allow-forms allow-same-origin") throw Error("add must reach the attribute");
        frame.sandbox.remove("allow-forms");
        if (frame.sandbox.toggle("allow-popups") !== true || frame.sandbox.toggle("allow-scripts", false) !== false)
            throw Error("toggle results");
        if (frame.sandbox.item(0) !== "allow-same-origin" || frame.sandbox.value !== "allow-same-origin allow-popups")
            throw Error("item or value: " + frame.sandbox.value);
        const seen = [];
        for (const token of frame.sandbox) seen.push(token);
        if (seen.join() !== "allow-same-origin,allow-popups" || String(frame.sandbox) !== frame.sandbox.value)
            throw Error("iteration or toString");
        frame.setAttribute("sandbox", "allow-top-navigation");
        if (frame.sandbox.toString() !== "allow-top-navigation") throw Error("setAttribute must update the list");
        frame.removeAttribute("sandbox");
        if (frame.sandbox.length !== 0 || frame.hasAttribute("sandbox")) throw Error("removeAttribute");
        if (document.createElement("div").sandbox !== undefined) throw Error("only iframes get sandbox");
    "#).unwrap();
}

#[test]
fn head_links_are_queryable_and_listed_in_style_sheets_after_load() {
    let dir = link_public_dir();
    std::fs::write(dir.join("theme.css"), ".theme-probe { color: #0000ff; }").unwrap();
    let engine = create_react_engine("", "").unwrap();
    engine.borrow_mut().eval_script(r#"
        globalThis.link = document.createElement("link");
        link.rel = "stylesheet";
        link.href = "theme.css";
        link.dataset.mxTheme = "dark";
        if (link.dataset.mxTheme !== "dark" || link.getAttribute("data-mx-theme") !== "dark")
            throw Error("dataset is not the attribute");
        if (link.getAttribute("href") !== "theme.css" || link.href !== "http://localhost/theme.css")
            throw Error("href must stay raw and read back absolute");
        document.head.appendChild(link);
        if (document.querySelectorAll("[data-mx-theme]")[0] !== link) throw Error("head link not found");
        globalThis.meta = document.createElement("meta");
        meta.setAttribute("name", "theme-color");
        document.head.appendChild(meta);
        if (document.querySelector('meta[name="theme-color"]') !== meta) throw Error("head meta not found");
    "#).unwrap();
    // Microtasks run at the end of each eval, so the sheet entry is checked in the next one.
    engine.borrow_mut().eval_script(r#"
        const sheet = [...document.styleSheets].find(s => s.href === link.href);
        if (!sheet || sheet.ownerNode !== link || sheet.disabled !== false) throw Error("no sheet entry after load");
        if (document.querySelector('link[rel="stylesheet"]') !== link) throw Error("querySelector on head");
        if (document.querySelector("link:first-child") !== link || document.querySelector("link:last-child") !== null)
            throw Error("head children must see their siblings");
        if (document.querySelectorAll('link[rel="stylesheet"], meta[name="theme-color"]').length !== 2)
            throw Error("selector lists must match each part");
        link.disabled = true;
        if (sheet.disabled !== true) throw Error("disabled is not mirrored");
        link.removeAttribute("disabled");
        if (sheet.disabled !== false) throw Error("re-enabling is not mirrored");
        link.setAttribute("disabled", "");
        if (link.disabled !== true || sheet.disabled !== true || link.getAttribute("disabled") !== "")
            throw Error("a boolean attribute written as a string must read as present");
        link.removeAttribute("disabled");
        link.remove();
        if (document.styleSheets.length !== 0 || document.querySelector("[data-mx-theme]") !== null)
            throw Error("link.remove() must drop the entry");
    "#).unwrap();
    // A link removed before its load microtask runs gets no sheet entry.
    engine.borrow_mut().eval_script(r#"
        document.head.appendChild(link);
        document.head.removeChild(link);
    "#).unwrap();
    engine.borrow_mut().eval_script(r#"
        if (document.styleSheets.length !== 0) throw Error("a link removed before load got a sheet entry");
    "#).unwrap();
}

/// Directory served as RACT_PUBLIC_DIR to every test that loads a stylesheet by href. The variable is process-wide,
/// so it always names this one directory. It is there for as long as a test holds what this returns.
pub(crate) fn link_public_dir() -> LinkPublicDir {
    let dir = std::env::temp_dir().join(format!("ract-link-tests-{}", std::process::id()));
    let mut holders = link_dir_holders();
    if *holders == 0 {
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("RACT_PUBLIC_DIR", &dir);
    }
    *holders += 1;
    LinkPublicDir(dir)
}

/// How many tests hold the directory. The last one deletes it, a panic included.
fn link_dir_holders() -> std::sync::MutexGuard<'static, usize> {
    static HOLDERS: std::sync::Mutex<usize> = std::sync::Mutex::new(0);
    HOLDERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) struct LinkPublicDir(std::path::PathBuf);

impl std::ops::Deref for LinkPublicDir {
    type Target = std::path::Path;

    fn deref(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for LinkPublicDir {
    fn drop(&mut self) {
        let mut holders = link_dir_holders();
        *holders -= 1;
        if *holders == 0 {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// The digest a client is given for the bytes of a file of the app at `name`.
fn digest_of(name: &str, bytes: &[u8]) -> [u8; 32] {
    aura_core::AssetFile::of(name.to_string(), bytes).digest
}

#[test]
fn read_asset_returns_the_bytes_of_a_file_whose_digest_matches() {
    let name = "read-asset-match.bin";
    let bytes = b"the bytes the client asked for";
    let dir = link_public_dir();
    std::fs::write(dir.join(name), bytes).unwrap();
    assert_eq!(read_asset(name, &digest_of(name, bytes)), Some(bytes.to_vec()));
}

#[test]
fn read_asset_returns_nothing_for_a_file_whose_digest_differs() {
    let name = "read-asset-mismatch.bin";
    let dir = link_public_dir();
    std::fs::write(dir.join(name), b"the bytes on disk now").unwrap();
    let digest = digest_of(name, b"the bytes the client was given");
    assert_eq!(read_asset(name, &digest), None, "a file that is not the one asked for is not returned");
}

#[test]
fn read_asset_returns_nothing_for_a_path_no_file_of_the_app_has() {
    let name = "read-asset-absent.bin";
    assert_eq!(read_asset(name, &digest_of(name, b"absent bytes")), None, "no file of the app has this path");
    // A file beside the app's folders, with bytes that do match the digest: a path that leaves those folders gets nothing.
    let outside = std::env::temp_dir().join("read-asset-outside.bin");
    std::fs::write(&outside, b"outside bytes").unwrap();
    let escape = "../read-asset-outside.bin";
    assert_eq!(read_asset(escape, &digest_of(escape, b"outside bytes")), None, "a path that leaves the app's folders is refused");
    let _ = std::fs::remove_file(&outside);
}

/// An engine whose only element is a `div.probe`, styled by the given base CSS.
fn probe_engine(css: &str) -> Rc<RefCell<JsEngine>> {
    create_react_engine(css, r#"
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement("div", { className: "probe" }));
    "#).unwrap()
}

/// Color of the probe div, after any pending sheet changes are applied. The root is a fragment once the body has
/// imperative children, so the first div is searched for.
fn probe_color(engine: &Rc<RefCell<JsEngine>>) -> aura_core::Color {
    fn first_div_color(el: &Element) -> Option<aura_core::Color> {
        match el {
            Element::Div { style, .. } => Some(style.color),
            Element::Fragment(children) => children.iter().find_map(first_div_color),
            Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) => first_div_color(inner),
            _ => None,
        }
    }
    let mut js = engine.borrow_mut();
    let root = js.render_element(engine).unwrap();
    first_div_color(&root).expect("Expected div")
}

#[test]
fn injected_style_applies_until_its_host_is_removed() {
    let engine = probe_engine("");
    let base = probe_color(&engine);
    engine.borrow_mut().eval_script(r#"
        globalThis.sheet = document.createElement("style");
        sheet.textContent = ".probe { color: #ff0000; }";
        document.body.appendChild(sheet);
    "#).unwrap();
    assert_eq!(probe_color(&engine), aura_core::Color::hex("#ff0000"));
    let raw_len = engine.borrow().stylesheet().raw_css_len();
    engine.borrow_mut().eval_script(r#"sheet.textContent = ".probe { color: #ff0000; }";"#).unwrap();
    assert_eq!(probe_color(&engine), aura_core::Color::hex("#ff0000"));
    assert_eq!(engine.borrow().stylesheet().raw_css_len(), raw_len, "the same text must not inject again");
    engine.borrow_mut().eval_script(r#"sheet.textContent = ".probe { color: #00ff00; }";"#).unwrap();
    assert_eq!(probe_color(&engine), aura_core::Color::hex("#00ff00"));
    engine.borrow_mut().eval_script("sheet.remove();").unwrap();
    assert_eq!(probe_color(&engine), base);
}

#[test]
fn later_injected_sheet_wins_and_removing_it_restores_the_earlier_one() {
    let engine = probe_engine("");
    let base = probe_color(&engine);
    engine.borrow_mut().eval_script(r#"
        globalThis.first = document.createElement("style");
        first.textContent = ".probe { color: #ff0000; }";
        document.body.appendChild(first);
        globalThis.second = document.createElement("style");
        second.textContent = ".probe { color: #00ff00; }";
        document.body.appendChild(second);
    "#).unwrap();
    assert_eq!(probe_color(&engine), aura_core::Color::hex("#00ff00"));
    engine.borrow_mut().eval_script("second.remove();").unwrap();
    assert_eq!(probe_color(&engine), aura_core::Color::hex("#ff0000"));
    engine.borrow_mut().eval_script("first.remove();").unwrap();
    assert_eq!(probe_color(&engine), base);
}

#[test]
fn head_link_applies_its_file_until_disabled_or_removed() {
    let dir = link_public_dir();
    std::fs::write(dir.join("link-theme.css"), ".probe { color: #0000ff; }").unwrap();
    let engine = probe_engine("");
    let base = probe_color(&engine);
    engine.borrow_mut().eval_script(r#"
        globalThis.link = document.createElement("link");
        link.rel = "stylesheet";
        link.href = "/link-theme.css";
        document.head.appendChild(link);
    "#).unwrap();
    assert_eq!(probe_color(&engine), aura_core::Color::hex("#0000ff"));
    engine.borrow_mut().eval_script(r#"
        if (document.styleSheets[0].ownerNode !== link || document.styleSheets[0].disabled !== false) throw Error("no entry");
        link.disabled = true;
        if (document.styleSheets[0].disabled !== true) throw Error("disabled is not mirrored");
    "#).unwrap();
    assert_eq!(probe_color(&engine), base);
    engine.borrow_mut().eval_script("link.disabled = false;").unwrap();
    assert_eq!(probe_color(&engine), aura_core::Color::hex("#0000ff"));
    engine.borrow_mut().eval_script("link.remove();").unwrap();
    assert_eq!(probe_color(&engine), base);
}

#[test]
fn head_link_appended_disabled_is_not_applied_until_enabled() {
    let dir = link_public_dir();
    std::fs::write(dir.join("late-theme.css"), ".probe { color: #0000ff; }").unwrap();
    let engine = probe_engine("");
    let base = probe_color(&engine);
    engine.borrow_mut().eval_script(r#"
        globalThis.link = document.createElement("link");
        link.rel = "stylesheet";
        link.href = "/late-theme.css";
        link.disabled = true;
        document.head.appendChild(link);
    "#).unwrap();
    assert_eq!(probe_color(&engine), base);
    engine.borrow_mut().eval_script("link.disabled = false;").unwrap();
    assert_eq!(probe_color(&engine), aura_core::Color::hex("#0000ff"));
}

#[test]
fn head_link_to_a_missing_file_fires_onerror_and_gets_no_entry() {
    let engine = probe_engine("");
    engine.borrow_mut().eval_script(r#"
        globalThis.failed = false;
        globalThis.link = document.createElement("link");
        link.rel = "stylesheet";
        link.href = "/no-such-theme.css";
        link.onerror = function () { failed = true; };
        document.head.appendChild(link);
    "#).unwrap();
    engine.borrow_mut().eval_script(r#"
        if (failed !== true) throw Error("onerror did not fire");
        if (document.styleSheets.length !== 0) throw Error("a missing file got an entry");
        if (__ract_eval_local_css("/no-such-theme.css") !== -1) throw Error("a missing file must be -1");
    "#).unwrap();
}

#[test]
fn link_to_the_initial_stylesheet_is_not_injected_again() {
    let css = ".probe { color: #123456; }";
    let dir = link_public_dir();
    std::fs::write(dir.join("initial-theme.css"), css).unwrap();
    let engine = probe_engine(css);
    let initial = aura_core::Color::hex("#123456");
    assert_eq!(probe_color(&engine), initial);
    let raw_len = engine.borrow().stylesheet().raw_css_len();
    engine.borrow_mut().eval_script(r#"
        globalThis.link = document.createElement("link");
        link.rel = "stylesheet";
        link.href = "/initial-theme.css";
        document.head.appendChild(link);
    "#).unwrap();
    assert_eq!(probe_color(&engine), initial);
    assert_eq!(engine.borrow().stylesheet().raw_css_len(), raw_len, "the initial CSS must not be injected again");
    engine.borrow_mut().eval_script(r#"
        if (document.styleSheets.length !== 1) throw Error("the link needs its entry");
        if (__ract_eval_local_css("/initial-theme.css") !== 0) throw Error("the initial CSS must map to id 0");
        __ract_remove_css(0);
    "#).unwrap();
    assert_eq!(probe_color(&engine), initial, "the runner's own CSS cannot be removed");
}

#[test]
fn add_only_frames_merge_each_sheet_without_a_full_rebuild() {
    let engine = probe_engine("");
    probe_color(&engine);
    let rebuilds = engine.borrow().css_full_rebuilds();
    for i in 0..200 {
        engine.borrow_mut().eval_script(&format!(
            r#"globalThis.lastSheet = __ract_inject_css(".n{i} {{ padding-top: {i}px; }}");"#
        )).unwrap();
        probe_color(&engine);
    }
    assert_eq!(engine.borrow().css_full_rebuilds(), rebuilds, "add-only frames must merge in place");
    let padding_top = |class: &str| engine.borrow().stylesheet().resolve("div", Some(class), None).padding.top;
    assert_eq!(padding_top("n0"), aura_core::Val::Px(0.0));
    assert_eq!(padding_top("n199"), aura_core::Val::Px(199.0));

    engine.borrow_mut().eval_script("__ract_remove_css(globalThis.lastSheet);").unwrap();
    probe_color(&engine);
    assert_eq!(engine.borrow().css_full_rebuilds(), rebuilds + 1, "a removal is a full rebuild");
    assert_eq!(padding_top("n198"), aura_core::Val::Px(198.0));

    engine.borrow_mut().eval_script(r#"__ract_inject_css(":root { --gap: 9px; } .vs { padding-top: var(--gap); }");"#).unwrap();
    probe_color(&engine);
    assert_eq!(engine.borrow().css_full_rebuilds(), rebuilds + 2, "a new variable is a full rebuild");
    assert_eq!(padding_top("vs"), aura_core::Val::Px(9.0));
}

/// The first box in the tree whose style matches, looking through wrappers.
fn find_box_style<'a>(el: &'a Element, matches: &dyn Fn(&aura_core::Style) -> bool) -> Option<&'a aura_core::Style> {
    match el {
        Element::Div { style, children, .. } | Element::Button { style, children, .. } => {
            if matches(style) {
                return Some(style);
            }
            children.iter().find_map(|child| find_box_style(child, matches))
        }
        Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) | Element::Background(inner, _) => find_box_style(inner, matches),
        Element::Fragment(items) => items.iter().find_map(|item| find_box_style(item, matches)),
        _ => None,
    }
}

#[test]
fn modernizr_display_table_probe_lays_out_cells_side_by_side() {
    // Element Web's displaytable probe: two table-cell children of a table are two columns in one row.
    let engine = create_react_engine(
        ".modernizr { display: table } .modernizr div { display: table-cell; padding: 10px }",
        r#"
            function App() {
                return React.createElement("div", { className: "modernizr" },
                    React.createElement("div", null, "A"),
                    React.createElement("div", null, "B"));
            }
            ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
        "#,
    ).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let boxes = aura_core::runner::layout_text_boxes(&el, 400.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>| wrapped_text_size(t, max));
    let rect_of = |painted: &str| boxes.iter().find(|(text, _)| text == painted).map(|(_, rect)| *rect).unwrap_or_else(|| panic!("{painted:?} is not painted"));
    let (first, second) = (rect_of("A"), rect_of("B"));
    assert!(second.x > first.x, "the second cell must be to the right of the first ({} <= {})", second.x, first.x);
    assert_eq!(second.y, first.y, "the cells share one row");
    assert_eq!(first.x, 10.0, "the padding of the first cell");
}

#[test]
fn table_rows_share_their_column_widths() {
    let engine = create_react_engine("", r#"
        function App() {
            return React.createElement("table", null,
                React.createElement("tr", null,
                    React.createElement("td", null, "a"), React.createElement("td", null, "longer text")),
                React.createElement("tr", null,
                    React.createElement("td", null, "xxxxxxxx"), React.createElement("td", null, "b")));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let boxes = aura_core::runner::layout_text_boxes(&el, 400.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>| wrapped_text_size(t, max));
    let rect_of = |painted: &str| boxes.iter().find(|(text, _)| text == painted).map(|(_, rect)| *rect).unwrap_or_else(|| panic!("{painted:?} is not painted"));
    let (a, longer, wide, b) = (rect_of("a"), rect_of("longer text"), rect_of("xxxxxxxx"), rect_of("b"));
    assert_eq!(a.x, wide.x, "column 1 starts at the same x in both rows");
    assert_eq!(longer.x, b.x, "column 2 starts at the same x in both rows");
    assert!(b.x >= wide.x + 80.0, "column 2 starts after the 80px first column ({} < {})", b.x, wide.x + 80.0);
    assert_eq!(longer.y, a.y, "the first row's cells share a line");
    assert!(wide.y > a.y, "the second row is below the first");
}

#[test]
fn colspan_attribute_makes_the_cell_span_its_columns() {
    let engine = create_react_engine("", r#"
        function App() {
            return React.createElement("table", null,
                React.createElement("tr", null, React.createElement("td", { colSpan: 2 }, "wide")),
                React.createElement("tr", null,
                    React.createElement("td", null, "a"), React.createElement("td", null, "b")));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let span_style = find_box_style(&el, &|style| style.grid_column.is_some()).expect("the colspan cell has a grid span");
    assert_eq!(span_style.grid_column.as_ref().map(|line| line.span()), Some(2), "colSpan={{2}} is a two-column span");
}

#[test]
fn clearfix_before_display_table_adds_no_height() {
    let engine = create_react_engine(".clearfix::before { content: \"\"; display: table; clear: both } .clearfix::after { content: \"\"; display: table; clear: both }", r#"
        function App() {
            return React.createElement("div", { className: "clearfix" },
                React.createElement("span", null, "Hello"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let boxes = aura_core::runner::layout_text_boxes(&el, 400.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>| wrapped_text_size(t, max));
    let hello = boxes.iter().find(|(text, _)| text == "Hello").map(|(_, rect)| *rect).expect("Hello is painted");
    assert_eq!(hello.y, 0.0, "the empty clearfix table above it takes no height");
}

/// The first paragraph in the tree, looking through wrappers.
fn find_paragraph(el: &Element) -> Option<&Element> {
    match el {
        Element::Paragraph { .. } => Some(el),
        Element::Div { children, .. } | Element::Button { children, .. } => children.iter().find_map(find_paragraph),
        Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) | Element::Background(inner, _) => find_paragraph(inner),
        Element::Fragment(items) => items.iter().find_map(find_paragraph),
        _ => None,
    }
}

#[test]
fn unsupported_browser_links_share_one_paragraph_and_baseline() {
    // Element Web's unsupported-browser line: text and links in a span inside a paragraph. The links have no
    // colour of their own (its :link rule does not apply here), so their runs merge into the text.
    let engine = create_react_engine("", r#"
        function Link({ href, children }) {
            return React.createElement("a", { href, target: "_blank", rel: "noreferrer noopener" }, children);
        }
        function App() {
            return React.createElement("p", { style: { fontSize: 16, lineHeight: 1.5 } },
                React.createElement("span", null,
                    "For the best experience, use ",
                    React.createElement(Link, { href: "https://google.com/chrome" }, "Chrome"),
                    ", ",
                    React.createElement(Link, { href: "https://firefox.com" }, "Firefox"),
                    ", or ",
                    React.createElement(Link, { href: "https://apple.com/safari" }, "Safari"),
                    "."));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Some(Element::Paragraph { runs, .. }) = find_paragraph(&el) else {
        panic!("The line with links must lay out as one paragraph, not a row of separate items")
    };
    let text: String = runs.iter().map(|run| run.text.as_str()).collect();
    assert_eq!(text, "For the best experience, use Chrome, Firefox, or Safari.");
    let boxes = aura_core::runner::layout_text_boxes(&el, 600.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>| wrapped_text_size(t, max));
    assert!(!boxes.is_empty(), "the line is painted");
    let top = boxes[0].1.y;
    assert!(boxes.iter().all(|(_, rect)| rect.y == top), "every segment of the line sits on one baseline: {boxes:?}");
}

#[test]
fn table_cell_with_inline_text_and_a_link_is_one_paragraph_in_its_column() {
    let engine = create_react_engine("", r#"
        function App() {
            return React.createElement("table", null,
                React.createElement("tr", null,
                    React.createElement("td", null, "Hello ", React.createElement("a", { href: "https://example.com" }, "world")),
                    React.createElement("td", null, "b")));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let Some(Element::Paragraph { runs, .. }) = find_paragraph(&el) else {
        panic!("A cell with inline text and a link lays out as one paragraph")
    };
    let text: String = runs.iter().map(|run| run.text.as_str()).collect();
    assert_eq!(text, "Hello world");
    let boxes = aura_core::runner::layout_text_boxes(&el, 400.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>| wrapped_text_size(t, max));
    // The link is underlined, so its run is painted as its own box beside "Hello ".
    let rect_of = |painted: &str| boxes.iter().find(|(text, _)| text.starts_with(painted)).map(|(_, rect)| *rect).unwrap_or_else(|| panic!("{painted:?} is not painted"));
    let (line, b) = (rect_of("Hello"), rect_of("b"));
    assert_eq!(rect_of("world").y, line.y, "the link's run sits on the paragraph's line: {boxes:?}");
    assert!(b.x >= 110.0, "the second column starts after the 110px paragraph cell ({})", b.x);
    assert_eq!(b.y, line.y, "the second cell is on the same row as the paragraph: {boxes:?}");
}

#[test]
fn modernizr_id_selectors_match_a_react_id_and_an_imperative_probe() {
    // Modernizr styles its probe by id and builds it from script, so both an id prop and a DOM id must match.
    const CSS: &str = "#modernizr{display: table} #modernizr div{display: table-cell; padding: 10px}";
    let engine = create_react_engine(CSS, r#"
        function App() {
            return React.createElement("div", { id: "modernizr" },
                React.createElement("div", null, "A"),
                React.createElement("div", null, "B"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    assert!(find_box_style(&el, &|style| style.display == aura_core::DisplayMode::Table).is_some(), "the id prop matches #modernizr");
    let boxes = aura_core::runner::layout_text_boxes(&el, 400.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>| wrapped_text_size(t, max));
    let rect_of = |painted: &str| boxes.iter().find(|(text, _)| text == painted).map(|(_, rect)| *rect).unwrap_or_else(|| panic!("{painted:?} is not painted"));
    assert!(rect_of("B").x > rect_of("A").x, "the id-styled probe lays its cells side by side");

    let engine = create_react_engine(CSS, r#"
        const probe = document.createElement("div");
        probe.id = "modernizr";
        const first = document.createElement("div");
        first.textContent = "A";
        const second = document.createElement("div");
        second.textContent = "B";
        probe.appendChild(first);
        probe.appendChild(second);
        document.body.appendChild(probe);
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement("span", null, "root"));
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    assert!(find_box_style(&el, &|style| style.display == aura_core::DisplayMode::Table).is_some(), "the DOM id matches #modernizr");
}

#[test]
fn table_without_a_width_shrinks_to_its_columns_in_a_flex_parent() {
    let engine = create_react_engine("", r#"
        function App() {
            return React.createElement("div", { style: { width: 400 } },
                React.createElement("table", null,
                    React.createElement("tr", null,
                        React.createElement("td", null, "a"), React.createElement("td", null, "b"))));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let boxes = aura_core::runner::layout_text_boxes(&el, 400.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>| wrapped_text_size(t, max));
    let b = boxes.iter().find(|(text, _)| text == "b").map(|(_, rect)| *rect).expect("b is painted");
    // The table is as wide as its columns: "a" is 10px, then the 2px spacing, so "b" starts at 12px, not at the 400px edge.
    assert_eq!(b.x, 12.0, "the table shrinks to fit its content");
}

/// Modernizr's testStyles: a probe with two child divs, styled and read in the same turn, before any frame.
/// The style joins document.head, the only place this runtime applies injected CSS.
fn modernizr_probe_js(style: &str) -> String {
    format!(
        r#"
        const probe = document.createElement("div");
        probe.id = "modernizr";
        const first = document.createElement("div");
        const second = document.createElement("div");
        probe.appendChild(first);
        probe.appendChild(second);
        document.body.appendChild(probe);
        const sheet = document.createElement("style");
        sheet.textContent = {style:?};
        document.head.appendChild(sheet);
        const left = first.offsetLeft;
        const right = second.offsetLeft;
        document.head.removeChild(sheet);
        document.body.removeChild(probe);
        if (!(left < right)) throw Error("probe children must lay out left to right: " + left + " " + right);
        "#
    )
}

#[test]
fn modernizr_probe_reads_layout_in_the_same_turn() {
    let engine = create_react_engine("", &modernizr_probe_js(r#"#modernizr{display:flex;direction:ltr}#modernizr div{padding:10px}"#));
    assert!(engine.is_ok(), "{}", engine.err().unwrap_or_default());
}

#[test]
fn modernizr_probe_with_display_table_reads_layout_in_the_same_turn() {
    let engine = create_react_engine("", &modernizr_probe_js(r#"#modernizr{display: table; direction: ltr}#modernizr div{display: table-cell; padding: 10px}"#));
    assert!(engine.is_ok(), "{}", engine.err().unwrap_or_default());
}

#[test]
fn text_span_offset_width_is_measured_synchronously() {
    let engine = create_react_engine("", r#"
        const wrap = document.createElement("div");
        const span = document.createElement("span");
        span.textContent = "hello";
        wrap.appendChild(span);
        wrap.appendChild(document.createElement("span"));
        document.body.appendChild(wrap);
        const width = span.offsetWidth;
        document.body.removeChild(wrap);
        if (!(width > 0)) throw Error("a text span must measure in the same turn: " + width);
    "#);
    assert!(engine.is_ok(), "{}", engine.err().unwrap_or_default());
}

#[test]
fn installed_text_measure_drives_synchronous_widths() {
    let engine = create_react_engine("", r#"
        const wrap = document.createElement("div");
        globalThis.probe = document.createElement("span");
        probe.textContent = "hello";
        wrap.appendChild(probe);
        wrap.appendChild(document.createElement("span"));
        document.body.appendChild(wrap);
    "#).unwrap();
    engine.borrow_mut().set_text_measurer(Box::new(|text, font_size, _, _, _, _| (text.len() as f32 * 100.0, font_size)));
    engine.borrow_mut().eval_script(r#"
        if (probe.offsetWidth !== 500) throw Error("the window measure must size the read: " + probe.offsetWidth);
    "#).unwrap();
}

#[test]
fn geometry_read_inside_a_render_returns_the_last_known_bounds() {
    let engine = create_react_engine("", r##"
        globalThis.seen = [];
        globalThis.readNow = false;
        function App() {
            if (readNow) seen.push(document.querySelector("#probe").offsetWidth);
            return React.createElement("div", { id: "probe" }, "text");
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "##).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r##"
        globalThis.before = document.querySelector("#probe").offsetWidth;
        if (!(before > 0)) throw Error("the first read lays out: " + before);
        readNow = true;
    "##).unwrap();
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r##"
        if (seen.length !== 1 || seen[0] !== before) throw Error("a read during render gets the last known bounds: " + JSON.stringify(seen));
    "##).unwrap();
}

#[test]
fn geometry_reads_share_one_layout_until_a_mutation() {
    let engine = create_react_engine("", r#"
        globalThis.probe = document.createElement("div");
        probe.textContent = "measure me";
        document.body.appendChild(probe);
    "#).unwrap();
    let base = engine.borrow().sync_layout_count();
    engine.borrow_mut().eval_script("for (let i = 0; i < 10; i++) probe.offsetWidth;").unwrap();
    assert_eq!(engine.borrow().sync_layout_count(), base + 1, "ten reads without a mutation lay out once");
    engine.borrow_mut().eval_script(r#"probe.style.width = "120px"; probe.offsetWidth;"#).unwrap();
    assert_eq!(engine.borrow().sync_layout_count(), base + 2, "a mutation followed by a read lays out once more");
    assert!(engine.borrow_mut().is_dirty(), "the frame after a synchronous layout must still render");
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    assert!(has_measured(&el), "the frame after a read must measure the probe");
}

fn has_measured(el: &Element) -> bool {
    match el {
        Element::Measured(..) => true,
        Element::Fragment(items) => items.iter().any(has_measured),
        Element::Div { children, .. } => children.iter().any(has_measured),
        Element::Background(inner, _) => has_measured(inner),
        _ => false,
    }
}

/// The click handler of the first element that has one, depth first.
fn first_click(el: &Element) -> Option<aura_core::ClickHandler> {
    match el {
        Element::Div { on_click: Some(handler), .. } => Some(handler.clone()),
        Element::Div { children, .. } => children.iter().find_map(first_click),
        Element::Fragment(items) => items.iter().find_map(first_click),
        Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) | Element::Background(inner, _) => first_click(inner),
        _ => None,
    }
}

#[test]
fn a_click_from_the_last_frame_still_runs_after_a_sync_layout() {
    // The read renders again with a keyed sibling first, so the callback ids shift; the button keeps its host by key.
    let engine = create_react_engine("", r##"
        globalThis.clicks = 0;
        globalThis.others = 0;
        globalThis.extra = false;
        function App() {
            const kids = [];
            if (extra) kids.push(React.createElement("div", { key: "other", id: "other", onClick: () => { others += 1; } }, "other"));
            kids.push(React.createElement("div", { key: "button", id: "button", onClick: () => { clicks += 1; } }, "press"));
            return React.createElement("div", null, ...kids);
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "##).unwrap();
    let frame = engine.borrow_mut().render_element(&engine).unwrap();
    let click = first_click(&frame).expect("the frame has a click handler");
    engine.borrow_mut().eval_script(r##"
        extra = true;
        if (!(document.querySelector("#button").offsetWidth > 0)) throw Error("the read lays out");
    "##).unwrap();
    click();
    engine.borrow_mut().eval_script(r##"
        if (clicks !== 1 || others !== 0) throw Error("the last frame's click reached its own closure: " + clicks + " " + others);
    "##).unwrap();
}

#[test]
fn a_sync_read_inside_a_scrolled_container_applies_the_window_scroll() {
    let engine = create_react_engine("", r##"
        function App() {
            return React.createElement("div", { className: "list", style: { overflow: "scroll", height: 100 } },
                React.createElement("div", { id: "item", style: { height: 300 } }, "x"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "##).unwrap();
    let scroll = aura_core::events::ScrollOffsets::default();
    engine.borrow_mut().set_scroll_offsets(Rc::clone(&scroll));
    let _ = engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().eval_script(r##"globalThis.before = document.querySelector("#item").getBoundingClientRect().top;"##).unwrap();
    scroll.borrow_mut().insert("list".to_string(), 40.0);
    engine.borrow_mut().eval_script(r##"
        const after = document.querySelector("#item").getBoundingClientRect().top;
        if (after !== before - 40) throw Error("the child moved with the scroll: " + before + " -> " + after);
    "##).unwrap();
}

#[test]
fn the_window_size_is_in_place_before_the_first_script_runs() {
    let config = WindowConfig { width: 1024, height: 700, ..WindowConfig::default() };
    let engine = create_engine("", r##"
        const probe = document.createElement("div");
        document.body.appendChild(probe);
        globalThis.width = probe.offsetWidth;
    "##, "app.js", &config).unwrap();
    engine.borrow_mut().eval_script(r##"if (width !== 1024) throw Error("the first read sees the window width: " + width);"##).unwrap();
}

/// The first span with this text, looking through wrappers.
fn find_span_style<'a>(el: &'a Element, text: &str) -> Option<&'a aura_core::Style> {
    match el {
        Element::Span { style, text: span_text } if span_text == text => Some(style),
        Element::Div { children, .. } | Element::Button { children, .. } => children.iter().find_map(|child| find_span_style(child, text)),
        Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) | Element::Background(inner, _) => find_span_style(inner, text),
        Element::Fragment(items) => items.iter().find_map(|item| find_span_style(item, text)),
        _ => None,
    }
}

#[test]
fn cell_text_centres_in_a_row_as_tall_as_its_tallest_cell() {
    // The second cell has inline runs, so it is a paragraph, and its height makes the row 40px tall.
    let engine = create_react_engine("", r#"
        function App() {
            return React.createElement("table", null,
                React.createElement("tbody", null,
                    React.createElement("tr", null,
                        React.createElement("td", null, "short"),
                        React.createElement("td", { style: { height: 40 } }, "two ", React.createElement("b", null, "lines")))));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let boxes = aura_core::runner::layout_text_boxes(&el, 400.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>| wrapped_text_size(t, max));
    let rect_of = |painted: &str| boxes.iter().find(|(text, _)| text == painted).map(|(_, rect)| *rect).unwrap_or_else(|| panic!("{painted:?} is not painted"));
    assert_eq!(rect_of("short").y, 10.0, "a plain cell's text centres in the 40px row: (40 - 20) / 2");
    assert_eq!(rect_of("lines").y, 10.0, "a cell with inline runs centres its text in the same row");
}

#[test]
fn header_cells_are_bold_and_centred() {
    let engine = create_react_engine("", r#"
        function App() {
            return React.createElement("table", null,
                React.createElement("thead", null,
                    React.createElement("tr", null, React.createElement("th", null, "Head"))));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let head = find_span_style(&el, "Head").expect("Head is painted");
    assert_eq!(head.font_weight, 700, "th text is bold");
    assert_eq!(head.text_align, aura_core::Align::Center, "th text is centred");
}

#[test]
fn col_width_attribute_sets_its_column() {
    // The table sits in a div, as it does in a real app, because a bare root table is given the full width of the root.
    let engine = create_react_engine("", r#"
        function App() {
            return React.createElement("div", null,
                React.createElement("table", null,
                    React.createElement("colgroup", null, React.createElement("col", { width: 120 })),
                    React.createElement("tbody", null,
                        React.createElement("tr", null,
                            React.createElement("td", null, "a"), React.createElement("td", null, "b")))));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let boxes = aura_core::runner::layout_text_boxes(&el, 400.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>| wrapped_text_size(t, max));
    let rect_of = |painted: &str| boxes.iter().find(|(text, _)| text == painted).map(|(_, rect)| *rect).unwrap_or_else(|| panic!("{painted:?} is not painted"));
    assert_eq!(rect_of("b").x, 122.0, "the first column is the 120px col, then the 2px spacing");
}

#[test]
fn table_without_a_width_shrinks_in_a_block_parent() {
    let engine = create_react_engine("", r#"
        function App() {
            return React.createElement("div", { style: { display: "block", width: 400 } },
                React.createElement("table", null,
                    React.createElement("tr", null,
                        React.createElement("td", null, "a"), React.createElement("td", null, "b"))));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let boxes = aura_core::runner::layout_text_boxes(&el, 400.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>| wrapped_text_size(t, max));
    let b = boxes.iter().find(|(text, _)| text == "b").map(|(_, rect)| *rect).expect("b is painted");
    // The same as the flex parent above: the table is as wide as its columns, not as its block parent.
    assert_eq!(b.x, 12.0, "the table shrinks to fit its content in a block parent too");
}

#[test]
fn table_cells_read_their_offsets_synchronously() {
    // Modernizr-style probe in real table markup, built and read in the same turn, before any frame.
    let engine = create_react_engine("", r#"
        const table = document.createElement("table");
        const tbody = document.createElement("tbody");
        const tr = document.createElement("tr");
        const first = document.createElement("td");
        const second = document.createElement("td");
        first.textContent = "a";
        second.textContent = "b";
        tr.appendChild(first);
        tr.appendChild(second);
        tbody.appendChild(tr);
        table.appendChild(tbody);
        // Top-level elements fill the width of the root, so the table sits in a div, as it does in an app.
        const wrap = document.createElement("div");
        wrap.appendChild(table);
        document.body.appendChild(wrap);
        const left = first.offsetLeft;
        const right = second.offsetLeft;
        document.body.removeChild(wrap);
        if (!(left < right)) throw Error("cells must lay out left to right: " + left + " " + right);
        const gap = right - (left + first.offsetWidth);
        if (gap !== 2) throw Error("the cells are separated by the 2px spacing: " + gap);
    "#);
    assert!(engine.is_ok(), "{}", engine.err().unwrap_or_default());
}

#[test]
fn table_at_the_root_shrinks_to_fit() {
    let engine = create_react_engine("", r#"
        function App() {
            return React.createElement("table", null,
                React.createElement("tr", null,
                    React.createElement("td", null, "a"), React.createElement("td", null, "b")));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let boxes = aura_core::runner::layout_text_boxes(&el, 400.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>| wrapped_text_size(t, max));
    let b = boxes.iter().find(|(text, _)| text == "b").map(|(_, rect)| *rect).expect("b is painted");
    // The table is the root, and it is as wide as its columns, as it is in a div.
    assert_eq!(b.x, 12.0, "a table at the root shrinks to fit instead of filling the window");
}

#[test]
fn table_appended_to_body_shrinks_to_fit() {
    let engine = create_react_engine("", r#"
        const table = document.createElement("table");
        const tbody = document.createElement("tbody");
        const tr = document.createElement("tr");
        const first = document.createElement("td");
        const second = document.createElement("td");
        first.textContent = "a";
        second.textContent = "b";
        tr.appendChild(first);
        tr.appendChild(second);
        tbody.appendChild(tr);
        table.appendChild(tbody);
        // No wrapping div: the table is a direct child of the body.
        document.body.appendChild(table);
        const left = table.offsetLeft;
        const width = table.offsetWidth;
        const cellsEnd = second.offsetLeft + second.offsetWidth;
        document.body.removeChild(table);
        if (width >= 512) throw Error("a table without a width stretched to the window: " + width);
        if (left + width !== cellsEnd) throw Error("the table ends where its last cell ends: " + (left + width) + " " + cellsEnd);
    "#);
    assert!(engine.is_ok(), "{}", engine.err().unwrap_or_default());
}

#[test]
fn table_rows_read_their_offsets_synchronously() {
    // A row's box is its cells' box: rows sit one spacing apart, cells are as tall as their row, and the group spans its rows.
    let engine = create_react_engine("", r#"
        const table = document.createElement("table");
        const tbody = document.createElement("tbody");
        const row1 = document.createElement("tr");
        const row2 = document.createElement("tr");
        const cells = ["a", "b", "c", "d"].map((text) => {
            const td = document.createElement("td");
            td.textContent = text;
            return td;
        });
        row1.appendChild(cells[0]);
        row1.appendChild(cells[1]);
        row2.appendChild(cells[2]);
        row2.appendChild(cells[3]);
        tbody.appendChild(row1);
        tbody.appendChild(row2);
        table.appendChild(tbody);
        const wrap = document.createElement("div");
        wrap.appendChild(table);
        document.body.appendChild(wrap);
        const row1Top = row1.offsetTop;
        const row1Height = row1.offsetHeight;
        const row2Top = row2.offsetTop;
        const row2Height = row2.offsetHeight;
        const groupHeight = tbody.offsetHeight;
        const cellHeight = cells[0].offsetHeight;
        document.body.removeChild(wrap);
        if (row1Height <= 0) throw Error("a row reads as no height: " + row1Height);
        if (row2Top !== row1Top + row1Height + 2) throw Error("the second row sits one spacing below the first: " + row2Top);
        if (cellHeight !== row1Height) throw Error("a cell is as tall as its row: " + cellHeight + " " + row1Height);
        if (groupHeight !== row1Height + 2 + row2Height) throw Error("the row group spans its rows: " + groupHeight);
    "#);
    assert!(engine.is_ok(), "{}", engine.err().unwrap_or_default());
}

/// The texts a frame paints for `el`, in paint order, with their boxes.
fn painted_text_boxes(el: &Element) -> Vec<(String, aura_core::ComputedRect)> {
    aura_core::runner::layout_text_boxes(el, 600.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>| wrapped_text_size(t, max))
}

fn painted_string(el: &Element) -> String {
    painted_text_boxes(el).into_iter().map(|(text, _)| text).collect()
}

#[test]
fn display_none_inline_children_paint_nothing() {
    let css = ".gone { display: none }";
    let cases = [
        r#"h("p", null, "Shown ", h("span", { className: "gone" }, "X"))"#,
        r#"h("p", null, "Shown ", h("span", { style: { display: "none" } }, "X"))"#,
        r#"h("p", null, "Shown ", h("span", { hidden: true }, "X"))"#,
        r#"h("p", null, h("span", { className: "gone" }, "X"), "Shown ")"#,
        r#"h("p", null, "Shown ", h("span", null, h("span", { className: "gone" }, "X")))"#,
        r#"h("p", null, "Shown ", h("strong", { className: "gone" }, "X"))"#,
        r#"h("p", null, h("b", null, "Shown "), h("span", { className: "gone" }, "X"), "too")"#,
        r#"h("p", { className: "gone" }, "Shown ", h("span", null, "X"))"#,
        r#"h("div", null, "Shown ", h("span", { className: "gone" }, "X"))"#,
        r#"h("div", null, "Shown ", h("span", { className: "gone" }, "X"), h("div", null, "Block"))"#,
        r#"h("button", null, "Shown ", h("span", { className: "gone" }, "X"))"#,
        r#"h("span", null, "Shown ", h("em", { className: "gone" }, "X"))"#,
        r#"h("div", null, "Shown ", h("input", { className: "gone", value: "X" }))"#,
    ];
    for case in cases {
        let js = format!(
            "function App() {{ const h = React.createElement; return {case}; }}
             ReactDOM.createRoot(document.getElementById('root')).render(React.createElement(App));"
        );
        let engine = create_react_engine(css, &js).unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let painted = painted_string(&el);
        assert!(!painted.contains('X'), "{case} painted {painted:?}");
        assert_eq!(painted.contains("Shown"), !case.starts_with(r#"h("p", { className: "gone" }"#), "{case} painted {painted:?}");
    }
}

#[test]
fn a_class_change_shows_and_hides_an_inline_child() {
    let js = r#"
        function App() {
            const [gone, setGone] = React.useState(true);
            globalThis.setGone = setGone;
            const h = React.createElement;
            return h("p", null, "Shown ", h("span", { className: gone ? "gone" : "" }, "X"));
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let engine = create_react_engine(".gone { display: none }", js).unwrap();
    engine.borrow_mut().render_element(&engine).unwrap();
    for (gone, expected) in [(true, "Shown "), (false, "Shown X"), (true, "Shown ")] {
        engine.borrow_mut().eval_script(&format!("globalThis.setGone({gone});")).unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        assert_eq!(painted_string(&el), expected);
    }
}

/// 10px per character and 20px per line, the fonts ignored.
struct FixedText;

impl aura_core::runner::FrameText for FixedText {
    fn load_font(&mut self, _font: FontFile) {}
    fn use_sans_family(&mut self, _family: &str) {}
    fn measure(&mut self, text: &str, _size: f32, _weight: u16, _line_height: f32, _spacing: f32, _max_width: Option<f32>) -> (f32, f32) {
        (text.chars().count() as f32 * 10.0, 20.0)
    }
}

/// An app drawn as a window draws it, 400 x 300, with its scroll requests applied by the frame.
struct Page {
    host: Rc<AppHost>,
    frame: aura_core::runner::FrameState,
    root: Box<dyn FnMut(&mut HookContext, f64, f64, f64) -> Element>,
}

impl Page {
    fn new(css: &str, source: &str) -> Self {
        let app = AppSource {
            css: css.to_string(),
            source: source.to_string(),
            filename: "app.tsx".to_string(),
            limits: JsLimits::default(),
            setup: Box::new(|_| Ok(())),
        };
        let host = AppHost::start_at(app, (400.0, 300.0, 1.0)).unwrap();
        let frame = aura_core::runner::FrameState::new();
        let measure: aura_core::TextMeasurer = Box::new(|text: &str, _: f32, _: u16, _: f32, _: f32, _: Option<f32>| {
            (text.chars().count() as f32 * 10.0, 20.0)
        });
        host.attach_window(measure, Rc::clone(&frame.interaction.scroll_offsets), Rc::clone(&frame.fonts));
        let root = Box::new(engine_root(Rc::clone(&host)));
        let mut page = Self { host, frame, root };
        page.settle();
        page
    }

    fn draw(&mut self) {
        self.frame.draw(&mut self.root, &mut FixedText, (400, 300), 1.0);
    }

    /// Runs timers and draws until nothing asks for a frame.
    fn settle(&mut self) {
        self.draw();
        for _ in 0..10 {
            if !tick_app(&self.host) {
                return;
            }
            self.draw();
        }
    }

    /// Runs `script` as an event handler would; it throws to fail.
    fn run(&mut self, script: &str) {
        self.host.current().borrow_mut().eval_script(script).unwrap();
    }

    fn offset(&self, id: &str) -> f32 {
        self.frame.interaction.scroll_offsets.borrow().get(id).copied().unwrap_or(0.0)
    }

    /// Runs an event as the window does when no paint comes between it and the one before it.
    fn event(&mut self, event: aura_core::WindowEvent) {
        let mut is_stale = || self.host.current().borrow_mut().is_dirty();
        self.frame.settle(&event, &mut is_stale, &mut self.root, &mut FixedText, (400, 300), 1.0);
        self.frame.input(&event);
    }

    fn wheel(&mut self, x: f32, y: f32, delta_y: f32) {
        self.frame.input(&aura_core::WindowEvent::CursorMoved { x, y });
        self.frame.input(&aura_core::WindowEvent::MouseWheel { delta_x: 0.0, delta_y });
    }
}

#[test]
fn input_that_comes_between_two_paints_of_a_window_each_sees_what_the_one_before_it_did() {
    use aura_core::{ElementState, MouseButton, WindowEvent};
    let mut page = Page::new(
        "input { height: 40px; width: 200px } button { height: 40px; width: 100px }",
        r#"
        function App() {
            const [text, setText] = React.useState("");
            const [count, setCount] = React.useState(0);
            globalThis.count = count;
            return <div>
                <input value={text} onChange={e => setText(e.target.value)}
                    onKeyDown={e => { if (e.key === "Enter") { (globalThis.sent ??= []).push(text); setText(""); } }} />
                <button onClick={() => setCount(count + 1)}>Add</button>
            </div>;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
        "#,
    );
    let click = |page: &mut Page, x: f32, y: f32| {
        for state in [ElementState::Pressed, ElementState::Released] {
            page.event(WindowEvent::MouseInput { button: MouseButton::Left, state, x, y });
        }
    };
    click(&mut page, 20.0, 20.0);
    page.settle();
    for word in ["one", "two"] {
        word.chars().for_each(|ch| page.event(WindowEvent::CharInput(ch)));
        page.event(WindowEvent::KeyInput { virtual_key: 0x0D, state: ElementState::Pressed });
    }
    for _ in 0..3 {
        click(&mut page, 20.0, 60.0);
    }
    page.settle();
    page.run(r#"if (sent.join() !== "one,two" || count !== 3) throw new Error(`${sent.join()} ${count}`);"#);
}

const SCROLL_CSS: &str = ".list { height: 100px; overflow: auto } .row { height: 30px; flex-shrink: 0 } \
    .outer { height: 100px; overflow: auto } .inner { height: 80px; overflow: auto; flex-shrink: 0 } \
    .gap { height: 60px; flex-shrink: 0 } .tall { height: 200px; flex-shrink: 0 } .plain { height: 40px }";

/// Ten 30px rows in a 100px list: the content and the 12px after it are 312px, so it scrolls 212px.
const LIST_APP: &str = r#"
    function App() {
        return <div>
            <div className="list" ref={el => { globalThis.list = el; }} onScroll={e => (globalThis.seen ??= []).push(e.target.scrollTop)}>
                {Array.from({ length: 10 }, (_, i) => <div key={i} className="row" ref={el => { (globalThis.rows ??= [])[i] = el; }}>row</div>)}
            </div>
            <div className="plain" ref={el => { globalThis.plain = el; }}><div className="row">x</div></div>
        </div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

const CHECK: &str = "function eq(a, b) { if (a !== b) throw new Error(`got ${a}, want ${b}`); }\n";

#[test]
fn an_app_writes_and_reads_scroll_offsets_clamped_to_the_content() {
    let mut page = Page::new(SCROLL_CSS, LIST_APP);
    page.run(CHECK);
    page.run("eq(list.scrollTop, 0); eq(list.scrollHeight, 312); eq(list.clientHeight, 100); eq(list.scrollWidth, list.clientWidth);");

    // Read back before any frame: the value the next frame will have.
    page.run("list.scrollTop = 50; eq(list.scrollTop, 50);");
    assert_eq!(page.offset("list"), 0.0);
    page.settle();
    assert_eq!(page.offset("list"), 50.0);

    page.run("list.scrollTop = 99999; eq(list.scrollTop, 212);");
    page.settle();
    assert_eq!(page.offset("list"), 212.0);
    page.run("list.scrollBy(0, -12); eq(list.scrollTop, 200);");
    page.settle();
    page.run("list.scrollBy({ top: -1000 });");
    page.settle();
    assert_eq!(page.offset("list"), 0.0);
    page.run("list.scrollTo({ top: 40, behavior: 'smooth' });");
    page.settle();
    assert_eq!(page.offset("list"), 40.0);
    page.run("list.scroll(0, -5); list.scrollLeft = 30; eq(list.scrollLeft, 0);");
    page.settle();
    assert_eq!(page.offset("list"), 0.0);
}

#[test]
fn a_frame_applies_each_request_once_and_the_user_scroll_after_it_stays() {
    let mut page = Page::new(SCROLL_CSS, LIST_APP);
    page.run("list.scrollTop = 100; list.scrollTop = 60;");
    assert!(tick_app(&page.host));
    page.draw();
    let applied = page.frame.applied_scrolls();
    assert_eq!(applied.len(), 2);
    assert!(applied[0].seq < applied[1].seq);
    assert_eq!(page.offset("list"), 60.0);
    page.wheel(10.0, 10.0, -30.0);
    page.settle();
    page.draw();
    assert!(page.frame.applied_scrolls().is_empty());
    assert_eq!(page.offset("list"), 90.0);
}

#[test]
fn scroll_into_view_lines_a_row_up_as_asked() {
    let mut page = Page::new(SCROLL_CSS, LIST_APP);
    for (from, call, to) in [
        (0, "rows[5].scrollIntoView()", 150.0),
        (0, "rows[5].scrollIntoView({ block: 'start' })", 150.0),
        (0, "rows[5].scrollIntoView({ block: 'center' })", 115.0),
        (0, "rows[5].scrollIntoView({ block: 'end' })", 80.0),
        (0, "rows[5].scrollIntoView(false)", 80.0),
        (0, "rows[5].scrollIntoView({ block: 'nearest' })", 80.0),
        (212, "rows[5].scrollIntoView({ block: 'nearest' })", 150.0),
        (100, "rows[5].scrollIntoView({ block: 'nearest' })", 100.0),
        (100, "rows[9].scrollIntoView({ block: 'start' })", 212.0),
    ] {
        page.run(&format!("list.scrollTop = {from};"));
        page.settle();
        page.run(call);
        page.settle();
        assert_eq!(page.offset("list"), to, "{call} from {from}");
    }
}

#[test]
fn scroll_into_view_moves_every_view_around_the_element() {
    let app = r#"
        function App() {
            return <div className="outer">
                <div className="gap" />
                <div className="inner">
                    {Array.from({ length: 10 }, (_, i) => <div key={i} className="row" ref={el => { (globalThis.rows ??= [])[i] = el; }}>row</div>)}
                </div>
                <div className="tall" />
            </div>;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;
    let mut page = Page::new(SCROLL_CSS, app);
    page.run("rows[5].scrollIntoView();");
    page.settle();
    assert_eq!((page.offset("inner"), page.offset("outer")), (150.0, 60.0));
    page.run("rows[0].scrollIntoView({ block: 'end' });");
    page.settle();
    assert_eq!((page.offset("inner"), page.offset("outer")), (0.0, 0.0));
}

#[test]
fn a_chat_that_grows_and_scrolls_in_one_commit_reaches_the_new_end() {
    for scroll in [
        "list.current.scrollTop = list.current.scrollHeight",
        "list.current.scrollTo({ top: list.current.scrollHeight, behavior: 'smooth' })",
        "end.current.scrollIntoView({ behavior: 'smooth' })",
        "list.current.scrollTop = 1e9",
    ] {
        let app = r#"
            function App() {
                const [count, setCount] = React.useState(5);
                const list = React.useRef(null);
                const end = React.useRef(null);
                globalThis.add = () => setCount(c => c + 3);
                React.useEffect(() => { SCROLL; }, [count]);
                return <div className="list" ref={list}>
                    {Array.from({ length: count }, (_, i) => <div key={i} className="row">message</div>)}
                    <div ref={end} />
                </div>;
            }
            ReactDOM.createRoot(document.getElementById("root")).render(<App />);
        "#
        .replace("SCROLL", scroll);
        let mut page = Page::new(SCROLL_CSS, &app);
        // The effect of the mount runs before any frame has named the boxes, and its scroll is made all the same.
        page.settle();
        assert_eq!(page.offset("list"), 5.0 * 30.0 + 12.0 - 100.0, "{scroll} at the mount");
        for rows in [8.0, 11.0] {
            page.run("add();");
            page.settle();
            // The end marker lines up with the view's top or stops at the last offset, which is the same here.
            assert_eq!(page.offset("list"), rows * 30.0 + 12.0 - 100.0, "{scroll}");
        }
    }
}

#[test]
fn the_scroll_event_fires_for_the_user_and_for_the_app() {
    let mut page = Page::new(SCROLL_CSS, LIST_APP);
    page.run("globalThis.heard = []; list.addEventListener('scroll', () => heard.push(list.scrollTop));");
    page.settle();
    page.wheel(10.0, 10.0, -30.0);
    page.draw();
    page.settle();
    page.run("list.scrollTop = 70;");
    page.settle();
    page.run("if (String(seen) !== '30,70' || String(heard) !== '30,70') throw new Error(seen + ' / ' + heard);");
}

#[test]
fn an_element_that_does_not_scroll_ignores_scrolling() {
    let mut page = Page::new(SCROLL_CSS, LIST_APP);
    page.run(CHECK);
    page.run("plain.scrollTop = 20; plain.scrollBy(0, 20); window.scrollTo(0, 50); eq(plain.scrollTop, 0);");
    page.settle();
    page.run("eq(plain.scrollTop, 0); eq(plain.scrollHeight, plain.clientHeight); eq(list.scrollTop, 0);");
    assert!(page.frame.interaction.scroll_offsets.borrow().is_empty());
}

#[test]
fn two_views_with_one_class_scroll_apart_and_the_window_scrolls_a_root_view() {
    let two = r#"
        ReactDOM.createRoot(document.getElementById("root")).render(<div>
            {[0, 1].map(n => <div key={n} className="list" ref={el => { (globalThis.lists ??= [])[n] = el; }}>
                <div className="tall" />
            </div>)}
        </div>);
    "#;
    let mut page = Page::new(SCROLL_CSS, two);
    page.run("lists[1].scrollTop = 20;");
    page.settle();
    page.run("if (lists[0].scrollTop !== 0 || lists[1].scrollTop !== 20) throw new Error('shared offset');");

    let root = r#"ReactDOM.createRoot(document.getElementById("root")).render(<div className="list"><div className="tall" /></div>);"#;
    let mut page = Page::new(SCROLL_CSS, root);
    page.run("window.scrollTo({ top: 25 });");
    page.settle();
    assert_eq!(page.offset("list"), 25.0);
    page.run("document.documentElement.scrollTop = 0;");
    page.settle();
    assert_eq!(page.offset("list"), 0.0);
}

#[test]
fn visibility_hidden_keeps_its_space_and_paints_nothing() {
    let css = ".inv { visibility: hidden } .seen { visibility: visible }";
    let render = |case: &str| {
        let js = format!(
            "function App() {{ const h = React.createElement; return {case}; }}
             ReactDOM.createRoot(document.getElementById('root')).render(React.createElement(App));"
        );
        let engine = create_react_engine(css, &js).unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        painted_text_boxes(&el)
    };
    let after = |boxes: &[(String, aura_core::ComputedRect)]| {
        boxes.iter().find(|(text, _)| text.contains("after")).map(|(_, rect)| (rect.x, rect.y)).expect("the text after is painted")
    };
    for (shown, hidden) in [
        (r#"h("p", null, "a ", h("span", { style: { color: "red" } }, "X"), " after")"#, r#"h("p", null, "a ", h("span", { className: "inv" }, "X"), " after")"#),
        (r#"h("div", null, h("div", null, h("p", null, "X")), h("div", null, "after"))"#, r#"h("div", null, h("div", { className: "inv" }, h("p", null, "X")), h("div", null, "after"))"#),
        (r#"h("div", null, h("p", null, "X ", h("b", null, "X")), h("div", null, "after"))"#, r#"h("div", null, h("p", { className: "inv" }, "X ", h("b", null, "X")), h("div", null, "after"))"#),
        (r#"h("div", null, h("span", null, "X"), h("div", null, "after"))"#, r#"h("div", null, h("span", { style: { visibility: "hidden" } }, "X"), h("div", null, "after"))"#),
    ] {
        let (shown, boxes) = (render(shown), render(hidden));
        assert!(boxes.iter().all(|(text, _)| !text.contains('X')), "{hidden} painted {boxes:?}");
        assert_eq!(after(&boxes), after(&shown), "{hidden} keeps the space");
    }
    // A descendant that sets `visible` is painted inside a hidden box.
    for case in [
        r#"h("div", { className: "inv" }, h("div", null, "X"), h("div", { className: "seen" }, "after"))"#,
        r#"h("p", { className: "inv" }, "X ", h("span", { className: "seen" }, "after"))"#,
    ] {
        let boxes = render(case);
        assert!(boxes.iter().all(|(text, _)| !text.contains('X')), "{case} painted {boxes:?}");
        after(&boxes);
    }
}

/// The lines a frame paints for `jsx`, a child of the root, with the texts of one line joined. `e` is an empty string.
fn painted_lines(jsx: &str) -> Vec<String> {
    let js = format!(
        r#"function App() {{ const e = "", ana = "ana"; return <div>{jsx}</div>; }}
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#
    );
    let engine = create_react_engine_with_filename("", &js, "App.tsx").unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    let mut lines: Vec<(f32, String)> = Vec::new();
    for (text, rect) in painted_text_boxes(&el) {
        match lines.last_mut() {
            Some((y, line)) if *y == rect.y => line.push_str(&text),
            _ => lines.push((rect.y, text)),
        }
    }
    lines.into_iter().map(|(_, line)| line).collect()
}

#[test]
fn a_fragment_inside_text_does_not_break_the_line() {
    for tag in ["div", "span", "p", "button", "li style={{ listStyle: 'none' }}"] {
        let name = tag.split(' ').next().unwrap();
        for (children, line) in [
            ("User [{e}]", "User []"),
            ("User [<></>]", "User []"),
            ("User [<><></>{e}</>]", "User []"),
            ("a <>b</> c", "a b c"),
            ("a <>b<>{ana}</></> c", "a bana c"),
            ("a {[\"b\", \"d\"]} c", "a bd c"),
            ("a <><b>b</b></> c", "a b c"),
            // These never had a fragment between texts.
            ("{`User [${e}]`}", "User []"),
            ("User [{null}]", "User []"),
            ("User [{false}]", "User []"),
            ("User [{0}]", "User [0]"),
            ("User [{ana}]", "User [ana]"),
            ("{e}User []", "User []"),
            ("User []{e}", "User []"),
            ("User [{e}<b>x</b>]", "User [x]"),
        ] {
            assert_eq!(painted_lines(&format!("<{tag}>{children}</{name}>")), [line], "<{tag}>{children}");
        }
    }
}

#[test]
fn a_block_inside_a_fragment_still_ends_the_line_before_it() {
    assert_eq!(painted_lines("<div>a<><div>block</div>c</></div>"), ["a", "block", "c"]);
    assert_eq!(painted_lines("<div>a <><b>b</b><div>block</div>c</> <b>d</b></div>"), ["a b", "block", "c d"]);
    // The same as with no fragment.
    assert_eq!(painted_lines("<div>a <>{ana}<div>block</div>c</></div>"), painted_lines("<div>a {ana}<div>block</div>c</div>"));
    assert_eq!(painted_lines("<div><><div>one</div></><><div>two</div></></div>"), ["one", "two"]);
}

#[test]
fn the_children_of_keyed_fragments_keep_their_state_and_handler_when_the_list_is_reordered() {
    let js = r#"
        globalThis.clicked = [];
        function Name({ id }) {
            const [first] = React.useState(id + globalThis.round);
            return <button onClick={() => clicked.push(first)}>{first}</button>;
        }
        globalThis.round = 1;
        function App() {
            const [ids, setIds] = React.useState(["a", "b", "c"]);
            globalThis.setIds = setIds;
            return <div>{ids.map(id => <React.Fragment key={id}>{id}:<Name id={id} />{""};</React.Fragment>)}</div>;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;
    fn buttons(el: &Element, out: &mut Vec<(String, aura_core::ClickHandler)>) {
        match el {
            Element::Button { children, on_click, .. } => {
                out.push((children.iter().map(element_text).collect(), on_click.clone().expect("a handler")));
            }
            Element::Div { children, .. } | Element::Fragment(children) => children.iter().for_each(|c| buttons(c, out)),
            Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) => buttons(inner, out),
            _ => {}
        }
    }
    let engine = create_react_engine_with_filename("", js, "App.tsx").unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    assert_eq!(painted_string(&el), "a:a1;b:b1;c:c1;");
    engine.borrow_mut().eval_script(r#"round = 2; setIds(["c", "a", "d", "b"]);"#).unwrap();
    let el = engine.borrow_mut().render_element(&engine).unwrap();
    assert_eq!(painted_string(&el), "c:c1;a:a1;d:d2;b:b1;");
    let mut found = Vec::new();
    buttons(&el, &mut found);
    assert_eq!(found.len(), 4);
    for (_, click) in &found {
        click();
    }
    engine.borrow_mut().eval_script(r#"if (clicked.join() !== "c1,a1,d2,b1") throw Error(clicked.join());"#).unwrap();
}

#[test]
fn texts_beside_a_block_share_a_line() {
    for (children, lines) in [
        ("a {ana}<div>block</div>", &["a ana", "block"][..]),
        ("<div>block</div>a {ana}", &["block", "a ana"]),
        ("a {ana}<div>block</div>c {ana}", &["a ana", "block", "c ana"]),
        ("a {0} z<div>block</div>", &["a 0 z", "block"]),
        ("a <>{ana}</><div>block</div>", &["a ana", "block"]),
        ("a <span>b</span><div>block</div>", &["a b", "block"]),
        ("a <b>b</b><div>block</div>", &["a b", "block"]),
        ("{ana}<div>block</div>", &["ana", "block"]),
        ("{e}<div>block</div>", &["block"]),
        ("a {e}<div>block</div>", &["a ", "block"]),
        ("a {null}{false}<div>block</div>", &["a ", "block"]),
        ("a <span style={{ display: 'none' }}>X</span>b<div>block</div>", &["a b", "block"]),
    ] {
        assert_eq!(painted_lines(&format!("<div>{children}</div>")), lines, "{children}");
    }
    // A list item lays out its text the same way, with its marker or without.
    assert_eq!(painted_lines("<li>a {ana}<div>block</div></li>"), ["•a ana", "block"]);
    assert_eq!(painted_lines("<li style={{ listStyle: 'none' }}>a {ana}<div>block</div></li>"), ["a ana", "block"]);
}

#[test]
fn texts_that_follow_one_another_in_a_flex_box_are_one_item() {
    let items = |jsx: String| {
        let js = format!(
            r#"function App() {{ const e = "", ana = "ana", Text = "Text"; return <div>{jsx}</div>; }}
            ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#
        );
        let engine = create_react_engine_with_filename("", &js, "App.tsx").unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        painted_text_boxes(&el).into_iter().map(|(text, _)| text).collect::<Vec<_>>()
    };
    for (tag, style) in [
        ("div", "display: 'flex'"),
        ("div", "display: 'inline-flex'"),
        ("div", "display: 'grid'"),
        ("div", "display: 'flex', flexDirection: 'column'"),
        ("span", "display: 'flex'"),
        ("button", "display: 'flex'"),
    ] {
        for (children, expected) in [
            ("User [{ana}]", &["User [ana]"][..]),
            ("User [{e}]", &["User []"]),
            ("User", &["User"]),
            ("{e}", &[]),
            ("{ana} {ana}", &["ana ana"]),
            ("a {null}{false}{ana}", &["a ana"]),
            ("a <>{ana}<></> c</>", &["a ana c"]),
            ("a<span style={{ display: 'none' }}>X</span>b", &["ab"]),
            ("a {ana}<b>x</b>c {ana}", &["a ana", "x", "c ana"]),
            ("<span>a</span><span>b</span>{ana}", &["a", "b", "ana"]),
            ("<Text>a</Text><Text>b</Text>", &["a", "b"]),
        ] {
            let jsx = format!("<{tag} style={{{{ {style} }}}}>{children}</{tag}>");
            // A span or a button of texts alone draws them as its own single text.
            if tag != "div" && children.contains('<') {
                continue;
            }
            assert_eq!(items(jsx.clone()), expected, "{jsx}");
        }
    }
}

/// Whether the element with `onMouseEnter={enter}` in `jsx` hears the pointer enter it, as the pointer goes over all of the window.
fn entered(jsx: &str) -> bool {
    let mut page = Page::new("", &format!(
        r#"const enter = () => {{ globalThis.entered = true; }};
        function App() {{ return <div>{jsx}</div>; }}
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#
    ));
    for y in (5..300).step_by(10) {
        for x in (5..400).step_by(5) {
            page.event(aura_core::WindowEvent::CursorMoved { x: x as f32, y: y as f32 });
        }
    }
    let heard = page.host.current().borrow_mut().eval_script("if (!globalThis.entered) throw Error();").is_ok();
    heard
}

#[test]
fn an_element_deep_in_the_text_beside_a_block_hears_the_pointer() {
    for text in [
        "a <span onMouseEnter={enter}>b</span>",
        "a <span><span onMouseEnter={enter}>b</span></span>",
        "a <span><><span><span onMouseEnter={enter}>b</span> c</span></></span>",
        "a <><span><span onMouseEnter={enter}>b</span></span></>",
    ] {
        for block in [format!("<div>{text}<div>block</div></div>"), format!("<ul><li>{text}<div>block</div></li></ul>")] {
            assert!(entered(&block), "{block}");
        }
    }
    // The text box of a list item with a marker keeps them even in a style of their own.
    for text in ["a <b onMouseEnter={enter}>b</b>", "a <b><i onMouseEnter={enter}>b</i></b>"] {
        assert!(entered(&format!("<ul><li>{text}<div>block</div></li></ul>")), "{text}");
    }
}

#[test]
fn an_element_of_another_style_in_a_text_hears_the_pointer() {
    for tag in ["b", "span style={{ color: 'red' }}", "a", "i", "em", "strong", "code"] {
        let name = tag.split(' ').next().unwrap();
        let text = format!("a <{tag} onMouseEnter={{enter}}>b</{name}>");
        for block in [format!("<div>{text}</div>"), format!("<div>{text}<div>block</div></div>"), format!("<ul><li>{text}</li></ul>")] {
            assert!(entered(&block), "{block}");
        }
    }
}

#[test]
fn a_pointer_handler_does_not_break_the_line_of_a_text_beside_a_block() {
    // As Edge lays them out: the text on one line, and the block on the next.
    for (open, close) in [("<div>", "</div>"), ("<ul style={{ padding: 0, margin: 0 }}><li>", "</li></ul>")] {
        let lines = |span: &str| painted_lines(&format!("{open}a {span}<div>block</div>{close}"));
        let drawn = lines("<span onMouseEnter={() => {}}>b</span>");
        assert_eq!(drawn, lines("<span>b</span>"), "{open}");
        assert_eq!(drawn.len(), 2, "{drawn:?}");
        let mut page = text_page(&format!(
            r#"{open}a <span onMouseEnter={{say("in")}} onMouseLeave={{say("out")}}>b</span><div>block</div>{close}"#
        ));
        moves(&mut page, &[(5.0, 10.0), (35.0, 10.0), (25.0, 30.0)], "");
        moves(&mut page, &[(25.0, 10.0)], "in");
        moves(&mut page, &[(35.0, 10.0)], "out");
    }
}

const HOVER_CSS: &str = ".h:hover { color: #ff0000; } .o:hover { color: #00ff00; } .card:hover .t { color: #ff0000; }\
    .big:hover { font-size: 32px; } .box:hover { background-color: #00ff00; }";

/// A measure whose widths follow the font size, unlike `FixedText`.
struct SizedText;

impl aura_core::runner::FrameText for SizedText {
    fn load_font(&mut self, _font: FontFile) {}
    fn use_sans_family(&mut self, _family: &str) {}
    fn measure(&mut self, text: &str, size: f32, _weight: u16, _line_height: f32, _spacing: f32, _max_width: Option<f32>) -> (f32, f32) {
        (text.chars().count() as f32 * size / 2.0, size)
    }
}

fn hover_page(jsx: &str) -> Page {
    let js = format!(
        r#"function App() {{ return <div>{jsx}<div>block</div></div>; }}
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#
    );
    Page::new(HOVER_CSS, &js)
}

/// The text runs of the frame after the pointer moved to (x, y): each with its place and whether it is red or green.
fn hovering(page: &mut Page, x: f32, y: f32) -> Vec<(String, aura_core::ComputedRect, &'static str)> {
    page.frame.input(&aura_core::WindowEvent::CursorMoved { x, y });
    let (commands, _) = page.frame.draw(&mut page.root, &mut SizedText, (400, 300), 1.0);
    let ink = |r: f32, g: f32| match (r > 0.9, g > 0.9) {
        (true, false) => "red",
        (false, true) => "green",
        _ => "",
    };
    commands
        .into_iter()
        .filter_map(|command| match command {
            aura_render::DisplayCommand::Text { text, rect, color, .. } => Some((text.trim().to_string(), rect, ink(color.r, color.g))),
            _ => None,
        })
        .collect()
}

/// The middle of the run of `text`.
fn middle(page: &mut Page, text: &str) -> (f32, f32) {
    let runs = hovering(page, 399.0, 299.0);
    let (_, rect, _) = runs.iter().find(|run| run.0 == text).unwrap_or_else(|| panic!("no {text:?} in {runs:?}"));
    (rect.x + rect.width / 2.0 - 1.0, rect.y + rect.height / 2.0)
}

/// The runs with an ink while the pointer is on the run of `on`, as "text:ink".
fn inked(page: &mut Page, on: &str) -> String {
    let (x, y) = middle(page, on);
    let runs = hovering(page, x, y);
    runs.iter().filter(|run| !run.2.is_empty()).map(|run| format!("{}:{}", run.0, run.2)).collect::<Vec<_>>().join(" ")
}

#[test]
fn a_css_hover_on_an_inline_element_in_a_text_applies() {
    let mut page = hover_page(r#"a <span className="h">b</span> c"#);
    assert_eq!(inked(&mut page, "b"), "b:red");
    assert_eq!(inked(&mut page, "a"), "", "the pointer left the element");
    assert_eq!(inked(&mut page, "block"), "");
}

#[test]
fn a_hovered_inline_element_that_wraps_changes_on_each_line() {
    let mut page = hover_page(r#"<div style={{ width: 100 }}>aaaa <b className="h">bbbb cccc</b></div>"#);
    assert_eq!(inked(&mut page, "bbbb"), "bbbb:red cccc:red");
    assert_eq!(inked(&mut page, "cccc"), "bbbb:red cccc:red");
    assert_eq!(inked(&mut page, "aaaa"), "");
}

#[test]
fn nested_inline_elements_hover_from_the_inside_out() {
    let mut page = hover_page(r#"x <span className="o">out <b className="h">in</b></span> z"#);
    assert_eq!(inked(&mut page, "in"), "out:green in:red");
    assert_eq!(inked(&mut page, "out"), "out:green in:green");
    assert_eq!(inked(&mut page, "x"), "");
}

#[test]
fn an_inline_element_hovers_in_a_list_item_and_under_a_hovered_box() {
    let mut page = hover_page(r#"<ul><li>a <b className="h">b</b> c</li></ul><div className="card">d <span className="t">e</span> f</div>"#);
    assert_eq!(inked(&mut page, "b"), "b:red");
    assert_eq!(inked(&mut page, "d"), "e:red", "a rule that names the box above");
    let mut page = hover_page(r#"<div className="box"><span className="h">alone</span></div>"#);
    let (x, y) = middle(&mut page, "alone");
    assert_eq!(inked(&mut page, "alone"), "alone:red");
    page.frame.input(&aura_core::WindowEvent::CursorMoved { x, y });
    let (commands, _) = page.frame.draw(&mut page.root, &mut SizedText, (400, 300), 1.0);
    let green = |command: &aura_render::DisplayCommand| matches!(command, aura_render::DisplayCommand::Quad { style, .. } if style.background_color.g > 0.9 && style.background_color.r < 0.1);
    assert!(commands.iter().any(green), "the box around the run keeps its own state");
}

#[test]
fn a_hover_that_changes_the_size_of_a_text_measures_its_paragraph_again() {
    let mut page = hover_page(r#"<div style={{ width: 100 }}>aa <b className="big">bbbb</b> cc</div>"#);
    let at = |runs: &[(String, aura_core::ComputedRect, &'static str)], text: &str| {
        runs.iter().find(|run| run.0 == text).unwrap_or_else(|| panic!("no {text:?} in {runs:?}")).1
    };
    // The first screen was measured by another measure, so the runs are measured again by this one first.
    let (x, y) = middle(&mut page, "bbbb");
    hovering(&mut page, x, y);
    let rest = hovering(&mut page, 399.0, 299.0);
    let (x, y) = (at(&rest, "bbbb").x + 4.0, at(&rest, "bbbb").y + 4.0);
    let over = hovering(&mut page, x, y);
    assert!(at(&over, "bbbb").width > at(&rest, "bbbb").width * 1.5, "{rest:?} {over:?}");
    assert!(at(&over, "block").y > at(&rest, "block").y, "the box below moves down: {rest:?} {over:?}");
    let again = hovering(&mut page, 399.0, 299.0);
    let places = |runs: &[(String, aura_core::ComputedRect, &str)]| runs.iter().map(|run| format!("{run:?}")).collect::<Vec<_>>();
    assert_eq!(places(&again), places(&rest));
}

#[test]
fn a_ref_inside_a_paragraph_is_measured() {
    let mut page = Page::new("", r#"function App() {
            return <p>a <b ref={(el) => { globalThis.measured = el; }}>bcd</b></p>;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#);
    page.run("if (!(measured.getBoundingClientRect().width >= 30)) throw Error('width ' + measured.getBoundingClientRect().width);");
}

#[test]
fn an_inline_flex_display_is_a_row_unless_a_direction_is_named() {
    let css = ".column { flex-direction: column } .flex { display: flex }";
    let in_a_row = |attrs: &str| {
        let js = format!(
            r#"function App() {{ return <div {attrs}><div>a</div><div>b</div></div>; }}
            ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#
        );
        let engine = create_react_engine_with_filename(css, &js, "App.tsx").unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        let boxes = painted_text_boxes(&el);
        boxes[0].1.y == boxes[1].1.y
    };
    for row in [
        "style={{ display: 'flex' }}",
        "style={{ display: 'inline-flex' }}",
        "style={{ display: 'flex', flexDirection: undefined }}",
        r#"style="display: flex""#,
        r#"className="flex""#,
    ] {
        assert!(in_a_row(row), "{row}");
    }
    for column in [
        "",
        "style={{ display: 'block' }}",
        "style={{ display: 'flex', flexDirection: 'column' }}",
        r#"style="display: flex; flex-direction: column""#,
        r#"className="column" style={{ display: 'flex' }}"#,
        r#"className="column" style="display: flex""#,
    ] {
        assert!(!in_a_row(column), "{column}");
    }
}

/// An app of `jsx` in a box, whose elements add to `log` with `say(name)`, a handler.
fn text_page(jsx: &str) -> Page {
    Page::new("", &format!(
        r#"globalThis.log = [];
        const say = (name) => () => {{ log.push(name); }};
        function App() {{ return <div>{jsx}</div>; }}
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#
    ))
}

/// Moves the pointer to each point in turn, and then checks what the app heard since the last call.
fn moves(page: &mut Page, points: &[(f32, f32)], heard: &str) {
    for &(x, y) in points {
        page.event(aura_core::WindowEvent::CursorMoved { x, y });
    }
    page.run(&format!("if (log.join() !== '{heard}') throw Error('heard ' + log.join() + ' at {points:?}'); log.length = 0;"));
}

#[test]
fn a_piece_of_text_that_wraps_hears_the_pointer_over_each_of_its_lines() {
    // 10px a character in a box of 100px: "aaaa bbbb" and then "cccc".
    let mut page = text_page(r#"<div style={{ width: 100 }}>aaaa <b onMouseEnter={say("in")} onMouseLeave={say("out")}>bbbb cccc</b></div>"#);
    moves(&mut page, &[(25.0, 10.0), (45.0, 10.0)], "");
    moves(&mut page, &[(55.0, 10.0), (85.0, 10.0)], "in");
    moves(&mut page, &[(95.0, 10.0)], "out");
    moves(&mut page, &[(5.0, 30.0), (35.0, 30.0)], "in");
    moves(&mut page, &[(45.0, 30.0)], "out");
}

#[test]
fn pieces_of_one_text_hear_the_pointer_each_over_its_own_area() {
    // "x a bc d e": the x is bold, so the text is a paragraph, and the rest is drawn as one string.
    let mut page = text_page(
        r#"<b>x</b> a <span onMouseEnter={say("b")} onMouseLeave={say("-b")}>b<span onMouseEnter={say("c")} onMouseLeave={say("-c")}>c</span></span> <span onMouseEnter={say("d")} onMouseLeave={say("-d")}>d</span> e"#,
    );
    moves(&mut page, &[(5.0, 10.0), (35.0, 10.0)], "");
    moves(&mut page, &[(45.0, 10.0)], "b");
    moves(&mut page, &[(55.0, 10.0)], "c");
    moves(&mut page, &[(65.0, 10.0)], "-c,-b");
    moves(&mut page, &[(75.0, 10.0)], "d");
    moves(&mut page, &[(85.0, 10.0)], "-d");
    // Handlers change nothing of what is drawn.
    let drawn = |jsx: &str| {
        let js = format!(r#"function App() {{ return <div>{jsx}</div>; }} ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#);
        let engine = create_react_engine_with_filename("", &js, "App.tsx").unwrap();
        let el = engine.borrow_mut().render_element(&engine).unwrap();
        painted_text_boxes(&el)
    };
    for (with, without) in [
        ("<b>x</b> a <span onMouseEnter={() => {}}>b</span> c", "<b>x</b> a <span>b</span> c"),
        ("a <b onMouseEnter={() => {}}>b</b> c", "a <b>b</b> c"),
    ] {
        assert_eq!(format!("{:?}", drawn(with)), format!("{:?}", drawn(without)), "{with}");
    }
}

#[test]
fn a_piece_of_text_in_a_list_item_hears_the_pointer() {
    let mut page = text_page(r#"<ul style={{ padding: 0, margin: 0 }}><li>a <b onMouseEnter={say("b")}>b</b></li></ul>"#);
    moves(&mut page, &[(5.0, 10.0)], "");
    moves(&mut page, &[(25.0, 10.0)], "b");
}

#[test]
fn a_link_in_a_text_takes_a_click_over_its_own_area() {
    use aura_core::{ElementState, MouseButton, WindowEvent};
    let mut page = text_page(r#"a <a onClick={say("click")} onMouseEnter={say("in")}>link</a> z"#);
    moves(&mut page, &[(25.0, 10.0)], "in");
    for state in [ElementState::Pressed, ElementState::Released] {
        page.event(WindowEvent::MouseInput { x: 25.0, y: 10.0, button: MouseButton::Left, state });
    }
    moves(&mut page, &[], "click");
}

#[test]
fn an_element_deep_in_the_text_beside_a_block_is_measured_and_scrolled_to() {
    for (open, close) in [("<div>", "</div>"), ("<ul><li>", "</li></ul>")] {
        let mut page = Page::new(SCROLL_CSS, &format!(
            r#"function App() {{
                return <div className="list">
                    <div className="tall" />
                    {open}a <span><span ref={{(el) => {{ globalThis.measured = el; }}}}>bcd</span></span><div>block</div>{close}
                    {open}a <span><span id="target">b</span></span><div>block</div>{close}
                    <div className="tall" />
                </div>;
            }}
            ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#
        ));
        page.run(CHECK);
        page.run("const box = measured.getBoundingClientRect(); eq(box.height, 20); eq(box.width >= 30 && box.top >= 200, true);");
        page.run("document.querySelector('#target').scrollIntoView();");
        page.settle();
        assert!(page.offset("list") >= 240.0, "{open}: scrolled to {}", page.offset("list"));
    }
}

#[test]
fn a_client_of_frames_hovers_a_run_without_the_server_unless_its_measure_changes() {
    use ract_remote::{FrameSender, Mirror, ServerMsg};
    let client = |jsx: &str| {
        let mut page = hover_page(jsx);
        page.frame.interaction.hover_slots = true;
        let (commands, _) = page.frame.draw(&mut page.root, &mut SizedText, (400, 300), 1.0);
        let mut mirror = Mirror::default();
        mirror.apply(ServerMsg::Frame(FrameSender::default().update(&commands))).unwrap();
        mirror
    };
    let inks = |mirror: &Mirror| {
        mirror
            .display()
            .iter()
            .filter_map(|command| match command {
                aura_render::DisplayCommand::Text { text, rect, color, .. } => Some((text.trim().to_string(), *rect, color.r > 0.9)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let mut mirror = client(r#"a <b className="h">b</b> c"#);
    assert!(!mirror.needs_pointer());
    let rect = inks(&mirror).iter().find(|run| run.0 == "b").expect("the run").1;
    assert!(mirror.pointer(rect.x + 1.0, rect.y + 1.0));
    assert!(inks(&mirror).iter().all(|run| run.2 == (run.0 == "b")), "{:?}", inks(&mirror));
    assert!(mirror.pointer(399.0, 299.0));
    assert!(inks(&mirror).iter().all(|run| !run.2), "{:?}", inks(&mirror));

    assert!(client(r#"a <b className="big">b</b> c"#).needs_pointer(), "only the server can measure the text again");
    assert!(!client(r#"<div><span className="h">solo</span><input /></div>"#).needs_pointer());
}

#[test]
fn a_hover_that_changes_the_case_of_a_run_is_left_to_the_server_of_frames() {
    use ract_remote::{FrameSender, Mirror, ServerMsg};
    let mut page = Page::new(".up:hover { text-transform: uppercase; }", r#"ReactDOM.createRoot(document.getElementById("root"))
        .render(<p>a <b className="up">b</b> c</p>);"#);
    page.frame.interaction.hover_slots = true;
    let (commands, _) = page.frame.draw(&mut page.root, &mut SizedText, (400, 300), 1.0);
    let mut mirror = Mirror::default();
    mirror.apply(ServerMsg::Frame(FrameSender::default().update(&commands))).unwrap();
    assert!(mirror.needs_pointer());
}

/// A page of `jsx` beside a block, whose elements with `ref={keep("name")}` are `globalThis.name`.
fn kept_page(css: &str, jsx: &str) -> Page {
    let js = format!(
        r#"const keeps = {{}};
        const keep = (name) => keeps[name] ??= (el) => {{ globalThis[name] = el; }};
        function App() {{ return <div>{jsx}<div ref={{keep("below")}}>block</div></div>; }}
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#
    );
    let mut page = Page::new(css, &js);
    page.settle();
    page
}

/// Checks the box of `globalThis.<name>`, as "x y width height".
fn rect_is(page: &mut Page, name: &str, expected: &str) {
    page.run(&format!(
        "(() => {{ const r = {name}.getBoundingClientRect(); const got = [r.x, r.y, r.width, r.height].map(Math.round).join(' ');
        if (got !== '{expected}') throw Error('{name} is ' + got); }})()"
    ));
}

#[test]
fn a_measured_inline_element_that_wraps_has_the_union_of_its_lines() {
    let mut page = kept_page("", r#"<div style={{ width: 100 }}>aaaa <b ref={keep("b")}>bbbb cccc</b> dd</div>"#);
    rect_is(&mut page, "b", "0 0 90 40");
    rect_is(&mut page, "below", "0 40 400 20");
}

#[test]
fn nested_measured_inline_elements_stay_on_their_line() {
    let mut page = kept_page("", r#"x <span ref={keep("o")}>out <b ref={keep("i")}>in</b></span> z"#);
    rect_is(&mut page, "o", "20 0 60 20");
    rect_is(&mut page, "i", "60 0 20 20");
    rect_is(&mut page, "below", "0 20 400 20");
}

#[test]
fn a_measured_inline_element_in_a_list_item_has_its_own_box() {
    let mut page = kept_page("ul { margin: 0; padding: 0; list-style: none; }", r#"<ul><li>a <b ref={keep("b")}>bcd</b></li></ul>"#);
    rect_is(&mut page, "b", "20 0 30 20");
}

#[test]
fn a_view_scrolls_to_an_inline_element_of_a_paragraph() {
    let mut page = kept_page(
        ".s { width: 100px; height: 40px; overflow-y: auto; }",
        r#"<div className="s"><div>aaaa bbbb cccc dddd eeee <b ref={keep("b")}>ffff</b> gggg hhhh</div></div>"#,
    );
    rect_is(&mut page, "b", "50 40 40 20");
    page.run("b.scrollIntoView()");
    page.settle();
    page.draw();
    assert_eq!(page.offset("s"), 40.0);
    rect_is(&mut page, "b", "50 0 40 20");
}

/// The texts of a frame with the pointer off the page, and then on the run that is `on` there.
fn texts_over(jsx: &str, on: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut page = Page::new(
        ".up:hover { text-transform: uppercase; } .down { text-transform: uppercase; } .down:hover { text-transform: none; }",
        &format!(
            r#"function App() {{ return <div>{jsx}<div>block</div></div>; }}
            ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#
        ),
    );
    let texts = |runs: Vec<(String, aura_core::ComputedRect, &str)>| runs.into_iter().map(|run| run.0).collect::<Vec<_>>();
    let (x, y) = middle(&mut page, on);
    let rest = texts(hovering(&mut page, 399.0, 299.0));
    let over = texts(hovering(&mut page, x, y));
    let again = texts(hovering(&mut page, 399.0, 299.0));
    (rest, over, again)
}

#[test]
fn a_hover_that_changes_the_case_of_a_run_changes_its_text() {
    let (rest, over, again) = texts_over(r#"<p>a <b className="up">bb cc</b> d</p>"#, "bb cc");
    assert_eq!(rest, ["a", "bb cc", "d", "block"]);
    assert_eq!(over, ["a", "BB CC", "d", "block"]);
    assert_eq!(again, rest);
    let (rest, over, again) = texts_over(r#"<p>a <b className="down">bb cc</b> d</p>"#, "BB CC");
    assert_eq!(rest, ["a", "BB CC", "d", "block"]);
    assert_eq!(over, ["a", "bb cc", "d", "block"]);
    assert_eq!(again, rest);
}

#[test]
fn a_hover_that_changes_the_case_of_a_run_measures_its_paragraph_again() {
    // Ten capital sharp ses take twice the room of the small ones, as they are written SS.
    let mut page = Page::new(".up:hover { text-transform: uppercase; }", r#"function App() {
            return <div><div style={{ width: 100 }}>aa <b className="up">ßßßßßßßßßß</b></div><div>block</div></div>;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#);
    let at = |runs: &[(String, aura_core::ComputedRect, &'static str)], text: &str| {
        runs.iter().find(|run| run.0 == text).unwrap_or_else(|| panic!("no {text:?} in {runs:?}")).1
    };
    let (x, y) = middle(&mut page, "ßßßßßßßßßß");
    hovering(&mut page, x, y);
    let rest = hovering(&mut page, 399.0, 299.0);
    let run = at(&rest, "ßßßßßßßßßß");
    let over = hovering(&mut page, run.x + 4.0, run.y + 4.0);
    assert!(at(&over, "SSSSSSSSSSSSSSSSSSSS").width > run.width * 1.5, "{rest:?} {over:?}");
}

/// The frame with the pointer off the page, then on the run of `on`: every command, as text.
fn box_hover(jsx: &str, on: &str) -> (Page, Vec<aura_render::DisplayCommand>) {
    let mut page = Page::new(
        ".h:hover { color: #ff0000; } .pill { padding: 4px; } .pill:hover { background-color: #00ff00; }\
            .row:hover .t { color: #ff0000; } img { width: 20px; height: 20px; }",
        &format!(
            r#"function App() {{ return <div>{jsx}<div>block</div></div>; }}
            ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#
        ),
    );
    let (x, y) = middle(&mut page, on);
    page.frame.input(&aura_core::WindowEvent::CursorMoved { x, y });
    let (commands, _) = page.frame.draw(&mut page.root, &mut SizedText, (400, 300), 1.0);
    (page, commands)
}

#[test]
fn a_css_hover_applies_to_an_inline_element_beside_an_image_or_an_input() {
    for jsx in [
        r#"<div><span className="h">solo</span><input /></div>"#,
        r#"<div><img src="x.png" /><span className="h">solo</span></div>"#,
        r#"<div><img src="x.png" /><a className="h">solo</a></div>"#,
        r#"<div><><span className="h">solo</span></><input /></div>"#,
        r#"<div><span><b className="h">solo</b></span><input /></div>"#,
        r#"<div style={{ overflow: "hidden" }}><span className="h">solo</span></div>"#,
    ] {
        let (mut page, _) = box_hover(jsx, "solo");
        assert_eq!(inked(&mut page, "solo"), "solo:red", "{jsx}");
        assert_eq!(inked(&mut page, "block"), "", "{jsx}");
    }
}

#[test]
fn a_boxed_inline_element_hovers_as_any_box() {
    for jsx in [
        r#"<div><span className="pill">solo</span><input /></div>"#,
        r#"<p>a <span className="pill">solo</span> b</p>"#,
        r#"<div><a className="pill">solo</a><input /></div>"#,
    ] {
        let green = |command: &aura_render::DisplayCommand| matches!(command, aura_render::DisplayCommand::Quad { style, .. } if style.background_color.g > 0.9 && style.background_color.r < 0.1);
        let (mut page, over) = box_hover(jsx, "solo");
        assert!(over.iter().any(green), "{jsx}");
        page.frame.input(&aura_core::WindowEvent::CursorMoved { x: 399.0, y: 299.0 });
        let (rest, _) = page.frame.draw(&mut page.root, &mut SizedText, (400, 300), 1.0);
        assert!(!rest.iter().any(green), "{jsx}");
    }
}

#[test]
fn a_hover_that_adds_padding_to_a_run_of_a_paragraph_moves_the_text_after_it() {
    let mut page = Page::new(".h:hover { padding: 0 8px; border: 1px solid #00ff00; }", r#"function App() {
            return <p>a <span className="h">bb</span> cc</p>;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#);
    let (x, y) = middle(&mut page, "bb");
    let after = |runs: Vec<(String, aura_core::ComputedRect, &str)>| runs.iter().find(|run| run.0 == "cc").expect("cc").1.x;
    let over = after(hovering(&mut page, x, y));
    // The page was laid out with `FixedText`: `SizedText` measures the paragraph from the first hover on.
    let rest = after(hovering(&mut page, 399.0, 299.0));
    assert_eq!(over, rest + 18.0);
}

const TAG_CSS: &str = ".tag { padding: 2px 6px; border: 1px solid #888888; border-radius: 4px; background-color: #eeeeee; }\
    .tint:hover { background-color: #00ff00; color: #ff0000; } .grow:hover { padding: 2px 9px; }";

#[test]
fn the_box_of_an_inline_element_has_its_padding_and_border_and_leaves_the_line_as_tall() {
    for tag in ["span", "code", "kbd", "a"] {
        let mut page = kept_page(TAG_CSS, &format!(r#"x <{tag} className="tag" style={{{{ fontSize: 16 }}}} ref={{keep("t")}}>ab</{tag}> <b ref={{keep("z")}}>z</b>"#));
        rect_is(&mut page, "t", "20 -3 34 26");
        rect_is(&mut page, "z", "64 0 10 20");
        rect_is(&mut page, "below", "0 20 400 20");
    }
    let mut page = kept_page(TAG_CSS, r#"<div style={{ width: 100 }}>aa <span className="tag" ref={keep("t")}>bbb ccc</span> d</div>"#);
    rect_is(&mut page, "t", "0 -3 67 46");
    rect_is(&mut page, "below", "0 40 400 20");
}

#[test]
fn an_inline_box_in_a_p_is_measured_with_what_is_in_it() {
    let mut page = kept_page(
        TAG_CSS,
        r#"<p style={{ margin: 0 }}>x <span className="tag" ref={keep("t")}>a<b ref={keep("i")}>b</b></span> z</p>"#,
    );
    rect_is(&mut page, "t", "20 -3 34 26");
    rect_is(&mut page, "i", "37 0 10 20");
    page.run("if (t.clientWidth !== 32) throw Error('client width ' + t.clientWidth);");
}

#[test]
fn the_padding_of_an_inline_element_takes_the_click_and_the_pointer() {
    use aura_core::{ElementState, MouseButton, WindowEvent};
    let mut page = text_page(
        r#"a <a style={{ padding: "0 10px" }} onClick={say("click")} onMouseEnter={say("in")} onMouseLeave={say("out")}>link</a> z"#,
    );
    moves(&mut page, &[(5.0, 10.0)], "");
    moves(&mut page, &[(22.0, 10.0)], "in");
    for state in [ElementState::Pressed, ElementState::Released] {
        page.event(WindowEvent::MouseInput { x: 22.0, y: 10.0, button: MouseButton::Left, state });
    }
    moves(&mut page, &[(78.0, 10.0)], "click");
    moves(&mut page, &[(85.0, 10.0)], "out");
}

/// The boxes with a border that the frame paints: each with its place, as x, y, width and height, and whether it is green.
fn quads(page: &mut Page, x: f32, y: f32) -> Vec<([f32; 4], bool)> {
    page.frame.input(&aura_core::WindowEvent::CursorMoved { x, y });
    let (commands, _) = page.frame.draw(&mut page.root, &mut SizedText, (400, 300), 1.0);
    let quad = |command| match command {
        aura_render::DisplayCommand::Quad { rect, style } if style.border_width.max(style.border_widths[0]) > 0.0 => {
            Some(([rect.x, rect.y, rect.width, rect.height], style.background_color.g > 0.99))
        }
        _ => None,
    };
    commands.into_iter().filter_map(quad).collect()
}

#[test]
fn the_box_of_an_inline_element_hovers_from_its_padding() {
    let mut page = Page::new(TAG_CSS, r#"ReactDOM.createRoot(document.getElementById("root"))
        .render(<p style={{ margin: 0 }}>a <span className="tag tint">bb</span> c</p>);"#);
    let rest = quads(&mut page, 399.0, 299.0);
    let [(rect, false)] = rest[..] else { panic!("one box behind the text: {rest:?}") };
    let (x, y) = (rect[0] + 2.0, rect[1] + rect[3] / 2.0);
    assert_eq!(quads(&mut page, x, y), [(rect, true)]);
    let red: Vec<String> = hovering(&mut page, x, y).into_iter().filter(|run| run.2 == "red").map(|run| run.0).collect();
    assert_eq!(red, ["bb"]);
}

#[test]
fn a_client_of_frames_hovers_an_inline_box_without_the_server_unless_its_room_changes() {
    use ract_remote::{FrameSender, Mirror, ServerMsg};
    let client = |class: &str| {
        let mut page = Page::new(TAG_CSS, &format!(
            r#"ReactDOM.createRoot(document.getElementById("root"))
                .render(<p style={{{{ margin: 0 }}}}>a <span className="tag {class}">bb</span> c</p>);"#
        ));
        page.frame.interaction.hover_slots = true;
        let (commands, _) = page.frame.draw(&mut page.root, &mut SizedText, (400, 300), 1.0);
        let mut mirror = Mirror::default();
        mirror.apply(ServerMsg::Frame(FrameSender::default().update(&commands))).unwrap();
        mirror
    };
    let boxes = |mirror: &Mirror| {
        let quad = |command: &aura_render::DisplayCommand| match command {
            aura_render::DisplayCommand::Quad { rect, style } if style.border_radius == 4.0 => {
                Some(([rect.x, rect.y, rect.width, rect.height], style.background_color.r < 0.1))
            }
            _ => None,
        };
        mirror.display().iter().filter_map(quad).collect::<Vec<_>>()
    };
    let mut mirror = client("tint");
    assert!(!mirror.needs_pointer());
    let [(rect, false)] = boxes(&mirror)[..] else { panic!("one box: {:?}", boxes(&mirror)) };
    assert!(mirror.pointer(rect[0] + 2.0, rect[1] + 5.0));
    assert_eq!(boxes(&mirror), [(rect, true)]);
    assert!(mirror.pointer(399.0, 299.0));
    assert_eq!(boxes(&mirror), [(rect, false)]);
    assert!(client("grow").needs_pointer(), "only the server can measure the text again");
}
