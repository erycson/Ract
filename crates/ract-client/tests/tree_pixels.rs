//! The screens of real apps drawn twice in one process with the GDI renderer: by the client, from the bytes a session in
//! `PointerMode::Tree` sends, and by a local window's frame state, from the app's own elements. No pixel may differ. No window
//! is opened and no socket either.
//!
//! The six apps of `tools/visual/apps.json` have to be built. Run it with
//!
//! ```text
//! cargo test --release -p ract-client --test tree_pixels --no-default-features --features backend-win32-gdi -- --ignored --nocapture
//! ```
//!
//! `RACT_APPS` limits it to some apps (`Notely,Heroic`), `RACT_LABEL` clicks another text than the app's own, and the images of both sides go to `target/tree-pixels`.
#![cfg(all(windows, feature = "backend-win32-gdi", not(feature = "backend-wgpu")))]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use aura_core::{ElementState, MouseButton, WindowEvent};
use aura_layout::Color;
use aura_render::{DisplayCommand, Renderer};
use ract_client::TreeScreen;
use ract_dom::session::{LocalWindow, Session};
use ract_remote::{decode, encode, Button, ClientMsg, Event, InputEvent, Mirror, PointerMode, ServerMsg};

/// The apps, as `tools/visual/apps.json` lists them: name, folder, preload, and a text on the first screen to click.
const APPS: [(&str, &str, &str, &str); 6] = [
    ("ElementWeb", "../apps/element-web/apps/web/dist-ract", "", "Create account"),
    ("Cinny", "../apps/cinny/dist-ract", "", "Register"),
    ("Actual", "../apps/actual/packages/desktop-client/dist-ract", "", "Don"),
    ("Heroic", "../apps/heroic/dist-ract", "preloads/heroic.js", "Settings"),
    ("Bruno", "../apps/bruno/packages/bruno-app/dist-ract", "preloads/bruno.js", "Cookies"),
    ("Notely", "../notely/dist-ract", "", "Settings"),
];

/// As the visual check waits for an app to load.
const LOAD: Duration = Duration::from_secs(15);
const AFTER_CLICK: Duration = Duration::from_secs(2);
/// How many clients a time is taken from.
const RUNS: usize = 11;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn out_dir() -> PathBuf {
    let dir = repo().join("target/tree-pixels");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The bundles nest their calls deeper than a test's stack allows, as they do in the client's window.
fn on_a_deep_stack(run: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new().stack_size(aura_core::depth::STACK_BYTES).spawn(run).unwrap().join().unwrap();
}

/// What a connection in tree mode has on the client's side.
struct Remote {
    screen: TreeScreen,
    mirror: Mirror,
    renderer: Renderer,
    seq: u64,
    /// Every message the server sent, to be replayed for the times.
    log: Vec<Vec<u8>>,
}

impl Remote {
    fn new(size: (u32, u32), scale: f32) -> Self {
        let mut renderer = Renderer::headless(scale);
        renderer.resize(size.0, size.1, scale);
        Self { screen: TreeScreen::new(), mirror: Mirror::default(), renderer, seq: 0, log: Vec::new() }
    }

    fn take(&mut self, session: &mut Session) {
        for msg in session.next_tree().unwrap() {
            let bytes = encode(&msg).unwrap();
            receive(&mut self.screen, &mut self.mirror, &bytes);
            self.log.push(bytes);
        }
        fetch(session, &mut self.mirror, &mut self.log);
    }

    fn send(&mut self, session: &mut Session) {
        for msg in self.screen.take_messages(&mut self.seq) {
            match decode(&encode(&msg).unwrap()).unwrap() {
                ClientMsg::Act(act) => drop(session.act(&act).unwrap()),
                ClientMsg::Input(input) => drop(session.apply(&input).unwrap()),
                other => panic!("{other:?}"),
            }
        }
    }

    fn draw(&mut self, size: (u32, u32), scale: f32) -> Vec<DisplayCommand> {
        self.screen.draw(&mut self.mirror, &mut self.renderer, size, scale).unwrap()
    }

    /// Runs the app for `time`, with the client drawing what it sends as a window would.
    fn settle(&mut self, session: &mut Session, time: Duration, size: (u32, u32), scale: f32) {
        let end = Instant::now() + time;
        while Instant::now() < end {
            session.pump();
            self.take(session);
            if self.screen.changed(&self.mirror) {
                self.draw(size, scale);
                self.send(session);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// The files the server only named, asked for and answered.
fn fetch(session: &Session, mirror: &mut Mirror, log: &mut Vec<Vec<u8>>) {
    for need in mirror.needs() {
        let data = session.asset(&need.digest).unwrap_or_else(|| panic!("the session named {} and does not have it", need.path));
        let msg = ServerMsg::AssetBytes { digest: need.digest, data };
        log.push(encode(&msg).unwrap());
        mirror.apply(msg).unwrap();
    }
}

fn receive(screen: &mut TreeScreen, mirror: &mut Mirror, bytes: &[u8]) {
    match decode::<ServerMsg>(bytes).unwrap() {
        ServerMsg::Tree(update) => screen.apply(update).unwrap(),
        ServerMsg::Ack { seq } => screen.acked(seq),
        msg => mirror.apply(msg).unwrap(),
    }
}

/// The local window, with a renderer of its own.
struct Local {
    window: LocalWindow,
    renderer: Renderer,
}

impl Local {
    fn draw(&mut self, session: &mut Session, remote: &mut Remote) -> Vec<DisplayCommand> {
        for _ in 0..500 {
            if let Some(commands) = session.draw_local(&mut self.window, &mut self.renderer) {
                return commands;
            }
            session.pump();
            remote.take(session);
        }
        panic!("the app never comes to rest");
    }
}

/// Draws the screen on both sides, saves both images and returns how many pixels differ, of how many.
fn compare(name: &str, session: &mut Session, remote: &mut Remote, local: &mut Local, size: (u32, u32), scale: f32) -> (usize, usize) {
    local.renderer.resize(size.0, size.1, scale);
    local.draw(session, remote);
    remote.draw(size, scale);
    // The local window is used as the client's is: the same focus, scrolling and pointer.
    let (mine, theirs) = (&mut local.window.frame.interaction, &remote.screen.frame().interaction);
    mine.focused_input = theirs.focused_input.clone();
    mine.scroll_offsets.borrow_mut().clone_from(&theirs.scroll_offsets.borrow());
    let (x, y) = theirs.cursor_pos;
    if (x, y) != (0.0, 0.0) {
        local.draw(session, remote);
        local.window.frame.interaction.update_hover(x, y, &[]);
        // A frame keeps its hover until the pointer moves, though its boxes moved, so the pointer moves on both sides.
        remote.screen.input(&WindowEvent::CursorMoved { x, y });
    }
    let own = local.draw(session, remote);
    let client = remote.draw(size, scale);

    let dir = out_dir();
    let save = |renderer: &mut Renderer, commands: &[DisplayCommand], side: &str| {
        let path = dir.join(format!("{name}-{side}.png"));
        renderer.render_and_save_png(commands, Color::WHITE, path.to_str().unwrap());
        aura_render::decode_image_bytes(&std::fs::read(&path).unwrap()).unwrap()
    };
    let (w, h, own) = save(&mut local.renderer, &own, "local");
    let (w2, h2, client) = save(&mut remote.renderer, &client, "client");
    assert_eq!(((w, h), (w2, h2)), (size, size));
    let blank = own.chunks(4).all(|px| px == &own[..4]);
    assert!(!blank, "{name}: nothing is drawn");
    let differ = own.chunks(4).zip(client.chunks(4)).filter(|(a, b)| a != b).count();
    (differ, (w * h) as usize)
}

/// The centre of the last text that starts with `label`: what is drawn last is on top.
fn centre(commands: &[DisplayCommand], label: &str) -> Option<(f32, f32)> {
    commands.iter().rev().find_map(|cmd| match cmd {
        DisplayCommand::Text { rect, text, .. } if text.starts_with(label) => {
            Some((rect.x + rect.width.min(40.0) / 2.0, rect.y + rect.height / 2.0))
        }
        _ => None,
    })
}

fn texts(commands: &[DisplayCommand]) -> Vec<&str> {
    let text = |cmd| match cmd {
        &DisplayCommand::Text { ref text, .. } => Some(text.as_str()),
        _ => None,
    };
    commands.iter().filter_map(text).collect()
}

fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.0
}

/// The middle of the times of one step, in milliseconds.
fn median(mut times: Vec<Duration>) -> f64 {
    times.sort();
    ms(times[times.len() / 2])
}

/// Runs the parts of `compare` on one app: as it loads, after a click, and with the window at another size and scale.
fn compare_screens(name: &str, session: &mut Session, label: &str, load: Duration) -> usize {
    let (size, scale) = ((1280, 800), 1.0);
    session.set_pointer_mode(PointerMode::Tree);
    let mut remote = Remote::new(size, scale);
    let mut renderer = Renderer::headless(scale);
    renderer.resize(size.0, size.1, scale);
    let mut local = Local { window: LocalWindow::default(), renderer };
    remote.settle(session, load, size, scale);

    let mut wrong = 0;
    let mut check = |step: &str, session: &mut Session, remote: &mut Remote, size, scale| {
        let (differ, of) = compare(&format!("{name}-{step}"), session, remote, &mut local, size, scale);
        println!("PIXELS {name} {step}: {differ} of {of} differ");
        wrong += differ;
    };
    check("first", session, &mut remote, size, scale);
    let loaded = remote.log.len();

    let commands = remote.draw(size, scale);
    match centre(&commands, label) {
        Some((x, y)) => {
            remote.screen.input(&WindowEvent::CursorMoved { x, y });
            for state in [ElementState::Pressed, ElementState::Released] {
                remote.screen.input(&WindowEvent::MouseInput { button: MouseButton::Left, state, x, y });
            }
            remote.send(session);
            remote.settle(session, AFTER_CLICK, size, scale);
            check("click", session, &mut remote, size, scale);
        }
        None => println!("PIXELS {name} click: no {label:?} in {:?}", texts(&commands)),
    }
    let after = remote.log.len();

    let (wide, dense) = ((1600, 1000), 1.25);
    let seq = remote.seq + 1;
    remote.seq = seq;
    session.apply(&InputEvent { seq, event: Event::Resize { width: wide.0, height: wide.1, scale: dense } }).unwrap();
    remote.renderer.resize(wide.0, wide.1, dense);
    remote.settle(session, Duration::from_secs(1), wide, dense);
    check("scaled", session, &mut remote, wide, dense);

    time_the_client(name, &remote.log[..loaded], &remote.log[loaded..after]);
    time_the_server(name, session, remote.seq);
    wrong
}

/// Prints how long the session takes to make a screen: again as it is, with the layout it has, and at a new size, which lays
/// it out again if the app measures a node. The first is the cost of a changed screen past the app's own render and layout.
fn time_the_server(name: &str, session: &mut Session, mut seq: u64) {
    let (mut again, mut resized) = (Vec::new(), Vec::new());
    let laid_out = session.layouts();
    for n in 0..RUNS * 3 {
        seq += 1;
        let event = Event::Resize { width: 1280 + n as u32 % 2, height: 800, scale: 1.0 };
        session.apply(&InputEvent { seq, event }).unwrap();
        let start = Instant::now();
        session.next_tree().unwrap();
        resized.push(start.elapsed());
        session.resync();
        let start = Instant::now();
        session.next_tree().unwrap();
        again.push(start.elapsed());
    }
    println!(
        "TIME {name} server: a screen {:.2} ms, at a new size {:.2} ms, {} layouts in {} sizes",
        median(again), median(resized), session.layouts() - laid_out, RUNS * 3
    );
}

/// Prints how near the screens came to the limits of a tree: the most items and bytes of one, and the largest style.
fn print_weights<'a>(name: &str, log: impl Iterator<Item = &'a Vec<u8>>) {
    let mut tree = ract_remote::tree::TreeStore::default();
    let (mut items, mut weight, mut style_bytes) = (0, 0, 0);
    for bytes in log {
        if let ServerMsg::Tree(update) = decode(bytes).unwrap() {
            for (_, style) in &update.styles {
                // The image URL does not count in the limit of a style.
                let bare = aura_layout::Style { background_image: None, ..style.clone() };
                style_bytes = style_bytes.max(encode(&bare).unwrap().len());
            }
            tree.apply(update).unwrap();
            items = items.max(tree.weight().0);
            weight = weight.max(tree.weight().1);
        }
    }
    println!("WEIGHT {name}: {items} items, {weight} bytes, largest style {style_bytes} bytes");
}

/// Replays what the server sent on new clients, and prints the time of each part of the first screen and of the updates
/// after the click.
fn time_the_client(name: &str, first: &[Vec<u8>], click: &[Vec<u8>]) {
    let (size, scale) = ((1280, 800), 1.0);
    let is_tree = |bytes: &Vec<u8>| matches!(decode::<ServerMsg>(bytes).unwrap(), ServerMsg::Tree(_));
    // The whole screen as one update, as a client that connects now gets it.
    let mut tree = ract_remote::tree::TreeStore::default();
    for bytes in first {
        if let ServerMsg::Tree(update) = decode(bytes).unwrap() {
            tree.apply(update).unwrap();
        }
    }
    let whole = whole_screen(&tree);
    print_weights(name, first.iter().chain(click));
    let mut times: [Vec<Duration>; 6] = Default::default();
    for _ in 0..RUNS {
        let mut remote = Remote::new(size, scale);
        for bytes in first.iter().filter(|bytes| !is_tree(bytes)) {
            receive(&mut remote.screen, &mut remote.mirror, bytes);
        }
        let mut step = |remote: &mut Remote, bytes: &[u8], at: usize| {
            let start = Instant::now();
            receive(&mut remote.screen, &mut remote.mirror, bytes);
            times[at].push(start.elapsed());
            let start = Instant::now();
            let commands = remote.draw(size, scale);
            times[at + 1].push(start.elapsed());
            let start = Instant::now();
            remote.renderer.render(&commands, Color::WHITE);
            times[at + 2].push(start.elapsed());
        };
        step(&mut remote, &whole, 0);
        // The updates of the click may name nodes of the screens before the last, so they follow the ones the server sent.
        let mut remote = Remote::new(size, scale);
        for bytes in first {
            receive(&mut remote.screen, &mut remote.mirror, bytes);
        }
        let commands = remote.draw(size, scale);
        remote.renderer.render(&commands, Color::WHITE);
        for bytes in click {
            if is_tree(bytes) {
                step(&mut remote, bytes, 3);
            } else {
                receive(&mut remote.screen, &mut remote.mirror, bytes);
            }
        }
    }
    let updates: Vec<usize> = click.iter().filter(|bytes| is_tree(bytes)).map(Vec::len).collect();
    let [a, b, c, d, e, f] = times;
    println!(
        "TIME {name} tree first: {} bytes, apply {:.2} layout+commands {:.2} raster {:.2} ms",
        whole.len(), median(a), median(b), median(c)
    );
    if !updates.is_empty() {
        println!(
            "TIME {name} tree click: {updates:?} bytes, apply {:.2} layout+commands {:.2} raster {:.2} ms",
            median(d), median(e), median(f)
        );
    }
}

/// One update that has everything the screen of `store` has, numbered as the last one it took.
fn whole_screen(store: &ract_remote::tree::TreeStore) -> Vec<u8> {
    use ract_remote::tree::{Insert, Node, NodeId, Op, StyleId, TreeUpdate};
    let mut nodes = Vec::new();
    let mut styles = Vec::<StyleId>::new();
    fn walk(
        store: &ract_remote::tree::TreeStore,
        id: NodeId,
        nodes: &mut Vec<(Node, u32)>,
        styles: &mut Vec<StyleId>,
    ) {
        let (node, children) = (store.node(id).unwrap(), store.children(id));
        node.for_each_style(|id| styles.push(id));
        nodes.push((node.clone(), children.len() as u32));
        children.iter().for_each(|child| walk(store, *child, nodes, styles));
    }
    walk(store, store.root().unwrap(), &mut nodes, &mut styles);
    styles.sort_by_key(|id| id.0);
    styles.dedup();
    let styles = styles.into_iter().map(|id| (id, store.style(id).unwrap().clone())).collect();
    let ops = vec![Op::Splice { parent: NodeId::TOP, at: 0, remove: 0, insert: vec![Insert::New(1)] }];
    encode(&ServerMsg::Tree(TreeUpdate { seq: store.seq(), acked: 0, reset: true, styles, nodes, ops, scrolls: Vec::new() })).unwrap()
}

/// The cost today: the same app and the same click with the server's drawing commands.
fn time_the_commands(name: &str, session: &mut Session, label: &str, load: Duration) {
    let (size, scale) = ((1280, 800), 1.0);
    let mut mirror = Mirror::default();
    let mut log = Vec::new();
    let settle = |session: &mut Session, mirror: &mut Mirror, log: &mut Vec<Vec<u8>>, time| {
        let end = Instant::now() + time;
        while Instant::now() < end {
            session.pump();
            for msg in session.next_frame() {
                let bytes = encode(&msg).unwrap();
                mirror.apply(decode(&bytes).unwrap()).unwrap();
                log.push(bytes);
            }
            fetch(session, mirror, log);
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    settle(session, &mut mirror, &mut log, load);
    let loaded = log.len();
    if let Some((x, y)) = centre(mirror.display(), label) {
        for (seq, event) in [Event::PointerMove { x, y }, Event::PointerDown { button: Button::Left, x, y }, Event::PointerUp { button: Button::Left, x, y }]
            .into_iter()
            .enumerate()
        {
            session.apply(&InputEvent { seq: seq as u64 + 1, event }).unwrap();
        }
        settle(session, &mut mirror, &mut log, AFTER_CLICK);
    }
    // A frame that changes nothing is a few bytes long, and says only that an input ran.
    let is_frame = |bytes: &Vec<u8>| bytes.len() > 16 && matches!(decode::<ServerMsg>(bytes).unwrap(), ServerMsg::Frame(_));
    // The whole screen as one frame, from a session that starts its connection again.
    session.resync();
    let after: Vec<Vec<u8>> = session.next_frame().iter().map(|msg| encode(msg).unwrap()).collect();
    let mut first = Vec::new();
    let mut updates = Vec::new();
    let mut raster = Vec::new();
    for _ in 0..RUNS {
        let mut mirror = Mirror::default();
        let mut renderer = Renderer::headless(scale);
        renderer.resize(size.0, size.1, scale);
        for bytes in &after {
            let start = Instant::now();
            mirror.apply(decode(bytes).unwrap()).unwrap();
            if is_frame(bytes) {
                first.push(start.elapsed());
            }
        }
        for font in mirror.take_fonts() {
            renderer.register_font_bytes(font);
        }
        if let Some(family) = mirror.take_sans() {
            renderer.set_sans_serif_family(&family);
        }
        let start = Instant::now();
        renderer.render(mirror.display(), Color::WHITE);
        raster.push(start.elapsed());
        let mut mirror = Mirror::default();
        for (at, bytes) in log.iter().enumerate() {
            let start = Instant::now();
            mirror.apply(decode(bytes).unwrap()).unwrap();
            if at >= loaded && is_frame(bytes) {
                updates.push(start.elapsed());
            }
        }
    }
    let size_of = |log: &[Vec<u8>]| log.iter().filter(|bytes| is_frame(bytes)).map(Vec::len).collect::<Vec<_>>();
    println!("TIME {name} commands first: {:?} bytes, apply {:.2} raster {:.2} ms", size_of(&after), median(first), median(raster));
    if !updates.is_empty() {
        println!("TIME {name} commands click: {:?} bytes, apply {:.2} ms", size_of(&log[loaded..]), median(updates));
    }
}

/// The app in `RACT_PUBLIC_DIR`, put together as the runner puts it.
fn app() -> Session {
    let dir = PathBuf::from(std::env::var_os("RACT_PUBLIC_DIR").unwrap());
    let read = |path: PathBuf| std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let css = ract_dom::inline_styles(&std::fs::read_to_string(dir.join("index.html")).unwrap_or_default()) + &read(dir.join("bundle.css"));
    let preload = std::env::var("RACT_PRELOAD").map(|path| read(path.into()) + "\n").unwrap_or_default();
    Session::new(&css, &(preload + &read(dir.join("bundle.js"))), "app.js", 1280, 800, 1.0).unwrap()
}

/// Each app runs in processes of its own, as its folder, its storage and its fonts are the process's.
#[test]
#[ignore = "needs the built apps of tools/visual/apps.json, and half a minute for each"]
fn the_apps_draw_the_same_pixels_on_both_sides() {
    if let Ok(name) = std::env::var("RACT_TREE_APP") {
        let label: String = std::env::var("RACT_LABEL").unwrap_or(APPS.iter().find(|app| app.0 == name).unwrap().3.to_string());
        let commands = std::env::var_os("RACT_TREE_COMMANDS").is_some();
        on_a_deep_stack(move || {
            if commands {
                time_the_commands(&name, &mut app(), &label, LOAD);
            } else {
                assert_eq!(compare_screens(&name, &mut app(), &label, LOAD), 0, "{name}: pixels differ, see target/tree-pixels");
            }
        });
        return;
    }
    let only = std::env::var("RACT_APPS").ok();
    let mut failed = Vec::new();
    for (name, dir, preload, _) in APPS {
        if only.as_ref().is_some_and(|only| !only.split(',').any(|one| one == name)) {
            continue;
        }
        for commands in [false, true] {
            let profile = out_dir().join("profile").join(name);
            let _ = std::fs::remove_dir_all(&profile);
            std::fs::create_dir_all(&profile).unwrap();
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args(["the_apps_draw_the_same_pixels_on_both_sides", "--exact", "--ignored", "--nocapture"])
                .env("RACT_TREE_APP", name)
                .env("RACT_PUBLIC_DIR", repo().join(dir))
                .env("RACT_PROFILE_DIR", &profile)
                .env("RACT_OFFSCREEN", "1");
            // With no console of the parent's to share, the child would open a terminal window.
            #[cfg(windows)]
            std::os::windows::process::CommandExt::creation_flags(&mut child, 0x0800_0000); // CREATE_NO_WINDOW
            if commands {
                child.env("RACT_TREE_COMMANDS", "1");
            }
            if !preload.is_empty() {
                child.env("RACT_PRELOAD", repo().join("tools/visual").join(preload)).env("RACT_ELECTRON_COMPAT", "1");
            }
            let status = child.status().unwrap();
            if !status.success() {
                failed.push(format!("{name}, commands {commands}: {status}"));
            }
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
}

/// The same check with no app from outside, so it runs always.
#[test]
fn a_small_app_draws_the_same_pixels_on_both_sides() {
    const CSS: &str = "
        .card { width: 220px; padding: 8px; margin: 6px; background-color: #e0e8ff; border-radius: 6px; border: 1px solid #335; }
        .card:hover { background-color: #ffd0d0; }
        .list { height: 90px; overflow-y: auto; }
        .row { height: 30px; opacity: 0.7; }
        .inv { visibility: hidden; }
        .seen { visibility: visible; }
        .flip .inv { visibility: visible; }
        input { width: 200px; height: 24px; }";
    const APP: &str = r##"
        const dot = "data:image/svg+xml," + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><circle cx="12" cy="12" r="10" fill="teal"/></svg>');
        function App() {
            const [open, setOpen] = React.useState(false);
            return <div>
                <h1>Title with <b>bold</b> and <i style={{ color: "#c00" }}>red</i></h1>
                <button onClick={() => setOpen(true)}>Open</button>
                {open && <div className="card">Now open <img src={dot} width="24" height="24" /></div>}
                <div className={open ? "flip" : ""}><div className="card inv">Hidden at first <b className="seen">but not this</b></div></div>
                <input defaultValue="Typed" /><input placeholder="Empty" />
                <select defaultValue="b"><option value="a">First</option><option value="b">Second</option></select>
                <div className="list">{[1, 2, 3, 4, 5].map((n) => <div className="row card" key={n}>{`Row ${n}`}</div>)}</div>
            </div>;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);"##;
    on_a_deep_stack(|| {
        let mut session = Session::new(CSS, APP, "App.tsx", 1280, 800, 1.0).unwrap();
        assert_eq!(compare_screens("Small", &mut session, "Open", Duration::from_millis(300)), 0);
    });
}

/// Inline elements with a box: on one line, over two, one in another, and one whose room the pointer changes.
#[test]
fn inline_boxes_draw_the_same_pixels_on_both_sides() {
    const CSS: &str = "
        p { width: 260px; }
        .tag, code, kbd { padding: 2px 6px; border: 1px solid #888; border-radius: 4px; background-color: #eee; }
        .wrap { padding: 1px 8px; border: 2px solid #c00; border-radius: 7px; background-color: #ffd; }
        .grow:hover { padding: 2px 14px; background-color: #cfc; border-color: #060; }";
    const APP: &str = r##"
        function App() {
            const [n, setN] = React.useState(0);
            return <div>
                <p>Some text <span className="tag grow" onClick={() => setN(n + 1)}>label</span> and more text after it {n}</p>
                <p>Press <kbd>Ctrl</kbd> and <kbd>K</kbd>, or run <code>cargo <b>build</b></code> there.</p>
                <p>A long <span className="wrap">box that goes on in the next line with a <span className="tag">tag</span> in it</span> and text.</p>
            </div>;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);"##;
    on_a_deep_stack(|| {
        let mut session = Session::new(CSS, APP, "App.tsx", 1280, 800, 1.0).unwrap();
        assert_eq!(compare_screens("Inline", &mut session, "label", Duration::from_millis(300)), 0);
    });
}

/// Draws `source` in a session of frames, where the engine's own draw makes the app's scrolls, and in one of trees, where the
/// client makes them. The two share nothing but the source, and each button is pressed in both.
#[test]
fn a_scroll_of_the_app_draws_the_same_pixels_on_both_sides() {
    const CSS: &str = "
        .list { height: 90px; width: 300px; overflow-y: auto; border: 1px solid #335; }
        .inner { height: 50px; flex-shrink: 0; overflow-y: auto; background-color: #e0e8ff; }
        .row { height: 30px; flex-shrink: 0; }";
    const APP: &str = r##"
        function App() {
            const [rows, setRows] = React.useState(6);
            const list = React.useRef(null);
            const deep = React.useRef(null);
            React.useEffect(() => { list.current.scrollTop = list.current.scrollHeight; }, [rows]);
            const all = Array.from({ length: rows }, (_, i) => i + 1);
            return <div>
                <button onClick={() => setRows(rows + 5)}>Add</button>
                <button onClick={() => deep.current.scrollIntoView({ block: "center" })}>Deep</button>
                <div className="list" ref={list}>
                    {all.map((n) => <div className="row" key={n}>{`Row ${n}`}</div>)}
                    <div className="inner">{all.map((n) => <div className="row" key={n} ref={n === 4 ? deep : null}>{`Inner ${n}`}</div>)}</div>
                    {all.map((n) => <div className="row" key={n}>{`After ${n}`}</div>)}
                </div>
            </div>;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);"##;
    on_a_deep_stack(|| {
        let ((w, h), scale) = ((800, 600), 1.0);
        let open = || Session::new(CSS, APP, "App.tsx", w, h, scale).unwrap();
        let (mut trees, mut frames) = (open(), open());
        trees.set_pointer_mode(PointerMode::Tree);
        let mut remote = Remote::new((w, h), scale);
        let mut mirror = Mirror::default();
        let mut renderer = Renderer::headless(scale);
        renderer.resize(w, h, scale);
        let mut seq = 0;
        let mut seen: Vec<Vec<u8>> = Vec::new();
        for label in ["", "Add", "Deep"] {
            if !label.is_empty() {
                let (x, y) = centre(&remote.draw((w, h), scale), label).unwrap();
                remote.screen.input(&WindowEvent::CursorMoved { x, y });
                for state in [ElementState::Pressed, ElementState::Released] {
                    remote.screen.input(&WindowEvent::MouseInput { button: MouseButton::Left, state, x, y });
                }
                remote.send(&mut trees);
                for event in [
                    Event::PointerMove { x, y },
                    Event::PointerDown { button: ract_remote::Button::Left, x, y },
                    Event::PointerUp { button: ract_remote::Button::Left, x, y },
                ] {
                    seq += 1;
                    frames.apply(&InputEvent { seq, event }).unwrap();
                }
            }
            remote.settle(&mut trees, Duration::from_millis(300), (w, h), scale);
            for _ in 0..20 {
                frames.pump();
                for msg in frames.next_frame() {
                    mirror.apply(decode(&encode(&msg).unwrap()).unwrap()).unwrap();
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            for font in mirror.take_fonts() {
                renderer.register_font_bytes(font);
            }
            if let Some(family) = mirror.take_sans() {
                renderer.set_sans_serif_family(&family);
            }
            let mine = remote.draw((w, h), scale);
            let shot = |renderer: &mut Renderer, commands: &[DisplayCommand], side: &str| {
                let path = out_dir().join(format!("Scrolled-{label}-{side}.png"));
                renderer.render_and_save_png(commands, Color::WHITE, path.to_str().unwrap());
                aura_render::decode_image_bytes(&std::fs::read(&path).unwrap()).unwrap().2.to_vec()
            };
            let own = shot(&mut renderer, mirror.display(), "local");
            let client = shot(&mut remote.renderer, &mine, "client");
            assert!(own == client, "{label:?}: the two differ, see target/tree-pixels/Scrolled-{label}-*.png");
            assert!(!seen.contains(&own), "{label:?} moved nothing");
            seen.push(own);
        }
    });
}
