//! The screen's tree on the wire (`docs/REMOTE.md`, part A): the server sends the `Element` tree without its closures, and
//! the client rebuilds it and runs the engine itself. This module has the types only, with no socket and no engine.
//!
//! A node is addressed by the hash of its content, its children included (`NodeHash`), so an update carries only the nodes
//! the client does not hold: a changed leaf travels with its ancestors, and a subtree that repeats travels once. Styles go
//! once each, in a table of the connection (`StyleId`); a node's hash takes the content of its styles, not their ids, so it
//! is the same on every connection.
//!
//! # Limits
//!
//! The server checks each screen before it sends it, and the client again before it builds it. A screen over a limit ends
//! the session, with the limit named to the client and in the server's log, though the same app runs in the other modes:
//!
//! | What | Limit |
//! |---|---|
//! | nodes, paragraph runs, elements around pointer spans and select options, repeats included | `MAX_TREE_ITEMS`, 200 000 |
//! | memory of the built elements (at least 3 KiB each, so about 80 000 of them) | `MAX_TREE_BYTES`, 256 MiB |
//! | levels | `MAX_TREE_DEPTH`, 512 |
//! | children of a node, runs of a paragraph, pointer spans of a run, options of a select | `MAX_CHILDREN`, 65 536 |
//! | elements around one pointer span | `MAX_TREE_DEPTH`, 512 |
//! | encoding of a style, image URLs apart | `MAX_STYLE_BYTES`, 16 KiB |
//! | `before_style` levels of a style | `MAX_STYLE_LEVELS`, 64 |
//! | new styles of an update | `MAX_UPDATE_STYLES`, 65 536 |
//! | scrolls of an update, past which the oldest are dropped | `MAX_UPDATE_SCROLLS`, 1024 |
//!
//! The pointer spans of a run are in order, apart from each other, not empty, within its text and on its character
//! boundaries, each with an element around it. A tree that says otherwise is refused.
//!
//! From the client, a text inserted by one act is at most `MAX_CHANGE_BYTES` (60 KiB; a longer paste goes in several acts),
//! and so is the value of an option chosen; a key name is at most `MAX_KEY_BYTES`.
//!
//! The largest screens of the six reference apps have under 600 items, 2 MiB and styles of 400 bytes.

use std::collections::{HashMap, HashSet, VecDeque};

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
/// How many of the last roots both ends keep the nodes of. A screen that goes back to one of them costs no node.
pub const RETAINED_ROOTS: usize = 8;
/// The most levels of a tree. The client builds and walks its elements by recursion.
pub const MAX_TREE_DEPTH: u32 = 512;
/// The most nodes, runs and options of a built tree, and the most bytes of memory it takes. A repeated subtree, and each use
/// of a style, counts each time, as the client builds a copy of it, so a few shared nodes cannot stand for a tree too large
/// to build. The heaviest screen of the six reference apps is far below both.
pub const MAX_TREE_ITEMS: u64 = 200_000;
pub const MAX_TREE_BYTES: u64 = 256 * 1024 * 1024;
/// What each part of a built tree weighs in `MAX_TREE_BYTES` before its texts and lists. They are fixed, and at least the
/// sizes of the types in a 64-bit process, so that both ends count the same whatever they were built for. `ract-client`
/// checks those of `aura_core` when it is compiled.
pub const STYLE_BYTES: u64 = 1024;
pub const ELEMENT_BYTES: u64 = 3 * STYLE_BYTES + 256;
pub const RUN_BYTES: u64 = STYLE_BYTES + 64;
/// A pointer span of a run, and each element around it with the closure the client makes for it.
pub const SPAN_BYTES: u64 = 96;
pub const HOST_BYTES: u64 = 192;
const MAX_SPAN_HOSTS: usize = MAX_TREE_DEPTH as usize;
const OPTION_BYTES: u64 = 64;
/// What the allocator adds to a block, at most.
const BLOCK_BYTES: u64 = 32;
const _: () = assert!(size_of::<Style>() as u64 <= STYLE_BYTES);
/// The most nodes and styles of one update.
pub const MAX_UPDATE_NODES: usize = MAX_TREE_ITEMS as usize;
pub const MAX_UPDATE_STYLES: usize = 65_536;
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

/// The address of a node: the first 128 bits of the SHA-256 of its content. SHA-256 is the digest this crate already uses
/// (`Digest`), it gives the same value in every process and on every machine, and the CPU computes it where it can.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NodeHash(pub [u8; 16]);

impl NodeHash {
    fn of(bytes: &[u8]) -> Self {
        let mut out = [0; 16];
        out.copy_from_slice(&content_digest(bytes)[..16]);
        NodeHash(out)
    }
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub text: String,
    pub style: StyleId,
    pub click: Option<Target>,
    #[serde(deserialize_with = "bounded::<_, _, MAX_CHILDREN>")]
    pub pointer: Vec<PointerSpan>,
}

/// The bytes `start..end` of a run's text that inline elements with pointer handlers hold, as `aura_core::PointerSpan`,
/// with those elements from the outermost in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PointerSpan {
    pub start: u32,
    pub end: u32,
    #[serde(deserialize_with = "bounded::<_, _, MAX_SPAN_HOSTS>")]
    pub hosts: Vec<PointerHost>,
}

/// One such element, as `aura_core::PointerSpec` and `Node::Pointer`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PointerHost {
    pub key: u64,
    pub kinds: u8,
    pub target: Target,
}

/// What a `<select>` needs to open, as `aura_core::SelectInfo`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Select {
    #[serde(deserialize_with = "bounded::<_, _, MAX_CHILDREN>")]
    pub options: Vec<(String, String)>,
    pub selected: u64,
    pub choose: Option<Target>,
}

/// An image, as `aura_core::ImageProps` without its pixels and its file: both reach the client as images already do
/// (`ImageSender`), by `key`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Image {
    pub key: u64,
    pub width: u32,
    pub height: u32,
    pub style: StyleId,
    pub click: Option<Target>,
}

/// One `aura_core::Element`, with its children named by hash, its styles by id, and each closure by its `Target`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Node {
    Div {
        style: StyleId,
        hover_style: Option<StyleId>,
        ancestor_hover_style: Option<StyleId>,
        hover_anchor: bool,
        click: Option<Target>,
        #[serde(deserialize_with = "bounded::<_, _, MAX_CHILDREN>")]
        children: Vec<NodeHash>,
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
        #[serde(deserialize_with = "bounded::<_, _, MAX_CHILDREN>")]
        children: Vec<NodeHash>,
        select: Option<Select>,
    },
    /// The client owns where a view stands, and tells the server with `Event::Scroll`. A scroll the app asks for is no part of
    /// the view, as it moves it once: it goes in `TreeUpdate::scrolls`.
    ScrollView {
        id: String,
        style: StyleId,
        #[serde(deserialize_with = "bounded::<_, _, MAX_CHILDREN>")]
        children: Vec<NodeHash>,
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
    Fragment(#[serde(deserialize_with = "bounded::<_, _, MAX_CHILDREN>")] Vec<NodeHash>),
    Measured {
        child: NodeHash,
        layout: Target,
    },
    Background {
        child: NodeHash,
        image: Image,
    },
    Pointer {
        child: NodeHash,
        key: u64,
        kinds: u8,
        target: Target,
    },
    /// The box a scroll request names by `key`.
    Anchor {
        child: NodeHash,
        key: u64,
    },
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
                    let Run { style, .. } = run;
                    $f(style);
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
            Node::Fragment(_) | Node::Measured { .. } | Node::Pointer { .. } | Node::Anchor { .. } => {}
        }
    };
}

impl Node {
    /// The hashes of the nodes this one holds, in order.
    pub fn children(&self) -> &[NodeHash] {
        match self {
            Node::Div { children, .. }
            | Node::Button { children, .. }
            | Node::ScrollView { children, .. }
            | Node::Fragment(children) => children,
            Node::Measured { child, .. }
            | Node::Background { child, .. }
            | Node::Pointer { child, .. }
            | Node::Anchor { child, .. } => std::slice::from_ref(child),
            Node::Span { .. } | Node::Paragraph { .. } | Node::TextInput { .. } | Node::Image(_) => &[],
        }
    }

    /// Whether its lists are within `MAX_CHILDREN` and the pointer spans of its runs are what the module says they are.
    fn check_lists(&self) -> Result<(), &'static str> {
        let listed = match self {
            Node::Paragraph { runs, .. } => runs.len(),
            Node::Button { select: Some(select), .. } => select.options.len(),
            _ => 0,
        };
        if self.children().len() > MAX_CHILDREN || listed > MAX_CHILDREN {
            return Err("a node with too many children");
        }
        let Node::Paragraph { runs, .. } = self else { return Ok(()) };
        for run in runs {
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

/// A style of a `Tree`, with the hash of its content.
#[derive(Debug, Clone)]
struct TreeStyle {
    hash: NodeHash,
    style: Style,
}

/// One screen as the server builds it: its nodes by hash, its distinct styles, and its root. The style ids of its nodes
/// are indexes into `styles`; a `TreeSender` turns them into the ids of its connection.
#[derive(Debug, Clone)]
pub struct Tree {
    root: NodeHash,
    nodes: HashMap<NodeHash, Node>,
    styles: StyleTable,
}

impl Tree {
    pub fn root(&self) -> NodeHash {
        self.root
    }

    /// How many distinct nodes the tree has.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn node(&self, hash: &NodeHash) -> Option<&Node> {
        self.nodes.get(hash)
    }

    pub fn style(&self, id: StyleId) -> Option<&Style> {
        self.styles.list.get(id.0 as usize).map(|s| &s.style)
    }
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

/// Builds a `Tree` from the leaves up: `style` gives the id of a style, and `node` the hash of a node, which its parent
/// then names.
#[derive(Debug, Default)]
pub struct TreeBuilder {
    nodes: HashMap<NodeHash, Node>,
    styles: StyleTable,
    scratch: Vec<u8>,
    used: Vec<StyleId>,
}

impl TreeBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// A builder for the screen after `tree`. It keeps the styles of that tree, which most of the next one's are, so they
    /// are not encoded and hashed again. It gives the same hashes as a new builder.
    pub fn after(tree: Tree) -> Self {
        let mut nodes = tree.nodes;
        nodes.clear();
        let styles = if tree.styles.list.len() < MAX_KEPT_STYLES { tree.styles } else { StyleTable::default() };
        Self { nodes, styles, ..Self::default() }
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
        list.push(TreeStyle { hash: NodeHash::of(&self.scratch), style: style.clone() });
        ids.insert(self.scratch.clone(), id);
        same_key.push(id);
        id
    }

    /// Adds a node and returns its hash.
    ///
    /// # Panics
    ///
    /// If the node has a style id this builder did not give.
    pub fn node(&mut self, mut node: Node) -> NodeHash {
        // The hash is of the node with its ids blanked, followed by the hashes of its styles in the order of the ids.
        let used = &mut self.used;
        used.clear();
        node.for_each_style_mut(|id| used.push(std::mem::replace(id, StyleId(0))));
        self.scratch.clear();
        encode_into(&node, &mut self.scratch);
        for id in used.iter() {
            self.scratch.extend_from_slice(&self.styles.list[id.0 as usize].hash.0);
        }
        let hash = NodeHash::of(&self.scratch);
        let mut ids = used.iter();
        node.for_each_style_mut(|id| *id = *ids.next().expect("the same ids as were blanked"));
        self.nodes.insert(hash, node);
        hash
    }

    /// The tree under `root`. A root or a child that `node` never returned is found by the `TreeSender`.
    pub fn finish(self, root: NodeHash) -> Tree {
        Tree { root, nodes: self.nodes, styles: self.styles }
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

/// An update of the client's screen tree: what it lacks of the tree under `root`, and the scrolls to make on it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeUpdate {
    /// The number of this screen, one more each time, which an `Act` names as its `frame`.
    pub seq: u64,
    /// The client forgets every node and style it holds before it takes this update, and takes any `seq`.
    pub reset: bool,
    /// The highest input or act number the server had run when it rendered this screen. A client that edited a text input
    /// ahead of the server keeps its own text until this, or a `ServerMsg::Ack`, reaches the number of its last edit.
    pub acked: u64,
    pub root: NodeHash,
    /// The styles the nodes below use and the client lacks, in rising order of id.
    #[serde(with = "wire_styles")]
    pub styles: Vec<(StyleId, Style)>,
    /// The nodes the client lacks, each after its children.
    #[serde(deserialize_with = "bounded::<_, _, MAX_UPDATE_NODES>")]
    pub nodes: Vec<(NodeHash, Node)>,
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

/// What the limits and the eviction need to know of a held node.
trait Shape {
    fn children(&self) -> &[NodeHash];
    fn styles(&self, f: &mut dyn FnMut(StyleId));
    /// The node, its runs and its options: what a client builds one value for.
    fn items(&self) -> u64;
    /// The memory of what a client builds for it, without its children and without what its styles hold (`Heft`).
    fn bytes(&self) -> u64;
    /// What a node that came from the peer must be.
    fn check(&self) -> Result<(), &'static str> {
        Ok(())
    }
}

/// The memory of a list of `len` items of `T`, or of a text of `len` bytes.
fn block<T>(len: usize) -> u64 {
    if len == 0 {
        return 0;
    }
    BLOCK_BYTES + len as u64 * size_of::<T>() as u64
}

impl Shape for Node {
    fn children(&self) -> &[NodeHash] {
        Node::children(self)
    }

    fn styles(&self, f: &mut dyn FnMut(StyleId)) {
        self.for_each_style(f);
    }

    fn check(&self) -> Result<(), &'static str> {
        self.check_lists()
    }

    fn items(&self) -> u64 {
        1 + match self {
            Node::Paragraph { runs, .. } => {
                let hosts = |run: &Run| run.pointer.iter().map(|span| span.hosts.len() as u64).sum::<u64>();
                runs.iter().map(|run| 1 + hosts(run)).sum()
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
                    runs.iter().map(|run| RUN_BYTES + text(&run.text) + run.pointer.iter().map(span).sum::<u64>()).sum()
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

/// A held style: the memory that each use of it takes beyond `STYLE_BYTES`, which the element or run that has it counts.
trait Heft {
    fn heft(&self) -> u64;
}

impl Heft for Style {
    fn heft(&self) -> u64 {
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
        let mut level = Some(self);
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
}

#[derive(Debug)]
struct Entry<N> {
    node: N,
    /// The nodes and roots that name this one.
    refs: u32,
    /// The levels of the tree under it, and its items and bytes once built: a repeated subtree counts each time.
    depth: u32,
    items: u64,
    bytes: u64,
}

/// What both ends hold: the nodes under the last `RETAINED_ROOTS` roots, and the styles those nodes use. The sender and the
/// store change theirs only through `admit`, with the same roots, nodes and styles in the same order, so they never differ.
/// A node is added after its children, so there is no cycle, and counting references drops exactly what no held root
/// reaches.
#[derive(Debug)]
struct Retained<N, S> {
    nodes: HashMap<NodeHash, Entry<N>>,
    /// Each style, with how many nodes use it and its heft.
    styles: HashMap<StyleId, (S, u32, u64)>,
    roots: VecDeque<NodeHash>,
    last_style: u32,
}

impl<N, S> Default for Retained<N, S> {
    fn default() -> Self {
        Self { nodes: HashMap::new(), styles: HashMap::new(), roots: VecDeque::new(), last_style: 0 }
    }
}

impl<N: Shape, S: Heft> Retained<N, S> {
    /// Adds the styles and nodes of one update, makes `root` the current root, and drops what the oldest root leaves
    /// behind. Everything is checked first: an error changes nothing.
    fn admit(&mut self, root: NodeHash, styles: Vec<(StyleId, S)>, nodes: Vec<(NodeHash, N)>) -> Result<(), &'static str> {
        // Each new style, with whether a new node uses it.
        let mut new_styles: HashMap<StyleId, (u64, bool)> = HashMap::with_capacity(styles.len());
        let mut last_style = self.last_style;
        for (id, style) in &styles {
            if id.0 <= last_style {
                return Err("style ids that do not rise");
            }
            last_style = id.0;
            new_styles.insert(*id, (style.heft(), false));
        }
        // Each new node: its depth, items and bytes, and whether a later one holds it.
        let mut staged: HashMap<NodeHash, (u32, u64, u64, bool)> = HashMap::with_capacity(nodes.len());
        for (hash, node) in &nodes {
            if self.nodes.contains_key(hash) || staged.contains_key(hash) {
                return Err("a node that is already held");
            }
            node.check()?;
            let (mut depth, mut items, mut bytes) = (1, node.items(), node.bytes());
            for child in node.children() {
                let (d, i, b) = if let Some(new) = staged.get_mut(child) {
                    new.3 = true;
                    (new.0, new.1, new.2)
                } else {
                    let held = self.nodes.get(child).ok_or("a child that is not held")?;
                    (held.depth, held.items, held.bytes)
                };
                depth = depth.max(d + 1);
                items = items.saturating_add(i);
                bytes = bytes.saturating_add(b);
            }
            let mut unknown = false;
            node.styles(&mut |id| {
                let heft = if let Some(new) = new_styles.get_mut(&id) {
                    new.1 = true;
                    new.0
                } else if let Some((_, _, heft)) = self.styles.get(&id) {
                    *heft
                } else {
                    unknown = true;
                    0
                };
                bytes = bytes.saturating_add(heft);
            });
            if unknown {
                return Err("a style that is not held");
            }
            if depth > MAX_TREE_DEPTH {
                return Err("a tree too deep");
            }
            if items > MAX_TREE_ITEMS || bytes > MAX_TREE_BYTES {
                return Err("a tree too large");
            }
            staged.insert(*hash, (depth, items, bytes, false));
        }
        if !staged.contains_key(&root) && !self.nodes.contains_key(&root) {
            return Err("a root that is not held");
        }
        if staged.iter().any(|(hash, new)| !new.3 && *hash != root) || new_styles.values().any(|new| !new.1) {
            return Err("a node or style that nothing uses");
        }

        self.last_style = last_style;
        self.styles.extend(styles.into_iter().map(|(id, style)| (id, (style, 0, new_styles[&id].0))));
        for (hash, node) in nodes {
            for child in node.children() {
                self.nodes.get_mut(child).expect("checked above").refs += 1;
            }
            node.styles(&mut |id| self.styles.get_mut(&id).expect("checked above").1 += 1);
            let (depth, items, bytes, _) = staged[&hash];
            self.nodes.insert(hash, Entry { node, refs: 0, depth, items, bytes });
        }
        self.nodes.get_mut(&root).expect("checked above").refs += 1;
        self.roots.push_back(root);
        if self.roots.len() > RETAINED_ROOTS {
            let oldest = self.roots.pop_front().expect("more than none");
            self.release(oldest);
        }
        Ok(())
    }

    /// Takes one reference from `root`, and drops it and what only it held.
    fn release(&mut self, root: NodeHash) {
        let mut pending = vec![root];
        while let Some(hash) = pending.pop() {
            let entry = self.nodes.get_mut(&hash).expect("a referenced node is held");
            entry.refs -= 1;
            if entry.refs > 0 {
                continue;
            }
            let entry = self.nodes.remove(&hash).expect("just found");
            pending.extend_from_slice(entry.node.children());
            entry.node.styles(&mut |id| {
                let style = self.styles.get_mut(&id).expect("a used style is held");
                style.1 -= 1;
                if style.1 == 0 {
                    self.styles.remove(&id);
                }
            });
        }
    }
}

/// What the sender keeps of a node the client holds: enough to apply the limits and the eviction.
#[derive(Debug)]
struct Outline {
    children: Box<[NodeHash]>,
    styles: Box<[StyleId]>,
    items: u64,
    bytes: u64,
}

impl Shape for Outline {
    fn children(&self) -> &[NodeHash] {
        &self.children
    }

    fn styles(&self, f: &mut dyn FnMut(StyleId)) {
        self.styles.iter().copied().for_each(f);
    }

    fn items(&self) -> u64 {
        self.items
    }

    fn bytes(&self) -> u64 {
        self.bytes
    }
}

#[derive(Debug)]
struct SentStyle {
    hash: NodeHash,
    heft: u64,
}

impl Heft for SentStyle {
    fn heft(&self) -> u64 {
        self.heft
    }
}

/// Server side, one per connection: turns each `Tree` into the update the client needs.
#[derive(Debug, Default)]
pub struct TreeSender {
    held: Retained<Outline, SentStyle>,
    /// The id of each held style, by the hash of its content.
    ids: HashMap<NodeHash, StyleId>,
    seq: u64,
    next_style: u32,
    reset: bool,
}

impl TreeSender {
    /// Forgets what the client holds, for a client that has nothing: the next update carries the whole tree and tells the
    /// client to drop what it has. The numbers of the screens go on.
    pub fn reset(&mut self) {
        self.held = Retained::default();
        self.ids.clear();
        self.next_style = 0;
        self.reset = true;
    }

    /// The update that takes the client to `tree`, or None when the client's current screen is that tree already. The client
    /// must get every update returned, in order: an update that cannot be sent is followed by `reset`. A tree that breaks a
    /// limit is an error and changes nothing. `acked` goes in the update as it is.
    pub fn update(&mut self, tree: &Tree, acked: u64) -> Result<Option<TreeUpdate>, WireError> {
        self.update_and_scroll(tree, acked, Vec::new())
    }

    /// `update` with the scrolls the app asked for, which go out even when the screen is the same.
    pub fn update_and_scroll(&mut self, tree: &Tree, acked: u64, scrolls: Vec<Scroll>) -> Result<Option<TreeUpdate>, WireError> {
        if scrolls.is_empty() && !self.reset && self.held.roots.back() == Some(&tree.root) {
            return Ok(None);
        }
        // A tree adds at most as many styles as it has: ids that would run out start again.
        if u64::from(self.next_style) + tree.styles.list.len() as u64 >= u64::from(u32::MAX) {
            self.reset();
        }
        let mut next_style = self.next_style;
        let mut new_styles = Vec::new();
        let mut sent_styles = Vec::new();
        let mut new_ids: HashMap<NodeHash, StyleId> = HashMap::new();
        let mut nodes: Vec<(NodeHash, Node)> = Vec::new();
        let mut outlines = Vec::new();

        // Depth first without recursion, each node after its children. A held node has its whole subtree held.
        let mut seen = HashSet::new();
        let mut pending = vec![(tree.root, false)];
        while let Some((hash, ready)) = pending.pop() {
            if !ready {
                if !self.held.nodes.contains_key(&hash) && seen.insert(hash) {
                    let node = tree.nodes.get(&hash).ok_or(WireError::BadTree("a node the builder did not make"))?;
                    pending.push((hash, true));
                    pending.extend(node.children().iter().rev().map(|child| (*child, false)));
                }
                continue;
            }
            if nodes.len() == MAX_UPDATE_NODES {
                return Err(WireError::BadTree("a tree too large"));
            }
            let mut node = tree.nodes[&hash].clone();
            let mut styles = Vec::new();
            let mut too_big = false;
            node.for_each_style_mut(|id| {
                let style = &tree.styles.list[id.0 as usize];
                let held = self.ids.get(&style.hash).or_else(|| new_ids.get(&style.hash));
                *id = match held {
                    Some(held) => *held,
                    None => {
                        next_style += 1;
                        let new = StyleId(next_style);
                        new_ids.insert(style.hash, new);
                        let (bare, images) = wire_styles::strip(&style.style);
                        too_big |= images.len() > MAX_STYLE_LEVELS
                            || postcard::to_allocvec(&bare).map_or(true, |bytes| bytes.len() > MAX_STYLE_BYTES);
                        new_styles.push((new, style.style.clone()));
                        sent_styles.push((new, SentStyle { hash: style.hash, heft: style.style.heft() }));
                        new
                    }
                };
                styles.push(*id);
            });
            if too_big {
                return Err(WireError::BadTree("a style too large"));
            }
            node.check_lists().map_err(WireError::BadTree)?;
            let outline = Outline {
                children: node.children().into(),
                styles: styles.into(),
                items: node.items(),
                bytes: node.bytes(),
            };
            outlines.push((hash, outline));
            nodes.push((hash, node));
        }
        if new_styles.len() > MAX_UPDATE_STYLES {
            return Err(WireError::BadTree("too many styles"));
        }

        self.held.admit(tree.root, sent_styles, outlines).map_err(WireError::BadTree)?;
        self.next_style = next_style;
        self.ids.extend(new_ids);
        self.ids.retain(|_, id| self.held.styles.contains_key(id));
        debug_assert!(self.ids.iter().all(|(hash, id)| self.held.styles[id].0.hash == *hash));
        self.seq += 1;
        let reset = std::mem::take(&mut self.reset);
        Ok(Some(TreeUpdate { seq: self.seq, reset, acked, root: tree.root, styles: new_styles, nodes, scrolls }))
    }

    /// How many nodes the client holds.
    pub fn len(&self) -> usize {
        self.held.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.held.nodes.is_empty()
    }
}

/// Client side: the nodes and styles received, and the root of the current screen. Every node under the root is held, the
/// tree has no cycle, and it is within the limits, so a walk from the root ends.
#[derive(Debug, Default)]
pub struct TreeStore {
    held: Retained<Node, Style>,
    seq: u64,
}

impl TreeStore {
    /// Takes the next update. A refused update changes nothing.
    pub fn apply(&mut self, update: TreeUpdate) -> Result<(), WireError> {
        let TreeUpdate { seq, reset, acked: _, root, styles, nodes, scrolls } = update;
        if reset {
            let mut fresh = Retained::default();
            fresh.admit(root, styles, nodes).map_err(WireError::BadTree)?;
            self.held = fresh;
        } else {
            let expected = self.seq.saturating_add(1);
            if seq != expected {
                return Err(WireError::OutOfOrder { expected, got: seq });
            }
            if scrolls.is_empty() && self.held.roots.back() == Some(&root) {
                return Err(WireError::BadTree("an update that changes nothing"));
            }
            self.held.admit(root, styles, nodes).map_err(WireError::BadTree)?;
        }
        self.seq = seq;
        Ok(())
    }

    /// The number of the current screen, for `Act::frame`.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// The root of the current screen, None before the first update.
    pub fn root(&self) -> Option<NodeHash> {
        self.held.roots.back().copied()
    }

    pub fn node(&self, hash: &NodeHash) -> Option<&Node> {
        self.held.nodes.get(hash).map(|entry| &entry.node)
    }

    pub fn style(&self, id: StyleId) -> Option<&Style> {
        self.held.styles.get(&id).map(|(style, ..)| style)
    }

    /// The items and the bytes of the current screen, as `MAX_TREE_ITEMS` and `MAX_TREE_BYTES` count them.
    pub fn weight(&self) -> (u64, u64) {
        self.root().map_or((0, 0), |root| (self.held.nodes[&root].items, self.held.nodes[&root].bytes))
    }

    /// How many nodes are held.
    pub fn len(&self) -> usize {
        self.held.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.held.nodes.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use aura_layout::Color;

    use super::*;
    use crate::{decode, encode};

    const H: NodeHash = NodeHash([1; 16]);
    const T: Target = Target(9);

    fn red() -> Style {
        Style { background_color: Color::hex("#f00"), ..Style::default() }
    }

    /// A span over each of `ranges`, with one element around it.
    fn spans(ranges: &[(u32, u32)]) -> Vec<PointerSpan> {
        let hosts = vec![PointerHost { key: 7, kinds: 3, target: T }];
        ranges.iter().map(|&(start, end)| PointerSpan { start, end, hosts: hosts.clone() }).collect()
    }

    #[test]
    fn a_pointer_span_that_its_text_does_not_have_is_refused() {
        let update = |pointer: Vec<PointerSpan>| {
            let mut b = TreeBuilder::new();
            let style = b.style(&red());
            let run = Run { text: "olá mundo".into(), style, click: None, pointer };
            let root = b.node(Node::Paragraph { style, runs: vec![run], click: None });
            let tree = b.finish(root);
            TreeSender::default().update(&tree, 0)
        };
        let good = update(spans(&[(0, 2), (2, 4), (5, 10)])).expect("spans of the text").expect("a first screen");
        let mut store = TreeStore::default();
        store.apply(good.clone()).expect("a client takes them");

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
            assert!(update(bad.clone()).is_err(), "the sender took {bad:?}");
            // A peer that sends it anyway.
            let mut update = good.clone();
            let Node::Paragraph { runs, .. } = &mut update.nodes[0].1 else { panic!("the paragraph") };
            runs[0].pointer = bad.clone();
            assert!(TreeStore::default().apply(update).is_err(), "the store took {bad:?}");
        }
    }

    /// One node of each variant, with every optional field set and styles 0 and 1.
    fn samples() -> Vec<Node> {
        let (a, b) = (StyleId(0), StyleId(1));
        let image = Image { key: 3, width: 4, height: 5, style: a, click: Some(T) };
        vec![
            Node::Div {
                style: a,
                hover_style: Some(b),
                ancestor_hover_style: Some(a),
                hover_anchor: true,
                click: Some(T),
                children: vec![H, H],
            },
            Node::Span { style: a, text: "olá".into() },
            Node::Paragraph { style: a, runs: vec![Run { text: "r".into(), style: b, click: Some(T), pointer: spans(&[(0, 1)]) }], click: Some(T) },
            Node::Button {
                style: a,
                hover_style: Some(b),
                ancestor_hover_style: Some(a),
                hover_anchor: true,
                click: Some(T),
                children: vec![H],
                select: Some(Select { options: vec![("v".into(), "l".into())], selected: 0, choose: Some(T) }),
            },
            Node::ScrollView { id: "s".into(), style: a, children: vec![H] },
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
            Node::Fragment(vec![H]),
            Node::Measured { child: H, layout: T },
            Node::Background { child: H, image },
            Node::Pointer { child: H, key: 7, kinds: 3, target: T },
            Node::Anchor { child: H, key: 7 },
        ]
    }

    fn hash_of(node: Node, first: &Style, second: &Style) -> NodeHash {
        let mut builder = TreeBuilder::new();
        builder.style(first);
        builder.style(second);
        builder.node(node)
    }

    #[test]
    fn every_variant_round_trips() {
        for node in samples() {
            assert_eq!(decode::<Node>(&encode(&node).unwrap()).unwrap(), node);
        }
    }

    #[test]
    fn a_hash_is_of_the_content_and_not_of_the_style_ids() {
        for node in samples() {
            assert_eq!(hash_of(node.clone(), &Style::default(), &red()), hash_of(node.clone(), &Style::default(), &red()));
            // The same content under other ids: another style comes first in the second tree.
            let mut builder = TreeBuilder::new();
            builder.style(&Style { gap: 77.0, ..Style::default() });
            let ids = [builder.style(&Style::default()), builder.style(&red())];
            let mut moved = node.clone();
            moved.for_each_style_mut(|id| *id = ids[id.0 as usize]);
            let hash = builder.node(moved.clone());
            assert_eq!(hash, hash_of(node, &Style::default(), &red()));
            let tree = builder.finish(hash);
            assert_eq!(tree.node(&hash), Some(&moved), "the builder keeps the ids it was given");
        }
    }

    #[test]
    fn a_builder_after_a_tree_gives_the_same_hashes_and_ids() {
        let styles = [Style::default(), red(), Style { translate_x: 3.0, ..red() }, Style { list_inside: true, ..red() }];
        let mut first = TreeBuilder::new();
        let ids: Vec<_> = styles.iter().map(|s| first.style(s)).collect();
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), 4, "styles that differ in any field are apart");
        let hashes: Vec<_> = ids.iter().map(|id| first.node(Node::Span { style: *id, text: "a".into() })).collect();
        let mut next = TreeBuilder::after(first.finish(hashes[0]));
        assert!(next.nodes.is_empty(), "the nodes are of the tree before");
        for ((style, id), hash) in styles.iter().zip(&ids).zip(&hashes).rev() {
            assert_eq!(next.style(style), *id);
            assert_eq!(next.node(Node::Span { style: *id, text: "a".into() }), *hash);
        }
    }

    #[test]
    fn a_builder_does_not_keep_styles_without_end() {
        let mut builder = TreeBuilder::new();
        for i in 0..MAX_KEPT_STYLES {
            builder.style(&Style { gap: i as f32, ..Style::default() });
        }
        assert!(TreeBuilder::after(builder.finish(H)).styles.list.is_empty());
        // A style that is not equal to itself is found by its encoding, and does not add one each time.
        let mut builder = TreeBuilder::new();
        let odd = Style { gap: f32::NAN, ..Style::default() };
        assert_eq!(builder.style(&odd), builder.style(&odd));
        assert_eq!(builder.styles.list.len(), 1);
    }

    #[test]
    fn any_field_that_differs_changes_the_hash() {
        let base = samples();
        let mut all = base.clone();
        for node in &base {
            let mut edit = |change: &dyn Fn(&mut Node)| {
                let mut other = node.clone();
                change(&mut other);
                assert_ne!(&other, node);
                all.push(other);
            };
            match node {
                Node::Div { .. } | Node::Button { .. } => {
                    edit(&|n| with_box(n, |s, _, _, _, _, _| *s = StyleId(1)));
                    edit(&|n| with_box(n, |_, h, _, _, _, _| *h = None));
                    edit(&|n| with_box(n, |_, _, a, _, _, _| *a = None));
                    edit(&|n| with_box(n, |_, _, _, anchor, _, _| *anchor = false));
                    edit(&|n| with_box(n, |_, _, _, _, click, _| *click = Some(Target(1))));
                    edit(&|n| with_box(n, |_, _, _, _, _, children| children.push(NodeHash([2; 16]))));
                    if matches!(node, Node::Button { .. }) {
                        edit(&|n| with_select(n, |s| s.options[0].0.push('x')));
                        edit(&|n| with_select(n, |s| s.options[0].1.push('x')));
                        edit(&|n| with_select(n, |s| s.selected = 1));
                        edit(&|n| with_select(n, |s| s.choose = None));
                    }
                }
                Node::Span { .. } => {
                    edit(&|n| *n = Node::Span { style: StyleId(1), text: "olá".into() });
                    edit(&|n| *n = Node::Span { style: StyleId(0), text: "ola".into() });
                }
                Node::Paragraph { .. } => {
                    edit(&|n| with_run(n, |r| r.text.push('x')));
                    edit(&|n| with_run(n, |r| r.style = StyleId(0)));
                    edit(&|n| with_run(n, |r| r.click = None));
                }
                Node::ScrollView { .. } => {
                    edit(&|n| *n = Node::ScrollView { id: "t".into(), style: StyleId(0), children: vec![H] });
                    edit(&|n| *n = Node::ScrollView { id: "s".into(), style: StyleId(1), children: vec![H] });
                    edit(&|n| *n = Node::ScrollView { id: "s".into(), style: StyleId(0), children: vec![] });
                }
                Node::TextInput { .. } => {
                    for field in 0..10 {
                        edit(&move |n| {
                            let Node::TextInput {
                                id,
                                value,
                                placeholder,
                                multiline,
                                auto_focus,
                                focused_style,
                                placeholder_style,
                                style,
                                change,
                                key_down,
                            } = n
                            else {
                                unreachable!()
                            };
                            match field {
                                0 => id.push('x'),
                                1 => value.push('x'),
                                2 => placeholder.push('x'),
                                3 => *multiline = false,
                                4 => *auto_focus = false,
                                5 => *focused_style = StyleId(1),
                                6 => *placeholder_style = StyleId(0),
                                7 => *style = StyleId(1),
                                8 => *change = None,
                                _ => *key_down = None,
                            }
                        });
                    }
                }
                Node::Image(_) | Node::Background { .. } => {
                    edit(&|n| with_image(n, |i| i.key = 30));
                    edit(&|n| with_image(n, |i| i.width = 40));
                    edit(&|n| with_image(n, |i| i.height = 50));
                    edit(&|n| with_image(n, |i| i.style = StyleId(1)));
                    edit(&|n| with_image(n, |i| i.click = None));
                }
                Node::Fragment(_) => edit(&|n| *n = Node::Fragment(vec![])),
                Node::Measured { .. } => edit(&|n| *n = Node::Measured { child: H, layout: Target(1) }),
                Node::Pointer { .. } => {
                    edit(&|n| *n = Node::Pointer { child: H, key: 8, kinds: 3, target: T });
                    edit(&|n| *n = Node::Pointer { child: H, key: 7, kinds: 1, target: T });
                    edit(&|n| *n = Node::Pointer { child: H, key: 7, kinds: 3, target: Target(1) });
                }
                Node::Anchor { .. } => edit(&|n| *n = Node::Anchor { child: H, key: 8 }),
            }
        }
        let hashes: HashSet<NodeHash> = all.iter().map(|n| hash_of(n.clone(), &Style::default(), &red())).collect();
        assert_eq!(hashes.len(), all.len());
        // The content of a style counts too.
        let node = base[1].clone();
        assert_ne!(hash_of(node.clone(), &Style::default(), &red()), hash_of(node, &red(), &Style::default()));
    }

    type BoxFields<'a> =
        fn(&'a mut StyleId, &mut Option<StyleId>, &mut Option<StyleId>, &mut bool, &mut Option<Target>, &mut Vec<NodeHash>);

    fn with_box<'a>(node: &'a mut Node, f: BoxFields<'a>) {
        match node {
            Node::Div { style, hover_style, ancestor_hover_style, hover_anchor, click, children }
            | Node::Button { style, hover_style, ancestor_hover_style, hover_anchor, click, children, .. } => {
                f(style, hover_style, ancestor_hover_style, hover_anchor, click, children)
            }
            _ => unreachable!(),
        }
    }

    fn with_select(node: &mut Node, f: fn(&mut Select)) {
        let Node::Button { select: Some(select), .. } = node else { unreachable!() };
        f(select);
    }

    fn with_run(node: &mut Node, f: fn(&mut Run)) {
        let Node::Paragraph { runs, .. } = node else { unreachable!() };
        f(&mut runs[0]);
    }

    fn with_image(node: &mut Node, f: fn(&mut Image)) {
        match node {
            Node::Image(image) | Node::Background { image, .. } => f(image),
            _ => unreachable!(),
        }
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

    /// The set of nodes and styles of one end, with their reference counts.
    fn contents<N: Shape, S: Heft>(held: &Retained<N, S>) -> (BTreeMap<NodeHash, u32>, BTreeMap<u32, u32>) {
        (
            held.nodes.iter().map(|(hash, entry)| (*hash, entry.refs)).collect(),
            held.styles.iter().map(|(id, (_, refs, _))| (id.0, *refs)).collect(),
        )
    }

    fn reachable(tree: &Tree) -> HashSet<NodeHash> {
        let mut seen = HashSet::new();
        let mut pending = vec![tree.root];
        while let Some(hash) = pending.pop() {
            if seen.insert(hash) {
                pending.extend_from_slice(tree.nodes[&hash].children());
            }
        }
        seen
    }

    /// Checks that the store's screen is `tree`: the same root, and under it the same nodes with the same styles.
    fn assert_shows(store: &TreeStore, tree: &Tree) {
        assert_eq!(store.root(), Some(tree.root));
        for hash in reachable(tree) {
            let (mut held, mut built) = (store.node(&hash).expect("a node of the screen").clone(), tree.nodes[&hash].clone());
            let (mut held_styles, mut built_styles) = (Vec::new(), Vec::new());
            held.for_each_style_mut(|id| held_styles.push(store.style(std::mem::replace(id, StyleId(0))).unwrap().clone()));
            built.for_each_style_mut(|id| built_styles.push(tree.style(std::mem::replace(id, StyleId(0))).unwrap().clone()));
            assert_eq!((held, held_styles), (built, built_styles));
        }
    }

    /// Sends `tree` through the wire format, if there is anything to send.
    fn send(sender: &mut TreeSender, store: &mut TreeStore, tree: &Tree) -> Option<TreeUpdate> {
        let update = sender.update(tree, 0).unwrap()?;
        let back: TreeUpdate = decode(&encode(&update).unwrap()).unwrap();
        assert_eq!(back, update);
        store.apply(back).unwrap();
        Some(update)
    }

    /// A column of `rows` rows of a span each, the span of row `i` saying `text(i)`.
    fn rows_tree(rows: usize, text: impl Fn(usize) -> String) -> Tree {
        let mut b = TreeBuilder::new();
        let (outer, row, label) = (b.style(&Style::default()), b.style(&red()), b.style(&Style { gap: 2.0, ..Style::default() }));
        let rows = (0..rows)
            .map(|i| {
                let span = b.node(Node::Span { style: label, text: text(i) });
                div(&mut b, row, vec![span])
            })
            .collect();
        let root = div(&mut b, outer, rows);
        b.finish(root)
    }

    fn div(b: &mut TreeBuilder, style: StyleId, children: Vec<NodeHash>) -> NodeHash {
        b.node(Node::Div { style, hover_style: None, ancestor_hover_style: None, hover_anchor: false, click: None, children })
    }

    #[test]
    fn a_changed_leaf_sends_itself_and_its_ancestors() {
        let (mut sender, mut store) = (TreeSender::default(), TreeStore::default());
        let first = rows_tree(3000, |i| format!("row {i}"));
        assert_eq!(send(&mut sender, &mut store, &first).unwrap().nodes.len(), 6001);
        let second = rows_tree(3000, |i| if i == 1500 { "changed".into() } else { format!("row {i}") });
        let update = send(&mut sender, &mut store, &second).unwrap();
        assert_eq!((update.nodes.len(), update.styles.len()), (3, 0));
        assert_shows(&store, &second);
        assert!(sender.update(&second, 0).unwrap().is_none(), "the same screen is not sent again");
        // The first screen is one of the last roots, so going back to it sends no node.
        let back = send(&mut sender, &mut store, &first).unwrap();
        assert!(back.nodes.is_empty());
        assert_shows(&store, &first);
    }

    #[test]
    fn a_scroll_goes_with_a_screen_that_did_not_change() {
        let (mut sender, mut store) = (TreeSender::default(), TreeStore::default());
        let tree = rows_tree(2, |_| "row".into());
        send(&mut sender, &mut store, &tree);
        let scrolls = vec![
            Scroll { seq: 1, key: 4, action: ScrollAction::To { top: Some(9.5), left: None } },
            Scroll { seq: 2, key: 0, action: ScrollAction::IntoView { block: ScrollAlign::End, inline: ScrollAlign::Nearest } },
        ];
        let update = sender.update_and_scroll(&tree, 0, scrolls.clone()).unwrap().expect("the scrolls");
        let back: TreeUpdate = decode(&encode(&update).unwrap()).unwrap();
        assert_eq!((back.nodes.len(), &back.scrolls), (0, &scrolls));
        store.apply(back).unwrap();
        assert_shows(&store, &tree);

        let refused = |scrolls| decode::<TreeUpdate>(&encode(&TreeUpdate { scrolls, ..update.clone() }).unwrap()).is_err();
        assert!(refused(vec![Scroll { seq: 1, key: 4, action: ScrollAction::To { top: Some(f32::NAN), left: None } }]));
        assert!(refused(vec![Scroll { seq: 1, key: 4, action: ScrollAction::To { top: None, left: Some(f32::INFINITY) } }]));
        assert!(refused(vec![scrolls[0]; MAX_UPDATE_SCROLLS + 1]));
    }

    #[test]
    fn a_repeated_subtree_travels_once() {
        let (mut sender, mut store) = (TreeSender::default(), TreeStore::default());
        let tree = rows_tree(1000, |_| "same".into());
        let update = send(&mut sender, &mut store, &tree).unwrap();
        assert_eq!((update.nodes.len(), update.styles.len()), (3, 3));
        assert_shows(&store, &tree);
    }

    #[test]
    fn what_no_held_root_reaches_is_dropped_on_both_ends() {
        let (mut sender, mut store) = (TreeSender::default(), TreeStore::default());
        let screen = |n: usize| {
            let mut b = TreeBuilder::new();
            // A style of each screen, as an animation makes one each frame.
            let style = b.style(&Style { gap: n as f32, ..Style::default() });
            let root = b.node(Node::Span { style, text: n.to_string() });
            b.finish(root)
        };
        for n in 0..100 {
            send(&mut sender, &mut store, &screen(n)).unwrap();
            assert_eq!(store.len(), (n + 1).min(RETAINED_ROOTS));
            assert_eq!(store.held.styles.len(), store.len());
            assert_eq!(sender.ids.len(), store.len());
            assert_eq!(contents(&sender.held), contents(&store.held));
        }
        // A screen dropped since comes again in full.
        assert_eq!(send(&mut sender, &mut store, &screen(0)).unwrap().nodes.len(), 1);
    }

    #[test]
    fn a_reset_sends_everything_again_to_a_new_or_old_client() {
        let (mut sender, mut old) = (TreeSender::default(), TreeStore::default());
        let tree = rows_tree(5, |i| i.to_string());
        send(&mut sender, &mut old, &tree).unwrap();
        for mut store in [TreeStore::default(), old] {
            sender.reset();
            let update = send(&mut sender, &mut store, &tree).unwrap();
            assert!(update.reset);
            assert_eq!((update.nodes.len(), update.styles.len()), (11, 3));
            assert_shows(&store, &tree);
            assert_eq!(contents(&sender.held), contents(&store.held));
        }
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
    }

    impl Model {
        fn random(rng: &mut Rng, depth: usize) -> Model {
            if depth == 0 || rng.below(4) == 0 {
                return Model::Leaf { style: rng.below(6), text: rng.below(20) };
            }
            let children = (0..rng.below(5)).map(|_| Model::random(rng, depth - 1)).collect();
            Model::Box { style: rng.below(6), hover: (rng.below(3) == 0).then(|| rng.below(40)), children }
        }

        fn mutate(&mut self, rng: &mut Rng) {
            match self {
                Model::Box { children, .. } if !children.is_empty() && rng.below(4) != 0 => {
                    let at = rng.below(children.len());
                    match rng.below(10) {
                        0 => {
                            children.remove(at);
                        }
                        1 => children.insert(at, children[at].clone()),
                        _ => children[at].mutate(rng),
                    }
                }
                _ if rng.below(2) == 0 => *self = Model::random(rng, 3),
                Model::Leaf { style, .. } => *style = rng.below(40),
                Model::Box { children, .. } => children.push(Model::random(rng, 2)),
            }
        }

        fn build(&self, b: &mut TreeBuilder) -> NodeHash {
            let style = |b: &mut TreeBuilder, n: usize| {
                let background_image = (n % 5 == 0).then(|| format!("{n}.png"));
                let before_style = (n % 7 == 0)
                    .then(|| Box::new(Style { background_image: Some("before.png".into()), ..red() }));
                b.style(&Style { gap: n as f32, background_image, before_style, ..Style::default() })
            };
            match self {
                Model::Leaf { style: s, text } => {
                    let style = style(b, *s);
                    b.node(Node::Span { style, text: text.to_string() })
                }
                Model::Box { style: s, hover, children } => {
                    let children = children.iter().map(|c| c.build(b)).collect();
                    let (style, hover_style) = (style(b, *s), hover.map(|h| style(b, h)));
                    b.node(Node::Div {
                        style,
                        hover_style,
                        ancestor_hover_style: None,
                        hover_anchor: false,
                        click: None,
                        children,
                    })
                }
            }
        }

        fn tree(&self) -> Tree {
            let mut b = TreeBuilder::new();
            let root = self.build(&mut b);
            b.finish(root)
        }
    }

    #[test]
    fn a_store_follows_hundreds_of_changing_screens() {
        for seed in 1..=4 {
            let mut rng = Rng(seed);
            let (mut sender, mut store) = (TreeSender::default(), TreeStore::default());
            let mut models = vec![Model::random(&mut rng, 6)];
            // The reachable nodes of the last screens sent, the newest last.
            let mut sent: VecDeque<HashSet<NodeHash>> = VecDeque::new();
            for step in 0..400 {
                let mut model = models.last().unwrap().clone();
                match rng.below(12) {
                    // An earlier screen, held or not any more.
                    0 => model = models[models.len() - 1 - rng.below(models.len().min(20))].clone(),
                    1 => {}
                    _ => (0..=rng.below(3)).for_each(|_| model.mutate(&mut rng)),
                }
                if step % 97 == 96 {
                    sender.reset();
                    store = TreeStore::default();
                    sent.clear();
                }
                let tree = model.tree();
                if send(&mut sender, &mut store, &tree).is_some() {
                    sent.push_back(reachable(&tree));
                    if sent.len() > RETAINED_ROOTS {
                        sent.pop_front();
                    }
                }
                models.push(model);
                assert_shows(&store, &tree);
                assert_eq!(contents(&sender.held), contents(&store.held), "seed {seed}, step {step}");
                let expected: HashSet<NodeHash> = sent.iter().flatten().copied().collect();
                assert_eq!(store.held.nodes.keys().copied().collect::<HashSet<_>>(), expected, "seed {seed}, step {step}");
            }
        }
    }

    fn span(n: u8) -> (NodeHash, Node) {
        (NodeHash([n; 16]), Node::Span { style: StyleId(1), text: String::new() })
    }

    fn fragment(n: u8, children: &[u8]) -> (NodeHash, Node) {
        (NodeHash([n; 16]), Node::Fragment(children.iter().map(|c| NodeHash([*c; 16])).collect()))
    }

    fn update(root: u8, styles: &[u32], nodes: Vec<(NodeHash, Node)>) -> TreeUpdate {
        let styles = styles.iter().map(|id| (StyleId(*id), Style::default())).collect();
        TreeUpdate { seq: 2, reset: false, acked: 0, root: NodeHash([root; 16]), styles, nodes, scrolls: Vec::new() }
    }

    #[test]
    fn a_bad_update_is_refused_and_changes_nothing() {
        let mut store = TreeStore::default();
        store.apply(TreeUpdate { seq: 1, ..update(1, &[1], vec![span(1)]) }).unwrap();
        let before = contents(&store.held);
        // A chain one level over the limit, and 40 nodes that would build 2^40.
        let chain = |levels: usize, width: usize| {
            let mut nodes = Vec::new();
            let mut below = NodeHash([1; 16]);
            for level in 0..levels {
                let hash = NodeHash((level as u128 + 1000).to_le_bytes());
                nodes.push((hash, Node::Fragment(vec![below; width])));
                below = hash;
            }
            TreeUpdate { root: below, ..update(0, &[], nodes) }
        };
        let cases = [
            ("missing child", update(2, &[], vec![fragment(2, &[9])])),
            ("child after its parent", update(2, &[], vec![fragment(2, &[3]), fragment(3, &[])])),
            ("a node in itself", update(2, &[], vec![fragment(2, &[2])])),
            ("missing root", update(9, &[], vec![])),
            ("unused node", update(1, &[], vec![fragment(2, &[])])),
            ("unused style", update(2, &[2], vec![fragment(2, &[])])),
            ("unknown style", update(2, &[], vec![(NodeHash([2; 16]), Node::Span { style: StyleId(7), text: String::new() })])),
            ("style id reused", update(2, &[1], vec![span(2)])),
            ("node sent twice", update(1, &[], vec![span(1)])),
            ("nothing new", update(1, &[], vec![])),
            ("too deep", chain(MAX_TREE_DEPTH as usize, 1)),
            ("too large", chain(40, 2)),
        ];
        for (name, bad) in cases {
            assert!(matches!(store.apply(bad.clone()), Err(WireError::BadTree(_))), "{name}");
            let fresh = TreeUpdate { reset: true, ..bad };
            // After a reset nothing is held, so an id or an update that was taken before is new again.
            assert!(name == "style id reused" || store.apply(fresh).is_err(), "{name} with a reset");
            assert_eq!((contents(&store.held), store.seq()), (before.clone(), 1), "{name}");
        }
        let skipped = TreeUpdate { seq: 3, ..update(2, &[], vec![fragment(2, &[1])]) };
        assert_eq!(store.apply(skipped), Err(WireError::OutOfOrder { expected: 2, got: 3 }));
        store.apply(chain(MAX_TREE_DEPTH as usize - 1, 1)).unwrap();
    }

    /// A small update whose styles or nodes stand for gigabytes once every use of them is a copy of its own.
    #[test]
    fn a_small_update_that_builds_a_heavy_tree_is_refused() {
        let grids = Style { grid_template_areas: vec![vec![String::new(); 100]; 20], ..Style::default() };
        let shadow = BoxShadow { offset_x: 0.0, offset_y: 0.0, blur_radius: 0.0, spread_radius: 0.0, color: Color::WHITE };
        let shadows = Style { additional_shadows: vec![shadow; 100], ..Style::default() };
        let pseudo = nested_style(10);
        for (name, style) in [("plain", Style::default()), ("grids", grids), ("shadows", shadows), ("before_style", pseudo)] {
            // Five levels of ten children over a span: 111 111 nodes from 6.
            let mut b = TreeBuilder::new();
            let id = b.style(&Style { background_image: None, ..style });
            let mut root = b.node(Node::Span { style: id, text: "x".into() });
            for _ in 0..5 {
                root = b.node(Node::Fragment(vec![root; 10]));
            }
            let tree = b.finish(root);
            assert!(matches!(TreeSender::default().update(&tree, 0), Err(WireError::BadTree("a tree too large"))), "{name}");
            let styles = tree.styles.list.iter().map(|s| (StyleId(1), s.style.clone())).collect();
            let mut nodes: Vec<_> = tree.nodes.clone().into_iter().collect();
            nodes.iter_mut().for_each(|(_, node)| node.for_each_style_mut(|id| *id = StyleId(1)));
            let below = |hash: &NodeHash| std::iter::successors(Some(hash), |at| tree.nodes[*at].children().first()).count();
            nodes.sort_by_key(|(hash, _)| below(hash));
            let update = TreeUpdate { seq: 1, reset: true, acked: 0, root, styles, nodes, scrolls: Vec::new() };
            let bytes = encode(&update).unwrap();
            assert!(bytes.len() < 20_000, "{name}: {} bytes", bytes.len());
            let mut store = TreeStore::default();
            assert_eq!(store.apply(decode(&bytes).unwrap()), Err(WireError::BadTree("a tree too large")), "{name}");
            assert!(store.is_empty(), "{name}");
        }
    }

    #[test]
    fn a_tree_over_the_limits_is_not_sent() {
        let (mut sender, mut store) = (TreeSender::default(), TreeStore::default());
        send(&mut sender, &mut store, &rows_tree(2, |i| i.to_string())).unwrap();
        let before = contents(&sender.held);
        let nested = |levels: usize| {
            let mut b = TreeBuilder::new();
            let style = b.style(&Style::default());
            let mut root = b.node(Node::Span { style, text: "x".into() });
            for _ in 1..levels {
                root = div(&mut b, style, vec![root]);
            }
            b.finish(root)
        };
        let huge_style = {
            let mut b = TreeBuilder::new();
            let style = b.style(&Style { grid_template_areas: vec![vec!["a".repeat(MAX_STYLE_BYTES)]], ..red() });
            let root = div(&mut b, style, vec![]);
            b.finish(root)
        };
        let unknown_root = TreeBuilder::new().finish(H);
        for tree in [nested(MAX_TREE_DEPTH as usize + 1), huge_style, unknown_root] {
            assert!(matches!(sender.update(&tree, 0), Err(WireError::BadTree(_))));
            assert_eq!(contents(&sender.held), before);
        }
        let deepest = nested(MAX_TREE_DEPTH as usize);
        send(&mut sender, &mut store, &deepest).unwrap();
        assert_shows(&store, &deepest);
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
        let deep = |levels| {
            let styles = vec![(StyleId(1), nested_style(levels))];
            encode(&TreeUpdate { styles, ..update(1, &[], vec![span(1)]) }).unwrap()
        };
        // The deepest style the byte limit lets through decodes on a test thread; a deeper one is refused by its size.
        let one = wire_styles::strip(&Style::default()).0;
        let one = postcard::to_allocvec(&one).unwrap().len();
        let bare = wire_styles::strip(&nested_style(MAX_STYLE_BYTES / one)).0;
        assert_eq!(postcard::from_bytes::<Style>(&postcard::to_allocvec(&bare).unwrap()).unwrap(), bare);
        let fits = MAX_STYLE_LEVELS.min(MAX_STYLE_BYTES / one);
        assert_eq!(decode::<TreeUpdate>(&deep(fits)).unwrap().styles[0].1, nested_style(fits));
        assert!(decode::<TreeUpdate>(&deep(500)).is_err());

        let many = TreeUpdate { nodes: vec![span(1); MAX_UPDATE_NODES + 1], ..update(1, &[], vec![]) };
        assert!(decode::<TreeUpdate>(&encode(&many).unwrap()).is_err());
        let wide = Node::Fragment(vec![H; MAX_CHILDREN + 1]);
        assert!(decode::<Node>(&encode(&wide).unwrap()).is_err());
        // A count of 2^32 - 1 children with none behind it.
        assert!(decode::<Node>(&[7, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F]).is_err());

        let tree = Model::random(&mut Rng(7), 5).tree();
        let update = TreeSender::default().update(&tree, 0).unwrap().unwrap();
        let bytes = encode(&update).unwrap();
        for end in 0..bytes.len() {
            assert!(decode::<TreeUpdate>(&bytes[..end]).is_err(), "cut at {end}");
        }
        let mut rng = Rng(11);
        for _ in 0..20_000 {
            let mut bad = bytes.clone();
            for _ in 0..=rng.below(3) {
                let at = rng.below(bad.len());
                bad[at] = rng.below(256) as u8;
            }
            if let Ok(update) = decode::<TreeUpdate>(&bad) {
                let _ = TreeStore::default().apply(update);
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
            let rows: Vec<NodeHash> = (0..rows)
                .map(|i| {
                    let leaf = |b: &mut TreeBuilder, n: usize, text: String| {
                        let style = b.style(&styles[(i + n) % styles.len()]);
                        b.node(Node::Span { style, text })
                    };
                    let name = leaf(&mut b, 0, format!("Item number {i}"));
                    let detail = leaf(&mut b, 1, if i == changed { "edited".into() } else { format!("detail of {i}") });
                    let label = leaf(&mut b, 2, format!("Open {i}"));
                    let value = leaf(&mut b, 3, format!("{}.00", i * 7));
                    let (style, hover) = (b.style(&styles[(i + 4) % 40]), b.style(&styles[(i + 5) % 40]));
                    let button = b.node(Node::Button {
                        style,
                        hover_style: Some(hover),
                        ancestor_hover_style: None,
                        hover_anchor: false,
                        click: Some(Target(i as u64)),
                        children: vec![label],
                        select: None,
                    });
                    let style = b.style(&styles[(i + 6) % 40]);
                    let cell = div(&mut b, style, vec![value]);
                    let style = b.style(&styles[i % 40]);
                    div(&mut b, style, vec![name, detail, button, cell])
                })
                .collect();
            let style = b.style(&styles[0]);
            let root = div(&mut b, style, rows);
            b.finish(root)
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
                let tree = black_box(build(rows, usize::MAX));
                builds.push(start.elapsed());
                let start = Instant::now();
                let first = sender.update(&tree, 0).unwrap().unwrap();
                firsts.push(start.elapsed());
                first_len = encode(&first).unwrap().len();
                let changed = build(rows, round);
                let start = Instant::now();
                let next = sender.update(&changed, 0).unwrap().unwrap();
                nexts.push(start.elapsed());
                next_len = encode(&next).unwrap().len();
                assert_eq!(next.nodes.len(), 3);
            }
            // The share of the build that is finding each node's styles, most of them seen before.
            let uses = rows * 8 + 1;
            let mut b = TreeBuilder::new();
            let start = Instant::now();
            for i in 0..uses {
                black_box(b.style(&styles[i % styles.len()]));
            }
            let lookups = start.elapsed();
            println!(
                "{} nodes: build and hash {:?} (of which {uses} style lookups {lookups:?}), first update {:?} and \
                 {first_len} bytes, one leaf changed {:?} and {next_len} bytes",
                rows * 7 + 1,
                median(builds),
                median(firsts),
                median(nexts),
            );
        }
    }
}
