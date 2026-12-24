//! The screen of `PointerMode::Tree`, against a session in this process. Every message goes through the wire's encoding, and
//! no socket is opened.

use std::collections::{HashSet, VecDeque};

use aura_core::{ElementState, MouseButton, TextFonts, WindowEvent};
use aura_render::DisplayCommand;
use ract_dom::session::{LocalWindow, Session};
use ract_remote::tree::{ActKind, Node, NodeHash, StyleId, Target, Tree, TreeBuilder, TreeSender, TreeUpdate};
use ract_remote::{decode, encode, ClientMsg, Event, Mirror, PointerMode, Resume, ServerMsg, WireError};

use crate::tree::{TreeScreen, MAX_PENDING_ACTS};
use crate::{Client, ClientOptions, Received};

const CSS: &str = r#"
    .card { width: 120px; height: 20px; padding: 4px; background-color: #ffffff; }
    .card:hover { background-color: #ff0000; }
    .list { height: 60px; overflow-y: auto; }
    .row { height: 30px; }
    input { width: 200px; height: 24px; }
"#;

const SIZE: (u32, u32) = (400, 300);

fn session(body: &str) -> Session {
    let source = format!(r#"{body} ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#);
    let mut session = Session::new(CSS, &source, "App.tsx", SIZE.0, SIZE.1, 1.0).unwrap();
    session.set_pointer_mode(PointerMode::Tree);
    session
}

/// A session and its client, with what each sent the other on its way until it is delivered.
struct Rig {
    session: Session,
    screen: TreeScreen,
    mirror: Mirror,
    text: TextFonts,
    seq: u64,
    up: VecDeque<Vec<u8>>,
    down: VecDeque<Vec<u8>>,
}

impl Rig {
    fn new(body: &str) -> Self {
        let mut rig = Self {
            session: session(body),
            screen: TreeScreen::new(),
            mirror: Mirror::default(),
            text: TextFonts::new(),
            seq: 0,
            up: VecDeque::new(),
            down: VecDeque::new(),
        };
        rig.answer();
        rig.deliver();
        rig.draw();
        rig
    }

    fn draw(&mut self) -> Vec<DisplayCommand> {
        self.screen.draw(&mut self.mirror, &mut self.text, SIZE, 1.0).unwrap()
    }

    fn event(&mut self, event: WindowEvent) -> bool {
        let redraw = self.screen.input(&event).0;
        self.send();
        redraw
    }

    fn send(&mut self) {
        for msg in self.screen.take_messages(&mut self.seq, true) {
            self.up.push_back(encode(&msg).unwrap());
        }
    }

    /// The server runs the oldest message on its way, and answers it.
    fn serve(&mut self) -> Option<ClientMsg> {
        let msg: ClientMsg = decode(&self.up.pop_front()?).unwrap();
        match &msg {
            ClientMsg::Act(act) => assert!(self.session.act(act).unwrap()),
            ClientMsg::Input(input) => {
                self.session.apply(input).unwrap();
            }
            other => panic!("a screen sends no {other:?}"),
        }
        self.session.pump();
        self.answer();
        Some(msg)
    }

    fn answer(&mut self) {
        for msg in self.session.next_tree().unwrap() {
            self.down.push_back(encode(&msg).unwrap());
        }
    }

    /// The client takes the oldest answer on its way.
    fn take(&mut self) -> bool {
        let Some(bytes) = self.down.pop_front() else { return false };
        match decode::<ServerMsg>(&bytes).unwrap() {
            ServerMsg::Tree(update) => self.screen.apply(update).unwrap(),
            ServerMsg::Ack { seq } => self.screen.acked(seq),
            msg => self.mirror.apply(msg).unwrap(),
        }
        self.send();
        true
    }

    fn deliver(&mut self) {
        while self.take() {}
    }

    /// Runs everything on its way, both ways.
    fn settle(&mut self) {
        while self.serve().is_some() {
            self.deliver();
        }
    }

    /// The acts on their way to the server.
    fn acts(&self) -> Vec<ActKind> {
        self.up
            .iter()
            .filter_map(|bytes| match decode(bytes).unwrap() {
                ClientMsg::Act(act) => Some(act.kind),
                _ => None,
            })
            .collect()
    }

    fn press(&mut self, x: f32, y: f32) {
        self.event(WindowEvent::CursorMoved { x, y });
        for state in [ElementState::Pressed, ElementState::Released] {
            self.event(WindowEvent::MouseInput { button: MouseButton::Left, state, x, y });
        }
    }

    fn press_on(&mut self, label: &str) {
        let (x, y) = centre(&self.draw(), label);
        self.press(x, y);
        self.draw();
    }

    fn typed(&mut self, text: &str) {
        for ch in text.chars() {
            self.event(WindowEvent::CharInput(ch));
        }
    }

    fn shows(&mut self, text: &str) -> bool {
        texts(&self.draw()).iter().any(|t| t == text)
    }

    /// What a window of the session's own process draws, once the client has the render it draws.
    fn local(&mut self, window: &mut LocalWindow, text: &mut TextFonts) -> Vec<DisplayCommand> {
        for _ in 0..10 {
            if let Some(commands) = self.session.draw_local(window, text) {
                return commands;
            }
            self.session.pump();
            self.answer();
            self.deliver();
        }
        panic!("the app never comes to rest");
    }

    /// A drop and a resume: what was on its way is lost, and the client sends `kept` again.
    fn resume(&mut self, kept: &[Vec<u8>]) {
        self.up.clear();
        self.down.clear();
        self.session.resync();
        let ran = self.session.input_seq();
        let resent: Vec<(u64, &Vec<u8>)> = kept
            .iter()
            .filter_map(|bytes| match decode(bytes).unwrap() {
                ClientMsg::Act(act) if act.seq > ran => Some((act.seq, bytes)),
                _ => None,
            })
            .collect();
        self.mirror.begin(true);
        self.screen.begin(true, ran, &resent.iter().map(|(seq, _)| *seq).collect::<HashSet<u64>>());
        self.up.extend(resent.into_iter().map(|(_, bytes)| bytes.clone()));
        self.answer();
    }
}

fn texts(commands: &[DisplayCommand]) -> Vec<String> {
    commands
        .iter()
        .filter_map(|cmd| match cmd {
            DisplayCommand::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn centre(commands: &[DisplayCommand], label: &str) -> (f32, f32) {
    crate::text_centre(commands, label).unwrap_or_else(|| panic!("no {label:?} in {:?}", texts(commands)))
}

const EVERYTHING: &str = r#"
    const dot = "data:image/svg+xml," + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="red"/></svg>');
    function App() {
        const [count, setCount] = React.useState(0);
        const [name, setName] = React.useState("Ann");
        const [pick, setPick] = React.useState("a");
        const box = React.useRef(null);
        React.useLayoutEffect(() => { box.current.getBoundingClientRect(); });
        return <div>
            <p>Some <b>bold</b> and <a onClick={() => setCount(count + 10)}>linked</a> text</p>
            <div className="card" ref={box}>Card</div>
            <button onClick={() => setCount(count + 1)}>{`Count ${count}`}</button>
            <input value={name} placeholder="Name" onChange={(e) => setName(e.target.value)} />
            <select value={pick} onChange={(e) => setPick(e.target.value)}>
                <option value="a">First</option><option value="b">Second</option>
            </select>
            <img src={dot} width="16" height="16" />
            <div className="list">{[1, 2, 3, 4].map((n) => <div className="row" key={n}>{`Row ${n}`}</div>)}</div>
        </div>;
    }
"#;

/// What a command draws. The pixels of an image are compared, and the file they came from is the server's own business.
fn drawn(commands: &[DisplayCommand]) -> Vec<String> {
    commands
        .iter()
        .map(|cmd| match cmd {
            DisplayCommand::Image { rect, key, rgba, width, height, border_radius, opacity, .. } => {
                format!("{rect:?} {key} {:?} {width} {height} {border_radius} {opacity}", aura_core::content_digest(rgba))
            }
            other => format!("{other:?}"),
        })
        .collect()
}

#[test]
fn a_screen_from_the_wire_draws_what_a_local_window_draws() {
    let mut rig = Rig::new(EVERYTHING);
    let mut local = LocalWindow::default();
    let mut text = TextFonts::new();
    let own = rig.local(&mut local, &mut text);
    let mine = rig.draw();
    assert!(own.iter().any(|cmd| matches!(cmd, DisplayCommand::Image { .. })), "the screen has an image");
    assert_eq!(drawn(&mine), drawn(&own));

    rig.press_on("Count 0");
    rig.settle();
    let mine = rig.draw();
    assert!(texts(&mine).iter().any(|t| t == "Count 1"), "{:?}", texts(&mine));
    // The local window has its pointer where the client's is, and no closure of its own runs.
    local.frame.interaction.focused_input = None;
    let (x, y) = centre(&mine, "Count 1");
    rig.local(&mut local, &mut text);
    local.frame.interaction.update_hover(x, y, &[]);
    let own = rig.local(&mut local, &mut text);
    assert_eq!(drawn(&mine), drawn(&own));
}

#[test]
fn hover_and_scroll_change_the_screen_with_no_act_and_no_layout() {
    let mut rig = Rig::new(EVERYTHING);
    let first = rig.draw();
    let layouts = rig.screen.layouts();
    let (x, y) = centre(&first, "Card");
    assert!(rig.event(WindowEvent::CursorMoved { x, y }));
    let hovered = rig.draw();
    assert_ne!(drawn(&hovered), drawn(&first), "the card took its hover style");
    assert!(rig.up.is_empty(), "a hover is no message");

    let before = centre(&hovered, "Row 1");
    rig.event(WindowEvent::CursorMoved { x: before.0, y: before.1 });
    rig.draw();
    rig.event(WindowEvent::MouseWheel { delta_x: 0.0, delta_y: -10.0 });
    let after = crate::text_centre(&rig.draw(), "Row 1");
    assert!(after.is_none_or(|after| after.1 < before.1), "the list moved before any answer");
    assert_eq!(rig.screen.layouts(), layouts, "neither lays the screen out");
    let sent: ClientMsg = decode(&rig.up[0]).unwrap();
    assert!(matches!(sent, ClientMsg::Input(ref input) if matches!(input.event, Event::Scroll { .. })), "{sent:?}");
    // A wheel that turns on while that one is unanswered waits, and the server hears the last place.
    rig.event(WindowEvent::MouseWheel { delta_x: 0.0, delta_y: -10.0 });
    assert_eq!(rig.up.len(), 1);
}

#[test]
fn a_popup_opens_here_and_a_choice_is_one_act() {
    let mut rig = Rig::new(EVERYTHING);
    rig.press_on("First  v");
    assert!(rig.shows("Second"), "the popup is open");
    assert!(rig.up.is_empty(), "the server does not hear of it");
    let at = centre(&rig.draw(), "Second");
    rig.press(at.0, at.1);
    assert_eq!(rig.acts(), [ActKind::Choose(1)]);
    rig.settle();
    assert!(rig.shows("Second  v"), "{:?}", texts(&rig.draw()));
}

const FIELD: &str = r#"
    function App() {
        const [name, setName] = React.useState("");
        return <div><input value={name} onChange={(e) => setName(e.target.value.replace("!", "?"))} /><p>{`Hello ${name}.`}</p></div>;
    }
"#;

#[test]
fn typing_shows_at_once_and_a_slow_server_does_not_take_it_back() {
    let mut rig = Rig::new(FIELD);
    rig.press(20.0, 12.0);
    rig.draw();
    // Three characters with no draw between them: each one edits the text the last one left.
    rig.typed("abc");
    assert_eq!(rig.acts(), ["a", "ab", "abc"].map(|t| ActKind::Change(t.into())));
    assert!(rig.shows("abc"), "{:?}", texts(&rig.draw()));
    assert!(rig.shows("Hello ."), "the rest of the screen is the server's");

    // The answers come one at a time, each behind the text. More is typed between them.
    rig.serve();
    rig.deliver();
    assert!(rig.shows("abc") && rig.shows("Hello a."), "{:?}", texts(&rig.draw()));
    rig.serve();
    rig.typed("d");
    rig.deliver();
    assert!(rig.shows("abcd") && rig.shows("Hello ab."), "{:?}", texts(&rig.draw()));
    rig.settle();
    assert!(rig.shows("abcd") && rig.shows("Hello abcd."), "{:?}", texts(&rig.draw()));
    assert_eq!(rig.screen.edited("any"), None);

    // The app has the last word: once it has run the last edit, its text is the one shown.
    rig.typed("!e");
    assert!(rig.shows("abcd!e"));
    rig.serve();
    rig.deliver();
    assert!(rig.shows("abcd!e"), "the app has not seen the last edit yet");
    rig.settle();
    assert!(rig.shows("abcd?e"), "{:?}", texts(&rig.draw()));
}

#[test]
fn an_edit_the_app_refuses_goes_back_when_the_server_answers() {
    let mut rig = Rig::new(
        r#"function App() {
            const [name, setName] = React.useState("no");
            return <div><input value={name} onChange={(e) => { if (e.target.value.length < 3) setName(e.target.value); }} /></div>;
        }"#,
    );
    rig.press(20.0, 12.0);
    rig.draw();
    rig.typed("x");
    assert!(rig.shows("nox"));
    // The app changed nothing, so the answer is an `Ack` and no tree.
    rig.serve();
    assert!(matches!(decode(&rig.down[0]).unwrap(), ServerMsg::Ack { .. }));
    rig.deliver();
    assert!(rig.shows("no"), "{:?}", texts(&rig.draw()));
}

#[test]
fn an_edit_too_long_to_send_is_not_made() {
    let mut rig = Rig::new(FIELD);
    rig.press(20.0, 12.0);
    rig.draw();
    let id = rig.input_id();
    rig.screen.input(&WindowEvent::CharInput('a'));
    // The next character edits a text that is at the limit already.
    rig.screen.frame_mut().set_input_value(&id, &"x".repeat(ract_remote::tree::MAX_CHANGE_BYTES));
    rig.screen.input(&WindowEvent::CharInput('y'));
    rig.send();
    assert_eq!(rig.acts(), [ActKind::Change("a".into())]);
}

impl Rig {
    fn input_id(&self) -> String {
        fn find(rig: &Rig, hash: &NodeHash) -> Option<String> {
            match rig.screen.store().node(hash).unwrap() {
                Node::TextInput { id, .. } => Some(id.clone()),
                node => node.children().iter().find_map(|child| find(rig, child)),
            }
        }
        find(self, &self.screen.store().root().unwrap()).expect("a text input")
    }
}

#[test]
fn a_resume_keeps_the_text_and_the_place_and_sends_the_lost_acts_again() {
    let mut rig = Rig::new(FIELD);
    rig.press(20.0, 12.0);
    rig.draw();
    rig.typed("ab");
    rig.draw();
    let kept: Vec<Vec<u8>> = rig.up.iter().cloned().collect();
    // The session ran the first act, and the connection drops before the answer and before the second.
    rig.serve();
    rig.resume(&kept);
    assert!(rig.shows("ab"), "the last screen stays until the new one comes");
    rig.deliver();
    assert!(rig.shows("ab") && rig.shows("Hello a."), "{:?}", texts(&rig.draw()));
    rig.typed("c");
    rig.settle();
    assert!(rig.shows("abc") && rig.shows("Hello abc."), "the focus held, and nothing was lost: {:?}", texts(&rig.draw()));
}

#[test]
fn a_resume_with_no_kept_input_goes_back_to_the_text_the_server_has() {
    let mut rig = Rig::new(FIELD);
    rig.press(20.0, 12.0);
    rig.draw();
    rig.typed("ab");
    rig.serve();
    rig.resume(&[]);
    rig.deliver();
    assert!(rig.shows("a") && rig.shows("Hello a."), "{:?}", texts(&rig.draw()));
}

#[test]
fn a_new_session_starts_with_no_focus_no_scroll_and_no_edit() {
    let mut rig = Rig::new(FIELD);
    rig.press(20.0, 12.0);
    rig.draw();
    rig.typed("ab");
    rig.session = session(FIELD);
    rig.up.clear();
    rig.mirror.begin(false);
    rig.screen.begin(false, 0, &HashSet::new());
    // The old screen is still drawn, and what is done in it reaches no one.
    rig.typed("c");
    assert!(rig.up.is_empty());
    rig.answer();
    rig.deliver();
    rig.draw();
    rig.typed("d");
    assert!(rig.up.is_empty(), "nothing has the focus");
    assert!(rig.shows("Hello ."), "{:?}", texts(&rig.draw()));
}

/// A screen of one button, by hand. `extra` changes the tree without changing what the test looks at.
fn button_tree(extra: &str) -> Tree {
    let mut builder = TreeBuilder::new();
    let style = builder.style(&aura_core::Style::default());
    let text = builder.node(Node::Span { style, text: format!("Press{extra}") });
    let root = builder.node(Node::Button {
        style,
        hover_style: None,
        ancestor_hover_style: None,
        hover_anchor: false,
        click: Some(Target(7)),
        children: vec![text],
        select: None,
    });
    builder.finish(root)
}

fn first_update(tree: &Tree) -> TreeUpdate {
    TreeSender::default().update(tree, 0).unwrap().unwrap()
}

#[test]
fn acts_past_the_limit_wait_for_an_answer() {
    let mut screen = TreeScreen::new();
    let mut mirror = Mirror::default();
    let mut text = TextFonts::new();
    screen.apply(first_update(&button_tree(""))).unwrap();
    let (x, y) = centre(&screen.draw(&mut mirror, &mut text, SIZE, 1.0).unwrap(), "Press");
    let mut seq = 0;
    let mut sent = 0;
    for _ in 0..1000 {
        screen.input(&WindowEvent::MouseInput { button: MouseButton::Left, state: ElementState::Released, x, y });
        sent += screen.take_messages(&mut seq, true).len();
    }
    assert_eq!(sent, MAX_PENDING_ACTS);
    screen.acked(10);
    assert_eq!(screen.take_messages(&mut seq, true).len(), 10);
    screen.acked(seq);
    assert_eq!(screen.take_messages(&mut seq, true).len(), MAX_PENDING_ACTS);
    screen.acked(seq);
    let mut left = 0;
    loop {
        let n = screen.take_messages(&mut seq, true).len();
        if n == 0 {
            break;
        }
        left += n;
        screen.acked(seq);
    }
    assert!(left < 256, "the ones that wait are bounded too, {left} left");
}

#[test]
fn a_view_that_comes_back_is_told_to_the_server_again() {
    let mut screen = TreeScreen::new();
    let mut mirror = Mirror::default();
    let mut text = TextFonts::new();
    let mut sender = TreeSender::default();
    let with_list = {
        let mut builder = TreeBuilder::new();
        let small = aura_core::Style { height: aura_core::Val::Px(20.0), ..Default::default() };
        let style = builder.style(&small);
        let children = ["One", "Two", "Three"].map(|n| builder.node(Node::Span { style, text: n.into() })).to_vec();
        let root = builder.node(Node::ScrollView { id: "list".into(), style, children });
        builder.finish(root)
    };
    let mut show = |screen: &mut TreeScreen, tree: &Tree| {
        screen.apply(sender.update(tree, 0).unwrap().unwrap()).unwrap();
        screen.draw(&mut mirror, &mut text, SIZE, 1.0).unwrap();
    };
    show(&mut screen, &with_list);
    screen.input(&WindowEvent::CursorMoved { x: 5.0, y: 5.0 });
    screen.input(&WindowEvent::MouseWheel { delta_x: 0.0, delta_y: -10.0 });
    let mut seq = 0;
    let first = screen.take_messages(&mut seq, true);
    assert_eq!(first.len(), 1, "{first:?}");
    screen.acked(seq);
    assert!(screen.take_messages(&mut seq, true).is_empty());

    // The server drops the offset of a view its screen lacks.
    show(&mut screen, &button_tree(""));
    show(&mut screen, &with_list);
    let again = screen.take_messages(&mut seq, true);
    let place = |msgs: &[ClientMsg]| match &msgs[0] {
        ClientMsg::Input(input) => input.event.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(place(&again), place(&first));
}

#[test]
fn an_update_that_breaks_the_tree_is_an_error_and_the_screen_stays() {
    let mut screen = TreeScreen::new();
    let mut mirror = Mirror::default();
    let mut text = TextFonts::new();
    let good = first_update(&button_tree(""));

    let mut no_node = good.clone();
    no_node.root = NodeHash([9; 16]);
    let mut no_style = good.clone();
    no_style.styles.clear();
    let mut lost_child = good.clone();
    lost_child.nodes.remove(0);
    for bad in [no_node, no_style, lost_child] {
        assert!(matches!(screen.apply(bad), Err(WireError::BadTree(_))));
        assert!(texts(&screen.draw(&mut mirror, &mut text, SIZE, 1.0).unwrap()).is_empty());
    }
    screen.apply(good.clone()).unwrap();
    assert!(screen.apply(good).is_err(), "the same number twice");
    assert_eq!(texts(&screen.draw(&mut mirror, &mut text, SIZE, 1.0).unwrap()), ["Press"]);
}

#[test]
fn an_image_keeps_its_box_until_its_pixels_come() {
    let mut builder = TreeBuilder::new();
    let style = builder.style(&aura_core::Style::default());
    let image = builder.node(Node::Image(ract_remote::tree::Image { key: 5, width: 2, height: 1, style, click: None }));
    let label = builder.node(Node::Span { style, text: "After".into() });
    let root = builder.node(Node::Div {
        style,
        hover_style: None,
        ancestor_hover_style: None,
        hover_anchor: false,
        click: None,
        children: vec![image, label],
    });
    let mut screen = TreeScreen::new();
    let mut mirror = Mirror::default();
    let mut text = TextFonts::new();
    screen.apply(first_update(&builder.finish(root))).unwrap();
    let without = screen.draw(&mut mirror, &mut text, SIZE, 1.0).unwrap();
    assert!(!without.iter().any(|cmd| matches!(cmd, DisplayCommand::Image { .. })));
    assert!(!screen.changed(&mirror));
    mirror.apply(ServerMsg::Image(ract_remote::ImageMsg { key: 5, width: 2, height: 1, rgba: vec![255; 8] })).unwrap();
    assert!(screen.changed(&mirror), "the pixels ask for a draw");
    let with = screen.draw(&mut mirror, &mut text, SIZE, 1.0).unwrap();
    assert!(with.iter().any(|cmd| matches!(cmd, DisplayCommand::Image { .. })));
    assert_eq!(centre(&without, "After"), centre(&with, "After"));
}

#[test]
fn the_deepest_tree_a_server_may_send_draws_on_the_windows_stack() {
    let run = || {
        let mut builder = TreeBuilder::new();
        let style: StyleId = builder.style(&aura_core::Style::default());
        let mut node = builder.node(Node::Span { style, text: "Deep".into() });
        for _ in 0..ract_remote::tree::MAX_TREE_DEPTH - 1 {
            node = builder.node(Node::Div {
                style,
                hover_style: None,
                ancestor_hover_style: None,
                hover_anchor: false,
                click: None,
                children: vec![node],
            });
        }
        let mut screen = TreeScreen::new();
        screen.apply(first_update(&builder.finish(node))).unwrap();
        let commands = screen.draw(&mut Mirror::default(), &mut TextFonts::new(), SIZE, 1.0).unwrap();
        assert_eq!(texts(&commands), ["Deep"]);
    };
    std::thread::Builder::new().stack_size(64 * 1024 * 1024).spawn(run).unwrap().join().unwrap();
}

/// A client with no connection, which keeps its input, as it is while one drops.
fn away() -> Client {
    let mut client =
        Client::start("127.0.0.1:1".parse().unwrap(), SIZE.0, SIZE.1, 1.0, ClientOptions { queue_limit: 32, ..Default::default() });
    client.start_session(token(), Resume::New, 0, PointerMode::Tree);
    client
}

fn token() -> ract_remote::Token {
    ract_remote::Token(vec![1; 16])
}

fn give(client: &mut Client, session: &mut Session) -> Received {
    let mut got = Received::default();
    let (mut acks, mut first) = (Vec::new(), false);
    for msg in session.next_tree().unwrap() {
        client.receive(&encode(&msg).unwrap(), &mut got, &mut acks, &mut first).unwrap();
    }
    acks.into_iter().for_each(|seq| client.acked(seq).unwrap());
    got
}

#[test]
fn the_client_takes_window_events_draws_the_tree_and_keeps_the_acts_made_while_away() {
    let mut session = session(EVERYTHING);
    let mut client = away();
    let mut text = TextFonts::new();
    assert_eq!(give(&mut client, &mut session).frames, 1);
    assert!(client.take_tree_changed());
    let commands = client.draw_tree(&mut text).unwrap().expect("a tree screen");
    assert!(!client.take_tree_changed());
    let (x, y) = centre(&commands, "Count 0");
    client.input(Event::PointerDown { button: ract_remote::Button::Left, x, y }).unwrap();
    let delivery = client.input(Event::PointerUp { button: ract_remote::Button::Left, x, y }).unwrap();
    assert_eq!(delivery, Some(crate::Delivery::Queued(1)));
    let (_, ClientMsg::Act(act)) = client.pending[0].clone() else { panic!("an act") };
    session.act(&act).unwrap();
    session.pump();
    give(&mut client, &mut session);
    let commands = client.draw_tree(&mut text).unwrap().unwrap();
    assert!(texts(&commands).iter().any(|t| t == "Count 1"));

    // The resume finds the act run, so it is not sent again. Another mode has no tree.
    session.resync();
    client.start_session(token(), Resume::Resumed, session.input_seq(), PointerMode::Tree);
    assert!(client.pending.is_empty());
    give(&mut client, &mut session);
    assert!(texts(&client.draw_tree(&mut text).unwrap().unwrap()).iter().any(|t| t == "Count 1"));
    client.start_session(token(), Resume::Expired, 0, PointerMode::Events);
    assert!(client.draw_tree(&mut text).unwrap().is_none());
}

#[test]
fn a_frame_of_commands_is_an_error_on_a_connection_of_trees() {
    let mut other = Session::new(CSS, "ReactDOM.createRoot(document.getElementById('root')).render('Hi');", "a.js", 10, 10, 1.0).unwrap();
    let mut client = away();
    let frame = other.next_frame().pop().unwrap();
    let result = client.receive(&encode(&frame).unwrap(), &mut Received::default(), &mut Vec::new(), &mut false);
    assert!(result.unwrap_err().contains("screen trees"));
}
