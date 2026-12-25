//! The tree mode: the tree of a screen is the app's own elements, and an act runs the closure its node stands for.

use std::cell::Cell;
use std::rc::Rc;

use aura_core::{ClickHandler, DisplayMode, Element, ImageProps, ScrollViewProps, Style, TextInputProps};
use ract_remote::tree::{ActKind, Image, Node, NodeHash, PointerKind, Scroll, ScrollAction, ScrollAlign, StyleId, Target, TreeSender, TreeStore};
use ract_remote::{encode, Act, AssetPolicy, Event, ImageSender, InputEvent, PointerMode, ServerMsg, TextEdit, TreeUpdate};

use crate::create_react_engine_with_filename;
use crate::screen_tree::{screen_of, Screen};
use crate::session::Session;

const CSS: &str = r#"
    .card { width: 120px; padding: 4px; background-color: #ffffff; }
    .card:hover { background-color: #ff0000; }
    .gone { display: none; }
    .list { height: 40px; overflow-y: auto; }
"#;

fn mount(body: &str) -> String {
    format!(r#"{body} ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#)
}

fn session(body: &str) -> Session {
    let mut session = Session::new(CSS, &mount(body), "App.tsx", 400, 300, 1.0).unwrap();
    session.set_pointer_mode(PointerMode::Tree);
    session
}

/// A client: the tree it holds, and the number of its last act.
#[derive(Default)]
struct Client {
    store: TreeStore,
    seq: u64,
}

impl Client {
    /// Takes the next screen over the wire's encoding, and gives the update back, if one came.
    fn take(&mut self, session: &mut Session) -> Option<TreeUpdate> {
        let mut last = None;
        for msg in session.next_tree().unwrap() {
            if let ServerMsg::Tree(update) = ract_remote::decode(&encode(&msg).unwrap()).unwrap() {
                self.store.apply(update.clone()).unwrap();
                last = Some(update);
            }
        }
        last
    }

    fn act(&mut self, session: &mut Session, target: Target, kind: ActKind) -> bool {
        let ran = self.send(session, target, kind);
        session.pump();
        ran
    }

    /// An act among others of one batch: the session gets no tick and makes no screen after it.
    fn send(&mut self, session: &mut Session, target: Target, kind: ActKind) -> bool {
        self.seq += 1;
        session.act(&Act { target, frame: self.store.seq(), seq: self.seq, kind }).unwrap()
    }

    fn nodes(&self) -> Vec<Node> {
        fn walk(store: &TreeStore, hash: &NodeHash, out: &mut Vec<Node>) {
            let node = store.node(hash).expect("the client holds every node of the screen");
            out.push(node.clone());
            node.children().iter().for_each(|child| walk(store, child, out));
        }
        let mut out = Vec::new();
        walk(&self.store, &self.store.root().expect("a screen"), &mut out);
        out
    }

    fn texts(&self) -> Vec<String> {
        texts(self.nodes().iter())
    }

    fn find<T>(&self, pick: impl Fn(&Node) -> Option<T>) -> T {
        self.nodes().iter().find_map(pick).expect("a node that matches")
    }

    /// The target of the button number `n`.
    fn button(&self, n: usize) -> Target {
        let clicks: Vec<Target> = self
            .nodes()
            .iter()
            .filter_map(|node| match node {
                Node::Button { click, .. } => *click,
                _ => None,
            })
            .collect();
        clicks[n]
    }
}

fn texts<'a>(nodes: impl Iterator<Item = &'a Node>) -> Vec<String> {
    nodes
        .flat_map(|node| match node {
            Node::Span { text, .. } => vec![text.clone()],
            Node::Paragraph { runs, .. } => vec![runs.iter().map(|run| run.text.as_str()).collect()],
            _ => Vec::new(),
        })
        .collect()
}

/// The act of `text` typed at the end of an input.
fn typed(text: &str) -> ActKind {
    ActKind::Change(TextEdit { at: None, removed: 0, inserted: text.into() })
}

const CLICK: ActKind = ActKind::Click { x: 1.0, y: 2.0, width: 30.0, height: 40.0 };

const COUNTER: &str = r#"
    function App() {
        const [count, setCount] = React.useState(0);
        return (
            <div>
                <span>Count {count}</span>
                <p>A row that stays</p>
                <button onClick={() => setCount(count + 1)}>Click</button>
            </div>
        );
    }
"#;

/// Asserts that the client's node `hash` is `el`: the same kind, styles, texts and children.
fn assert_same(el: &Element, store: &TreeStore, hash: &NodeHash) {
    let style = |id: &StyleId, own: &Style| assert_eq!(store.style(*id).unwrap(), own);
    let optional = |id: &Option<StyleId>, own: &Option<Style>| assert_eq!(id.map(|id| store.style(id).unwrap()), own.as_ref());
    let all = |els: &[Element], hashes: &[NodeHash]| {
        assert_eq!(els.len(), hashes.len());
        els.iter().zip(hashes).for_each(|(el, hash)| assert_same(el, store, hash));
    };
    let image = |props: &ImageProps, sent: &Image| {
        assert_eq!((sent.key, sent.width, sent.height), (props.key, props.width, props.height));
        assert_eq!(sent.click.is_some(), props.on_click.is_some());
        style(&sent.style, &props.style);
    };
    match (el, store.node(hash).expect("the client holds the node")) {
        (
            Element::Div { style: own, hover_style, ancestor_hover_style, hover_anchor, on_click, children },
            Node::Div { style: s, hover_style: h, ancestor_hover_style: a, hover_anchor: anchor, click, children: c },
        ) => {
            style(s, own);
            optional(h, hover_style);
            optional(a, ancestor_hover_style);
            assert_eq!((hover_anchor, on_click.is_some()), (anchor, click.is_some()));
            all(children, c);
        }
        (
            Element::Button { style: own, hover_style, ancestor_hover_style, hover_anchor, on_click, children, select },
            Node::Button { style: s, hover_style: h, ancestor_hover_style: a, hover_anchor: anchor, click, children: c, select: sent },
        ) => {
            style(s, own);
            optional(h, hover_style);
            optional(a, ancestor_hover_style);
            assert_eq!((hover_anchor, on_click.is_some()), (anchor, click.is_some()));
            assert_eq!(select.as_ref().map(|s| (&s.options, s.selected as u64)), sent.as_ref().map(|s| (&s.options, s.selected)));
            all(children, c);
        }
        (Element::Span { style: own, text }, Node::Span { style: s, text: t }) => {
            style(s, own);
            assert_eq!(text, t);
        }
        (Element::Paragraph { style: own, runs, on_click }, Node::Paragraph { style: s, runs: r, click }) => {
            style(s, own);
            assert_eq!((on_click.is_some(), runs.len()), (click.is_some(), r.len()));
            for (own, sent) in runs.iter().zip(r) {
                style(&sent.style, &own.style);
                assert_eq!((&own.text, own.on_click.is_some()), (&sent.text, sent.click.is_some()));
            }
        }
        (Element::ScrollView(props), Node::ScrollView { id, style: s, children }) => {
            style(s, &props.style);
            assert_eq!(&props.id, id);
            all(&props.children, children);
        }
        (
            Element::TextInput(props),
            Node::TextInput { id, value, placeholder, multiline, focused_style, placeholder_style, style: s, change, .. },
        ) => {
            style(s, &props.style);
            style(focused_style, &props.focused_style);
            style(placeholder_style, &props.placeholder_style);
            assert_eq!((&props.id, &props.value, &props.placeholder, &props.multiline), (id, value, placeholder, multiline));
            assert_eq!(props.on_change.is_some(), change.is_some());
        }
        (Element::Image(props), Node::Image(sent)) => image(props, sent),
        (Element::Fragment(items), Node::Fragment(c)) => all(items, c),
        (Element::Measured(inner, _), Node::Measured { child, .. }) => assert_same(inner, store, child),
        (Element::Background(inner, props), Node::Background { child, image: sent }) => {
            image(props, sent);
            assert_same(inner, store, child);
        }
        (Element::Pointer(inner, spec), Node::Pointer { child, key, kinds, .. }) => {
            assert_eq!((spec.key, spec.kinds), (*key, *kinds));
            assert_same(inner, store, child);
        }
        (Element::Anchor(inner, key), Node::Anchor { child, key: sent }) => {
            assert_eq!(key, sent);
            assert_same(inner, store, child);
        }
        (_, node) => panic!("another kind of node: {node:?}"),
    }
}

fn screen(root: &Element) -> Screen {
    screen_of(root, None, &mut ImageSender::default(), &AssetPolicy::default())
}

fn sent(screen: &Screen) -> TreeStore {
    let update = TreeSender::default().update(&screen.tree, 0).unwrap().expect("a first tree");
    let mut store = TreeStore::default();
    store.apply(ract_remote::decode(&encode(&update).unwrap()).unwrap()).unwrap();
    store
}

#[test]
fn the_tree_a_client_rebuilds_is_the_apps_own_element_tree() {
    let source = mount(
        r#"
        function App() {
            const box = React.useRef(null);
            return (
                <div>
                    <h1>Title</h1>
                    <p onClick={() => {}}>One <b>bold</b> <a onClick={() => {}}>link</a></p>
                    <div className="card" ref={box} onMouseMove={() => {}}>Card</div>
                    <div className="list"><div>a</div><div>b</div></div>
                    <input id="name" placeholder="Name" value="Ann" onChange={() => {}} />
                    <textarea defaultValue="Long" />
                    <select value="b" onChange={() => {}}><option value="a">A</option><option value="b">B</option></select>
                    <button onClick={() => {}} disabled>Off</button>
                </div>
            );
        }
    "#,
    );
    let engine = create_react_engine_with_filename(CSS, &source, "App.tsx").unwrap();
    engine.borrow_mut().render_element(&engine).unwrap();
    engine.borrow_mut().tick();
    let root = engine.borrow_mut().render_element(&engine).unwrap();
    let screen = screen(&root);
    let store = sent(&screen);
    assert_same(&root, &store, &store.root().unwrap());
    assert!(store.len() > 15, "the app is on the tree: {}", store.len());
    assert!(screen.measured, "the ref makes a measured node");
    assert_eq!(screen.views.len(), 1);
}

#[test]
fn a_click_changes_the_state_and_only_the_changed_nodes_travel() {
    let mut session = session(COUNTER);
    let mut client = Client::default();
    let first = client.take(&mut session).expect("a first screen");
    assert!(client.texts().contains(&"Count 0".to_string()), "{:?}", client.texts());
    let button = client.button(0);

    assert!(client.act(&mut session, button, CLICK));
    let update = client.take(&mut session).expect("a new screen");
    assert_eq!(update.acked, 1);
    assert!(client.texts().contains(&"Count 1".to_string()));
    assert_eq!(texts(update.nodes.iter().map(|(_, node)| node)), ["Count 1"], "no other text comes again");
    assert!(update.nodes.len() < first.nodes.len(), "{} of {}", update.nodes.len(), first.nodes.len());
    assert!(update.styles.is_empty());
    assert_eq!(client.button(0), button, "a node keeps its target across renders");
}

#[test]
fn a_change_reaches_a_controlled_input_and_a_key_its_handler() {
    let mut session = session(
        r#"function App() {
            const [name, setName] = React.useState("");
            const [key, setKey] = React.useState("none");
            return <div>
                <input value={name} onChange={(e) => setName(e.target.value.toUpperCase())} onKeyDown={(e) => setKey(e.key)} />
                <span>Key {key}</span>
            </div>;
        }"#,
    );
    let mut client = Client::default();
    client.take(&mut session);
    let input = |client: &Client| {
        client.find(|node| match node {
            Node::TextInput { change, key_down, value, .. } => Some((change.unwrap(), key_down.unwrap(), value.clone())),
            _ => None,
        })
    };
    let (change, key_down, _) = input(&client);
    assert_ne!(change, key_down, "two closures of one node are two targets");
    client.act(&mut session, change, typed("ann"));
    client.take(&mut session).expect("the value moved");
    assert_eq!(input(&client).2, "ANN");
    // In the middle, and then past the end of the text the app has.
    for (at, removed, inserted, value) in [(1, 1, "éé", "AÉÉN"), (90, 7, "x", "AÉÉNX")] {
        let edit = TextEdit { at: Some(at), removed, inserted: inserted.into() };
        client.act(&mut session, change, ActKind::Change(edit));
        client.take(&mut session).expect("the value moved");
        assert_eq!(input(&client).2, value);
    }
    client.act(&mut session, key_down, ActKind::KeyDown("Enter".into()));
    client.take(&mut session).expect("the key moved");
    assert!(client.texts().contains(&"Key Enter".to_string()), "{:?}", client.texts());
}

#[test]
fn a_choice_gives_a_select_the_value_of_its_option() {
    let mut session = session(
        r#"function App() {
            const [pick, setPick] = React.useState("a");
            return <div><span>Pick {pick}</span>
                <select value={pick} onChange={(e) => setPick(e.target.value)}>
                    <option value="a">First</option><option value="b">Second</option>
                </select></div>;
        }"#,
    );
    let mut client = Client::default();
    client.take(&mut session);
    let select = |client: &Client| {
        client.find(|node| match node {
            Node::Button { select: Some(select), .. } => Some((select.choose.unwrap(), select.selected)),
            _ => None,
        })
    };
    let (choose, selected) = select(&client);
    assert_eq!(selected, 0);
    client.act(&mut session, choose, ActKind::Choose { index: 1, value: "b".into() });
    client.take(&mut session).expect("a new screen");
    assert_eq!(select(&client).1, 1);
    assert!(client.texts().contains(&"Pick b".to_string()));
    // An option the select does not have chooses nothing, and neither does another one at its place.
    for (index, value) in [(7, "a"), (0, "b"), (1, "a")] {
        client.act(&mut session, choose, ActKind::Choose { index, value: value.into() });
        assert!(client.take(&mut session).is_none());
    }
}

#[test]
fn a_pointer_act_calls_the_handler_with_its_position() {
    let mut session = session(
        r#"function App() {
            const [at, setAt] = React.useState("none");
            return <div><span>At {at}</span>
                <div className="card" onMouseMove={(e) => setAt(e.clientX + "," + e.clientY)}>Card</div></div>;
        }"#,
    );
    let mut client = Client::default();
    client.take(&mut session);
    let (key, target) = client.find(|node| match node {
        Node::Pointer { key, target, .. } => Some((*key, *target)),
        _ => None,
    });
    client.act(&mut session, target, ActKind::Pointer { kind: PointerKind::Move, x: 12.0, y: 7.0, target: key });
    client.take(&mut session).expect("a new screen");
    assert!(client.texts().contains(&"At 12,7".to_string()), "{:?}", client.texts());
}

#[test]
fn an_act_that_changes_nothing_is_acknowledged_and_a_repeat_does_not_run() {
    let mut session = session(COUNTER);
    let mut client = Client::default();
    client.take(&mut session);
    let button = client.button(0);

    // No node has this target, and the button's takes a click and not a text.
    client.act(&mut session, Target(12345), CLICK);
    client.act(&mut session, button, typed("x"));
    let msgs = session.next_tree().unwrap();
    assert!(matches!(msgs[..], [ServerMsg::Ack { seq: 2 }]), "{msgs:?}");
    assert!(session.next_tree().unwrap().is_empty(), "nothing is owed twice");

    client.act(&mut session, button, CLICK);
    client.seq -= 1;
    assert!(!client.act(&mut session, button, CLICK), "a repeat of the same number");
    client.take(&mut session);
    assert!(client.texts().contains(&"Count 1".to_string()), "{:?}", client.texts());
    assert_eq!(session.input_seq(), 3);
}

#[test]
fn a_resync_sends_the_whole_tree_again() {
    let mut session = session(COUNTER);
    let mut client = Client::default();
    let first = client.take(&mut session).unwrap();
    let button = client.button(0);
    client.act(&mut session, button, CLICK);
    client.take(&mut session);

    session.resync();
    let mut resumed = Client { seq: client.seq, ..Client::default() };
    let again = resumed.take(&mut session).expect("a whole tree");
    assert!(again.reset);
    assert_eq!(again.nodes.len(), first.nodes.len());
    assert!(resumed.texts().contains(&"Count 1".to_string()));
    let button = resumed.button(0);
    resumed.act(&mut session, button, CLICK);
    resumed.take(&mut session);
    assert!(resumed.texts().contains(&"Count 2".to_string()), "{:?}", resumed.texts());
}

#[test]
fn what_display_none_hides_is_in_no_byte_sent() {
    let mut session = session(
        r#"function App() {
            const [open, setOpen] = React.useState(false);
            return <div>
                <div className={open ? "card" : "gone"}>SECRET one<div className="list">SECRET two</div></div>
                <div>Shown <div className="gone">SECRET three</div></div>
                <div className="gone list"><button onClick={() => {}}>SECRET four</button></div>
                <button onClick={() => setOpen(true)}>Open</button>
            </div>;
        }"#,
    );
    let bytes: Vec<u8> = session.next_tree().unwrap().iter().flat_map(|msg| encode(msg).unwrap()).collect();
    let has = |bytes: &[u8], text: &str| bytes.windows(text.len()).any(|part| part == text.as_bytes());
    assert!(has(&bytes, "Shown") && has(&bytes, "Open"));
    assert!(!has(&bytes, "SECRET"), "hidden text went out");

    // It travels when it shows.
    session.resync();
    let mut client = Client::default();
    client.take(&mut session);
    let open = client.button(0);
    client.act(&mut session, open, CLICK);
    client.take(&mut session);
    assert!(client.texts().iter().any(|text| text.contains("SECRET one")), "{:?}", client.texts());
}

#[test]
fn hidden_elements_of_every_kind_leave_the_tree_without_what_they_hold() {
    let gone = || Style { display: DisplayMode::None, ..Style::default() };
    let secret = || Element::Span { style: Style::default(), text: "SECRET".into() };
    let image = |style: Style, key: u64| ImageProps {
        key,
        rgba: std::sync::Arc::new(vec![7; 4]),
        width: 1,
        height: 1,
        style,
        on_click: None,
        file: None,
    };
    let button = |style: Style| Element::Button {
        style,
        hover_style: None,
        ancestor_hover_style: None,
        hover_anchor: false,
        on_click: Some(ClickHandler::new(|| {})),
        children: vec![secret()],
        select: None,
    };
    let root = Element::Fragment(vec![
        button(gone()),
        Element::Background(Box::new(button(gone())), image(Style::default(), 1)),
        Element::Span { style: gone(), text: "SECRET".into() },
        Element::ScrollView(ScrollViewProps { id: "view".into(), style: gone(), children: vec![secret()] }),
        Element::TextInput(TextInputProps {
            id: "field".into(),
            value: "SECRET".into(),
            placeholder: "SECRET".into(),
            multiline: false,
            auto_focus: false,
            focused_style: Style::default(),
            placeholder_style: Style::default(),
            style: gone(),
            on_change: None,
            on_key_down: None,
        }),
        Element::Image(image(gone(), 2)),
        Element::Image(image(Style::default(), 3)),
    ]);
    let screen = screen(&root);
    let store = sent(&screen);
    let Some(Node::Fragment(children)) = store.node(&store.root().unwrap()) else { panic!("a fragment") };
    // The layout keeps an empty box for a hidden span, scroll view and image, so their nodes stay.
    let kinds: Vec<&Node> = children.iter().map(|hash| store.node(hash).unwrap()).collect();
    assert!(
        matches!(&kinds[..], [Node::Span { text, .. }, Node::ScrollView { children, .. }, Node::Image(_), Node::Image(_)]
            if text.is_empty() && children.is_empty()),
        "{kinds:?}"
    );
    assert!(matches!(&screen.images[..], [ServerMsg::Image(image)] if image.key == 3), "only the image on screen is sent");
}

#[test]
fn closures_of_one_key_get_targets_of_their_own_which_stay_across_renders() {
    let ran = Rc::new(Cell::new(0));
    let click = |n: i32, key: u64| {
        let ran = Rc::clone(&ran);
        ClickHandler::new(move || ran.set(n)).with_key(key)
    };
    let boxed = |on_click: &ClickHandler, text: &str| Element::Div {
        style: Style::default(),
        hover_style: None,
        ancestor_hover_style: None,
        hover_anchor: false,
        on_click: Some(on_click.clone()),
        children: vec![Element::Span { style: Style::default(), text: text.into() }],
    };
    let render = || {
        // Two closures of one key, two with none, and one closure on two boxes.
        let shared = click(5, 8);
        let clicks = [click(1, 7), click(2, 7), click(3, 0), click(4, 0), shared.clone(), shared];
        let screen = screen(&Element::Fragment(clicks.iter().enumerate().map(|(i, c)| boxed(c, &i.to_string())).collect()));
        let store = sent(&screen);
        let Some(Node::Fragment(children)) = store.node(&store.root().unwrap()) else { panic!("a fragment") };
        let targets: Vec<Target> = children
            .iter()
            .map(|hash| match store.node(hash) {
                Some(Node::Div { click: Some(target), .. }) => *target,
                other => panic!("a clickable box: {other:?}"),
            })
            .collect();
        (screen, targets)
    };
    let (screen, targets) = render();
    for (target, n) in targets.iter().zip([1, 2, 3, 4, 5, 5]) {
        screen.handlers.run(*target, &CLICK);
        assert_eq!(ran.get(), n, "each box runs its own closure");
    }
    assert_eq!(targets[0], Target(7), "the first keeps its key");
    assert_eq!(targets[4], targets[5]);
    assert_eq!(render().1, targets, "the same tree names its closures the same way");
}

#[test]
fn a_keyed_row_keeps_its_target_when_the_list_moves() {
    let mut session = session(
        r#"function App() {
            const [rows, setRows] = React.useState(["a", "b", "c"]);
            return <div>{rows.map((row) =>
                <button key={row} onClick={() => setRows(rows.filter((r) => r !== row))}>{row}</button>)}</div>;
        }"#,
    );
    let mut client = Client::default();
    client.take(&mut session);
    let (a, c) = (client.button(0), client.button(2));
    client.act(&mut session, a, CLICK);
    client.take(&mut session);
    assert_eq!(client.texts(), ["b", "c"]);
    assert_eq!(client.button(1), c);
    // The row is gone, so a second click that was on its way runs nothing.
    client.act(&mut session, a, CLICK);
    assert!(client.take(&mut session).is_none());
}

#[test]
fn only_an_app_that_measures_a_node_is_laid_out() {
    let mut plain = session(COUNTER);
    let mut client = Client::default();
    client.take(&mut plain);
    let button = client.button(0);
    client.act(&mut plain, button, CLICK);
    client.take(&mut plain);
    let resize = InputEvent { seq: 2, event: Event::Resize { width: 500, height: 300, scale: 1.0 } };
    assert!(plain.apply(&resize).unwrap());
    client.take(&mut plain);
    assert_eq!(plain.layouts(), 0, "the client lays the app out");

    let mut measured = session(
        r#"function App() {
            const box = React.useRef(null);
            const [wide, setWide] = React.useState(0);
            React.useEffect(() => {
                new ResizeObserver((entries) => setWide(entries[0].contentRect.width)).observe(box.current);
            }, []);
            return <div><div className="card" ref={box}>Card</div><span>Wide {wide}</span></div>;
        }"#,
    );
    let mut client = Client::default();
    for _ in 0..3 {
        client.take(&mut measured);
        measured.pump();
    }
    assert!(measured.layouts() > 0, "the app reads a box, so the server has to make it");
    assert!(client.texts().contains(&"Wide 120".to_string()), "{:?}", client.texts());
}

#[test]
fn a_scroll_is_kept_for_a_view_of_the_screen_and_raw_pointer_events_do_not_run() {
    let mut session = session(
        r#"function App() {
            const [n, setN] = React.useState(0);
            return <div><button onClick={() => setN(n + 1)}>N {n}</button>
                <div className="list"><div>a</div><div>b</div><div>c</div></div></div>;
        }"#,
    );
    let mut client = Client::default();
    client.take(&mut session);
    let id = client.find(|node| match node {
        Node::ScrollView { id, .. } => Some(id.clone()),
        _ => None,
    });
    let up = Event::PointerUp { button: ract_remote::Button::Left, x: 5.0, y: 5.0 };
    assert!(!session.apply(&InputEvent { seq: 1, event: up }).unwrap());
    let scroll = |seq, id: &str, offset| InputEvent { seq, event: Event::Scroll { id: id.into(), offset } };
    session.apply(&scroll(2, &id, 12.0)).unwrap();
    session.apply(&scroll(3, "no such view", 9.0)).unwrap();
    let msgs = session.next_tree().unwrap();
    assert!(matches!(msgs[..], [ServerMsg::Ack { seq: 3 }]), "{msgs:?}");
    assert_eq!(session.layouts(), 0);
    assert_eq!(session.scroll_offset(&id), Some(12.0));
    assert_eq!(session.scroll_offset("no such view"), None);
}

/// Two buttons that scroll, one to an offset past the end and one to itself, in a view of a page nothing measures.
const SCROLLER: &str = r#"
    function App() {
        return <div className="list">
            <button onClick={(e) => e.currentTarget.parentElement.scrollTo(NaN, Infinity)}>End</button>
            <button onClick={(e) => e.currentTarget.scrollIntoView({ block: "center" })}>Here</button>
            <div>a</div><div>b</div><div>c</div>
        </div>;
    }
"#;

fn anchors(client: &Client) -> Vec<u64> {
    let key = |node: &Node| match node {
        Node::Anchor { key, .. } => Some(*key),
        _ => None,
    };
    client.nodes().iter().filter_map(key).collect()
}

#[test]
fn a_scroll_of_the_app_goes_once_with_the_box_it_names() {
    let mut session = session(SCROLLER);
    let mut client = Client::default();
    assert!(client.take(&mut session).unwrap().scrolls.is_empty());

    let (end, here) = (client.button(0), client.button(1));
    client.act(&mut session, end, CLICK);
    let first = client.take(&mut session).expect("a tree with the scroll").scrolls;
    let [Scroll { seq, key, action: ScrollAction::To { top, .. } }] = first[..] else { panic!("{first:?}") };
    assert_eq!((seq, top), (1, Some(f32::MAX)), "a number, as far as the wire goes");
    assert_eq!(anchors(&client), [key]);
    assert!(client.take(&mut session).is_none(), "sent once");

    // The screen has the box marked by now, so the next scroll of it goes with no other change.
    client.act(&mut session, end, CLICK);
    client.act(&mut session, here, CLICK);
    let update = client.take(&mut session).unwrap();
    assert_eq!(update.scrolls.iter().map(|scroll| scroll.seq).collect::<Vec<_>>(), [2, 3]);
    assert_eq!(update.scrolls[1].action, ScrollAction::IntoView { block: ScrollAlign::Center, inline: ScrollAlign::Nearest });
    client.act(&mut session, end, CLICK);
    let update = client.take(&mut session).unwrap();
    assert_eq!((update.nodes.len(), update.scrolls.len()), (0, 1), "a scroll with nothing else changed");
    assert_eq!(session.layouts(), 0, "the client makes the scrolls, so the server lays nothing out");
}

#[test]
fn a_new_connection_gets_the_scrolls_that_did_not_go_out_and_no_other() {
    let mut session = session(SCROLLER);
    let mut client = Client::default();
    client.take(&mut session);
    let end = client.button(0);
    client.act(&mut session, end, CLICK);
    assert_eq!(client.take(&mut session).unwrap().scrolls.len(), 1);
    session.resync();
    assert!(client.take(&mut session).unwrap().scrolls.is_empty(), "the old scroll is not made again");
    client.act(&mut session, end, CLICK);
    session.resync();
    assert_eq!(client.take(&mut session).unwrap().scrolls.len(), 1);
}

#[test]
fn an_app_that_measures_reads_where_its_scroll_led_before_the_client_answers() {
    let mut session = session(
        r#"function App() {
            const list = React.useRef(null);
            const [at, setAt] = React.useState("?");
            return <div><button onClick={() => { list.current.scrollTop = 1e6; }}>End</button>
                <button onClick={() => setAt(Math.round(list.current.scrollTop))}>Read</button><span>{`At ${at}`}</span>
                <div className="list" ref={list}><div style={{ height: 100, flexShrink: 0 }}>a</div></div></div>;
        }"#,
    );
    let mut client = Client::default();
    client.take(&mut session);
    let (end, read) = (client.button(0), client.button(1));
    client.act(&mut session, end, CLICK);
    assert_eq!(client.take(&mut session).unwrap().scrolls.len(), 1);
    client.act(&mut session, read, CLICK);
    client.take(&mut session);
    // 100 px of content and the 12 of the view's tail, in a view of 40.
    assert!(client.texts().contains(&"At 72".to_string()), "{:?}", client.texts());
}

#[test]
fn an_act_on_a_session_of_frames_is_an_error() {
    let mut session = Session::new(CSS, &mount(COUNTER), "App.tsx", 400, 300, 1.0).unwrap();
    session.next_frame();
    assert!(session.act(&Act { target: Target(1), frame: 1, seq: 1, kind: CLICK }).is_err());
}

/// A field whose Enter sends its text, and a counter: both read the state of their own render.
const COMPOSER: &str = r#"
    function App() {
        const [text, setText] = React.useState("");
        const [sent, setSent] = React.useState([]);
        const [count, setCount] = React.useState(0);
        return <div>
            <input value={text} onChange={(e) => setText(e.target.value)}
                onKeyDown={(e) => { if (e.key === "Enter") { setSent([...sent, text]); setText(""); } }} />
            <span>{"Sent " + sent.join("|")}</span>
            <span>{"Count " + count}</span>
            <button onClick={() => setCount(count + 1)}>More</button>
        </div>;
    }
"#;

/// The change and key targets of the screen's text input, and its value.
fn field(client: &Client) -> (Target, Target, String) {
    client.find(|node| match node {
        Node::TextInput { change, key_down, value, .. } => Some((change.unwrap(), key_down.unwrap(), value.clone())),
        _ => None,
    })
}

#[test]
fn an_act_of_a_batch_runs_the_closure_of_the_state_the_one_before_it_left() {
    let mut session = session(COMPOSER);
    let mut client = Client::default();
    client.take(&mut session);
    let (change, key_down, _) = field(&client);
    let button = client.button(0);
    // The server takes up to 64 acts before it makes a screen, so none of these has one of its own.
    for (target, kind) in [
        (change, typed("abc")),
        (key_down, ActKind::KeyDown("Enter".into())),
        (button, CLICK),
        (button, CLICK),
    ] {
        client.send(&mut session, target, kind);
    }
    let update = client.take(&mut session).expect("one screen for all four");
    assert_eq!((update.seq, update.acked), (2, 4), "the renders between the acts sent nothing");
    assert_eq!(field(&client).2, "");
    let texts = client.texts();
    assert!(texts.contains(&"Sent abc".to_string()), "{texts:?}");
    assert!(texts.contains(&"Count 2".to_string()), "{texts:?}");
}

#[test]
fn the_burst_of_a_resumed_client_runs_in_order_before_its_first_screen() {
    let mut session = session(COMPOSER);
    let mut client = Client::default();
    client.take(&mut session);
    let (change, key_down, _) = field(&client);
    let button = client.button(0);
    client.send(&mut session, button, CLICK);

    session.resync();
    let mut resumed = Client { seq: client.seq, ..Client::default() };
    resumed.send(&mut session, button, CLICK);
    resumed.send(&mut session, change, typed("hi"));
    resumed.send(&mut session, key_down, ActKind::KeyDown("Enter".into()));
    let update = resumed.take(&mut session).expect("a whole tree");
    assert!(update.reset);
    let texts = resumed.texts();
    assert!(texts.contains(&"Sent hi".to_string()) && texts.contains(&"Count 2".to_string()), "{texts:?}");
}

#[test]
fn an_image_met_in_a_render_between_acts_goes_with_the_next_screen() {
    let pixel = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
    let mut session = session(&format!(
        r#"function App() {{
            const [n, setN] = React.useState(0);
            return <div>{{n > 0 && <img src="{pixel}" />}}<button onClick={{() => setN(n + 1)}}>N {{n}}</button></div>;
        }}"#
    ));
    let mut client = Client::default();
    client.take(&mut session);
    let button = client.button(0);
    client.send(&mut session, button, CLICK);
    // This one renders first, which is where the image is met.
    client.send(&mut session, button, CLICK);
    session.pump();
    let msgs = session.next_tree().unwrap();
    let images = msgs.iter().filter(|msg| matches!(msg, ServerMsg::Image(_))).count();
    assert_eq!(images, 1, "{} messages", msgs.len());
    assert!(matches!(msgs.last(), Some(ServerMsg::Tree(_))));
}
