//! What a server in `PointerMode::Tree` holds to when its client is not to be trusted: acts that name nothing or the wrong
//! thing, more acts than a person could make, and messages that are no message. None of it reaches another session.

#[allow(dead_code)]
mod common;
mod peer;

use std::net::{SocketAddr, TcpListener};
use std::thread;
use std::time::{Duration, Instant};

use ract_net::NetError;
use ract_remote::tree::{Act, ActKind, Node, NodeId, PointerKind, Target, TreeStore, MAX_KEY_BYTES};
use ract_remote::{encode, ClientMsg, Event, InputEvent, PointerMode, ServerMsg, TextEdit};
use ract_server::{serve, AppSpec, Options};

use peer::Peer;

const APP: &str = r#"
    function App() {
        const [count, setCount] = React.useState(0);
        const [name, setName] = React.useState("");
        const [keys, setKeys] = React.useState("");
        const [pick, setPick] = React.useState("a");
        const [shown, setShown] = React.useState(true);
        return <div>
            <div>{`Count ${count}.`}</div>
            <div>{`Name ${name}.`}</div>
            <div>{`Keys ${keys}.`}</div>
            <div>{`Picked ${pick}.`}</div>
            <button onClick={() => setCount(count + 1)}>Click</button>
            <button onClick={() => setShown(false)}>Hide</button>
            <input value={name} onChange={(e) => setName(e.target.value)} onKeyDown={(e) => setKeys(keys + e.key)} />
            <select value={pick} onChange={(e) => setPick(e.target.value)}>
                <option value="a">First</option><option value="b">Second</option>
            </select>
            <div>{shown ? <button onClick={() => setCount(count + 100)}>Gone</button> : null}</div>
        </div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

const CLICK: ActKind = ActKind::Click { x: 1.0, y: 1.0, width: 10.0, height: 10.0 };

fn start(options: Options) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    let options = Options { pointer: PointerMode::Tree, ..options };
    thread::spawn(move || {
        let _ = serve(listener, app, options);
    });
    addr
}

/// A raw client of a tree: the connection, the tree it holds, and the number of its last message.
struct Client {
    peer: Peer,
    store: TreeStore,
    seq: u64,
}

impl Client {
    /// Connects, and waits for the first screen.
    fn connect(addr: SocketAddr) -> Self {
        let (peer, _) = Peer::connect(addr, None).expect("a session");
        let mut client = Self { peer, store: TreeStore::default(), seq: 0 };
        client.wait_text("Count 0.");
        client
    }

    fn nodes(&self) -> Vec<Node> {
        fn walk(store: &TreeStore, id: NodeId, out: &mut Vec<Node>) {
            out.push(store.node(id).expect("a node of the screen").clone());
            store.children(id).iter().for_each(|child| walk(store, *child, out));
        }
        let mut out = Vec::new();
        if let Some(root) = self.store.root() {
            walk(&self.store, root, &mut out);
        }
        out
    }

    fn texts(&self) -> Vec<String> {
        self.nodes()
            .iter()
            .filter_map(|node| match node {
                Node::Span { text, .. } => Some(text.clone()),
                Node::Paragraph { runs, .. } => Some(runs.iter().map(|run| run.text.as_str()).collect()),
                _ => None,
            })
            .collect()
    }

    fn shows(&self, text: &str) -> bool {
        self.texts().iter().any(|shown| shown == text)
    }

    /// Takes what the server sends until `text` is on the screen.
    fn wait_text(&mut self, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !self.shows(text) {
            assert!(Instant::now() < deadline, "no {text:?}: {:?}", self.texts());
            self.read(deadline);
        }
    }

    /// Takes the next thing the server sends, if it comes before `deadline`.
    fn read(&mut self, deadline: Instant) {
        if let Some(ServerMsg::Tree(update)) = self.peer.next(deadline).expect("the connection") {
            self.store.apply(update).expect("an update of the tree held");
        }
    }

    /// Runs `work` while this client goes on reading.
    fn meanwhile<T: Send>(&mut self, work: impl FnOnce() -> T + Send) -> T {
        peer::meanwhile(|| self.read(Instant::now() + Duration::from_millis(50)), work)
    }

    fn find<T>(&self, pick: impl Fn(&Node) -> Option<T>) -> T {
        self.nodes().iter().find_map(pick).expect("a node that matches")
    }

    /// The target of the button number `n`, the select apart.
    fn button(&self, n: usize) -> Target {
        let clicks: Vec<Target> = self
            .nodes()
            .iter()
            .filter_map(|node| match node {
                Node::Button { click, select: None, .. } => *click,
                _ => None,
            })
            .collect();
        clicks[n]
    }

    /// The targets of the input: its edit and its key.
    fn input(&self) -> (Target, Target) {
        self.find(|node| match node {
            Node::TextInput { change, key_down, .. } => Some((change.expect("a change"), key_down.expect("a key"))),
            _ => None,
        })
    }

    fn choose(&self) -> Target {
        self.find(|node| match node {
            Node::Button { select: Some(select), .. } => select.choose,
            _ => None,
        })
    }

    /// The next act, as it goes on the wire.
    fn act_bytes(&mut self, target: Target, kind: ActKind) -> Vec<u8> {
        self.seq += 1;
        encode(&ClientMsg::Act(Act { target, frame: self.store.seq(), seq: self.seq, kind })).expect("an act encodes")
    }

    fn act(&mut self, target: Target, kind: ActKind) {
        let bytes = self.act_bytes(target, kind);
        self.peer.link.queue(bytes);
    }

    fn input_bytes(&mut self, event: Event) -> Vec<u8> {
        self.seq += 1;
        encode(&ClientMsg::Input(InputEvent { seq: self.seq, event })).expect("an input encodes")
    }

    fn click(&mut self) {
        let button = self.button(0);
        self.act(button, CLICK);
    }

    /// Sends `messages` at once and reads until the connection ends or `text` is on the screen. Returns why it ended.
    fn burst(&mut self, messages: Vec<Vec<u8>>, text: &str) -> Option<NetError> {
        messages.into_iter().for_each(|bytes| self.peer.link.queue(bytes));
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            assert!(Instant::now() < deadline, "neither refused nor run: {:?}", self.texts());
            // A write may fail once the server has closed; the reason is still to be read.
            let _ = self.peer.link.service();
            match self.peer.link.recv() {
                Ok(Some(bytes)) => {
                    if let Ok(ServerMsg::Tree(update)) = ract_remote::decode(&bytes) {
                        self.store.apply(update).expect("an update of the tree held");
                        if self.shows(text) {
                            return None;
                        }
                    }
                }
                Ok(None) => thread::sleep(Duration::from_millis(1)),
                Err(e) => return Some(e),
            }
        }
    }
}

/// The screen is as it began, but for the count.
fn assert_untouched(client: &Client) {
    for text in ["Name .", "Keys .", "Picked a."] {
        assert!(client.shows(text), "{text:?} is gone: {:?}", client.texts());
    }
}

fn an_act_that_names_nothing_or_the_wrong_closure_runs_nothing() {
    let addr = start(common::options());
    let mut other = Client::connect(addr);
    other.meanwhile(|| send_what_names_nothing(addr));
    other.click();
    other.wait_text("Count 1.");
    assert_untouched(&other);
}

fn send_what_names_nothing(addr: SocketAddr) {
    let mut hostile = Client::connect(addr);
    let (click, hide, gone) = (hostile.button(0), hostile.button(1), hostile.button(2));
    let (change, key) = hostile.input();
    let choose = hostile.choose();
    let edit = ActKind::Change(TextEdit { at: None, removed: 0, inserted: "x".into() });
    let enter = ActKind::KeyDown("Enter".into());
    let chosen = ActKind::Choose { index: 1, value: "b".into() };
    let pointer = ActKind::Pointer { kind: PointerKind::Enter, x: 0.0, y: 0.0, target: 7 };
    let layout = ActKind::Layout { x: 0.0, y: 0.0, width: 1.0, height: 1.0, padding: [0.0; 4], border: [0.0; 4] };
    for nothing in [Target::NOTHING, Target(0), Target(u64::MAX), Target(click.0 ^ 1)] {
        for kind in [CLICK, edit.clone(), enter.clone(), chosen.clone(), pointer.clone(), layout.clone()] {
            hostile.act(nothing, kind);
        }
    }
    for (target, kind) in [
        (click, edit.clone()),
        (click, enter.clone()),
        (click, chosen.clone()),
        (click, pointer),
        (click, layout),
        (change, CLICK),
        (change, enter),
        (key, edit),
        (choose, CLICK),
    ] {
        hostile.act(target, kind);
    }
    // A closure of a screen that is gone.
    hostile.act(hide, CLICK);
    hostile.act(gone, CLICK);
    hostile.act(click, CLICK);
    hostile.wait_text("Count 1.");
    assert_untouched(&hostile);
}

fn a_choice_that_does_not_match_its_option_runs_nothing() {
    let mut client = Client::connect(start(common::options()));
    let choose = client.choose();
    for (index, value) in [(0, "b"), (1, "a"), (1, "zzz"), (1, ""), (2, "b"), (u32::MAX, "b")] {
        client.act(choose, ActKind::Choose { index, value: value.into() });
    }
    client.click();
    client.wait_text("Count 1.");
    assert_untouched(&client);
    client.act(choose, ActKind::Choose { index: 1, value: "b".into() });
    client.wait_text("Picked b.");
}

fn an_edit_of_places_the_text_has_not_is_held_inside_it() {
    let mut client = Client::connect(start(common::options()));
    let (change, _) = client.input();
    for (at, removed, inserted, name) in [
        (Some(u32::MAX), u32::MAX, "x", "Name x."),
        (Some(1), u32::MAX, "\u{e9}", "Name x\u{e9}."),
        // Byte 2 is inside the second character.
        (Some(2), 0, "-", "Name x-\u{e9}."),
        (None, u32::MAX, "end", "Name end."),
    ] {
        client.act(change, ActKind::Change(TextEdit { at, removed, inserted: inserted.into() }));
        client.wait_text(name);
    }
}

fn raw_events_and_scrolls_of_no_view_run_nothing() {
    let mut client = Client::connect(start(common::options()));
    let (x, y) = (10.0, 10.0);
    let mut messages: Vec<Vec<u8>> = [
        Event::PointerMove { x, y },
        Event::PointerDown { button: ract_remote::Button::Left, x, y },
        Event::PointerUp { button: ract_remote::Button::Left, x, y },
        Event::Key { virtual_key: 0x0D, down: true },
        Event::Char { ch: 'x' },
        Event::Choose { select: 0, index: 1, value: "b".into(), x, y },
    ]
    .into_iter()
    .map(|event| client.input_bytes(event))
    .collect();
    for offset in [10.0, -1e30, 1e30, f32::NAN, f32::INFINITY] {
        messages.push(client.input_bytes(Event::Scroll { id: "no such view".into(), offset }));
    }
    let button = client.button(0);
    messages.push(client.act_bytes(button, CLICK));
    assert!(client.burst(messages, "Count 1.").is_none(), "the session ended");
    assert_untouched(&client);
}

fn a_message_that_breaks_the_protocol_ends_its_own_session_only() {
    let addr = start(common::options());
    let mut other = Client::connect(addr);
    let messages: [&(dyn Fn(&mut Client) -> Vec<u8> + Sync); 5] = [
        &|client| {
            let button = client.button(0);
            client.act_bytes(button, ActKind::Click { x: f32::NAN, y: 0.0, width: 1.0, height: 1.0 })
        },
        &|client| {
            let (_, key) = client.input();
            client.act_bytes(key, ActKind::KeyDown("k".repeat(MAX_KEY_BYTES + 1)))
        },
        &|client| client.input_bytes(Event::Resize { width: 400, height: 300, scale: f32::NAN }),
        &|client| client.input_bytes(Event::Resize { width: 0, height: u32::MAX, scale: 1.0 }),
        &|_| vec![0xff; 64],
    ];
    other.meanwhile(|| {
        for (n, message) in messages.iter().enumerate() {
            let mut hostile = Client::connect(addr);
            let bytes = message(&mut hostile);
            assert!(hostile.burst(vec![bytes], "Count 1.").is_some(), "message {n} was taken");
        }
    });
    other.click();
    other.wait_text("Count 1.");
    assert_untouched(&other);
}

fn a_flood_of_acts_edits_or_scrolls_ends_its_own_session_with_the_reason() {
    // A rate the server keeps up with when the machine is loaded: one that is slower than the rate is never flooded.
    let options = Options { max_message_rate: 5, flood_patience: Duration::from_secs(1), ..common::options() };
    let addr = start(options);
    let mut other = Client::connect(addr);
    let kinds: [(&str, &(dyn Fn(&mut Client) -> Vec<u8> + Sync)); 3] = [
        ("acts", &|client| {
            let button = client.button(0);
            client.act_bytes(button, CLICK)
        }),
        ("edits", &|client| {
            let (change, _) = client.input();
            client.act_bytes(change, ActKind::Change(TextEdit { at: None, removed: 0, inserted: "x".into() }))
        }),
        ("scrolls", &|client| client.input_bytes(Event::Scroll { id: "list".into(), offset: 1.0 })),
    ];
    for (count, (name, message)) in (1..).zip(kinds) {
        let end = other.meanwhile(|| {
            let mut hostile = Client::connect(addr);
            let messages: Vec<Vec<u8>> = (0..500).map(|_| message(&mut hostile)).collect();
            hostile.burst(messages, "never shown")
        });
        match end {
            Some(NetError::Refused(reason)) => assert!(reason.contains("too many messages"), "{name}: {reason}"),
            end => panic!("{name}: not refused with a reason: {end:?}"),
        }
        other.click();
        other.wait_text(&format!("Count {count}."));
    }
}

fn a_burst_of_acts_over_the_rate_is_slowed_down_and_all_of_it_runs() {
    // 400 go at once, and the other 200 at 200 a second.
    let mut client = Client::connect(start(Options { max_message_rate: 200, ..common::options() }));
    let button = client.button(0);
    let messages: Vec<Vec<u8>> = (0..600).map(|_| client.act_bytes(button, CLICK)).collect();
    let started = Instant::now();
    assert!(client.burst(messages, "Count 600.").is_none(), "the session ended");
    assert!(started.elapsed() >= Duration::from_millis(900), "not slowed down: {:?}", started.elapsed());
}

in_both_isolations!(
    an_act_that_names_nothing_or_the_wrong_closure_runs_nothing,
    a_choice_that_does_not_match_its_option_runs_nothing,
    an_edit_of_places_the_text_has_not_is_held_inside_it,
    raw_events_and_scrolls_of_no_view_run_nothing,
    a_message_that_breaks_the_protocol_ends_its_own_session_only,
    a_flood_of_acts_edits_or_scrolls_ends_its_own_session_with_the_reason,
    a_burst_of_acts_over_the_rate_is_slowed_down_and_all_of_it_runs,
);
