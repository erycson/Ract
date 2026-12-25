//! What the refs and layout effects of a frame read of its boxes: the boxes of that frame, before anybody sees it, and the
//! same in a window of this process, in frames and in trees.

use std::rc::Rc;

use aura_core::runner::FrameState;
use aura_core::{DisplayCommand, TextFonts};
use ract_remote::tree::TreeStore;
use ract_remote::{encode, Event, InputEvent, PointerMode, ServerMsg};

use crate::session::Session;
use crate::{engine_root, tick_app, AppHost, AppSource};

const CSS: &str = "
    .card { width: 120px; padding: 4px; }
    .half { width: 50%; }
    .narrow { width: 70px; }
";
const SIZE: (u32, u32) = (400, 300);

fn mount(body: &str) -> String {
    format!(r#"{body} ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#)
}

/// An app that shows what `read` left in `seen`. `box` is a card, `word` is a part of a paragraph.
fn reader(read: &str) -> String {
    mount(&format!(
        r#"function App() {{
            const box = React.useRef(null);
            const word = React.useRef(null);
            const [seen, setSeen] = React.useState("nothing");
            {read}
            return <div><div className="card" ref={{box}}>Card</div><p>a <b ref={{word}}>word</b> here</p><span>{{`Seen ${{seen}}`}}</span></div>;
        }}"#
    ))
}

fn session(source: &str, mode: PointerMode) -> Session {
    let mut session = Session::new(CSS, source, "App.tsx", SIZE.0, SIZE.1, 1.0).unwrap();
    session.set_pointer_mode(mode);
    session
}

/// The texts of the first frame that a window of this process draws.
fn window(source: &str) -> Vec<String> {
    let setup = Box::new(|_: &mut ract_js::JsEngine| Ok(()));
    let app = AppSource { css: CSS.into(), source: source.into(), filename: "App.tsx".into(), limits: Default::default(), setup };
    let host = AppHost::start_at(app, (f64::from(SIZE.0), f64::from(SIZE.1), 1.0)).unwrap();
    let mut frame = FrameState::new();
    let mut text = TextFonts::new();
    host.attach_window(text.measurer(), Rc::clone(&frame.interaction.scroll_offsets), Rc::clone(&frame.fonts));
    let mut root = engine_root(Rc::clone(&host));
    tick_app(&host);
    let (commands, _) = frame.draw(&mut root, &mut text, SIZE, 1.0);
    commands.iter().filter_map(|cmd| if let DisplayCommand::Text { text, .. } = cmd { Some(text.clone()) } else { None }).collect()
}

/// What the app shows of its reads in the messages that `session` sends now. None when they change no text of it.
fn seen(session: &mut Session) -> Option<String> {
    let sent = session.next_screen().unwrap().iter().map(|msg| format!("{msg:?}")).collect::<String>();
    let at = sent.find("Seen ")? + 5;
    Some(sent[at..].split('"').next().unwrap().to_string())
}

#[test]
fn a_ref_or_a_layout_effect_reads_the_boxes_of_its_own_frame_in_every_mode() {
    let cases = [
        ("React.useLayoutEffect(() => { setSeen(Math.round(box.current.getBoundingClientRect().width)); }, []);", "128"),
        ("React.useLayoutEffect(() => { setSeen(Math.round(box.current.getBoundingClientRect().width)); });", "128"),
        ("React.useLayoutEffect(() => { setSeen(box.current.offsetWidth); }, []);", "128"),
        // No ref names the box, so nothing asked for its measure before the read.
        (r#"React.useLayoutEffect(() => { setSeen(document.querySelector("p").offsetWidth); }, []);"#, "400"),
        // The runs of a paragraph, whose box is the union of their line boxes.
        ("React.useLayoutEffect(() => { const w = word.current.offsetWidth; setSeen(w > 10 && w < 100); }, []);", "true"),
        // What the effect wrote before it read.
        (r#"React.useLayoutEffect(() => { box.current.style.width = "60px"; setSeen(box.current.offsetWidth); }, []);"#, "68"),
        (r#"React.useLayoutEffect(() => { box.current.className = "narrow"; setSeen(box.current.offsetWidth); }, []);"#, "70"),
        (
            r#"React.useLayoutEffect(() => {
                const div = document.createElement("div");
                div.className = "card";
                document.body.appendChild(div);
                setSeen(div.offsetWidth);
                div.remove();
            }, []);"#,
            "128",
        ),
    ];
    for (read, expected) in cases {
        let source = reader(read);
        let texts = window(&source);
        assert!(texts.contains(&format!("Seen {expected}")), "{read}\n{texts:?}");
        for mode in [PointerMode::Events, PointerMode::Stream, PointerMode::Tree] {
            assert_eq!(seen(&mut session(&source, mode)).as_deref(), Some(expected), "{mode:?}: {read}");
        }
    }
}

#[test]
fn a_ref_callback_and_a_class_read_the_boxes_of_their_own_frame() {
    let sources = [
        r#"function App() {
            const [seen, setSeen] = React.useState(0);
            const measure = React.useCallback((el) => { if (el) setSeen(el.offsetWidth); }, []);
            return <div><div className="card" ref={measure} /><span>{`Seen ${seen}`}</span></div>;
        }"#,
        r#"class App extends React.Component {
            constructor(props) { super(props); this.state = { seen: 0 }; this.box = React.createRef(); }
            componentDidMount() { this.setState({ seen: this.box.current.offsetWidth }); }
            render() { return <div><div className="card" ref={this.box} /><span>{`Seen ${this.state.seen}`}</span></div>; }
        }"#,
    ];
    for source in sources {
        assert_eq!(seen(&mut session(&mount(source), PointerMode::Tree)).as_deref(), Some("128"), "{source}");
    }
}

#[test]
fn an_effect_reads_the_new_boxes_after_the_content_and_the_window_change() {
    let source = mount(
        r#"function App() {
            const box = React.useRef(null);
            const [size, setSize] = React.useState(20);
            const [seen, setSeen] = React.useState("");
            globalThis.grow = () => setSize(50);
            React.useLayoutEffect(() => { const { width, height } = box.current.getBoundingClientRect(); setSeen(`${width}x${height}`); });
            return <div><div className="half" ref={box}><div style={{ height: size }} /></div><span>{`Seen ${seen}`}</span></div>;
        }
        globalThis.setTimeout(() => grow(), 0);"#,
    );
    let mut session = session(&source, PointerMode::Tree);
    assert_eq!(seen(&mut session).as_deref(), Some("200x20"));
    assert!(session.pump());
    assert_eq!(seen(&mut session).as_deref(), Some("200x50"));
    let resize = InputEvent { seq: 1, event: Event::Resize { width: 600, height: 300, scale: 1.0 } };
    assert!(session.apply(&resize).unwrap());
    assert_eq!(seen(&mut session).as_deref(), Some("300x50"));
}

#[test]
fn an_app_that_measures_comes_to_rest() {
    let source = reader("globalThis.renders = (globalThis.renders ?? 0) + 1; React.useLayoutEffect(() => { setSeen(box.current.offsetWidth); });");
    let mut session = session(&source, PointerMode::Tree);
    assert_eq!(seen(&mut session).as_deref(), Some("128"));
    let until = std::time::Instant::now() + std::time::Duration::from_millis(700);
    while std::time::Instant::now() < until {
        session.pump();
        assert!(session.next_tree().unwrap().is_empty(), "a box that did not change sends nothing");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let laid_out = session.layouts();
    session.pump();
    session.next_tree().unwrap();
    assert_eq!(session.layouts(), laid_out);
}

#[test]
fn a_layout_effect_that_always_updates_does_not_hold_the_frame() {
    let source = mount(
        r#"function App() {
            const box = React.useRef(null);
            const [seen, setSeen] = React.useState(0);
            React.useLayoutEffect(() => { box.current.offsetWidth; setSeen((n) => n + 1); });
            return <div ref={box}>{`Seen ${seen}`}</div>;
        }"#,
    );
    let mut session = session(&source, PointerMode::Tree);
    assert_eq!(seen(&mut session).as_deref(), Some("3"), "a frame renders at most four times");
    session.pump();
    assert_eq!(seen(&mut session).as_deref(), Some("7"));
}

#[test]
fn an_effect_that_only_draws_later_is_shown_before_it() {
    let source = reader("React.useEffect(() => { setSeen(box.current.offsetWidth); }, []);");
    let mut session = session(&source, PointerMode::Tree);
    assert_eq!(seen(&mut session).as_deref(), Some("nothing"));
    assert_eq!(seen(&mut session).as_deref(), Some("128"));
}

#[test]
fn a_resumed_connection_is_sent_the_measured_screen() {
    let mut session = session(&reader("React.useLayoutEffect(() => { setSeen(box.current.offsetWidth); }, []);"), PointerMode::Tree);
    assert_eq!(seen(&mut session).as_deref(), Some("128"));
    session.resync();
    let mut store = TreeStore::default();
    for msg in session.next_tree().unwrap() {
        if let ServerMsg::Tree(update) = ract_remote::decode(&encode(&msg).unwrap()).unwrap() {
            assert!(format!("{update:?}").contains("Seen 128"));
            store.apply(update).unwrap();
        }
    }
    assert!(store.root().is_some());
}

/// A layout inside a frame makes the elements that the frame then shows, so they are not made twice.
#[test]
fn a_frame_that_was_read_shows_what_was_written_after_the_read() {
    let source = reader(
        r#"React.useLayoutEffect(() => {
            setSeen(box.current.offsetWidth);
            box.current.style.color = "rgb(1, 2, 3)";
            document.documentElement.className = "late";
            const style = document.createElement("style");
            style.textContent = ".card { height: 77px; }";
            document.head.appendChild(style);
        }, []);"#,
    );
    let mut session = session(&source, PointerMode::Tree);
    let sent = format!("{:?}", session.next_tree().unwrap());
    assert!(sent.contains("Seen 128"));
    assert!(sent.contains("77.0"), "{sent}");
}
