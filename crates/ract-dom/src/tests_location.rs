use super::*;

/// Lets the queued navigation tasks run, then runs `check`, which reads what they did.
fn after_queued_tasks(engine: &Rc<RefCell<JsEngine>>, check: &str) {
    engine.borrow_mut().tick();
    engine.borrow_mut().eval_script(check).unwrap();
}

#[test]
fn location_assign_pushes_an_entry_and_fires_hashchange_as_a_task() {
    let engine = create_react_engine("", r##"
        globalThis.seen = [];
        addEventListener("hashchange", event => seen.push(event.oldURL + " " + event.newURL));
        globalThis.before = history.length;
        location.assign("#/room/x");
        if (location.hash !== "#/room/x" || history.length !== before + 1) {
            throw Error("assign did not push an entry: " + location.href);
        }
        if (seen.length !== 0) throw Error("hashchange must wait for a queued task");
    "##).unwrap();
    after_queued_tasks(&engine, r##"
        if (seen.join("|") !== "http://localhost/ http://localhost/#/room/x") {
            throw Error("Unexpected hashchange: " + seen.join("|"));
        }
    "##);
}

#[test]
fn location_replace_keeps_the_history_length() {
    let engine = create_react_engine("", r##"
        globalThis.seen = [];
        addEventListener("hashchange", event => seen.push(event.newURL));
        globalThis.before = history.length;
        location.replace("#/home");
        if (location.hash !== "#/home" || history.length !== before) {
            throw Error("replace changed the history length");
        }
    "##).unwrap();
    after_queued_tasks(&engine, r##"
        if (seen.join() !== "http://localhost/#/home") throw Error("Unexpected hashchange: " + seen.join());
    "##);
}

#[test]
fn location_hash_setter_fires_hashchange_with_the_new_fragment() {
    let engine = create_react_engine("", r##"
        globalThis.seen = [];
        addEventListener("hashchange", event => seen.push(event.newURL));
        location.hash = "a";
    "##).unwrap();
    after_queued_tasks(&engine, r##"
        if (location.hash !== "#a" || seen.join() !== "http://localhost/#a") {
            throw Error("Unexpected hash change: " + location.hash + " " + seen.join());
        }
    "##);
}

#[test]
fn location_setters_replace_one_part_and_keep_the_rest() {
    create_react_engine("", r##"
        location.search = "q=2";
        location.hash = "h";
        location.pathname = "room";
        if (location.href !== "http://localhost/room?q=2#h") throw Error("Unexpected href: " + location.href);
        location.href = "/other?x=1#y";
        if (location.pathname !== "/other" || location.search !== "?x=1" || location.hash !== "#y") {
            throw Error("The href setter lost a part: " + location.href);
        }
        location.assign("#t");
        if (location.href !== "http://localhost/other?x=1#t") throw Error("A fragment assign dropped the path: " + location.href);
    "##).unwrap();
}

#[test]
fn history_back_forward_and_go_move_through_the_stack_and_fire_popstate() {
    let engine = create_react_engine("", r##"
        globalThis.seen = [];
        addEventListener("popstate", event => seen.push(event.state === null ? "null" : event.state.n + "@" + location.pathname));
        globalThis.before = history.length;
        history.pushState({ n: 1 }, "", "/a");
        history.pushState({ n: 2 }, "", "/b");
        if (seen.length !== 0 || history.length !== before + 2) throw Error("pushState fired events or missed an entry");
    "##).unwrap();
    engine.borrow_mut().eval_script("history.back();").unwrap();
    after_queued_tasks(&engine, r##"
        if (seen.join() !== "1@/a" || location.pathname !== "/a") throw Error("back: " + seen.join() + " " + location.pathname);
    "##);
    engine.borrow_mut().eval_script("history.forward();").unwrap();
    after_queued_tasks(&engine, r##"
        if (seen.join() !== "1@/a,2@/b" || location.pathname !== "/b") throw Error("forward: " + seen.join());
    "##);
    engine.borrow_mut().eval_script("history.go(-2);").unwrap();
    after_queued_tasks(&engine, r##"
        if (seen.join() !== "1@/a,2@/b,null" || location.pathname !== "/" || history.length !== 3) {
            throw Error("go(-2): " + seen.join() + " " + location.pathname);
        }
    "##);
    engine.borrow_mut().eval_script(r##"
        history.pushState({ n: 3 }, "", "/c");
        if (history.length !== 2) throw Error("pushState kept the forward entries");
    "##).unwrap();
    engine.borrow_mut().eval_script("history.forward();").unwrap();
    after_queued_tasks(&engine, r##"
        if (seen.length !== 3 || location.pathname !== "/c") throw Error("forward past the end moved: " + location.pathname);
    "##);
}

#[test]
fn traversal_to_another_fragment_fires_popstate_then_hashchange() {
    let engine = create_react_engine("", r##"
        globalThis.seen = [];
        addEventListener("popstate", () => seen.push("pop"));
        addEventListener("hashchange", event => seen.push("hash " + event.oldURL.split("#")[1] + ">" + event.newURL.split("#")[1]));
        location.assign("#one");
        location.assign("#two");
    "##).unwrap();
    engine.borrow_mut().tick();
    engine.borrow_mut().eval_script(r##"globalThis.seen = []; history.back();"##).unwrap();
    after_queued_tasks(&engine, r##"
        if (seen.join() !== "pop,hash two>one" || location.hash !== "#one") throw Error("Unexpected events: " + seen.join());
    "##);
}

#[test]
fn window_onpopstate_and_onhashchange_are_handler_properties() {
    let engine = create_react_engine("", r##"
        globalThis.seen = [];
        onpopstate = event => seen.push("pop " + location.pathname);
        onhashchange = event => seen.push("hash " + event.newURL.split("#")[1]);
        location.assign("/rooms/1");
        location.assign("#t");
    "##).unwrap();
    after_queued_tasks(&engine, r##"
        if (seen.join() !== "pop /rooms/1,pop /rooms/1,hash t") throw Error("Unexpected handler calls: " + seen.join());
    "##);
}

#[test]
fn push_state_with_a_cross_origin_url_throws_security_error() {
    let engine = create_react_engine("", r##"
        let thrown = null;
        try { history.pushState(null, "", "https://example.com/x"); } catch (error) { thrown = error; }
        if (!thrown || thrown.name !== "SecurityError") throw Error("Expected SecurityError, got " + (thrown && thrown.name));
        if (location.href !== "http://localhost/" || history.length !== 1) throw Error("A refused pushState changed the history");
    "##);
    assert!(engine.is_ok(), "{}", engine.err().unwrap_or_default());
}

#[test]
fn location_is_a_location_and_stringifies_to_its_href() {
    let engine = create_react_engine("", r##"
        if (!(location instanceof Location) || !(history instanceof History)) throw Error("location and history must be instances");
        if (String(location) !== location.href || location.toString() !== location.href || location.valueOf() !== location.href) {
            throw Error("toString and valueOf must return the href");
        }
        if (location.href !== "http://localhost/" || location.origin !== "http://localhost" || location.host !== "localhost") {
            throw Error("Unexpected initial URL: " + location.href);
        }
        if (!Array.isArray(location.ancestorOrigins) || location.ancestorOrigins.length !== 0) throw Error("ancestorOrigins must be empty");
        location.reload();
        if (history.state !== null || history.length !== 1) throw Error("Unexpected initial history");
        history.scrollRestoration = "manual";
        if (history.scrollRestoration !== "manual") throw Error("scrollRestoration did not stick");
        const hashEvent = new HashChangeEvent("hashchange", { oldURL: "http://localhost/#a", newURL: "http://localhost/#b" });
        if (hashEvent.newURL !== "http://localhost/#b" || new PopStateEvent("popstate", { state: 3 }).state !== 3) {
            throw Error("The event constructors lost their init");
        }
        const copy = { ...location };
        if (copy.href !== location.href || copy.pathname !== "/") throw Error("Location members must be own properties");
    "##);
    assert!(engine.is_ok(), "{}", engine.err().unwrap_or_default());
}

#[test]
fn mail_phone_and_sms_urls_go_to_the_os_and_other_schemes_are_ignored() {
    // The page's native opener is replaced, so no mail client or browser starts from a test.
    create_react_engine("", r##"
        globalThis.opened = [];
        __ract_open_external = url => { opened.push(url); return true; };
        location.assign("mailto:a@b.c");
        location.href = "tel:+15550100";
        location.replace("sms:+15550100");
        if (opened.join() !== "mailto:a@b.c,tel:+15550100,sms:+15550100") throw Error("Opened: " + opened.join());
        location.assign("javascript:void 0");
        location.assign("blob:http://localhost/a");
        location.assign("data:text/html,hi");
        if (opened.length !== 3 || location.href !== "http://localhost/" || history.length !== 1) {
            throw Error("An ignored scheme moved the page: " + location.href);
        }
        let thrown = null;
        try { history.pushState(null, "", "mailto:a@b.c"); } catch (error) { thrown = error; }
        if (!thrown || thrown.name !== "SecurityError") throw Error("pushState must refuse another scheme");
    "##).unwrap();
}

#[test]
fn link_clicks_navigate_like_assign_and_mail_links_open_the_os() {
    let engine = create_react_engine("", r##"
        globalThis.seen = [];
        globalThis.opened = [];
        __ract_open_external = url => { opened.push(url); return true; };
        addEventListener("popstate", () => seen.push("pop"));
        addEventListener("hashchange", event => seen.push("hash " + event.newURL.split("#")[1]));
        const fragment = React.createElement("a", { href: "#/active" }, "Active");
        const mail = React.createElement("a", { href: "mailto:a@b.c" }, "Mail");
        const blocked = React.createElement("a", {
            href: "#/completed", onClick: event => event.preventDefault()
        }, "Completed");
        ReactDOM.createRoot(document.getElementById("root")).render(
            React.createElement(React.Fragment, null, fragment, mail, blocked));
    "##).unwrap();
    let Element::Fragment(links) = engine.borrow_mut().render_element(&engine).unwrap() else {
        panic!("Expected three links");
    };
    for link in links {
        let Element::Button { on_click: Some(click), .. } = link else {
            panic!("Expected a clickable link");
        };
        click();
    }
    engine.borrow_mut().eval_script(r##"
        if (location.hash !== "#/active") throw Error("The fragment link did not move the URL at once: " + location.href);
        if (seen.length !== 0) throw Error("A link's events must wait for a queued task");
        if (opened.join() !== "mailto:a@b.c") throw Error("The mail link did not reach the OS: " + opened.join());
    "##).unwrap();
    after_queued_tasks(&engine, r##"
        if (seen.join() !== "pop,hash /active") throw Error("Unexpected link events: " + seen.join());
    "##);
}

#[test]
fn push_state_stores_a_copy_and_refuses_uncloneable_state() {
    let engine = create_react_engine("", r##"
        const state = { n: 1, when: new Date(5) };
        history.pushState(state, "", "/a");
        state.n = 2;
        if (history.state.n !== 1 || !(history.state.when instanceof Date) || history.state === state) {
            throw Error("The state was shared instead of copied");
        }
        let thrown = null;
        try { history.pushState(() => 1, "", "/b"); } catch (error) { thrown = error; }
        if (!thrown || thrown.name !== "DataCloneError") throw Error("An uncloneable state must throw DataCloneError");
        if (history.length !== 2 || location.pathname !== "/a") throw Error("A refused state changed the stack");
        history.replaceState({ n: 3 }, "", "/c");
        if (history.state.n !== 3 || location.pathname !== "/c") throw Error("replaceState did not store its copy");
        history.pushState(undefined, "", "/u");
        if (location.pathname !== "/u") throw Error("pushState without a state failed");
    "##);
    assert!(engine.is_ok(), "{}", engine.err().unwrap_or_default());
}

/// An app host for a reload test: the source, with no stylesheet and the default window.
fn start_app(source: &str) -> Rc<AppHost> {
    let app = AppSource {
        css: String::new(),
        source: source.to_string(),
        filename: "app.js".to_string(),
        limits: Default::default(),
        setup: Box::new(|_| Ok(())),
    };
    AppHost::start(app, &WindowConfig::default()).unwrap()
}

#[test]
fn reload_builds_a_fresh_engine_at_the_same_url_and_keeps_the_window() {
    let host = start_app(r##"globalThis.runs = (globalThis.runs || 0) + 1;"##);
    host.current().borrow_mut().eval_script(r##"
        if (runs !== 1) throw Error("the app ran " + runs + " times before the reload");
        location.assign("/rooms/1#x");
        location.reload();
    "##).unwrap();
    let first = host.current();
    assert!(host.reload_if_requested(), "the script asked for a reload");
    let second = host.current();
    assert!(!Rc::ptr_eq(&first, &second), "a reload builds a new engine");
    assert_eq!(host.generation.get(), 1);
    second.borrow_mut().eval_script(&format!(r##"
        if (runs !== 1) throw Error("the new engine must run the app script once: " + runs);
        if (location.href !== "http://localhost/rooms/1#x") throw Error("The reload lost the URL: " + location.href);
        if (innerWidth !== {width}) throw Error("The reload lost the window size: " + innerWidth);
    "##, width = WindowConfig::default().width)).unwrap();
    assert!(!host.reload_if_requested(), "without a new request there is no reload");
}

#[test]
fn reload_keeps_the_window_text_measure() {
    let host = start_app(r##"
        const wrap = document.createElement("div");
        globalThis.probe = document.createElement("span");
        probe.textContent = "hello";
        wrap.appendChild(probe);
        wrap.appendChild(document.createElement("span"));
        document.body.appendChild(wrap);
    "##);
    host.attach_window(
        Box::new(|text, font_size, _, _, _, _| (text.len() as f32 * 100.0, font_size)),
        Rc::new(RefCell::new(std::collections::HashMap::new())),
        Rc::new(RefCell::new(FontInbox::default())),
    );
    host.current().borrow_mut().eval_script(r##"
        if (probe.offsetWidth !== 500) throw Error("the window measure must size the read: " + probe.offsetWidth);
        location.reload();
    "##).unwrap();
    assert!(host.reload_if_requested());
    host.current().borrow_mut().eval_script(r##"
        if (probe.offsetWidth !== 500) throw Error("the reloaded engine lost the window measure: " + probe.offsetWidth);
    "##).unwrap();
}

#[test]
fn go_zero_and_go_without_a_delta_reload_but_a_traversal_does_not() {
    let host = start_app("globalThis.ready = true;");
    host.current().borrow_mut().eval_script("history.go(0);").unwrap();
    assert!(host.reload_if_requested(), "go(0) reloads");
    host.current().borrow_mut().eval_script("history.go();").unwrap();
    assert!(host.reload_if_requested(), "go() with no delta reloads");
    host.current().borrow_mut().eval_script("history.pushState(null, '', '/a'); history.back();").unwrap();
    assert!(!host.reload_if_requested(), "a traversal is not a reload");
}

#[test]
fn reload_carries_the_session_stack_and_each_state_across() {
    let host = start_app("");
    host.current().borrow_mut().eval_script(r##"
        history.pushState({ n: 1 }, "", "/a");
        const shared = new SharedArrayBuffer(2);
        new Uint8Array(shared)[1] = 6;
        history.pushState({ n: 2, when: new Date(5), bytes: new Uint8Array([7, 8]), shared }, "", "/b");
        location.reload();
    "##).unwrap();
    assert!(host.reload_if_requested(), "the script asked for a reload");
    let engine = host.current();
    engine.borrow_mut().eval_script(r##"
        // The initial entry and the two pushes: a reload keeps all three.
        if (history.length !== 3) throw Error("the reload changed the history length: " + history.length);
        const state = history.state;
        if (location.pathname !== "/b" || state.n !== 2) throw Error("the reload lost the current entry: " + location.href);
        if (!(state.when instanceof Date) || state.when.getTime() !== 5) throw Error("the reload lost a Date");
        if (!(state.bytes instanceof Uint8Array) || state.bytes[1] !== 8) throw Error("the reload lost a typed array");
        if (!(state.shared instanceof SharedArrayBuffer) || new Uint8Array(state.shared)[1] !== 6) {
            throw Error("the reload lost a SharedArrayBuffer");
        }
        addEventListener("popstate", event => globalThis.popped = event.state.n);
        history.back();
    "##).unwrap();
    after_queued_tasks(&engine, r##"
        if (location.pathname !== "/a" || popped !== 1 || history.state.n !== 1) {
            throw Error("back after the reload failed: " + location.href);
        }
    "##);
}
