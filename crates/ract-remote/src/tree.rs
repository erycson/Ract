//! The screen's tree on the wire (`docs/REMOTE.md`, part A): the server sends the `Element` tree without its closures, and
//! the client rebuilds it and runs the engine itself. This module has the types only, with no socket and no engine.
//!
//! The first update of a connection, and the first after a reset, carries the whole tree. Each later one carries what
//! changed, as operations on the tree the client holds (`Op`): a node's own content, or a run of a node's children taken
//! out, put in or moved. A node has an id from when it is sent until it goes. Nobody sends the ids of new nodes: both ends
//! number them in the order they travel. Styles go once each, in a table of the connection (`StyleId`), and leave it with
//! the last node that uses them.
//!
//! The server keeps no copy of the tree it sent, only two hashes and three numbers of each node (`Sent`).
//!
//! # Limits
//!
//! The server checks each screen before it sends it, and the client checks the tree that each update results in before it
//! builds it. A screen over a limit ends the session, with the limit named to the client and in the server's log, though
//! the same app runs in the other modes:
//!
//! | What | Limit |
//! |---|---|
//! | nodes, paragraph runs, elements around pointer spans and select options | `MAX_TREE_ITEMS`, 200 000 |
//! | memory of the built elements (at least 3 KiB each, so about 80 000 of them) | `MAX_TREE_BYTES`, 256 MiB |
//! | levels | `MAX_TREE_DEPTH`, 512 |
//! | children of a node, runs of a paragraph, pointer spans of a run, options of a select | `MAX_CHILDREN`, 65 536 |
//! | elements around one pointer span | `MAX_TREE_DEPTH`, 512 |
//! | encoding of a style, image URLs apart | `MAX_STYLE_BYTES`, 16 KiB |
//! | `before_style` levels of a style | `MAX_STYLE_LEVELS`, 64 |
//! | new styles of an update | `MAX_UPDATE_STYLES`, 65 536 |
//! | operations of an update | `MAX_UPDATE_OPS`, 600 000 |
//! | scrolls of an update, past which the oldest are dropped | `MAX_UPDATE_SCROLLS`, 1024 |
//!
//! The pointer spans of a run are in order, apart from each other, not empty, within its text and on its character
//! boundaries, each with an element around it. A tree that says otherwise is refused.
//!
//! From the client, a text inserted by one act is at most `MAX_CHANGE_BYTES` (60 KiB; a longer paste goes in several acts),
//! and so is the value of an option chosen; a key name is at most `MAX_KEY_BYTES`.
//!
//! The largest screens of the six reference apps have under 600 items, 2 MiB and styles of 400 bytes.

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher, RandomState};

use aura_layout::{BackgroundGradient, BoxShadow, GridEdge, GridLine, GridTrack, Style, Val};
use aura_render::content_digest;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use crate::edit::TextEdit;
use crate::frame::bounded;
use crate::WireError;

/// The most children of one node, runs of one paragraph, pointer spans of one run, and options of one select.
pub const MAX_CHILDREN: usize = 65_536;
/// The longest text a `Change` inserts and the longest value a `Choose` names, in bytes. It leaves room for the rest of a client message.
pub const MAX_CHANGE_BYTES: usize = 60 * 1024;
/// The longest key name a `KeyDown` carries, in bytes.
pub const MAX_KEY_BYTES: usize = 64;
/// The most levels of a tree. The client builds and walks its elements by recursion.
pub const MAX_TREE_DEPTH: u32 = 512;
/// The most nodes, runs and options of a built tree, and the most bytes of memory it takes. Each use of a style counts, as
/// the client builds a copy of it, so a shared style cannot stand for a tree too large to build. The heaviest screen of the
/// six reference apps is far below both.
pub const MAX_TREE_ITEMS: u64 = 200_000;
pub const MAX_TREE_BYTES: u64 = 256 * 1024 * 1024;
/// What each part of a built tree weighs in `MAX_TREE_BYTES` before its texts and lists. They are fixed, and at least the
/// sizes of the types in a 64-bit process, so that both ends count the same whatever they were built for. `ract-client`
/// checks those of `aura_core` when it is compiled.
pub const STYLE_BYTES: u64 = 1024;
pub const ELEMENT_BYTES: u64 = 3 * STYLE_BYTES + 256;
pub const RUN_BYTES: u64 = STYLE_BYTES + 96;
/// A pointer span of a run, and each element around it with the closure the client makes for it.
pub const SPAN_BYTES: u64 = 96;
pub const HOST_BYTES: u64 = 192;
const MAX_SPAN_HOSTS: usize = MAX_TREE_DEPTH as usize;
/// The most entries of `Run::boxes`: an element may be scrolled to and have a box.
const MAX_RUN_BOXES: usize = 2 * MAX_SPAN_HOSTS;
const OPTION_BYTES: u64 = 64;
/// What the allocator adds to a block, at most.
const BLOCK_BYTES: u64 = 32;
const _: () = assert!(size_of::<Style>() as u64 <= STYLE_BYTES);
/// The most new nodes, styles and operations of one update. A tree at its limit that turns into another one at its limit
/// changes each node once, and takes out or puts in each of both once.
pub const MAX_UPDATE_NODES: usize = MAX_TREE_ITEMS as usize;
pub const MAX_UPDATE_STYLES: usize = 65_536;
pub const MAX_UPDATE_OPS: usize = 3 * MAX_TREE_ITEMS as usize;
/// The most runs of a node's children that the server takes out or puts in one by one: past it, one `Splice` changes the
/// list. It bounds what an update costs, as each `Splice` moves the children after it.
const MAX_SPLICE_RUNS: usize = 32;
/// The most children that the splices of one update go over, counting the whole list each time. The server stays below it:
/// `MAX_SPLICE_RUNS` twice, over at most the nodes of two trees.
const MAX_SPLICED_CHILDREN: usize = 4 * MAX_SPLICE_RUNS * MAX_TREE_ITEMS as usize;
/// The most scrolls of one update.
pub const MAX_UPDATE_SCROLLS: usize = 1024;
/// The largest encoding of a style without its image URLs, and the most `before_style` levels of one. The bytes leave room
/// for a long `grid-template-areas` or some 350 gradients, and bound the recursion of the decoder (see `wire_styles`).
pub const MAX_STYLE_BYTES: usize = 16 * 1024;
pub const MAX_STYLE_LEVELS: usize = 64;
/// The most styles a builder keeps for the next tree. An animation makes a new style each frame, so the table is emptied
/// once it has this many.
const MAX_KEPT_STYLES: usize = 4096;
/// The most styles of one quick key that `TreeBuilder::style` compares before it encodes.
const MAX_SAME_KEY: usize = 8;

/// The content of a style: the first 128 bits of the SHA-256 of its encoding.
type StyleHash = [u8; 16];

fn style_hash(bytes: &[u8]) -> StyleHash {
    let mut out = [0; 16];
    out.copy_from_slice(&content_digest(bytes)[..16]);
    out
}

/// A node of a connection's tree. Both ends give the new nodes of an update the next numbers in the order they travel, from
/// 1 after a reset, so a number names one node and is never used again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NodeId(pub u32);

impl NodeId {
    /// The fragment that both ends always hold. Its only child is the root of the screen.
    pub const TOP: NodeId = NodeId(0);
}

/// A style in a connection's table. In a `Tree` it is an index into the tree's own styles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StyleId(pub u32);

/// The node of the server that a closure belonged to: what an `Act` names.
///
/// It comes from the node's place in the app's tree, where a React `key` stands for the place among siblings. So an act on
/// its way while a list changes finds its item only if the items have a `key`. Without one, or with a key that a sibling
/// has too, an item is known by its position, and the act runs the closure of the item that is there by then. A list that
/// changes must have `key`s, each of them once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Target(pub u64);

impl Target {
    /// The click of a disabled control. The client takes it there and sends nothing, and it names no closure of the server.
    pub const NOTHING: Target = Target(u64::MAX);
}

/// What a pointer handler hears, with the discriminants of `aura_core::PointerKind`: the bit of each in a `kinds` mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PointerKind {
    Enter,
    Leave,
    Over,
    Out,
    Move,
}

/// One run of a paragraph, as `aura_core::InlineRun`.
#[derive(Debug, Clone, PartialEq, Hash, Serialize, Deserialize)]
pub struct Run {
    pub text: String,
    pub style: StyleId,
    pub click: Option<Target>,
    #[serde(deserialize_with = "bounded::<_, _, MAX_CHILDREN>")]
    pub pointer: Vec<PointerSpan>,
    pub hover: Option<RunHover>,
    /// The inline elements around the run that are scrolled to or have a box, outermost first, at most `MAX_RUN_BOXES`.
    #[serde(deserialize_with = "bounded::<_, _, MAX_RUN_BOXES>")]
    pub boxes: Vec<RunBox>,
}

/// One of them, as `aura_core::RunBox`.
#[derive(Debug, Clone, PartialEq, Hash, Serialize, Deserialize)]
pub enum RunBox {
    /// The key of a scrolled-to one (see `Node::Anchor`).
    Anchor(u64),
    Box(InlineBox),
}

/// The padding, border and background of an inline element, as `aura_core::InlineBox`.
#[derive(Debug, Clone, PartialEq, Hash, Serialize, Deserialize)]
pub struct InlineBox {
    pub key: u64,
    pub style: StyleId,
    pub hover: Option<RunHover>,
    pub click: Option<Target>,
    #[serde(deserialize_with = "bounded::<_, _, MAX_SPAN_HOSTS>")]
    pub pointer: Vec<PointerHost>,
    /// How many of the anchors right before it are of the same element.
    pub own: u32,
}

/// The `:hover` styles of a run, as `aura_core::RunHover`: one style for each key, at most `MAX_SPAN_HOSTS` of them.
#[derive(Debug, Clone, PartialEq, Hash, Serialize, Deserialize)]
pub struct RunHover {
    #[serde(deserialize_with = "bounded::<_, _, MAX_SPAN_HOSTS>")]
    pub keys: Vec<u64>,
    #[serde(deserialize_with = "bounded::<_, _, MAX_SPAN_HOSTS>")]
    pub styles: Vec<StyleId>,
    pub within: Option<StyleId>,
}

/// The bytes `start..end` of a run's text that inline elements with pointer handlers hold, as `aura_core::PointerSpan`,
/// with those elements from the outermost in.
#[derive(Debug, Clone, PartialEq, Hash, Serialize, Deserialize)]
pub struct PointerSpan {
    pub start: u32,
    pub end: u32,
    #[serde(deserialize_with = "bounded::<_, _, MAX_SPAN_HOSTS>")]
    pub hosts: Vec<PointerHost>,
}

/// One such element, as `aura_core::PointerSpec` and `Node::Pointer`.
#[derive(Debug, Clone, PartialEq, Hash, Serialize, Deserialize)]
pub struct PointerHost {
    pub key: u64,
    pub kinds: u8,
    pub target: Target,
}

/// What a `<select>` needs to open, as `aura_core::SelectInfo`.
#[derive(Debug, Clone, PartialEq, Hash, Serialize, Deserialize)]
pub struct Select {
    #[serde(deserialize_with = "bounded::<_, _, MAX_CHILDREN>")]
    pub options: Vec<(String, String)>,
    pub selected: u64,
    pub choose: Option<Target>,
}

/// An image, as `aura_core::ImageProps` without its pixels and its file: both reach the client as images already do
/// (`ImageSender`), by `key`.
#[derive(Debug, Clone, PartialEq, Hash, Serialize, Deserialize)]
pub struct Image {
    pub key: u64,
    pub width: u32,
    pub height: u32,
    pub style: StyleId,
    pub click: Option<Target>,
}

/// One `aura_core::Element` without its children, which are held beside it, with its styles by id and each closure by its
/// `Target`.
#[derive(Debug, Clone, PartialEq, Hash, Serialize, Deserialize)]
pub enum Node {
    Div {
        style: StyleId,
        hover_style: Option<StyleId>,
        ancestor_hover_style: Option<StyleId>,
        hover_anchor: bool,
        click: Option<Target>,
    },
    Span {
        style: StyleId,
        text: String,
    },
    Paragraph {
        style: StyleId,
        #[serde(deserialize_with = "bounded::<_, _, MAX_CHILDREN>")]
        runs: Vec<Run>,
        click: Option<Target>,
    },
    Button {
        style: StyleId,
        hover_style: Option<StyleId>,
        ancestor_hover_style: Option<StyleId>,
        hover_anchor: bool,
        click: Option<Target>,
        select: Option<Select>,
    },
    /// The client owns where a view stands, and tells the server with `Event::Scroll`. A scroll the app asks for is no part of
    /// the view, as it moves it once: it goes in `TreeUpdate::scrolls`.
    ScrollView {
        id: String,
        style: StyleId,
    },
    TextInput {
        id: String,
        value: String,
        placeholder: String,
        multiline: bool,
        auto_focus: bool,
        focused_style: StyleId,
        placeholder_style: StyleId,
        style: StyleId,
        change: Option<Target>,
        key_down: Option<Target>,
    },
    Image(Image),
    Fragment,
    /// This one and those below wrap one child.
    Measured {
        layout: Target,
    },
    Background {
        image: Image,
    },
    Pointer {
        key: u64,
        kinds: u8,
        target: Target,
    },
    /// The box a scroll request names by `key`.
    Anchor {
        key: u64,
    },
}

/// `visit_styles` for the hover styles of a run or of a box.
macro_rules! visit_hover_styles {
    ($hover:expr, $f:expr) => {
        if let Some(RunHover { styles, within, .. }) = $hover {
            for id in styles {
                $f(id);
            }
            if let Some(id) = within {
                $f(id);
            }
        }
    };
}

/// Calls `$f` on each style id of a node, in a fixed order. A macro, so that it serves `&Node` and `&mut Node`.
macro_rules! visit_styles {
    ($node:expr, $f:ident) => {
        match $node {
            Node::Div { style, hover_style, ancestor_hover_style, .. }
            | Node::Button { style, hover_style, ancestor_hover_style, .. } => {
                $f(style);
                if let Some(id) = hover_style {
                    $f(id);
                }
                if let Some(id) = ancestor_hover_style {
                    $f(id);
                }
            }
            Node::Span { style, .. } | Node::ScrollView { style, .. } => $f(style),
            Node::Paragraph { style, runs, .. } => {
                $f(style);
                for run in runs {
                    let Run { style, hover, boxes, .. } = run;
                    $f(style);
                    visit_hover_styles!(hover, $f);
                    for run_box in boxes {
                        if let RunBox::Box(InlineBox { style, hover, .. }) = run_box {
                            $f(style);
                            visit_hover_styles!(hover, $f);
                        }
                    }
                }
            }
            Node::TextInput { focused_style, placeholder_style, style, .. } => {
                $f(focused_style);
                $f(placeholder_style);
                $f(style);
            }
            Node::Image(image) | Node::Background { image, .. } => {
                let Image { style, .. } = image;
                $f(style);
            }
            Node::Fragment | Node::Measured { .. } | Node::Pointer { .. } | Node::Anchor { .. } => {}
        }
    };
}

/// How many children a node may have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arity {
    None,
    One,
    Many,
}

impl Node {
    fn arity(&self) -> Arity {
        match self {
            Node::Div { .. } | Node::Button { .. } | Node::ScrollView { .. } | Node::Fragment => Arity::Many,
            Node::Measured { .. } | Node::Background { .. } | Node::Pointer { .. } | Node::Anchor { .. } => Arity::One,
            Node::Span { .. } | Node::Paragraph { .. } | Node::TextInput { .. } | Node::Image(_) => Arity::None,
        }
    }

    /// Whether it may have `children` children.
    fn check_children(&self, children: usize) -> Result<(), &'static str> {
        match self.arity() {
            Arity::None if children > 0 => Err("a child of a node that takes none"),
            Arity::One if children != 1 => Err("a node that wraps one child, without it or with more"),
            Arity::Many if children > MAX_CHILDREN => Err("a node with too many children"),
            _ => Ok(()),
        }
    }

    /// Whether its lists are within `MAX_CHILDREN` and the pointer spans of its runs are what the module says they are.
    fn check_lists(&self) -> Result<(), &'static str> {
        let listed = match self {
            Node::Paragraph { runs, .. } => runs.len(),
            Node::Button { select: Some(select), .. } => select.options.len(),
            _ => 0,
        };
        if listed > MAX_CHILDREN {
            return Err("a node with too many children");
        }
        let Node::Paragraph { runs, .. } = self else { return Ok(()) };
        for run in runs {
            let hover_fits = |hover: &RunHover| hover.keys.len() == hover.styles.len() && hover.keys.len() <= MAX_SPAN_HOSTS;
            let box_fits = |run_box: &RunBox| match run_box {
                RunBox::Anchor(_) => true,
                RunBox::Box(inline) => inline.pointer.len() <= MAX_SPAN_HOSTS && inline.hover.as_ref().is_none_or(hover_fits),
            };
            let boxes_fit = run.boxes.len() <= MAX_RUN_BOXES && run.boxes.iter().all(box_fits);
            if !run.hover.as_ref().is_none_or(hover_fits) || !boxes_fit {
                return Err("a run whose hover styles do not match its keys");
            }
            if run.pointer.len() > MAX_CHILDREN {
                return Err("a run with too many pointer spans");
            }
            let mut past = 0;
            for span in &run.pointer {
                let (start, end) = (span.start as usize, span.end as usize);
                let in_text = run.text.is_char_boundary(start) && run.text.is_char_boundary(end);
                if start < past || end <= start || !in_text || span.hosts.is_empty() || span.hosts.len() > MAX_SPAN_HOSTS {
                    return Err("a pointer span that its text does not have");
                }
                past = end;
            }
        }
        Ok(())
    }

    pub fn for_each_style(&self, mut f: impl FnMut(StyleId)) {
        let mut visit = |id: &StyleId| f(*id);
        visit_styles!(self, visit);
    }

    fn for_each_style_mut(&mut self, mut f: impl FnMut(&mut StyleId)) {
        visit_styles!(self, f);
    }
}

/// A node of a `Tree`, with how many children it has, and how many nodes it and all under it are.
#[derive(Debug, Clone)]
struct Placed {
    node: Node,
    children: u32,
    size: u32,
}

/// One screen as the server builds it: `NodeId::TOP` and the nodes under it, each before its children, and its distinct
/// styles. The style ids of its nodes are indexes into `styles`; a `TreeSender` turns them into the ids of its connection.
#[derive(Debug, Clone)]
pub struct Tree {
    nodes: Vec<Placed>,
    styles: StyleTable,
}

impl Tree {
    /// The nodes from the root, each before its children, with how many children it has. None are left once the tree is sent.
    pub fn nodes(&self) -> impl ExactSizeIterator<Item = (&Node, usize)> {
        self.nodes.iter().skip(1).map(|placed| (&placed.node, placed.children as usize))
    }

    pub fn style(&self, id: StyleId) -> Option<&Style> {
        self.styles.list.get(id.0 as usize).map(|s| &s.style)
    }
}

/// A style of a `Tree`, with the hash of its content.
#[derive(Debug, Clone)]
struct TreeStyle {
    hash: StyleHash,
    style: Style,
}

/// The distinct styles of a tree, with the ways to find one. `TreeBuilder::after` carries it to the next tree.
#[derive(Debug, Clone, Default)]
struct StyleTable {
    list: Vec<TreeStyle>,
    /// The id of each style by its encoding, so that a style is hashed once however many nodes use it.
    ids: HashMap<Vec<u8>, StyleId>,
    /// The ids of the styles of each `quick_key`, so that most styles are found with a comparison and no encoding.
    quick: HashMap<u64, Vec<StyleId>>,
}

/// A number that equal styles share and that most different ones do not, from the fields an app varies the most.
fn quick_key(style: &Style) -> u64 {
    let val = |v: Val| match v {
        Val::Auto => -1.5,
        Val::Px(v) => v,
        Val::Percent(v) => v + 0.25,
        Val::Calc(a, b) => a + b,
        Val::Viewport { vw, vh, px } => vw + vh + px,
    };
    let fields = [
        [val(style.width), val(style.height)],
        [val(style.padding.left), val(style.padding.top)],
        [val(style.margin.left), val(style.margin.top)],
        [val(style.inset.left), val(style.inset.top)],
        [style.color.r, style.color.a],
        [style.background_color.b, style.background_color.a],
        [style.font_size, f32::from(style.font_weight)],
        [style.gap, style.border_radius],
        [style.translate_x, style.translate_y],
        [style.opacity, style.rotate_deg],
    ];
    // Adding zero gives -0.0 the bits of 0.0, which it is equal to.
    let bits = |v: f32| u64::from((v + 0.0).to_bits());
    fields.iter().fold(0, |key: u64, [a, b]| {
        (key.rotate_left(5) ^ (bits(*a) << 32 | bits(*b))).wrapping_mul(0x517c_c1b7_2722_0a95)
    })
}

/// Builds a `Tree` from the root down: `open` takes the place of a node, its children go next, and `close` puts it there.
#[derive(Debug)]
pub struct TreeBuilder {
    nodes: Vec<Placed>,
    /// The nodes open now, from `NodeId::TOP` in.
    open: Vec<usize>,
    styles: StyleTable,
    scratch: Vec<u8>,
}

impl Default for TreeBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl TreeBuilder {
    pub fn new() -> Self {
        let mut builder = Self { nodes: Vec::new(), open: Vec::new(), styles: StyleTable::default(), scratch: Vec::new() };
        builder.open();
        builder
    }

    /// A builder for the screen after `tree`. It keeps the styles of that tree, which most of the next one's are, so they
    /// are not encoded and hashed again.
    pub fn after(tree: Tree) -> Self {
        let styles = if tree.styles.list.len() < MAX_KEPT_STYLES { tree.styles } else { StyleTable::default() };
        Self { styles, ..Self::new() }
    }

    /// The id of `style` in this tree: the same one for equal styles.
    pub fn style(&mut self, style: &Style) -> StyleId {
        let StyleTable { list, ids, quick } = &mut self.styles;
        let same_key = quick.entry(quick_key(style)).or_default();
        if let Some(id) = same_key.iter().take(MAX_SAME_KEY).find(|id| list[id.0 as usize].style == *style) {
            return *id;
        }
        self.scratch.clear();
        encode_into(style, &mut self.scratch);
        if let Some(id) = ids.get(self.scratch.as_slice()) {
            return *id;
        }
        let id = StyleId(u32::try_from(list.len()).expect("a tree has at most u32::MAX styles"));
        list.push(TreeStyle { hash: style_hash(&self.scratch), style: style.clone() });
        ids.insert(self.scratch.clone(), id);
        same_key.push(id);
        id
    }

    /// Starts a node after those already under the open one. Its children go in until `close` or `cancel`.
    pub fn open(&mut self) {
        self.open.push(self.nodes.len());
        self.nodes.push(Placed { node: Node::Fragment, children: 0, size: 0 });
    }

    /// Ends the node opened last, which is `node`.
    ///
    /// # Panics
    ///
    /// As `cancel`, if no node is open.
    pub fn close(&mut self, node: Node) {
        let at = self.open.pop().expect("a node is open");
        let size = (self.nodes.len() - at) as u32;
        let placed = &mut self.nodes[at];
        (placed.node, placed.size) = (node, size);
        if let Some(parent) = self.open.last() {
            self.nodes[*parent].children += 1;
        }
    }

    /// Drops the node opened last, and all that went in it.
    pub fn cancel(&mut self) {
        let at = self.open.pop().expect("a node is open");
        self.nodes.truncate(at);
    }

    /// Adds a node without children.
    pub fn leaf(&mut self, node: Node) {
        self.open();
        self.close(node);
    }

    /// The tree. The nodes closed under no other are its roots: a `TreeSender` takes one.
    ///
    /// # Panics
    ///
    /// If a node is still open.
    pub fn finish(mut self) -> Tree {
        assert!(self.open.len() == 1, "every node is closed");
        self.close(Node::Fragment);
        Tree { nodes: self.nodes, styles: self.styles }
    }
}

fn encode_into<T: Serialize>(value: &T, out: &mut Vec<u8>) {
    let taken = std::mem::take(out);
    *out = postcard::to_extend(value, taken).expect("a value of known lengths always encodes into a vector");
}

/// What the user did in a node of the tree, with the values its closure takes. The server runs the closure of `target`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Act {
    pub target: Target,
    /// The `TreeUpdate::seq` of the screen the client saw the node in. The server does not refuse an act of an older screen:
    /// that would drop fast clicks on an element whose content changes, such as a counter. `Target` says what that means
    /// for a list without `key`s.
    pub frame: u64,
    /// The number of this action, so that the server runs it once. It shares the numbers of `InputEvent::seq`.
    pub seq: u64,
    pub kind: ActKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ActKind {
    /// A click, or a press that a click stands for. The box is the one clicked, in window CSS pixels, which the app reads as
    /// the bounds of the event's target when the server has not laid the target out.
    Click {
        #[serde(deserialize_with = "finite")]
        x: f32,
        #[serde(deserialize_with = "finite")]
        y: f32,
        #[serde(deserialize_with = "finite")]
        width: f32,
        #[serde(deserialize_with = "finite")]
        height: f32,
    },
    /// An edit of a text input. The server makes it on the text the app gives the input now, and calls `on_change` with the
    /// outcome, unless the edit changes nothing of that text.
    Change(TextEdit),
    /// The name of a key pressed in a focused text input ("Enter", "ArrowUp"), as `on_key_down` takes it.
    KeyDown(#[serde(deserialize_with = "text::<_, MAX_KEY_BYTES>")] String),
    /// The option chosen in a select, by its index and its value. The app may have changed the options since the client drew
    /// them: when the one at `index` has another value, the act runs nothing.
    Choose {
        index: u32,
        #[serde(deserialize_with = "text::<_, MAX_CHANGE_BYTES>")]
        value: String,
    },
    /// A pointer handler's call: the window position in CSS pixels, and the key of the innermost box under the pointer.
    Pointer {
        kind: PointerKind,
        #[serde(deserialize_with = "finite")]
        x: f32,
        #[serde(deserialize_with = "finite")]
        y: f32,
        target: u64,
    },
    /// The box of a measured node, as `aura_core::LayoutBox`. Padding and border are top, right, bottom, left.
    Layout {
        #[serde(deserialize_with = "finite")]
        x: f32,
        #[serde(deserialize_with = "finite")]
        y: f32,
        #[serde(deserialize_with = "finite")]
        width: f32,
        #[serde(deserialize_with = "finite")]
        height: f32,
        #[serde(deserialize_with = "finite_sides")]
        padding: [f32; 4],
        #[serde(deserialize_with = "finite_sides")]
        border: [f32; 4],
    },
}

pub(crate) fn text<'de, D: Deserializer<'de>, const MAX: usize>(deserializer: D) -> Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    if text.len() > MAX {
        return Err(D::Error::custom(format_args!("a text of {} bytes is over {MAX}", text.len())));
    }
    Ok(text)
}

fn finite<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
    let value = f32::deserialize(deserializer)?;
    value.is_finite().then_some(value).ok_or_else(|| D::Error::custom("a number that is not finite"))
}

fn finite_sides<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[f32; 4], D::Error> {
    let sides = <[f32; 4]>::deserialize(deserializer)?;
    sides.iter().all(|v| v.is_finite()).then_some(sides).ok_or_else(|| D::Error::custom("a number that is not finite"))
}

/// One scroll the app asked for (`aura_core::scrolling::ScrollRequest`), as the app asked for it: an offset past the end of
/// the content, or a box to show. The client resolves it, as only its layout has the sizes the user sees.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Scroll {
    /// Grows with each scroll of a session. The client applies a number once.
    pub seq: u64,
    /// The `Node::Anchor` the scroll names, or 0 for the document.
    pub key: u64,
    pub action: ScrollAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ScrollAction {
    To {
        #[serde(deserialize_with = "finite_offset")]
        top: Option<f32>,
        #[serde(deserialize_with = "finite_offset")]
        left: Option<f32>,
    },
    IntoView {
        block: ScrollAlign,
        inline: ScrollAlign,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScrollAlign {
    Start,
    Center,
    End,
    Nearest,
}

fn finite_offset<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f32>, D::Error> {
    let offset = Option::<f32>::deserialize(deserializer)?;
    offset.is_none_or(f32::is_finite).then_some(offset).ok_or_else(|| D::Error::custom("a number that is not finite"))
}

/// One change of the client's tree. The operations of an update are done in order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Op {
    /// The node is `node` now. Its children stay.
    Content { id: NodeId, node: Node },
    /// `remove` children of `parent` go from the position `at` on, and those of `insert` go in there. A child that went
    /// may come back in the same update, with `Insert::Moved`; one that did not is gone, with all under it.
    Splice {
        parent: NodeId,
        at: u32,
        remove: u32,
        #[serde(deserialize_with = "bounded::<_, _, MAX_CHILDREN>")]
        insert: Vec<Insert>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Insert {
    /// The next so many of `TreeUpdate::nodes` that no operation before took, each with all under it.
    New(u32),
    /// A child that the same parent lost earlier in this update.
    Moved(NodeId),
}

/// An update of the client's screen tree: what changes in it, and the scrolls to make on it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeUpdate {
    /// The number of this screen, one more each time, which an `Act` names as its `frame`.
    pub seq: u64,
    /// The client forgets every node and style it holds before it takes this update, and takes any `seq`.
    pub reset: bool,
    /// The highest input or act number the server had run when it rendered this screen. A client that edited a text input
    /// ahead of the server keeps its own text until this, or a `ServerMsg::Ack`, reaches the number of its last edit.
    pub acked: u64,
    /// The styles the nodes below use and the client lacks, in rising order of id.
    #[serde(with = "wire_styles")]
    pub styles: Vec<(StyleId, Style)>,
    /// The new nodes, each before its children, with how many it has. `Insert::New` says where they go.
    #[serde(deserialize_with = "bounded::<_, _, MAX_UPDATE_NODES>")]
    pub nodes: Vec<(Node, u32)>,
    #[serde(deserialize_with = "bounded::<_, _, MAX_UPDATE_OPS>")]
    pub ops: Vec<Op>,
    /// The scrolls the app asked for since the last update, in order. The client makes each one once, on its first layout of
    /// this screen. An update that carries one may change nothing else.
    #[serde(deserialize_with = "bounded::<_, _, MAX_UPDATE_SCROLLS>")]
    pub scrolls: Vec<Scroll>,
}

/// `Style` holds a `Box<Style>` (`before_style`), so decoding one recurses as deep as its bytes say. Each style therefore
/// goes as bytes of its own, at most `MAX_STYLE_BYTES` of them, which bounds that depth. Its image URLs, which may be long
/// `data:` ones, go outside those bytes.
mod wire_styles {
    use aura_layout::Style;
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::{StyleId, MAX_STYLE_BYTES, MAX_STYLE_LEVELS, MAX_UPDATE_STYLES};
    use crate::frame::bounded;

    #[derive(Serialize, Deserialize)]
    struct WireStyle {
        id: StyleId,
        #[serde(deserialize_with = "bounded::<_, _, MAX_STYLE_BYTES>")]
        bytes: Vec<u8>,
        /// The `background_image` of the style, then of each `before_style` below it.
        #[serde(deserialize_with = "bounded::<_, _, MAX_STYLE_LEVELS>")]
        images: Vec<Option<String>>,
    }

    /// The style without its image URLs, and the URLs by level.
    pub(super) fn strip(style: &Style) -> (Style, Vec<Option<String>>) {
        let mut bare = style.clone();
        let mut images = Vec::new();
        let mut level = Some(&mut bare);
        while let Some(style) = level {
            images.push(style.background_image.take());
            level = style.before_style.as_deref_mut();
        }
        (bare, images)
    }

    pub(super) fn serialize<S: Serializer>(styles: &[(StyleId, Style)], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(styles.iter().map(|(id, style)| {
            let (bare, images) = strip(style);
            let bytes = postcard::to_allocvec(&bare).expect("a style always encodes");
            WireStyle { id: *id, bytes, images }
        }))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<(StyleId, Style)>, D::Error> {
        let wire: Vec<WireStyle> = bounded::<_, _, MAX_UPDATE_STYLES>(deserializer)?;
        wire.into_iter()
            .map(|WireStyle { id, bytes, images }| {
                let (mut style, rest): (Style, _) = postcard::take_from_bytes(&bytes).map_err(D::Error::custom)?;
                if !rest.is_empty() {
                    return Err(D::Error::custom("bytes after a style"));
                }
                let mut images = images.into_iter();
                let mut level = Some(&mut style);
                while let Some(style) = level {
                    style.background_image = images.next().ok_or_else(|| D::Error::custom("a style with too few images"))?;
                    level = style.before_style.as_deref_mut();
                }
                if images.next().is_some() {
                    return Err(D::Error::custom("a style with too many images"));
                }
                Ok((id, style))
            })
            .collect()
    }
}

/// The memory of a list of `len` items of `T`, or of a text of `len` bytes.
fn block<T>(len: usize) -> u64 {
    if len == 0 {
        return 0;
    }
    BLOCK_BYTES + len as u64 * size_of::<T>() as u64
}

/// How much of the limits a node takes, or a tree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Weight {
    items: u64,
    bytes: u64,
}

impl Weight {
    fn check(self) -> Result<(), &'static str> {
        if self.items > MAX_TREE_ITEMS || self.bytes > MAX_TREE_BYTES {
            return Err("a tree too large");
        }
        Ok(())
    }
}

impl std::ops::AddAssign for Weight {
    fn add_assign(&mut self, other: Weight) {
        self.items = self.items.saturating_add(other.items);
        self.bytes = self.bytes.saturating_add(other.bytes);
    }
}

impl std::ops::SubAssign for Weight {
    fn sub_assign(&mut self, other: Weight) {
        self.items -= other.items;
        self.bytes -= other.bytes;
    }
}

impl Node {
    /// The node, its runs and its options: what a client builds one value for.
    fn items(&self) -> u64 {
        1 + match self {
            Node::Paragraph { runs, .. } => {
                let hosts = |run: &Run| run.pointer.iter().map(|span| span.hosts.len() as u64).sum::<u64>();
                let styles = |hover: &Option<RunHover>| hover.as_ref().map_or(0, |hover| hover.styles.len() as u64 + 1);
                let of_box = |run_box: &RunBox| match run_box {
                    RunBox::Anchor(_) => 0,
                    RunBox::Box(inline) => 1 + inline.pointer.len() as u64 + styles(&inline.hover),
                };
                let boxes = |run: &Run| run.boxes.iter().map(of_box).sum::<u64>();
                runs.iter().map(|run| 1 + hosts(run) + styles(&run.hover) + boxes(run)).sum()
            }
            Node::Button { select: Some(select), .. } => select.options.len() as u64,
            _ => 0,
        }
    }

    fn bytes(&self) -> u64 {
        let text = |text: &String| block::<u8>(text.len());
        ELEMENT_BYTES
            + match self {
                Node::Span { text: content, .. } => text(content),
                Node::Paragraph { runs, .. } => {
                    let span = |span: &PointerSpan| SPAN_BYTES + span.hosts.len() as u64 * HOST_BYTES;
                    // A client keeps each hover style of each run whole, with the one for a hovered box above.
                    let hover = |hover: &RunHover| (hover.styles.len() as u64 + 1) * (STYLE_BYTES + 8);
                    let run = |run: &Run| {
                        let spans = run.pointer.iter().map(span).sum::<u64>();
                        // What a client keeps of each scrolled-to element around a run.
                        let of_box = |run_box: &RunBox| match run_box {
                            RunBox::Anchor(_) => 32,
                            RunBox::Box(inline) => {
                                RUN_BYTES + inline.pointer.len() as u64 * 48 + inline.hover.as_ref().map_or(0, hover)
                            }
                        };
                        let boxes: u64 = run.boxes.iter().map(of_box).sum();
                        RUN_BYTES + text(&run.text) + spans + boxes + run.hover.as_ref().map_or(0, hover)
                    };
                    runs.iter().map(run).sum()
                }
                // The handler of a select has the values too.
                Node::Button { select: Some(select), .. } => {
                    select.options.iter().map(|(value, label)| OPTION_BYTES + 2 * text(value) + text(label)).sum()
                }
                Node::ScrollView { id, .. } => text(id),
                Node::TextInput { id, value, placeholder, .. } => 2 * text(id) + text(value) + text(placeholder),
                _ => 0,
            }
    }
}

/// The memory that each use of a style takes beyond `STYLE_BYTES`, which the element or run that has it counts.
fn heft(style: &Style) -> u64 {
    let text = |text: &Option<String>| text.as_ref().map_or(0, |text| block::<u8>(text.len()));
    let line = |line: &Option<GridLine>| {
        let name = |edge: &Option<GridEdge>| match edge {
            Some(GridEdge::Name(name)) => block::<u8>(name.len()),
            _ => 0,
        };
        line.as_ref().map_or(0, |line| name(&line.start) + name(&line.end))
    };
    let areas = |areas: &[Vec<String>]| {
        let row = |row: &Vec<String>| block::<String>(row.len()) + row.iter().map(|name| block::<u8>(name.len())).sum::<u64>();
        block::<Vec<String>>(areas.len()) + areas.iter().map(row).sum::<u64>()
    };
    let mut heft = 0;
    let mut level = Some(style);
    while let Some(style) = level {
        heft += text(&style.background_image)
            + style.generated_content.as_ref().map_or(0, text)
            + block::<f32>(style.grid_cols_fr.len())
            + block::<GridTrack>(style.grid_template_columns.len())
            + block::<GridTrack>(style.grid_template_rows.len())
            + line(&style.grid_column)
            + line(&style.grid_row)
            + areas(&style.grid_template_areas)
            + block::<BackgroundGradient>(style.gradients.len())
            + block::<BoxShadow>(style.additional_shadows.len());
        level = style.before_style.as_deref();
        if level.is_some() {
            heft += STYLE_BYTES + BLOCK_BYTES;
        }
    }
    heft
}

/// What the server keeps of a node the client holds.
#[derive(Debug, Clone, Copy)]
struct Sent {
    /// The hash of the node without its children, and the one of the node with all under it. They are keyed for the
    /// connection, so an app's content cannot be made to collide.
    own: u64,
    all: u64,
    id: NodeId,
    children: u32,
    size: u32,
    /// Its `Arity`.
    arity: u8,
}

/// The positions of the children of the node at `at`.
fn children_of(tree: &[Sent], at: usize) -> Vec<usize> {
    let mut next = at + 1;
    let step = |_| {
        let child = next;
        next += tree[child].size as usize;
        child
    };
    (0..tree[at].children).map(step).collect()
}

/// Server side, one per connection: turns each `Tree` into the update the client needs.
#[derive(Debug, Default)]
pub struct TreeSender {
    /// The tree the client holds, in the order of `Tree`. Empty when it holds none.
    sent: Vec<Sent>,
    /// The id of each style the client holds, by the hash of its content.
    ids: HashMap<StyleHash, StyleId>,
    keys: RandomState,
    seq: u64,
    last_node: u32,
    last_style: u32,
}

impl TreeSender {
    /// Forgets what the client holds, for a client that has nothing: the next update carries the whole tree and tells the
    /// client to drop what it has. The numbers of the screens go on.
    pub fn reset(&mut self) {
        *self = Self { keys: std::mem::take(&mut self.keys), seq: self.seq, ..Self::default() };
    }

    /// The update that takes the client to `tree`, or None when the client's current screen is that tree already. It takes
    /// the nodes out of `tree`, whose styles stay for the next one (`TreeBuilder::after`). The client must get every update
    /// returned, in order: an update that cannot be sent is followed by `reset`. A tree that breaks a limit is an error and
    /// changes nothing here. `acked` goes in the update as it is.
    pub fn update(&mut self, tree: &mut Tree, acked: u64) -> Result<Option<TreeUpdate>, WireError> {
        self.update_and_scroll(tree, acked, Vec::new())
    }

    /// `update` with the scrolls the app asked for, which go out even when the screen is the same.
    pub fn update_and_scroll(&mut self, tree: &mut Tree, acked: u64, scrolls: Vec<Scroll>) -> Result<Option<TreeUpdate>, WireError> {
        let mut nodes = std::mem::take(&mut tree.nodes);
        // Ids that would run out start again.
        let runs_out = |last: u32, more: usize| u64::from(last) + more as u64 >= u64::from(u32::MAX);
        if runs_out(self.last_node, nodes.len()) || runs_out(self.last_style, tree.styles.list.len()) {
            self.reset();
        }
        if nodes.first().is_none_or(|top| top.children != 1) {
            return Err(WireError::BadTree("a tree without one root"));
        }
        check_depth(&nodes)?;
        let mut styles = StyleIds { sender: self, table: &tree.styles.list, given: Vec::new(), new: Vec::new() };
        styles.given.resize(styles.table.len(), None);
        let mut weight = Weight::default();
        let mut next: Vec<Sent> = Vec::with_capacity(nodes.len());
        for (at, Placed { node, children, size }) in nodes.iter_mut().enumerate() {
            let mut node_weight = Weight { items: node.items(), bytes: node.bytes() };
            let mut bad = None;
            node.for_each_style_mut(|id| match styles.of(*id) {
                Ok((sent, heft)) => {
                    *id = sent;
                    node_weight.bytes = node_weight.bytes.saturating_add(heft);
                }
                Err(error) => bad = Some(error),
            });
            match bad {
                Some(error) => return Err(WireError::BadTree(error)),
                None => node.check_lists().and_then(|()| node.check_children(*children as usize)).map_err(WireError::BadTree)?,
            }
            if at > 0 {
                weight += node_weight;
            }
            let own = self.keys.hash_one(&*node);
            next.push(Sent { own, all: 0, id: NodeId::TOP, children: *children, size: *size, arity: node.arity() as u8 });
        }
        weight.check().map_err(WireError::BadTree)?;
        let StyleIds { given, new, .. } = styles;
        if new.len() > MAX_UPDATE_STYLES {
            return Err(WireError::BadTree("too many styles"));
        }
        // Children come after their parent, so from the last to the first each finds its children done.
        for at in (0..next.len()).rev() {
            let mut hasher = self.keys.build_hasher();
            hasher.write_u64(next[at].own);
            let mut child = at + 1;
            for _ in 0..next[at].children {
                hasher.write_u64(next[child].all);
                child += next[child].size as usize;
            }
            next[at].all = hasher.finish();
        }

        let reset = self.sent.is_empty();
        let mut diff = Diff { old: &self.sent, new: &mut next, nodes: &mut nodes, last: self.last_node, sent: Vec::new(), ops: Vec::new() };
        if reset {
            diff.add(1);
            diff.ops.push(Op::Splice { parent: NodeId::TOP, at: 0, remove: 0, insert: vec![Insert::New(1)] });
        } else {
            diff.node(0, 0);
        }
        let Diff { last, sent, ops, .. } = diff;
        self.sent = next;
        self.last_node = last;
        self.last_style += new.len() as u32;
        self.ids = tree.styles.list.iter().zip(given).filter_map(|(style, id)| Some((style.hash, id?.0))).collect();
        Ok(self.wrap(reset, acked, new, sent, ops, scrolls))
    }

    /// The update for a screen that did not change since the last one sent: its scrolls, if there are any.
    pub fn scroll(&mut self, acked: u64, scrolls: Vec<Scroll>) -> Option<TreeUpdate> {
        self.wrap(false, acked, Vec::new(), Vec::new(), Vec::new(), scrolls)
    }

    fn wrap(
        &mut self,
        reset: bool,
        acked: u64,
        styles: Vec<(StyleId, Style)>,
        nodes: Vec<(Node, u32)>,
        ops: Vec<Op>,
        scrolls: Vec<Scroll>,
    ) -> Option<TreeUpdate> {
        if ops.is_empty() && scrolls.is_empty() {
            return None;
        }
        self.seq += 1;
        Some(TreeUpdate { seq: self.seq, reset, acked, styles, nodes, ops, scrolls })
    }

    /// How many nodes the client holds.
    pub fn len(&self) -> usize {
        self.sent.len().saturating_sub(1)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Whether no node is under more than `MAX_TREE_DEPTH` levels. The rest of the sender recurses, so this does not.
fn check_depth(nodes: &[Placed]) -> Result<(), WireError> {
    // Where each open node ends, from the outermost in. `NodeId::TOP` is no level.
    let mut ends = Vec::new();
    for (at, placed) in nodes.iter().enumerate() {
        while ends.last().is_some_and(|end| *end <= at) {
            ends.pop();
        }
        ends.push(at + placed.size as usize);
        if ends.len() > MAX_TREE_DEPTH as usize + 1 {
            return Err(WireError::BadTree("a tree too deep"));
        }
    }
    Ok(())
}

/// The connection's ids of the styles of a tree.
struct StyleIds<'a> {
    sender: &'a TreeSender,
    table: &'a [TreeStyle],
    /// The id and the heft of each style of the tree met so far.
    given: Vec<Option<(StyleId, u64)>>,
    new: Vec<(StyleId, Style)>,
}

impl StyleIds<'_> {
    fn of(&mut self, id: StyleId) -> Result<(StyleId, u64), &'static str> {
        let given = self.given.get_mut(id.0 as usize).ok_or("a style the builder did not give")?;
        if let Some(given) = given {
            return Ok(*given);
        }
        let TreeStyle { hash, style } = &self.table[id.0 as usize];
        let sent = match self.sender.ids.get(hash) {
            Some(held) => *held,
            None => {
                let (bare, images) = wire_styles::strip(style);
                if images.len() > MAX_STYLE_LEVELS || postcard::to_allocvec(&bare).map_or(true, |b| b.len() > MAX_STYLE_BYTES) {
                    return Err("a style too large");
                }
                let new = StyleId(self.sender.last_style + 1 + self.new.len() as u32);
                self.new.push((new, style.clone()));
                new
            }
        };
        Ok(*given.insert((sent, heft(style))))
    }
}

/// Compares the tree the client holds with the next one, and writes the operations between them.
struct Diff<'a> {
    old: &'a [Sent],
    new: &'a mut [Sent],
    /// The nodes of the next tree. Those that travel are taken out.
    nodes: &'a mut [Placed],
    last: u32,
    sent: Vec<(Node, u32)>,
    ops: Vec<Op>,
}

impl Diff<'_> {
    /// Makes the old node at `o` the new one at `n`.
    fn node(&mut self, o: usize, n: usize) {
        let (old, new) = (self.old[o], self.new[n]);
        if self.same(o, n) {
            self.keep(o, n);
            return;
        }
        self.new[n].id = old.id;
        if old.own != new.own {
            let node = self.take(n);
            self.ops.push(Op::Content { id: old.id, node });
        }
        self.children(old.id, &children_of(self.old, o), &children_of(self.new, n));
    }

    fn same(&self, o: usize, n: usize) -> bool {
        (self.old[o].all, self.old[o].size) == (self.new[n].all, self.new[n].size)
    }

    /// The client holds the new node at `n`, with all under it: they are those at `o`.
    fn keep(&mut self, o: usize, n: usize) {
        let size = self.new[n].size as usize;
        for (new, old) in self.new[n..n + size].iter_mut().zip(&self.old[o..o + size]) {
            new.id = old.id;
        }
    }

    fn take(&mut self, n: usize) -> Node {
        std::mem::replace(&mut self.nodes[n].node, Node::Fragment)
    }

    /// Sends the node at `n` and all under it.
    fn add(&mut self, n: usize) {
        for at in n..n + self.new[n].size as usize {
            self.last += 1;
            self.new[at].id = NodeId(self.last);
            let node = self.take(at);
            self.sent.push((node, self.new[at].children));
        }
    }

    fn children(&mut self, parent: NodeId, old: &[usize], new: &[usize]) {
        let before = old.iter().zip(new).take_while(|(o, n)| self.same(**o, **n)).count();
        for (o, n) in old.iter().zip(new).take(before) {
            self.keep(*o, *n);
        }
        let (old, new) = (&old[before..], &new[before..]);
        let after = old.iter().rev().zip(new.iter().rev()).take_while(|(o, n)| self.same(**o, **n)).count();
        let (old, old_after) = old.split_at(old.len() - after);
        let (new, new_after) = new.split_at(new.len() - after);
        for (o, n) in old_after.iter().zip(new_after) {
            self.keep(*o, *n);
        }
        if old.is_empty() && new.is_empty() {
            return;
        }
        let from = self.matches(old, new);
        let mut kept = rising(&from);
        if runs(&kept, old.len(), &from) > MAX_SPLICE_RUNS {
            kept.iter_mut().for_each(|kept| *kept = false);
        }
        // First what goes, from the last run to the first, so that the positions before it hold.
        let mut stays = vec![false; old.len()];
        for (from, _) in from.iter().zip(&kept).filter(|(_, kept)| **kept) {
            stays[from.expect("a kept child was one")] = true;
        }
        let mut end = old.len();
        while end > 0 {
            let start = stays[..end].iter().rposition(|stays| *stays).map_or(0, |at| at + 1);
            if start < end {
                self.splice(parent, before + start, end - start, Vec::new());
            }
            end = start.saturating_sub(1);
        }
        // Then what comes, from the first run on.
        let mut at = 0;
        while at < new.len() {
            let start = at;
            let mut insert = Vec::new();
            while at < new.len() && !kept[at] {
                match (from[at], insert.last_mut()) {
                    (Some(from), _) => insert.push(Insert::Moved(self.old[old[from]].id)),
                    (None, Some(Insert::New(count))) => *count += 1,
                    (None, _) => insert.push(Insert::New(1)),
                }
                if from[at].is_none() {
                    self.add(new[at]);
                }
                at += 1;
            }
            if !insert.is_empty() {
                self.splice(parent, before + start, 0, insert);
            }
            at += 1;
        }
        for (n, from) in new.iter().zip(from) {
            if let Some(from) = from {
                self.node(old[from], *n);
            }
        }
    }

    /// Writes a splice, in one with the last when that one only took out the children where this one puts some in.
    fn splice(&mut self, parent: NodeId, at: usize, remove: usize, insert: Vec<Insert>) {
        let at = at as u32;
        if let Some(Op::Splice { parent: p, at: a, insert: i, .. }) = self.ops.last_mut() {
            if remove == 0 && i.is_empty() && (*p, *a) == (parent, at) {
                *i = insert;
                return;
            }
        }
        self.ops.push(Op::Splice { parent, at, remove: remove as u32, insert });
    }

    /// Which of the `old` children each of the `new` ones is, by its place in `old`: one that is the same with all under it,
    /// else one that is the same without its children, else one that may have as many.
    fn matches(&self, old: &[usize], new: &[usize]) -> Vec<Option<usize>> {
        let mut from = vec![None; new.len()];
        let mut taken = vec![false; old.len()];
        for pass in 0..3 {
            let key = |sent: &Sent| match pass {
                0 => sent.all,
                1 => sent.own,
                _ => u64::from(sent.arity),
            };
            let mut free: HashMap<u64, Vec<usize>> = HashMap::new();
            for (at, o) in old.iter().enumerate().rev().filter(|(at, _)| !taken[*at]) {
                free.entry(key(&self.old[*o])).or_default().push(at);
            }
            if free.is_empty() {
                break;
            }
            for (from, n) in from.iter_mut().zip(new).filter(|(from, _)| from.is_none()) {
                *from = free.get_mut(&key(&self.new[*n])).and_then(Vec::pop);
                if let Some(at) = *from {
                    taken[at] = true;
                }
            }
        }
        from
    }
}

/// Which of the children stay where they are: the longest run of `from` that rises. The others move.
fn rising(from: &[Option<usize>]) -> Vec<bool> {
    // The place of the last of the best run of each length, and of the one before each in its run.
    let (mut ends, mut before): (Vec<usize>, Vec<Option<usize>>) = (Vec::new(), vec![None; from.len()]);
    for (at, value) in from.iter().enumerate().filter_map(|(at, value)| Some((at, (*value)?))) {
        let length = ends.partition_point(|end| from[*end].is_some_and(|end| end < value));
        before[at] = length.checked_sub(1).map(|shorter| ends[shorter]);
        if length == ends.len() {
            ends.push(at);
        } else {
            ends[length] = at;
        }
    }
    let mut kept = vec![false; from.len()];
    let mut next = ends.last().copied();
    while let Some(at) = next {
        kept[at] = true;
        next = before[at];
    }
    kept
}

/// How many splices the change takes at most.
fn runs(kept: &[bool], old: usize, from: &[Option<usize>]) -> usize {
    let come = kept.split(|kept| *kept).filter(|run| !run.is_empty()).count();
    let mut last = 0;
    let mut go = 0;
    for from in from.iter().zip(kept).filter_map(|(from, kept)| from.filter(|_| *kept)) {
        go += usize::from(from > last);
        last = from + 1;
    }
    come.max(go + usize::from(old > last))
}

/// A node the client holds.
#[derive(Debug)]
struct Entry {
    node: Node,
    parent: NodeId,
    /// How many nodes it is under, `NodeId::TOP` included.
    depth: u32,
    children: Vec<NodeId>,
}

#[derive(Debug)]
struct HeldStyle {
    style: Style,
    heft: u64,
    /// How many times the nodes name it.
    uses: u32,
}

/// The nodes that changed since `TreeStore::take_changes`. Some may be gone since.
#[derive(Debug, Default)]
pub struct Changes {
    /// Every node is new, as after a reset. The lists say nothing then.
    pub all: bool,
    /// The nodes whose own content changed.
    pub content: Vec<NodeId>,
    /// The nodes whose list of children changed.
    pub children: Vec<NodeId>,
}

/// Client side: the tree received. It has no cycle and is within the limits, so a walk from the root ends.
#[derive(Debug)]
pub struct TreeStore {
    nodes: HashMap<NodeId, Entry>,
    styles: HashMap<StyleId, HeldStyle>,
    weight: Weight,
    seq: u64,
    last_node: u32,
    last_style: u32,
    changes: Changes,
}

impl Default for TreeStore {
    fn default() -> Self {
        let top = Entry { node: Node::Fragment, parent: NodeId::TOP, depth: 0, children: Vec::new() };
        Self {
            nodes: HashMap::from([(NodeId::TOP, top)]),
            styles: HashMap::new(),
            weight: Weight::default(),
            seq: 0,
            last_node: 0,
            last_style: 0,
            changes: Changes { all: true, ..Changes::default() },
        }
    }
}

/// What puts back a change of a refused update.
enum Undo {
    Content(NodeId, Node),
    Splice { parent: NodeId, at: usize, inserted: usize, removed: Vec<NodeId> },
    New(NodeId),
}

/// An update on its way into the store.
struct Applying {
    nodes: std::vec::IntoIter<(Node, u32)>,
    undo: Vec<Undo>,
    /// The nodes that a splice took out and none has put back, each with its parent.
    loose: HashMap<NodeId, NodeId>,
    spliced: usize,
}

impl TreeStore {
    /// Takes the next update. A refused update changes nothing.
    pub fn apply(&mut self, update: TreeUpdate) -> Result<(), WireError> {
        if update.reset {
            let mut fresh = Self { seq: update.seq, ..Self::default() };
            fresh.change(update).map_err(WireError::BadTree)?;
            *self = fresh;
            return Ok(());
        }
        let (seq, expected) = (update.seq, self.seq.saturating_add(1));
        if seq != expected {
            return Err(WireError::OutOfOrder { expected, got: seq });
        }
        if update.ops.is_empty() && update.scrolls.is_empty() {
            return Err(WireError::BadTree("an update that changes nothing"));
        }
        self.change(update).map_err(WireError::BadTree)?;
        self.seq = seq;
        Ok(())
    }

    fn change(&mut self, update: TreeUpdate) -> Result<(), &'static str> {
        let (last_node, last_style, weight) = (self.last_node, self.last_style, self.weight);
        let mut applying =
            Applying { nodes: update.nodes.into_iter(), undo: Vec::new(), loose: HashMap::new(), spliced: 0 };
        let outcome = self.add_styles(update.styles).and_then(|()| {
            update.ops.into_iter().try_for_each(|op| self.run(op, &mut applying))?;
            self.finish(&mut applying, last_style)
        });
        if outcome.is_ok() {
            for undo in applying.undo {
                match undo {
                    Undo::Content(id, _) => self.changes.content.push(id),
                    Undo::Splice { parent, .. } => self.changes.children.push(parent),
                    Undo::New(_) => {}
                }
            }
            // Whoever takes no changes does not make the lists grow without end.
            if self.changes.content.len() + self.changes.children.len() > self.nodes.len() {
                self.changes = Changes { all: true, ..Changes::default() };
            }
            return Ok(());
        }
        for undo in applying.undo.into_iter().rev() {
            match undo {
                Undo::Content(id, node) => {
                    let new = std::mem::replace(&mut self.entry(id).node, node);
                    self.use_styles(&new, false);
                    let entry = self.nodes.remove(&id).expect("a changed node is held");
                    self.use_styles(&entry.node, true);
                    self.nodes.insert(id, entry);
                }
                Undo::Splice { parent, at, inserted, removed } => {
                    self.entry(parent).children.splice(at..at + inserted, removed);
                }
                Undo::New(id) => {
                    let entry = self.nodes.remove(&id).expect("a new node is held");
                    self.use_styles(&entry.node, false);
                }
            }
        }
        self.styles.retain(|id, _| id.0 <= last_style);
        (self.last_node, self.last_style, self.weight) = (last_node, last_style, weight);
        outcome
    }

    fn entry(&mut self, id: NodeId) -> &mut Entry {
        self.nodes.get_mut(&id).expect("a node the store found before")
    }

    fn add_styles(&mut self, styles: Vec<(StyleId, Style)>) -> Result<(), &'static str> {
        for (id, style) in styles {
            if id.0 <= self.last_style {
                return Err("style ids that do not rise");
            }
            self.last_style = id.0;
            let heft = heft(&style);
            self.styles.insert(id, HeldStyle { style, heft, uses: 0 });
        }
        Ok(())
    }

    /// Counts the uses that `node` makes of its styles, or takes them back. The styles must be held.
    fn use_styles(&mut self, node: &Node, add: bool) {
        node.for_each_style(|id| {
            let uses = &mut self.styles.get_mut(&id).expect("a node's styles are held").uses;
            *uses = if add { *uses + 1 } else { *uses - 1 };
        });
    }

    /// The weight of a node, if what it says of itself is right and its styles are held.
    fn check(&self, node: &Node) -> Result<Weight, &'static str> {
        node.check_lists()?;
        let mut weight = Weight { items: node.items(), bytes: node.bytes() };
        let mut unknown = false;
        node.for_each_style(|id| match self.styles.get(&id) {
            Some(held) => weight.bytes = weight.bytes.saturating_add(held.heft),
            None => unknown = true,
        });
        if unknown {
            return Err("a style that is not held");
        }
        Ok(weight)
    }

    fn run(&mut self, op: Op, applying: &mut Applying) -> Result<(), &'static str> {
        match op {
            Op::Content { id, node } => {
                let new = self.check(&node)?;
                let held = self.nodes.get(&id).filter(|_| id != NodeId::TOP).ok_or("a change of a node that is not held")?;
                node.check_children(held.children.len())?;
                let old = self.check(&held.node).expect("a held node was checked");
                self.weight -= old;
                self.weight += new;
                self.use_styles(&node, true);
                let old = std::mem::replace(&mut self.entry(id).node, node);
                self.use_styles(&old, false);
                applying.undo.push(Undo::Content(id, old));
            }
            Op::Splice { parent, at, remove, insert } => {
                let (at, remove) = (at as usize, remove as usize);
                let entry = self.nodes.get_mut(&parent).ok_or("children of a node that is not held")?;
                let end = at.checked_add(remove).filter(|end| *end <= entry.children.len()).ok_or("a position past the children")?;
                applying.spliced += entry.children.len();
                let removed: Vec<NodeId> = entry.children.drain(at..end).collect();
                applying.loose.extend(removed.iter().map(|id| (*id, parent)));
                applying.undo.push(Undo::Splice { parent, at, inserted: 0, removed });
                let undo = applying.undo.len() - 1;
                let depth = entry.depth + 1;
                // The list is whole again before the first error goes out, for the undo to find it so.
                let mut come = Vec::with_capacity(insert.len());
                let outcome = insert.into_iter().try_for_each(|insert| self.insert(insert, parent, depth, applying, &mut come));
                let Undo::Splice { inserted, .. } = &mut applying.undo[undo] else { unreachable!("pushed above") };
                *inserted = come.len();
                let children = &mut self.entry(parent).children;
                children.splice(at..at, come);
                applying.spliced += children.len();
                outcome?;
                if children.len() > MAX_CHILDREN {
                    return Err("a node with too many children");
                }
                if applying.spliced > MAX_SPLICED_CHILDREN {
                    return Err("too many changes of children");
                }
            }
        }
        Ok(())
    }

    fn insert(
        &mut self,
        insert: Insert,
        parent: NodeId,
        depth: u32,
        applying: &mut Applying,
        come: &mut Vec<NodeId>,
    ) -> Result<(), &'static str> {
        match insert {
            Insert::Moved(id) => {
                if applying.loose.get(&id) != Some(&parent) {
                    return Err("a node moved from where it was not");
                }
                applying.loose.remove(&id);
                come.push(id);
            }
            Insert::New(count) => {
                for _ in 0..count {
                    come.push(self.graft(parent, depth, applying)?);
                }
            }
        }
        Ok(())
    }

    /// Adds the next new node and all under it, and gives its id. `parent` does not name it yet.
    fn graft(&mut self, parent: NodeId, depth: u32, applying: &mut Applying) -> Result<NodeId, &'static str> {
        let root = NodeId(self.last_node.wrapping_add(1));
        // The nodes that lack children, from the outermost in, each with how many.
        let mut open: Vec<(NodeId, u32)> = Vec::new();
        loop {
            let (node, count) = applying.nodes.next().ok_or("fewer nodes than an update says")?;
            let depth = depth + open.len() as u32;
            if depth > MAX_TREE_DEPTH {
                return Err("a tree too deep");
            }
            node.check_children(count as usize)?;
            self.weight += self.check(&node)?;
            self.last_node = self.last_node.checked_add(1).ok_or("more nodes than there are ids")?;
            let id = NodeId(self.last_node);
            let above = match open.last_mut() {
                Some((above, left)) => {
                    *left -= 1;
                    let above = *above;
                    self.entry(above).children.push(id);
                    above
                }
                None => parent,
            };
            self.use_styles(&node, true);
            // A count that lies reserves little.
            let children = Vec::with_capacity((count as usize).min(1024));
            self.nodes.insert(id, Entry { node, parent: above, depth, children });
            applying.undo.push(Undo::New(id));
            // A node that lacks no more children is done, and leaves its own place among the open ones.
            open.push((id, count));
            while open.last().is_some_and(|(_, left)| *left == 0) {
                open.pop();
            }
            if open.is_empty() {
                return Ok(root);
            }
        }
    }

    /// Checks the tree that the update made, and drops what it left out. An error comes before anything is dropped.
    fn finish(&mut self, applying: &mut Applying, last_style: u32) -> Result<(), &'static str> {
        if applying.nodes.len() > 0 {
            return Err("a new node that no operation puts in");
        }
        if self.nodes[&NodeId::TOP].children.len() != 1 {
            return Err("a tree without one root");
        }
        for undo in &applying.undo {
            if let Undo::Splice { parent, .. } = undo {
                let entry = &self.nodes[parent];
                entry.node.check_children(entry.children.len())?;
            }
        }
        if self.styles.iter().any(|(id, style)| style.uses == 0 && id.0 > last_style) {
            return Err("a style that nothing uses");
        }
        let mut gone: Vec<NodeId> = applying.loose.keys().copied().collect();
        let mut at = 0;
        let mut weight = self.weight;
        while let Some(id) = gone.get(at) {
            let entry = &self.nodes[id];
            weight -= self.check(&entry.node).expect("a held node was checked");
            gone.extend_from_slice(&entry.children);
            at += 1;
        }
        weight.check()?;
        self.weight = weight;
        for id in gone {
            let entry = self.nodes.remove(&id).expect("found above");
            self.use_styles(&entry.node, false);
        }
        self.styles.retain(|_, style| style.uses > 0);
        Ok(())
    }

    /// The nodes that changed since the last call.
    pub fn take_changes(&mut self) -> Changes {
        std::mem::take(&mut self.changes)
    }

    /// The number of the current screen, for `Act::frame`.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// The root of the current screen, None before the first update.
    pub fn root(&self) -> Option<NodeId> {
        self.nodes[&NodeId::TOP].children.first().copied()
    }

    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(&id).map(|entry| &entry.node)
    }

    /// The children of a node, in order. None of a node that is not held.
    pub fn children(&self, id: NodeId) -> &[NodeId] {
        self.nodes.get(&id).map_or(&[], |entry| &entry.children)
    }

    /// The node that holds this one: `NodeId::TOP` for the root.
    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes.get(&id).map(|entry| entry.parent)
    }

    pub fn style(&self, id: StyleId) -> Option<&Style> {
        self.styles.get(&id).map(|held| &held.style)
    }

    /// The items and the bytes of the current screen, as `MAX_TREE_ITEMS` and `MAX_TREE_BYTES` count them.
    pub fn weight(&self) -> (u64, u64) {
        (self.weight.items, self.weight.bytes)
    }

    /// How many nodes are held.
    pub fn len(&self) -> usize {
        self.nodes.len() - 1
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashSet};

    use aura_layout::Color;

    use super::*;
    use crate::{decode, encode};

    const T: Target = Target(9);

    fn red() -> Style {
        Style { background_color: Color::hex("#f00"), ..Style::default() }
    }

    /// A span over each of `ranges`, with one element around it.
    fn spans(ranges: &[(u32, u32)]) -> Vec<PointerSpan> {
        let hosts = vec![PointerHost { key: 7, kinds: 3, target: T }];
        ranges.iter().map(|&(start, end)| PointerSpan { start, end, hosts: hosts.clone() }).collect()
    }

    /// The tree of one node.
    fn tree_of(style: &Style, node: impl Fn(StyleId) -> Node) -> Tree {
        let mut b = TreeBuilder::new();
        let style = b.style(style);
        b.leaf(node(style));
        b.finish()
    }

    fn box_of(style: StyleId) -> Node {
        Node::Div { style, hover_style: None, ancestor_hover_style: None, hover_anchor: false, click: None }
    }

    #[test]
    fn a_pointer_span_that_its_text_does_not_have_is_refused() {
        let update = |pointer: Vec<PointerSpan>| {
            let run = |style| Run { text: "olá mundo".into(), style, click: None, pointer: pointer.clone(), hover: None, boxes: Vec::new() };
            let mut tree = tree_of(&red(), |style| Node::Paragraph { style, runs: vec![run(style)], click: None });
            TreeSender::default().update(&mut tree, 0)
        };
        let good = update(spans(&[(0, 2), (2, 4), (5, 10)])).expect("spans of the text").expect("a first screen");
        TreeStore::default().apply(good.clone()).expect("a client takes them");

        let mut no_host = spans(&[(0, 2)]);
        no_host[0].hosts.clear();
        let mut too_deep = spans(&[(0, 2)]);
        too_deep[0].hosts = vec![too_deep[0].hosts[0].clone(); MAX_SPAN_HOSTS + 1];
        for bad in [
            spans(&[(0, 11)]),
            spans(&[(11, 12)]),
            spans(&[(0, u32::MAX)]),
            spans(&[(4, 2)]),
            spans(&[(2, 2)]),
            spans(&[(0, 3)]),
            spans(&[(3, 5)]),
            spans(&[(0, 4), (2, 6)]),
            spans(&[(5, 6), (0, 2)]),
            no_host,
            too_deep,
        ] {
            assert!(update(bad.clone()).is_err(), "the sender sent {bad:?}");
            let mut update = good.clone();
            let Node::Paragraph { runs, .. } = &mut update.nodes[0].0 else { panic!("the paragraph") };
            runs[0].pointer = bad.clone();
            assert!(TreeStore::default().apply(update).is_err(), "the store took {bad:?}");
        }
    }

    fn inline_box(hover: Option<RunHover>) -> RunBox {
        let pointer = vec![PointerHost { key: 7, kinds: 3, target: T }];
        RunBox::Box(InlineBox { key: 5, style: StyleId(0), hover, click: Some(T), pointer, own: 1 })
    }

    #[test]
    fn hover_styles_that_do_not_match_their_keys_or_the_table_are_refused() {
        let update = |hover: RunHover| {
            let run = |style| Run { text: "r".into(), style, click: None, pointer: Vec::new(), hover: Some(hover.clone()), boxes: vec![RunBox::Anchor(7), inline_box(Some(hover.clone()))] };
            let mut tree = tree_of(&red(), |style| Node::Paragraph { style, runs: vec![run(style)], click: None });
            TreeSender::default().update(&mut tree, 0)
        };
        let good_hover = RunHover { keys: vec![1], styles: vec![StyleId(0)], within: Some(StyleId(0)) };
        let good = update(good_hover.clone()).expect("a style for each key").expect("a first screen");
        TreeStore::default().apply(good.clone()).expect("a client takes it");

        let too_many = MAX_SPAN_HOSTS + 1;
        for bad in [
            RunHover { keys: Vec::new(), ..good_hover.clone() },
            RunHover { keys: vec![1, 2], ..good_hover.clone() },
            RunHover { keys: vec![1; too_many], styles: vec![StyleId(0); too_many], within: None },
            RunHover { styles: vec![StyleId(99)], ..good_hover.clone() },
            RunHover { within: Some(StyleId(99)), ..good_hover.clone() },
        ] {
            let mut update = good.clone();
            let Node::Paragraph { runs, .. } = &mut update.nodes[0].0 else { panic!("the paragraph") };
            runs[0].hover = Some(bad.clone());
            assert!(TreeStore::default().apply(update).is_err(), "the store took {bad:?}");
            let mut update = good.clone();
            let Node::Paragraph { runs, .. } = &mut update.nodes[0].0 else { panic!("the paragraph") };
            runs[0].boxes = vec![inline_box(Some(bad.clone()))];
            assert!(TreeStore::default().apply(update).is_err(), "the store took {bad:?} in a box");
        }
        let mut update = good.clone();
        let Node::Paragraph { runs, .. } = &mut update.nodes[0].0 else { panic!("the paragraph") };
        runs[0].boxes = vec![RunBox::Anchor(1); MAX_RUN_BOXES + 1];
        assert!(TreeStore::default().apply(update).is_err(), "the store took more boxes than elements can nest");
    }

    #[test]
    fn every_variant_round_trips() {
        let (a, b) = (StyleId(0), StyleId(1));
        let image = Image { key: 3, width: 4, height: 5, style: a, click: Some(T) };
        let hover = Some(RunHover { keys: vec![9], styles: vec![a], within: Some(b) });
        let boxes = vec![RunBox::Anchor(4), inline_box(hover.clone())];
        let run = Run { text: "r".into(), style: b, click: Some(T), pointer: spans(&[(0, 1)]), hover, boxes };
        let select = Select { options: vec![("v".into(), "l".into())], selected: 0, choose: Some(T) };
        let nodes = [
            Node::Div { style: a, hover_style: Some(b), ancestor_hover_style: Some(a), hover_anchor: true, click: Some(T) },
            Node::Span { style: a, text: "olá".into() },
            Node::Paragraph { style: a, runs: vec![run], click: Some(T) },
            Node::Button {
                style: a,
                hover_style: Some(b),
                ancestor_hover_style: Some(a),
                hover_anchor: true,
                click: Some(T),
                select: Some(select),
            },
            Node::ScrollView { id: "s".into(), style: a },
            Node::TextInput {
                id: "i".into(),
                value: "v".into(),
                placeholder: "p".into(),
                multiline: true,
                auto_focus: true,
                focused_style: a,
                placeholder_style: b,
                style: a,
                change: Some(T),
                key_down: Some(T),
            },
            Node::Image(image.clone()),
            Node::Fragment,
            Node::Measured { layout: T },
            Node::Background { image },
            Node::Pointer { key: 7, kinds: 3, target: T },
            Node::Anchor { key: 7 },
        ];
        for node in nodes {
            assert_eq!(decode::<Node>(&encode(&node).unwrap()).unwrap(), node);
        }
    }

    #[test]
    fn a_builder_after_a_tree_gives_the_same_ids() {
        let styles = [Style::default(), red(), Style { translate_x: 3.0, ..red() }, Style { list_inside: true, ..red() }];
        let mut first = TreeBuilder::new();
        let ids: Vec<_> = styles.iter().map(|s| first.style(s)).collect();
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), 4, "styles that differ in any field are apart");
        let mut next = TreeBuilder::after(first.finish());
        for (style, id) in styles.iter().zip(&ids).rev() {
            assert_eq!(next.style(style), *id);
        }
    }

    #[test]
    fn a_builder_does_not_keep_styles_without_end() {
        let mut builder = TreeBuilder::new();
        for i in 0..MAX_KEPT_STYLES {
            builder.style(&Style { gap: i as f32, ..Style::default() });
        }
        assert!(TreeBuilder::after(builder.finish()).styles.list.is_empty());
        // A style that is not equal to itself is found by its encoding, and does not add one each time.
        let mut builder = TreeBuilder::new();
        let odd = Style { gap: f32::NAN, ..Style::default() };
        assert_eq!(builder.style(&odd), builder.style(&odd));
        assert_eq!(builder.styles.list.len(), 1);
    }

    #[test]
    fn a_cancelled_node_leaves_nothing() {
        let mut b = TreeBuilder::new();
        let style = b.style(&red());
        b.open();
        b.open();
        b.leaf(Node::Span { style, text: "gone".into() });
        b.cancel();
        b.leaf(Node::Span { style, text: "here".into() });
        b.close(box_of(style));
        let tree = b.finish();
        let nodes: Vec<_> = tree.nodes().collect();
        assert_eq!(nodes, [(&box_of(style), 1), (&Node::Span { style, text: "here".into() }, 0)]);
    }

    #[test]
    fn acts_round_trip_and_keep_their_limits() {
        let kinds = [
            ActKind::Click { x: 1.0, y: 2.0, width: 3.0, height: 4.0 },
            ActKind::Change(TextEdit { at: Some(u32::MAX), removed: u32::MAX, inserted: "a".repeat(MAX_CHANGE_BYTES) }),
            ActKind::KeyDown("Enter".into()),
            ActKind::Choose { index: 3, value: "c".repeat(MAX_CHANGE_BYTES) },
            ActKind::Pointer { kind: PointerKind::Move, x: 1.5, y: -2.0, target: 8 },
            ActKind::Layout { x: 1.0, y: 2.0, width: 3.0, height: 4.0, padding: [1.0; 4], border: [0.0; 4] },
        ];
        for kind in kinds {
            let act = Act { target: T, frame: 2, seq: 3, kind };
            let bytes = encode(&act).unwrap();
            assert!(bytes.len() <= crate::MAX_CLIENT_MESSAGE_BYTES);
            assert_eq!(decode::<Act>(&bytes).unwrap(), act);
        }
        let bad = [
            ActKind::Change(TextEdit { at: None, removed: 0, inserted: "a".repeat(MAX_CHANGE_BYTES + 1) }),
            ActKind::Choose { index: 0, value: "a".repeat(MAX_CHANGE_BYTES + 1) },
            ActKind::KeyDown("a".repeat(MAX_KEY_BYTES + 1)),
            ActKind::Pointer { kind: PointerKind::Move, x: f32::NAN, y: 0.0, target: 8 },
            ActKind::Layout { x: 0.0, y: 0.0, width: 0.0, height: 0.0, padding: [f32::INFINITY; 4], border: [0.0; 4] },
        ];
        for kind in bad {
            let bytes = encode(&Act { target: T, frame: 0, seq: 0, kind }).unwrap();
            assert!(decode::<Act>(&bytes).is_err());
        }
    }

    /// All that a store holds, in a form to compare: the nodes, each with its parent, depth and children, and the uses of the
    /// styles.
    #[allow(clippy::type_complexity)]
    fn contents(store: &TreeStore) -> (BTreeMap<NodeId, (Node, NodeId, u32, Vec<NodeId>)>, BTreeMap<u32, u32>, Weight, [u32; 2]) {
        let node = |entry: &Entry| (entry.node.clone(), entry.parent, entry.depth, entry.children.clone());
        (
            store.nodes.iter().map(|(id, entry)| (*id, node(entry))).collect(),
            store.styles.iter().map(|(id, held)| (id.0, held.uses)).collect(),
            store.weight,
            [store.last_node, store.last_style],
        )
    }

    /// The nodes of the store in the order of a `Tree`, with their ids and how many children they have.
    fn walk(store: &TreeStore) -> Vec<(NodeId, usize)> {
        let mut out = Vec::new();
        let mut pending = vec![store.root().expect("a screen")];
        while let Some(id) = pending.pop() {
            let children = store.children(id);
            assert!(children.iter().all(|child| store.parent(*child) == Some(id)));
            out.push((id, children.len()));
            pending.extend(children.iter().rev());
        }
        out
    }

    /// Checks that the store's screen is `tree`, that it holds nothing else, and that the counts it keeps are those of a store
    /// that gets the tree whole. The ids the sender knows are those of the store.
    fn assert_shows(sender: &TreeSender, store: &TreeStore, tree: &Tree) {
        let held = walk(store);
        assert_eq!((held.len(), held.len()), (tree.nodes().len(), store.len()));
        assert_eq!(held.iter().map(|(id, _)| *id).collect::<Vec<_>>(), sender.sent[1..].iter().map(|s| s.id).collect::<Vec<_>>());
        for ((id, children), (built, built_children)) in held.iter().zip(tree.nodes()) {
            let (mut held, mut built) = (store.node(*id).unwrap().clone(), built.clone());
            let (mut held_styles, mut built_styles) = (Vec::new(), Vec::new());
            held.for_each_style_mut(|id| held_styles.push(store.style(std::mem::replace(id, StyleId(0))).unwrap().clone()));
            built.for_each_style_mut(|id| built_styles.push(tree.style(std::mem::replace(id, StyleId(0))).unwrap().clone()));
            assert_eq!((*children, held, held_styles), (built_children, built, built_styles));
        }
        let mut whole = TreeStore::default();
        whole.apply(TreeSender::default().update(&mut tree.clone(), 0).unwrap().unwrap()).unwrap();
        assert_eq!(whole.weight, store.weight);
        let uses = |store: &TreeStore| {
            let mut uses: Vec<u32> = store.styles.values().map(|held| held.uses).collect();
            uses.sort();
            uses
        };
        assert_eq!(uses(&whole), uses(store));
        assert_eq!(sender.ids.values().collect::<HashSet<_>>(), store.styles.keys().collect::<HashSet<_>>());
        let depths = |store: &TreeStore| walk(store).iter().map(|(id, _)| store.nodes[id].depth).collect::<Vec<_>>();
        assert_eq!(depths(&whole), depths(store));
    }

    /// Sends `tree` through the wire format, if there is anything to send, and checks what the client has then.
    fn send(sender: &mut TreeSender, store: &mut TreeStore, tree: &Tree) -> Option<TreeUpdate> {
        let update = sender.update(&mut tree.clone(), 0).unwrap();
        if let Some(update) = &update {
            let back: TreeUpdate = decode(&encode(update).unwrap()).unwrap();
            assert_eq!(back, *update);
            store.apply(back).unwrap();
        }
        assert_shows(sender, store, tree);
        update
    }

    /// A column of rows of a span each, with the texts of `rows`.
    fn rows_tree<S: ToString>(rows: impl IntoIterator<Item = S>) -> Tree {
        let mut b = TreeBuilder::new();
        let (outer, row, label) = (b.style(&Style::default()), b.style(&red()), b.style(&Style { gap: 2.0, ..Style::default() }));
        b.open();
        for text in rows {
            b.open();
            b.leaf(Node::Span { style: label, text: text.to_string() });
            b.close(box_of(row));
        }
        b.close(box_of(outer));
        b.finish()
    }

    #[test]
    fn a_changed_leaf_sends_itself_alone() {
        let (mut sender, mut store) = (TreeSender::default(), TreeStore::default());
        let first = rows_tree(0..3000);
        assert_eq!(send(&mut sender, &mut store, &first).unwrap().nodes.len(), 6001);
        let second = rows_tree((0..3000).map(|i| if i == 1500 { -1 } else { i }));
        let update = send(&mut sender, &mut store, &second).unwrap();
        assert!(matches!(update.ops.as_slice(), [Op::Content { node: Node::Span { .. }, .. }]), "{:?}", update.ops);
        assert_eq!((update.nodes.len(), update.styles.len()), (0, 0));
        assert!(encode(&update).unwrap().len() < 20);
        assert!(send(&mut sender, &mut store, &second).is_none(), "the same screen is not sent again");
    }

    #[test]
    fn a_list_that_changes_sends_what_came_and_what_moved() {
        // The rows before and after, then the most nodes and operations the update may take.
        let cases: [(&[usize], &[usize], usize, usize); 8] = [
            (&[1, 2, 3, 4], &[1, 2, 9, 3, 4], 2, 1),
            (&[1, 2, 3, 4], &[1, 4], 0, 1),
            (&[1, 2, 3, 4], &[4, 1, 2, 3], 0, 2),
            (&[1, 2, 3, 4], &[2, 3, 4, 1], 0, 2),
            (&[1, 2, 3, 4, 5], &[5, 4, 3, 2, 1], 0, 4),
            (&[1, 2, 3], &[], 0, 1),
            (&[], &[1, 2, 3], 6, 1),
            (&[1, 2, 3, 4, 5, 6], &[7, 1, 3, 6, 4, 5], 0, 5),
        ];
        for (before, after, nodes, ops) in cases {
            let (mut sender, mut store) = (TreeSender::default(), TreeStore::default());
            send(&mut sender, &mut store, &rows_tree(before));
            let update = send(&mut sender, &mut store, &rows_tree(after)).unwrap();
            assert!(update.nodes.len() <= nodes && update.ops.len() <= ops, "{before:?} to {after:?}: {update:?}");
        }
    }

    #[test]
    fn a_long_list_in_another_order_is_one_change_and_sends_no_row() {
        let (mut sender, mut store) = (TreeSender::default(), TreeStore::default());
        let (mut rng, mut rows) = (Rng(5), (0..2000).collect::<Vec<usize>>());
        send(&mut sender, &mut store, &rows_tree(&rows));
        (1..rows.len()).for_each(|at| rows.swap(at, rng.below(at + 1)));
        let update = send(&mut sender, &mut store, &rows_tree(&rows)).unwrap();
        assert_eq!((update.nodes.len(), update.ops.len()), (0, 1));
    }

    #[test]
    fn a_scroll_goes_with_a_screen_that_did_not_change() {
        let (mut sender, mut store) = (TreeSender::default(), TreeStore::default());
        let tree = rows_tree(["row", "row"]);
        send(&mut sender, &mut store, &tree);
        let scrolls = vec![
            Scroll { seq: 1, key: 4, action: ScrollAction::To { top: Some(9.5), left: None } },
            Scroll { seq: 2, key: 0, action: ScrollAction::IntoView { block: ScrollAlign::End, inline: ScrollAlign::Nearest } },
        ];
        assert!(sender.scroll(0, Vec::new()).is_none());
        for update in [
            sender.update_and_scroll(&mut tree.clone(), 0, scrolls.clone()).unwrap().expect("the scrolls"),
            sender.scroll(0, scrolls.clone()).expect("the scrolls"),
        ] {
            let back: TreeUpdate = decode(&encode(&update).unwrap()).unwrap();
            assert_eq!((back.nodes.len(), back.ops.len(), &back.scrolls), (0, 0, &scrolls));
            store.apply(back).unwrap();
            assert_shows(&sender, &store, &tree);
        }
        let update = sender.scroll(0, scrolls.clone()).unwrap();
        let refused = |scrolls| decode::<TreeUpdate>(&encode(&TreeUpdate { scrolls, ..update.clone() }).unwrap()).is_err();
        assert!(refused(vec![Scroll { seq: 1, key: 4, action: ScrollAction::To { top: Some(f32::NAN), left: None } }]));
        assert!(refused(vec![Scroll { seq: 1, key: 4, action: ScrollAction::To { top: None, left: Some(f32::INFINITY) } }]));
        assert!(refused(vec![scrolls[0]; MAX_UPDATE_SCROLLS + 1]));
    }

    #[test]
    fn a_style_no_node_uses_is_dropped_on_both_ends() {
        let (mut sender, mut store) = (TreeSender::default(), TreeStore::default());
        for n in 0..100 {
            // A style of each screen, as an animation makes one each frame.
            let tree = tree_of(&Style { gap: n as f32, ..Style::default() }, |style| Node::Span { style, text: "x".into() });
            assert_eq!(send(&mut sender, &mut store, &tree).unwrap().styles.len(), 1);
            assert_eq!((store.len(), store.styles.len(), sender.ids.len()), (1, 1, 1));
        }
    }

    #[test]
    fn a_reset_sends_everything_again_to_a_new_or_old_client() {
        let (mut sender, mut old) = (TreeSender::default(), TreeStore::default());
        let tree = rows_tree(0..5);
        send(&mut sender, &mut old, &tree).unwrap();
        for mut store in [TreeStore::default(), old] {
            sender.reset();
            let update = send(&mut sender, &mut store, &tree).unwrap();
            assert!(update.reset && store.take_changes().all);
            assert_eq!((update.nodes.len(), update.styles.len()), (11, 3));
        }
    }

    #[test]
    fn a_store_says_what_changed() {
        let (mut sender, mut store) = (TreeSender::default(), TreeStore::default());
        send(&mut sender, &mut store, &rows_tree(0..5));
        assert!(store.take_changes().all);
        let root = store.root().unwrap();
        let label = store.children(store.children(root)[4])[0];
        send(&mut sender, &mut store, &rows_tree([0, 1, 2, 3, 7]));
        send(&mut sender, &mut store, &rows_tree([0, 2, 3, 7]));
        let changes = store.take_changes();
        assert_eq!((changes.all, changes.content, changes.children), (false, vec![label], vec![root]));
        // Changes that nobody takes do not pile up.
        for n in 0..100 {
            send(&mut sender, &mut store, &rows_tree([n]));
        }
        let changes = store.take_changes();
        assert!(changes.all && changes.content.len() + changes.children.len() <= store.nodes.len());
    }

    /// xorshift64*: the same numbers on every run.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % n
        }
    }

    #[derive(Clone)]
    enum Model {
        Leaf { style: usize, text: usize },
        Box { style: usize, hover: Option<usize>, children: Vec<Model> },
        Wrap { key: u64, child: Box<Model> },
    }

    impl Model {
        fn random(rng: &mut Rng, depth: usize) -> Model {
            if depth == 0 || rng.below(4) == 0 {
                return Model::Leaf { style: rng.below(6), text: rng.below(20) };
            }
            if rng.below(6) == 0 {
                return Model::Wrap { key: rng.below(9) as u64, child: Box::new(Model::random(rng, depth - 1)) };
            }
            let children = (0..rng.below(5)).map(|_| Model::random(rng, depth - 1)).collect();
            Model::Box { style: rng.below(6), hover: (rng.below(3) == 0).then(|| rng.below(40)), children }
        }

        fn mutate(&mut self, rng: &mut Rng) {
            match self {
                Model::Wrap { child, .. } if rng.below(4) != 0 => child.mutate(rng),
                Model::Wrap { key, .. } => *key += 1,
                Model::Box { children, .. } if !children.is_empty() && rng.below(4) != 0 => {
                    let at = rng.below(children.len());
                    match rng.below(12) {
                        0 => {
                            children.remove(at);
                        }
                        1 => children.insert(at, children[at].clone()),
                        2 => children.swap(at, 0),
                        3 => children.rotate_left(at),
                        _ => children[at].mutate(rng),
                    }
                }
                _ if rng.below(2) == 0 => *self = Model::random(rng, 3),
                Model::Leaf { style, .. } => *style = rng.below(40),
                Model::Box { children, .. } => children.push(Model::random(rng, 2)),
            }
        }

        fn build(&self, b: &mut TreeBuilder) {
            let style = |b: &mut TreeBuilder, n: usize| {
                let background_image = (n % 5 == 0).then(|| format!("{n}.png"));
                let before_style =
                    (n % 7 == 0).then(|| Box::new(Style { background_image: Some("before.png".into()), ..red() }));
                b.style(&Style { gap: n as f32, background_image, before_style, ..Style::default() })
            };
            match self {
                Model::Leaf { style: s, text } => {
                    let style = style(b, *s);
                    b.leaf(Node::Span { style, text: text.to_string() });
                }
                Model::Box { style: s, hover, children } => {
                    b.open();
                    children.iter().for_each(|c| c.build(b));
                    let (style, hover_style) = (style(b, *s), hover.map(|h| style(b, h)));
                    b.close(Node::Div { style, hover_style, ancestor_hover_style: None, hover_anchor: false, click: None });
                }
                Model::Wrap { key, child } => {
                    b.open();
                    child.build(b);
                    b.close(Node::Anchor { key: *key });
                }
            }
        }

        fn tree(&self) -> Tree {
            let mut b = TreeBuilder::new();
            self.build(&mut b);
            b.finish()
        }
    }

    #[test]
    fn a_store_follows_hundreds_of_changing_screens() {
        for seed in 1..=6 {
            let mut rng = Rng(seed);
            let (mut sender, mut store) = (TreeSender::default(), TreeStore::default());
            let mut models = vec![Model::random(&mut rng, 6)];
            for step in 0..400 {
                let mut model = models.last().unwrap().clone();
                match rng.below(12) {
                    0 => model = models[models.len() - 1 - rng.below(models.len().min(20))].clone(),
                    1 => {}
                    _ => (0..=rng.below(3)).for_each(|_| model.mutate(&mut rng)),
                }
                if step % 97 == 96 {
                    sender.reset();
                    store = TreeStore::default();
                }
                send(&mut sender, &mut store, &model.tree());
                models.push(model);
            }
        }
    }

    /// The list that the kept children and the splices make is the new one, for lists of any kind.
    #[test]
    fn lists_follow_any_change_of_order() {
        let mut rng = Rng(3);
        let (mut sender, mut store) = (TreeSender::default(), TreeStore::default());
        let mut list: Vec<usize> = (0..60).collect();
        for step in 0..600 {
            match rng.below(5) {
                0 => list = (0..rng.below(120)).map(|_| rng.below(80)).collect(),
                1 => {
                    let at = rng.below(list.len() + 1);
                    list.insert(at, step + 1000);
                }
                2 if !list.is_empty() => {
                    let at = rng.below(list.len());
                    list.remove(at);
                }
                3 if !list.is_empty() => {
                    let (a, b) = (rng.below(list.len()), rng.below(list.len()));
                    list.swap(a, b);
                }
                _ => list.reverse(),
            }
            send(&mut sender, &mut store, &rows_tree(&list));
        }
    }

    fn span() -> Node {
        Node::Span { style: StyleId(1), text: String::new() }
    }

    /// An update after the first, with the styles of the ids `styles`.
    fn update(styles: &[u32], nodes: Vec<(Node, u32)>, ops: Vec<Op>) -> TreeUpdate {
        let styles = styles.iter().map(|id| (StyleId(*id), Style::default())).collect();
        TreeUpdate { seq: 2, reset: false, acked: 0, styles, nodes, ops, scrolls: Vec::new() }
    }

    fn splice(parent: u32, at: u32, remove: u32, insert: Vec<Insert>) -> Op {
        Op::Splice { parent: NodeId(parent), at, remove, insert }
    }

    fn content(id: u32, node: Node) -> Op {
        Op::Content { id: NodeId(id), node }
    }

    #[test]
    fn a_bad_update_is_refused_and_changes_nothing() {
        use Insert::{Moved, New};
        // A box (1) with a span (2), a wrapper (3) of a span (4), and a box (5) with a span (6).
        let mut store = TreeStore::default();
        let (block, wrap) = (|| box_of(StyleId(1)), || Node::Anchor { key: 1 });
        let nodes = vec![(block(), 3), (span(), 0), (wrap(), 1), (span(), 0), (block(), 1), (span(), 0)];
        store.apply(TreeUpdate { seq: 1, ..update(&[1], nodes, vec![splice(0, 0, 0, vec![New(1)])]) }).unwrap();
        store.take_changes();
        let before = contents(&store);
        let chain = |levels: u32| (0..levels).map(|at| (Node::Fragment, u32::from(at + 1 < levels))).collect::<Vec<_>>();
        let heavy = Style { background_image: Some("x".repeat(1 << 20)), ..Style::default() };
        let spans = |count| vec![(span(), 0); count];
        let cases = [
            ("nothing", update(&[], vec![], vec![])),
            ("content of an unknown node", update(&[], vec![], vec![content(9, span())])),
            ("content of the top", update(&[], vec![], vec![content(0, block())])),
            ("a leaf in place of a box with a child", update(&[], vec![], vec![content(5, span())])),
            ("a wrapper in place of a box with three", update(&[], vec![], vec![content(1, wrap())])),
            ("a style that nobody sent", update(&[], vec![], vec![content(2, Node::Span { style: StyleId(7), text: String::new() })])),
            ("a style that nothing uses", update(&[2], vec![], vec![content(2, span())])),
            ("a style sent twice", update(&[1], vec![], vec![content(2, span())])),
            ("children of an unknown node", update(&[], spans(1), vec![splice(9, 0, 0, vec![New(1)])])),
            ("children of a leaf", update(&[], spans(1), vec![splice(2, 0, 0, vec![New(1)])])),
            ("a second child of a wrapper", update(&[], spans(1), vec![splice(3, 0, 0, vec![New(1)])])),
            ("a wrapper left empty", update(&[], vec![], vec![splice(3, 0, 1, vec![])])),
            ("a screen left empty", update(&[], vec![], vec![splice(0, 0, 1, vec![])])),
            ("two roots", update(&[], spans(1), vec![splice(0, 0, 0, vec![New(1)])])),
            ("a position past the end", update(&[], spans(1), vec![splice(1, 4, 0, vec![New(1)])])),
            ("more removed than there are", update(&[], vec![], vec![splice(1, 1, 3, vec![])])),
            ("a removal that wraps around", update(&[], vec![], vec![splice(1, 1, u32::MAX, vec![])])),
            ("a move of a node in its place", update(&[], vec![], vec![splice(1, 0, 0, vec![Moved(NodeId(2))])])),
            ("a move of an unknown node", update(&[], vec![], vec![splice(1, 0, 0, vec![Moved(NodeId(77))])])),
            ("a move twice", update(&[], vec![], vec![splice(1, 0, 1, vec![Moved(NodeId(2)), Moved(NodeId(2))])])),
            ("a move to another parent", update(&[], vec![], vec![splice(1, 0, 1, vec![]), splice(5, 0, 0, vec![Moved(NodeId(2))])])),
            // A cycle takes a node put under one of its own.
            ("a move into itself", update(&[], vec![], vec![splice(1, 2, 1, vec![]), splice(5, 0, 0, vec![Moved(NodeId(5))])])),
            ("fewer nodes than named", update(&[], spans(1), vec![splice(1, 0, 0, vec![New(2)])])),
            ("fewer children than said", update(&[], vec![(block(), 2), (span(), 0)], vec![splice(1, 0, 0, vec![New(1)])])),
            ("nodes that go nowhere", update(&[], spans(2), vec![splice(1, 0, 0, vec![New(1)])])),
            ("a new leaf with a child", update(&[], vec![(span(), 1), (span(), 0)], vec![splice(1, 0, 0, vec![New(1)])])),
            ("a new wrapper without one", update(&[], vec![(wrap(), 0)], vec![splice(1, 0, 0, vec![New(1)])])),
            ("too deep", update(&[], chain(MAX_TREE_DEPTH), vec![splice(1, 0, 0, vec![New(1)])])),
            ("too many children", update(&[], spans(MAX_CHILDREN), vec![splice(5, 0, 0, vec![New(MAX_CHILDREN as u32)])])),
            ("too heavy", {
                let nodes = (0..300).map(|_| (Node::Span { style: StyleId(2), text: String::new() }, 0)).collect();
                TreeUpdate { styles: vec![(StyleId(2), heavy)], ..update(&[], nodes, vec![splice(5, 0, 0, vec![New(300)])]) }
            }),
            ("too much work", {
                let mut ops = vec![splice(5, 0, 0, vec![New(60_000)])];
                ops.extend((0..1000).map(|_| splice(5, 0, 1, vec![Moved(NodeId(7))])));
                update(&[], vec![(Node::Fragment, 0); 60_000], ops)
            }),
        ];
        for (name, bad) in cases {
            assert!(matches!(store.apply(bad.clone()), Err(WireError::BadTree(_))), "{name}");
            // The same after changes that are right, which go back too.
            let mut late = bad.clone();
            let mut first = vec![
                content(2, Node::Span { style: StyleId(1), text: "new".into() }),
                splice(1, 0, 3, vec![Moved(NodeId(5)), Moved(NodeId(2)), Moved(NodeId(3))]),
                splice(1, 0, 3, vec![Moved(NodeId(2)), Moved(NodeId(3)), Moved(NodeId(5))]),
            ];
            first.append(&mut late.ops);
            late.ops = first;
            assert!(name == "nothing" || store.apply(late).is_err(), "{name}, late");
            assert!(store.apply(TreeUpdate { reset: true, ..bad }).is_err(), "{name}, with a reset");
            assert!(contents(&store) == before && store.seq() == 1, "{name}");
            let changes = store.take_changes();
            assert!(!changes.all && changes.content.is_empty() && changes.children.is_empty(), "{name}");
        }
        let skipped = TreeUpdate { seq: 3, ..update(&[], vec![], vec![content(2, span())]) };
        assert_eq!(store.apply(skipped), Err(WireError::OutOfOrder { expected: 2, got: 3 }));
        store.apply(update(&[], chain(MAX_TREE_DEPTH - 1), vec![splice(1, 0, 0, vec![New(1)])])).unwrap();
    }

    /// The limits are of the tree an update ends in, and not of what it goes through.
    #[test]
    fn a_full_tree_may_change_into_another() {
        let (mut sender, mut store) = (TreeSender::default(), TreeStore::default());
        let full = |from: usize| rows_tree(from..from + 38_000);
        send(&mut sender, &mut store, &full(0));
        assert!(store.weight().1 > MAX_TREE_BYTES * 9 / 10);
        let update = send(&mut sender, &mut store, &full(100_000)).unwrap();
        assert!(update.ops.len() >= 38_000);
        let nodes = vec![(Node::Fragment, 1), (Node::Span { style: update_style(&store), text: "x".into() }, 0)];
        let swap = TreeUpdate { seq: store.seq() + 1, ..update_with(nodes, vec![splice(0, 0, 1, vec![Insert::New(1)])]) };
        store.apply(swap).unwrap();
        assert_eq!((store.len(), store.styles.len()), (2, 1));
    }

    fn update_with(nodes: Vec<(Node, u32)>, ops: Vec<Op>) -> TreeUpdate {
        update(&[], nodes, ops)
    }

    fn update_style(store: &TreeStore) -> StyleId {
        *store.styles.keys().next().expect("a style")
    }

    #[test]
    fn a_tree_over_the_limits_is_not_sent() {
        let (mut sender, mut store) = (TreeSender::default(), TreeStore::default());
        let shown = rows_tree(0..2);
        send(&mut sender, &mut store, &shown).unwrap();
        let nested = |levels: u32| {
            let mut b = TreeBuilder::new();
            let style = b.style(&Style::default());
            (1..levels).for_each(|_| b.open());
            b.leaf(Node::Span { style, text: "x".into() });
            (1..levels).for_each(|_| b.close(box_of(style)));
            b.finish()
        };
        let huge = Style { grid_template_areas: vec![vec!["a".repeat(MAX_STYLE_BYTES)]], ..red() };
        let areas = Style { grid_template_areas: vec![vec![String::new(); 100]; 20], ..Style::default() };
        let mut heavy = TreeBuilder::new();
        let style = heavy.style(&areas);
        heavy.open();
        (0..30_000).for_each(|_| heavy.leaf(Node::Span { style, text: "x".into() }));
        heavy.close(Node::Fragment);
        let bad = [
            (nested(MAX_TREE_DEPTH + 1), "a tree too deep"),
            (tree_of(&huge, box_of), "a style too large"),
            (tree_of(&nested_style(MAX_STYLE_LEVELS + 1), box_of), "a style too large"),
            (TreeBuilder::new().finish(), "a tree without one root"),
            (heavy.finish(), "a tree too large"),
            (tree_of(&red(), |_| Node::Anchor { key: 1 }), "a node that wraps one child, without it or with more"),
        ];
        for (tree, why) in bad {
            assert_eq!(sender.update(&mut tree.clone(), 0), Err(WireError::BadTree(why)));
            assert_shows(&sender, &store, &shown);
        }
        send(&mut sender, &mut store, &nested(MAX_TREE_DEPTH)).unwrap();
    }

    /// A style with `levels` of `before_style`, the innermost one included.
    fn nested_style(levels: usize) -> Style {
        let mut style = Style { background_image: Some("data:x".repeat(2000)), ..Style::default() };
        for _ in 1..levels {
            style = Style { before_style: Some(Box::new(style)), ..Style::default() };
        }
        style
    }

    #[test]
    fn hostile_bytes_are_errors_and_never_a_crash() {
        let whole = |styles| TreeUpdate { styles, reset: true, ..update(&[], vec![(span(), 0)], vec![splice(0, 0, 0, vec![Insert::New(1)])]) };
        let deep = |levels| encode(&whole(vec![(StyleId(1), nested_style(levels))])).unwrap();
        // The deepest style the byte limit lets through decodes on a test thread; a deeper one is refused by its size.
        let one = wire_styles::strip(&Style::default()).0;
        let one = postcard::to_allocvec(&one).unwrap().len();
        let bare = wire_styles::strip(&nested_style(MAX_STYLE_BYTES / one)).0;
        assert_eq!(postcard::from_bytes::<Style>(&postcard::to_allocvec(&bare).unwrap()).unwrap(), bare);
        let fits = MAX_STYLE_LEVELS.min(MAX_STYLE_BYTES / one);
        assert_eq!(decode::<TreeUpdate>(&deep(fits)).unwrap().styles[0].1, nested_style(fits));
        assert!(decode::<TreeUpdate>(&deep(500)).is_err());

        let refused = |update: TreeUpdate| decode::<TreeUpdate>(&encode(&update).unwrap()).is_err();
        assert!(refused(update(&[], vec![(Node::Fragment, 0); MAX_UPDATE_NODES + 1], vec![])));
        assert!(refused(update(&[], vec![], vec![splice(0, 0, 0, vec![]); MAX_UPDATE_OPS + 1])));
        assert!(refused(update(&[], vec![], vec![splice(0, 0, 0, vec![Insert::New(1); MAX_CHILDREN + 1])])));
        // A splice that says it has 2^32 - 1 children, with none behind it.
        assert!(decode::<Op>(&[1, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F]).is_err());

        // A screen, then the update to the next one: what bytes that were changed on the way do to a store that holds it.
        let mut rng = Rng(7);
        let mut sender = TreeSender::default();
        let mut model = Model::random(&mut rng, 5);
        let first = sender.update(&mut model.tree(), 0).unwrap().unwrap();
        (0..12).for_each(|_| model.mutate(&mut rng));
        let second = sender.update(&mut model.tree(), 0).unwrap().unwrap();
        let mut held = TreeStore::default();
        held.apply(first.clone()).unwrap();
        for bytes in [encode(&first).unwrap(), encode(&second).unwrap()] {
            for end in 0..bytes.len() {
                assert!(decode::<TreeUpdate>(&bytes[..end]).is_err(), "cut at {end}");
            }
            for _ in 0..20_000 {
                let mut bad = bytes.clone();
                for _ in 0..=rng.below(3) {
                    let at = rng.below(bad.len());
                    bad[at] = rng.below(256) as u8;
                }
                if let Ok(update) = decode::<TreeUpdate>(&bad) {
                    let before = contents(&held);
                    if held.apply(update).is_err() {
                        assert!(contents(&held) == before, "a refused update left something");
                    } else {
                        assert_eq!(walk(&held).len(), held.len());
                        held = TreeStore::default();
                        held.apply(first.clone()).unwrap();
                    }
                }
            }
        }
    }

    /// Times the server's work for a frame. Run it in release:
    /// `cargo test -p ract-remote --release measure -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn measure_building_and_sending_a_screen() {
        use std::hint::black_box;
        use std::time::{Duration, Instant};

        use aura_layout::{Align, DisplayMode, Edges, FlexDir, Val};

        // Forty styles with the fields an app commonly sets.
        let styles: Vec<Style> = (0..40)
            .map(|i| Style {
                display: DisplayMode::Flex,
                flex_direction: FlexDir::Row,
                align_items: Align::Center,
                gap: 8.0,
                width: Val::Percent(100.0),
                padding: Edges::xy(Val::Px(12.0), Val::Px(i as f32)),
                background_color: Color::rgba(i * 6, 40, 40, 1.0),
                border_radius: 6.0,
                border_width: 1.0,
                font_size: 14.0,
                ..Style::default()
            })
            .collect();
        // Rows of seven nodes: a row holds two spans, a button with its span, and a cell with its span.
        let build = |rows: usize, changed: usize| {
            let mut b = TreeBuilder::new();
            b.open();
            for i in 0..rows {
                let leaf = |b: &mut TreeBuilder, n: usize, text: String| {
                    let style = b.style(&styles[(i + n) % styles.len()]);
                    b.leaf(Node::Span { style, text });
                };
                b.open();
                leaf(&mut b, 0, format!("Item number {i}"));
                leaf(&mut b, 1, if i == changed { "edited".into() } else { format!("detail of {i}") });
                b.open();
                leaf(&mut b, 2, format!("Open {i}"));
                let (style, hover) = (b.style(&styles[(i + 4) % 40]), b.style(&styles[(i + 5) % 40]));
                b.close(Node::Button {
                    style,
                    hover_style: Some(hover),
                    ancestor_hover_style: None,
                    hover_anchor: false,
                    click: Some(Target(i as u64)),
                    select: None,
                });
                b.open();
                leaf(&mut b, 3, format!("{}.00", i * 7));
                let style = b.style(&styles[(i + 6) % 40]);
                b.close(box_of(style));
                let style = b.style(&styles[i % 40]);
                b.close(box_of(style));
            }
            let style = b.style(&styles[0]);
            b.close(box_of(style));
            b.finish()
        };
        let median = |mut times: Vec<Duration>| {
            times.sort();
            times[times.len() / 2]
        };
        for nodes in [5_000, 50_000] {
            let rows = nodes / 7;
            let (mut builds, mut firsts, mut nexts) = (Vec::new(), Vec::new(), Vec::new());
            let (mut first_len, mut next_len) = (0, 0);
            for round in 0..15 {
                let mut sender = TreeSender::default();
                let start = Instant::now();
                let mut tree = black_box(build(rows, usize::MAX));
                builds.push(start.elapsed());
                let start = Instant::now();
                let first = sender.update(&mut tree, 0).unwrap().unwrap();
                firsts.push(start.elapsed());
                first_len = encode(&first).unwrap().len();
                let mut changed = build(rows, round);
                let start = Instant::now();
                let next = sender.update(&mut changed, 0).unwrap().unwrap();
                nexts.push(start.elapsed());
                next_len = encode(&next).unwrap().len();
                assert_eq!((next.nodes.len(), next.ops.len()), (0, 1));
            }
            println!(
                "{} nodes: build {:?}, first update {:?} and {first_len} bytes, one leaf changed {:?} and {next_len} bytes",
                rows * 7 + 1,
                median(builds),
                median(firsts),
                median(nexts),
            );
        }
    }
}
