//! The screen of `PointerMode::Tree`, against a session in this process. Every message goes through the wire's encoding, and
//! no socket is opened.

use std::collections::{HashSet, VecDeque};
use std::net::SocketAddr;

use aura_core::{ElementState, MouseButton, TextFonts, WindowEvent};
use aura_render::DisplayCommand;
use ract_dom::session::{LocalWindow, Session};
use ract_remote::tree::{ActKind, Node, NodeId, Op, StyleId, Target, Tree, TreeBuilder, TreeSender, TreeUpdate};
use ract_remote::{decode, encode, ClientMsg, Event, Mirror, PointerMode, Resume, ServerMsg, TextEdit, WireError};

use crate::tree::{TreeScreen, MAX_PENDING_ACTS};
use crate::{Client, ClientOptions, Received};

const CSS: &str = r#"
    .card { width: 120px; height: 20px; padding: 4px; background-color: #ffffff; }
    .card:hover { background-color: #ff0000; }
    .list { height: 60px; overflow-y: auto; }
    .row { height: 30px; }
    input { width: 200px; height: 24px; }
    .hot:hover { color: #ff0000; }
    .big:hover { font-size: 32px; }
    .up:hover { text-transform: uppercase; }
    .room:hover { padding: 0 5px; }
    .pill { padding: 4px; }
    .pill:hover { background-color: #00ff00; }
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
        for msg in self.screen.take_messages(&mut self.seq) {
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

/// The act of `text` typed at the end of an input.
fn typed(text: &str) -> ActKind {
    ActKind::Change(TextEdit { at: None, removed: 0, inserted: text.into() })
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
fn a_run_of_a_paragraph_hovers_here_also_after_a_resume() {
    let mut rig = Rig::new(
        r#"function App() { return <div><p>aa <b className="hot">bold</b> cc <b className="big">grow</b></p><div>below</div></div>; }"#,
    );
    let ink = |rig: &mut Rig, label: &str| {
        let commands = rig.draw();
        let found = commands.iter().find_map(|cmd| match cmd {
            DisplayCommand::Text { text, color, rect, .. } if text.trim() == label => Some((color.r > 0.9, *rect)),
            _ => None,
        });
        found.unwrap_or_else(|| panic!("no {label:?} in {:?}", texts(&commands)))
    };
    let (red, bold) = ink(&mut rig, "bold");
    assert!(!red);
    rig.event(WindowEvent::CursorMoved { x: bold.x + 2.0, y: bold.y + 2.0 });
    assert!(ink(&mut rig, "bold").0);
    assert!(rig.up.is_empty(), "a hover is no message");
    rig.resume(&[]);
    rig.deliver();
    assert!(ink(&mut rig, "bold").0, "the new screen is under the same pointer");

    let (_, below) = ink(&mut rig, "below");
    let (_, grow) = ink(&mut rig, "grow");
    rig.event(WindowEvent::CursorMoved { x: grow.x + 2.0, y: grow.y + 2.0 });
    assert!(!ink(&mut rig, "bold").0);
    assert!(ink(&mut rig, "grow").1.height > grow.height);
    assert!(ink(&mut rig, "below").1.y > below.y, "the paragraph was measured again");
    rig.event(WindowEvent::CursorMoved { x: 390.0, y: 290.0 });
    assert_eq!(ink(&mut rig, "below").1.y, below.y);
    assert!(rig.up.is_empty());
}

#[test]
fn inline_elements_in_a_paragraph_and_beside_an_input_hover_here() {
    let mut rig = Rig::new(
        r#"function App() {
            return <div><p>aa <b className="up">case</b> cc</p><div><span className="hot">solo</span><input /></div>
                <div><span className="pill">pill</span><input /></div></div>;
        }"#,
    );
    let text = |rig: &mut Rig, label: &str| {
        let commands = rig.draw();
        let found = commands.iter().find_map(|cmd| match cmd {
            DisplayCommand::Text { text, color, rect, .. } if text.trim() == label => Some((color.r > 0.9, *rect)),
            _ => None,
        });
        found.unwrap_or_else(|| panic!("no {label:?} in {:?}", texts(&commands)))
    };
    let over = |rig: &mut Rig, rect: aura_core::ComputedRect| {
        rig.event(WindowEvent::CursorMoved { x: rect.x + 2.0, y: rect.y + 2.0 });
    };
    let (_, case) = text(&mut rig, "case");
    over(&mut rig, case);
    assert!(text(&mut rig, "CASE").1.width >= case.width);
    let (red, solo) = text(&mut rig, "solo");
    assert!(!red);
    over(&mut rig, solo);
    assert!(text(&mut rig, "solo").0);
    text(&mut rig, "case");
    let green = |commands: &[DisplayCommand]| {
        commands.iter().any(|cmd| matches!(cmd, DisplayCommand::Quad { style, .. } if style.background_color.g > 0.9 && style.background_color.r < 0.1))
    };
    let (_, pill) = text(&mut rig, "pill");
    assert!(!green(&rig.draw()));
    over(&mut rig, pill);
    assert!(green(&rig.draw()));
    assert!(rig.up.is_empty(), "a hover is no message");
}

#[test]
fn an_inline_box_of_a_paragraph_hovers_and_is_clicked_here_from_its_padding() {
    let mut rig = Rig::new(
        r#"function App() {
            const [n, setN] = React.useState(0);
            return <div><p>aa <a className="pill" style={{ padding: "2px 9px" }} onClick={() => setN(n + 1)}>tag</a> cc <b className="room">grow</b> dd</p>
                <div>{`clicks ${n}`}</div></div>;
        }"#,
    );
    let green = |rig: &mut Rig| {
        let found = rig.draw().into_iter().find_map(|cmd| match cmd {
            DisplayCommand::Quad { style, rect } if style.background_color.g > 0.9 && style.background_color.r < 0.1 => Some(rect),
            _ => None,
        });
        found
    };
    let left = |rig: &mut Rig, label: &str| {
        let commands = rig.draw();
        let found = commands.iter().find_map(|cmd| match cmd {
            DisplayCommand::Text { text, rect, .. } if text.trim() == label => Some((rect.x, rect.y + rect.height / 2.0)),
            _ => None,
        });
        found.unwrap_or_else(|| panic!("no {label:?} in {:?}", texts(&commands)))
    };
    let tag = left(&mut rig, "tag");
    assert!(green(&mut rig).is_none());
    rig.event(WindowEvent::CursorMoved { x: tag.0 - 5.0, y: tag.1 });
    assert_eq!(green(&mut rig).expect("the box under the pointer").x, tag.0 - 9.0);
    let (grow, after) = (left(&mut rig, "grow"), left(&mut rig, "dd"));
    rig.event(WindowEvent::CursorMoved { x: grow.0 + 2.0, y: grow.1 });
    assert_eq!(left(&mut rig, "dd").0, after.0 + 10.0, "the client measured the paragraph again");
    assert!(rig.up.is_empty(), "a hover is no message");
    rig.press(tag.0 - 5.0, tag.1);
    rig.settle();
    assert!(rig.shows("clicks 1"), "{:?}", texts(&rig.draw()));
}

#[test]
fn an_inline_element_of_a_paragraph_is_measured_and_scrolled_to() {
    let mut rig = Rig::new(
        r#"function App() {
            const word = React.useRef(null);
            const [width, setWidth] = React.useState(0);
            return <div><button onClick={() => { setWidth(Math.round(word.current.getBoundingClientRect().width)); word.current.scrollIntoView(); }}>Go</button>
                <div className="list"><div style={{ height: 90 }}>top</div><p>a <b ref={word}>word</b> here</p><div style={{ height: 90 }} /></div>
                <div>{`width ${width > 10 && width < 100 ? true : width}`}</div></div>;
        }"#,
    );
    rig.settle();
    let before = crate::text_centre(&rig.draw(), "word");
    rig.press_on("Go");
    rig.settle();
    let after = centre(&rig.draw(), "word");
    assert!(rig.shows("width true"), "{:?}", texts(&rig.draw()));
    assert!(before.is_none_or(|before| after.1 < before.1), "{before:?} {after:?}");
}

#[test]
fn a_popup_opens_here_and_a_choice_is_one_act() {
    let mut rig = Rig::new(EVERYTHING);
    rig.press_on("First  v");
    assert!(rig.shows("Second"), "the popup is open");
    assert!(rig.up.is_empty(), "the server does not hear of it");
    let at = centre(&rig.draw(), "Second");
    rig.press(at.0, at.1);
    assert_eq!(rig.acts(), [ActKind::Choose { index: 1, value: "b".into() }]);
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
    assert_eq!(rig.acts(), ["a", "b", "c"].map(typed));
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

    // The app has the last word on each edit it has run, and the ones behind it are still shown.
    rig.typed("!e");
    assert!(rig.shows("abcd!e"));
    rig.serve();
    rig.deliver();
    assert!(rig.shows("abcd?e"), "{:?}", texts(&rig.draw()));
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
fn an_edit_too_long_for_one_act_goes_up_in_several() {
    let mut rig = Rig::focused(FIELD);
    let id = rig.input_id();
    // The engine has no paste, so its text is set, and the next character makes one long edit of it.
    let long = "é".repeat(ract_remote::tree::MAX_CHANGE_BYTES);
    rig.screen.frame_mut().set_input_value(&id, &long);
    rig.typed("y");
    assert_eq!(rig.acts().len(), 3);
    assert!(rig.shows(&format!("{long}y")));
    rig.settle();
    assert!(rig.shows(&format!("Hello {long}y.")));
    assert_eq!(rig.screen.edited(&id), None);
}

/// A field whose Enter sends its text and empties it, at once or after a moment as `clear` says.
fn composer(clear: &str) -> String {
    format!(
        r#"function App() {{
            const [text, setText] = React.useState("");
            const [sent, setSent] = React.useState([]);
            return <div><input value={{text}} onChange={{(e) => setText(e.target.value)}}
                onKeyDown={{(e) => {{ if (e.key === "Enter") {{ setSent([...sent, text]); {clear} }} }}}} />
                <span>{{`Sent ${{sent.join("|")}}.`}}</span><span>{{`Text ${{text}}.`}}</span></div>;
        }}"#
    )
}

/// A field whose app keeps `keep(value)` of each edit.
fn field(start: &str, keep: &str) -> String {
    format!(
        r#"function App() {{
            const [text, setText] = React.useState("{start}");
            return <div><input value={{text}} onChange={{(e) => {{ const v = e.target.value; setText({keep}); }}}} />
                <span>{{`Text ${{text}}.`}}</span></div>;
        }}"#
    )
}

impl Rig {
    fn focused(body: &str) -> Self {
        let mut rig = Self::new(body);
        rig.press(20.0, 12.0);
        rig.draw();
        rig
    }

    fn enter(&mut self) {
        self.event(WindowEvent::KeyInput { virtual_key: 0x0D, state: ElementState::Pressed });
        self.event(WindowEvent::CharInput('\r'));
    }

    fn assert_shows(&mut self, texts: &[&str]) {
        let drawn = self::texts(&self.draw());
        assert!(texts.iter().all(|text| drawn.iter().any(|d| d == text)), "{texts:?} in {drawn:?}");
    }

    /// Runs the server with no input until the client shows `text`.
    fn wait_for(&mut self, text: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !self.shows(text) {
            assert!(std::time::Instant::now() < deadline, "{text:?} in {:?}", texts(&self.draw()));
            self.session.pump();
            self.answer();
            self.deliver();
        }
    }
}

#[test]
fn what_is_typed_behind_an_enter_that_empties_the_field_is_all_that_stays() {
    let mut rig = Rig::focused(&composer(r#"setText("");"#));
    rig.typed("abc");
    rig.enter();
    rig.typed("de");
    rig.assert_shows(&["abcde", "Sent ."]);
    rig.settle();
    rig.assert_shows(&["de", "Sent abc.", "Text de."]);
}

#[test]
fn a_field_emptied_later_keeps_what_is_on_its_way() {
    let mut rig = Rig::focused(&composer(r#"setTimeout(() => setText(""), 1);"#));
    rig.typed("abc");
    rig.enter();
    // The server runs these, and not what is typed next, before the timer empties the field.
    let server = rig.up.len();
    rig.typed("de");
    for _ in 0..server {
        rig.serve();
        rig.deliver();
    }
    rig.wait_for("Text .");
    rig.assert_shows(&["de", "Sent abc."]);
    rig.settle();
    rig.assert_shows(&["de", "Text de."]);
}

#[test]
fn an_app_that_changes_the_text_is_seen_under_what_is_on_its_way() {
    let mut rig = Rig::focused(&field("", "v.toUpperCase()"));
    rig.typed("éab");
    rig.assert_shows(&["éab"]);
    rig.serve();
    rig.deliver();
    rig.assert_shows(&["Éab", "Text É."]);
    rig.settle();
    rig.assert_shows(&["ÉAB", "Text ÉAB."]);

    // A mask that puts a slash behind the second digit. The third digit was typed before the slash came, at the end.
    let mask = r#"v.replace(/[^0-9]/g, "").replace(/^(..)/, "$1/")"#;
    let mut rig = Rig::focused(&field("", mask));
    rig.typed("123");
    rig.serve();
    rig.serve();
    rig.deliver();
    rig.assert_shows(&["12/3", "Text 12/."]);
    rig.settle();
    rig.assert_shows(&["12/3", "Text 12/3."]);
}

#[test]
fn an_app_that_refuses_the_text_keeps_its_own_and_takes_the_next_edit() {
    let mut rig = Rig::focused(&field("", r#"/^[a-z]*$/.test(v) ? v : text"#));
    rig.typed("a1b");
    rig.assert_shows(&["a1b"]);
    rig.settle();
    rig.assert_shows(&["ab", "Text ab."]);
}

#[test]
fn a_backspace_takes_a_whole_character_of_the_text_the_app_has() {
    let mut rig = Rig::focused(&field("", "v"));
    rig.typed("aé😀\u{8}\u{8}ç");
    rig.assert_shows(&["aç"]);
    rig.settle();
    rig.assert_shows(&["aç", "Text aç."]);
}

const SHRINKING: &str = r#"
    function App() {
        const [rows, setRows] = React.useState(9);
        const [top, setTop] = React.useState("?");
        const first = React.useRef(null);
        const list = React.useRef(null);
        const measure = () => setTop(Math.round(list.current.getBoundingClientRect().top - first.current.getBoundingClientRect().top));
        return <div>
            <button onClick={() => setRows(2)}>Less</button><button onClick={() => setRows(9)}>More</button>
            <button onClick={measure}>Measure</button><span>{`Top ${top}`}</span>
            <div className="list" ref={list}>{Array.from({ length: rows }, (_, n) =>
                <div className="row" key={n} ref={n === 0 ? first : null}>{`Row ${n}`}</div>)}</div>
        </div>;
    }
"#;

#[test]
fn a_scroll_the_server_held_back_is_told_again_when_the_view_grows() {
    let mut rig = Rig::new(SHRINKING);
    rig.press_on("Measure");
    rig.settle();
    rig.assert_shows(&["Top 0"]);
    // The app has two rows by the time the scroll comes, so it holds the scroll to them.
    rig.press_on("Less");
    let (x, y) = centre(&rig.draw(), "Row 1");
    rig.event(WindowEvent::CursorMoved { x, y });
    rig.event(WindowEvent::MouseWheel { delta_x: 0.0, delta_y: -20.0 });
    let place = centre(&rig.draw(), "Row 1").1;
    rig.settle();
    rig.draw();
    rig.press_on("More");
    rig.settle();
    assert_eq!(centre(&rig.draw(), "Row 1").1, place, "the client's view stands where the user put it");
    rig.press_on("Measure");
    rig.settle();
    rig.assert_shows(&[&format!("Top {}", (y - place).round())]);
}

#[test]
fn what_is_done_between_a_resume_and_its_first_screen_is_kept() {
    let mut rig = Rig::focused(FIELD);
    rig.typed("a");
    rig.settle();
    rig.resume(&[]);
    rig.typed("b");
    assert!(rig.up.is_empty(), "the screen it was typed in is not there yet");
    rig.deliver();
    rig.settle();
    rig.assert_shows(&["ab", "Hello ab."]);
}

/// A box that logs the pointer in and out, and a button in it.
const HOVERED: &str = r#"
    function App() {
        const [log, setLog] = React.useState([]);
        const [count, setCount] = React.useState(0);
        const add = (what) => setLog((log) => [...log, what]);
        return <div>
            <div className="card" onMouseEnter={() => add("in")} onMouseLeave={() => add("out")}>
                <button onClick={() => setCount((n) => n + 1)}>Inside</button></div>
            <button onClick={() => setCount((n) => n + 1)}>Outside</button>
            <div>{`Log ${log.join(" ")}.`}</div><div>{count > 0 ? "Clicked" : "Rest"}</div></div>;
    }
"#;

#[test]
fn a_full_queue_keeps_the_leave_of_an_enter_that_went_up() {
    let mut rig = Rig::new(HOVERED);
    let drawn = rig.draw();
    let (inside, outside) = (centre(&drawn, "Inside"), centre(&drawn, "Outside"));
    for _ in 0..400 {
        rig.press(inside.0, inside.1);
    }
    rig.press(outside.0, outside.1);
    // The queue is full, so the server never hears of this visit, and of neither end of it.
    rig.event(WindowEvent::CursorMoved { x: inside.0, y: inside.1 });
    rig.event(WindowEvent::CursorMoved { x: outside.0, y: outside.1 });
    rig.settle();
    rig.assert_shows(&["Log in out.", "Clicked"]);
}

const SELECT: &str = r#"
    function App() {
        const [pick, setPick] = React.useState("a");
        const [all, setAll] = React.useState(["a", "b", "c"]);
        return <div>
            <button onClick={() => setAll(["a", "c", "d"])}>Change</button>
            <select value={pick} onChange={(e) => setPick(e.target.value)}>
                {all.map((v) => <option key={v} value={v}>{`Option ${v}`}</option>)}
            </select>
            <span>{`Pick ${pick}`}</span></div>;
    }
"#;

#[test]
fn a_choice_on_its_way_never_becomes_another_option() {
    let mut rig = Rig::new(SELECT);
    // The app changes the options before the choice comes. At the place of "b" there is "c" now.
    rig.press_on("Change");
    rig.press_on("Option a  v");
    rig.press_on("Option b");
    rig.settle();
    rig.assert_shows(&["Pick a", "Option a  v"]);
    // The same place with the same value is the same choice.
    rig.press_on("Option a  v");
    rig.press_on("Option c");
    rig.settle();
    rig.assert_shows(&["Pick c"]);
}

#[test]
fn a_click_on_its_way_finds_its_keyed_item_after_the_list_changed() {
    let mut rig = Rig::new(
        r#"function App() {
            const [items, setItems] = React.useState(["one", "two", "three"]);
            const [got, setGot] = React.useState("none");
            return <div><button onClick={() => setItems(items.slice(1))}>Drop first</button>
                {items.map((item) => <button key={item} onClick={() => setGot(item)}>{`Take ${item}`}</button>)}
                <span>{`Got ${got}`}</span></div>;
        }"#,
    );
    rig.press_on("Drop first");
    rig.press_on("Take two");
    rig.press_on("Drop first");
    rig.press_on("Take one");
    rig.settle();
    // "two" was clicked while its list lost "one". The click on "one" came after it was gone, and falls on no other item.
    rig.assert_shows(&["Got two", "Take three"]);
}

impl Rig {
    fn input_id(&self) -> String {
        fn find(rig: &Rig, node: NodeId) -> Option<String> {
            match rig.screen.store().node(node).unwrap() {
                Node::TextInput { id, .. } => Some(id.clone()),
                _ => rig.screen.store().children(node).iter().find_map(|child| find(rig, *child)),
            }
        }
        find(self, self.screen.store().root().unwrap()).expect("a text input")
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
    builder.open();
    builder.leaf(Node::Span { style, text: format!("Press{extra}") });
    builder.close(Node::Button {
        style,
        hover_style: None,
        ancestor_hover_style: None,
        hover_anchor: false,
        click: Some(Target(7)),
        select: None,
    });
    builder.finish()
}

fn first_update(tree: &Tree) -> TreeUpdate {
    TreeSender::default().update(&mut tree.clone(), 0).unwrap().unwrap()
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
        sent += screen.take_messages(&mut seq).len();
    }
    assert_eq!(sent, MAX_PENDING_ACTS);
    screen.acked(10);
    assert_eq!(screen.take_messages(&mut seq).len(), 10);
    screen.acked(seq);
    assert_eq!(screen.take_messages(&mut seq).len(), MAX_PENDING_ACTS);
    screen.acked(seq);
    let mut left = 0;
    loop {
        let n = screen.take_messages(&mut seq).len();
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
        builder.open();
        ["One", "Two", "Three"].iter().for_each(|n| builder.leaf(Node::Span { style, text: n.to_string() }));
        builder.close(Node::ScrollView { id: "list".into(), style });
        builder.finish()
    };
    let mut show = |screen: &mut TreeScreen, tree: &Tree| {
        screen.apply(sender.update(&mut tree.clone(), 0).unwrap().unwrap()).unwrap();
        screen.draw(&mut mirror, &mut text, SIZE, 1.0).unwrap();
    };
    show(&mut screen, &with_list);
    screen.input(&WindowEvent::CursorMoved { x: 5.0, y: 5.0 });
    screen.input(&WindowEvent::MouseWheel { delta_x: 0.0, delta_y: -10.0 });
    let mut seq = 0;
    let first = screen.take_messages(&mut seq);
    assert_eq!(first.len(), 1, "{first:?}");
    screen.acked(seq);
    assert!(screen.take_messages(&mut seq).is_empty());

    // The server drops the offset of a view its screen lacks, so the client does not tell it of one.
    show(&mut screen, &button_tree(""));
    assert!(screen.take_messages(&mut seq).is_empty());
    show(&mut screen, &with_list);
    let again = screen.take_messages(&mut seq);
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
    no_node.ops.push(Op::Content { id: NodeId(9), node: Node::Fragment });
    let mut no_style = good.clone();
    no_style.styles.clear();
    let mut lost_child = good.clone();
    lost_child.nodes.pop();
    for bad in [no_node, no_style, lost_child] {
        assert!(matches!(screen.apply(bad), Err(WireError::BadTree(_))));
        assert!(texts(&screen.draw(&mut mirror, &mut text, SIZE, 1.0).unwrap()).is_empty());
    }
    screen.apply(good.clone()).unwrap();
    assert!(screen.apply(TreeUpdate { reset: false, ..good }).is_err(), "the same number twice");
    assert_eq!(texts(&screen.draw(&mut mirror, &mut text, SIZE, 1.0).unwrap()), ["Press"]);
}

/// A size whose bytes do not fit in 64 bits, or that has no pixel at all, is never what the pixels held are.
#[test]
fn an_image_of_an_absurd_size_is_not_drawn() {
    for (width, height) in [(1 << 31, 1 << 31), (0, 0), (0, 5), (5, 0), (u32::MAX, u32::MAX)] {
        let mut builder = TreeBuilder::new();
        let style = builder.style(&aura_core::Style::default());
        let image = ract_remote::tree::Image { key: 5, width, height, style, click: None };
        builder.open();
        builder.leaf(Node::Image(image.clone()));
        builder.open();
        builder.leaf(Node::Span { style, text: "After".into() });
        builder.close(Node::Background { image });
        builder.close(Node::Fragment);
        let mut screen = TreeScreen::new();
        screen.apply(first_update(&builder.finish())).unwrap();
        let commands = screen.draw(&mut Mirror::default(), &mut TextFonts::new(), SIZE, 1.0).unwrap();
        assert!(!commands.iter().any(|cmd| matches!(cmd, DisplayCommand::Image { .. })), "{width}x{height}");
        assert_eq!(texts(&commands), ["After"]);
    }
}

#[test]
fn an_image_keeps_its_box_until_its_pixels_come() {
    let mut builder = TreeBuilder::new();
    let style = builder.style(&aura_core::Style::default());
    builder.open();
    builder.leaf(Node::Image(ract_remote::tree::Image { key: 5, width: 2, height: 1, style, click: None }));
    builder.leaf(Node::Span { style, text: "After".into() });
    builder.close(Node::Div {
        style,
        hover_style: None,
        ancestor_hover_style: None,
        hover_anchor: false,
        click: None,
    });
    let mut screen = TreeScreen::new();
    let mut mirror = Mirror::default();
    let mut text = TextFonts::new();
    screen.apply(first_update(&builder.finish())).unwrap();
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
        let boxes = ract_remote::tree::MAX_TREE_DEPTH - 1;
        (0..boxes).for_each(|_| builder.open());
        builder.leaf(Node::Span { style, text: "Deep".into() });
        for _ in 0..boxes {
            builder.close(Node::Div {
                style,
                hover_style: None,
                ancestor_hover_style: None,
                hover_anchor: false,
                click: None,
            });
        }
        let mut screen = TreeScreen::new();
        screen.apply(first_update(&builder.finish())).unwrap();
        let commands = screen.draw(&mut Mirror::default(), &mut TextFonts::new(), SIZE, 1.0).unwrap();
        assert_eq!(texts(&commands), ["Deep"]);
    };
    std::thread::Builder::new().stack_size(aura_core::depth::STACK_BYTES).spawn(run).unwrap().join().unwrap();
}

/// The same with every kind of box that takes other code to lay out and paint, each with a style of nested `before_style`s.
#[test]
fn the_deepest_tree_of_mixed_boxes_draws_on_the_windows_stack() {
    use aura_layout::{DisplayMode, Style, TableRole};
    let run = || {
        let mut builder = TreeBuilder::new();
        let mut before = Style::default();
        for _ in 0..8 {
            before = Style { before_style: Some(Box::new(before)), ..Style::default() };
        }
        let role = DisplayMode::TableRole;
        let styles = [
            DisplayMode::Table,
            role(TableRole::RowGroup),
            role(TableRole::Row),
            role(TableRole::Cell),
            DisplayMode::Grid,
            DisplayMode::Block,
            DisplayMode::Flex,
        ]
        .map(|display| builder.style(&Style { display, before_style: Some(Box::new(before.clone())), ..Style::default() }));
        let boxes = ract_remote::tree::MAX_TREE_DEPTH as usize - 1;
        (0..boxes).for_each(|_| builder.open());
        builder.leaf(Node::Span { style: styles[5], text: "Deep".into() });
        for level in (0..boxes).rev() {
            let style = styles[level % styles.len()];
            builder.close(match level % styles.len() {
                5 => Node::ScrollView { id: format!("view-{level}"), style },
                6 => Node::Button {
                    style,
                    hover_style: Some(styles[4]),
                    ancestor_hover_style: None,
                    hover_anchor: false,
                    click: Some(Target(level as u64 + 1)),
                    select: None,
                },
                _ => Node::Div {
                    style,
                    hover_style: Some(styles[4]),
                    ancestor_hover_style: None,
                    hover_anchor: false,
                    click: Some(Target(level as u64 + 1)),
                },
            });
        }
        let mut screen = TreeScreen::new();
        screen.apply(first_update(&builder.finish())).unwrap();
        let commands = screen.draw(&mut Mirror::default(), &mut TextFonts::new(), SIZE, 1.0).unwrap();
        assert_eq!(texts(&commands), ["Deep"]);
    };
    std::thread::Builder::new().stack_size(aura_core::depth::STACK_BYTES).spawn(run).unwrap().join().unwrap();
}

/// A client with no connection, which keeps its input, as it is while one drops.
fn away() -> Client {
    let mut client =
        Client::start(SocketAddr::from(([127, 0, 0, 1], 1)), SIZE.0, SIZE.1, 1.0, ClientOptions { queue_limit: 32, ..Default::default() });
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
    client.send_tree().unwrap();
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
    // The act has no number until the connection is back. The test is the connection.
    let sent = client.tree.as_mut().unwrap().take_messages(&mut client.seq).pop();
    let Some(ClientMsg::Act(act)) = sent else { panic!("{sent:?}") };
    client.pending.push_back((act.seq, ClientMsg::Act(act.clone())));
    session.act(&act).unwrap();
    session.pump();
    // An act that has its answer is not kept, so the client keeps no more than the unanswered ones.
    give(&mut client, &mut session);
    assert!(client.pending.is_empty());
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

#[test]
fn a_disabled_control_sends_no_act_and_neither_does_what_is_behind_it() {
    let mut rig = Rig::new(include_str!("../../ract-dom/tests/disabled_controls.jsx"));
    for row in 0..9 {
        rig.typed("x");
        rig.press(20.0, 28.0 * row as f32 + 14.0);
        rig.draw();
        rig.typed("x");
        rig.enter();
        assert_eq!(rig.acts().is_empty(), ![6, 8].contains(&row), "row {row}: {:?}", rig.acts());
        rig.settle();
        assert!(!rig.shows("Second"));
    }
    rig.assert_shows(&["Log legend outer enabled outer.", "input", "area"]);
}
