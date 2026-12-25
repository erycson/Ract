//! Screens as deep as the engine takes, and deeper.

use ract_remote::PointerMode;

use crate::session::Session;
use crate::{Fault, STACK_BYTES};

const CSS: &str = r#"
    .b::before { content: "x"; display: block }
    .grid { display: grid }
    .view { overflow-y: auto; height: 90% }
    .flex { display: flex }
"#;

/// Nests `LEVELS` boxes of every kind, and says how far down the innermost is once it has read it.
const APP: &str = r#"
    const e = React.createElement;
    const TAGS = ["table", "tbody", "tr", "td", "div", "div", "button", "div"];
    const NAMES = ["b", "b", "b", "b", "b grid", "b view", "b flex", "b"];
    function App() {
        const inner = React.useRef(null);
        const [top, setTop] = React.useState(0);
        React.useEffect(() => { setTimeout(() => setTop(inner.current.getBoundingClientRect().top), 0); }, []);
        let node = e("div", { ref: inner }, "Deep");
        for (let i = LEVELS - 1; i >= 0; i--) node = e(TAGS[i % 8], { className: NAMES[i % 8] }, node);
        return e("div", null, e("span", null, top > 5000 ? "Far down" : "Unknown"), node);
    }
    ReactDOM.createRoot(document.getElementById("root")).render(e(App));
"#;

/// What is sent of the first screens, or why the app was stopped, of an app of `levels` on a thread with `stack` bytes.
fn screen(levels: usize, mode: PointerMode, stack: usize) -> Result<String, Fault> {
    let run = move || {
        let app = APP.replace("LEVELS", &levels.to_string());
        let mut session = Session::new(CSS, &app, "App.tsx", 400, 300, 1.0).expect("the app starts");
        session.set_pointer_mode(mode);
        let mut sent = String::new();
        for _ in 0..4 {
            let messages = session.next_screen().expect("a screen that can be sent");
            sent.push_str(&format!("{messages:?}"));
            session.pump();
        }
        session.fault().map_or(Ok(sent), Err)
    };
    std::thread::Builder::new().stack_size(stack).spawn(run).unwrap().join().unwrap()
}

#[test]
fn a_screen_near_the_limit_is_laid_out_measured_and_drawn() {
    for mode in [PointerMode::Events, PointerMode::Tree] {
        let screen = screen(500, mode, STACK_BYTES).expect("a screen within the limit");
        assert!(screen.contains("Far down"), "{mode:?}");
    }
}

#[test]
fn a_screen_past_the_limit_ends_the_app_with_that_reason() {
    for mode in [PointerMode::Events, PointerMode::Tree] {
        // Just past the limit, far past it, and past what the script itself can walk.
        for levels in [512, 1500, 20_000] {
            assert_eq!(screen(levels, mode, STACK_BYTES), Err(Fault::Depth), "{levels} {mode:?}");
        }
    }
}

#[test]
fn a_screen_past_the_stack_of_its_thread_ends_the_app_and_not_the_process() {
    let stack = if cfg!(debug_assertions) { 24 << 20 } else { 10 << 20 };
    assert_eq!(screen(500, PointerMode::Events, stack), Err(Fault::Depth));
}
