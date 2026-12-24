//! The screen's tree on the wire (`docs/REMOTE.md`, part A): the server sends the `Element` tree without its closures, and
//! the client rebuilds it and runs the engine itself. This module has the types only, with no socket and no engine.
//!
//! A node is addressed by the hash of its content, its children included (`NodeHash`), so an update carries only the nodes
//! the client does not hold: a changed leaf travels with its ancestors, and a subtree that repeats travels once. Styles go
//! once each, in a table of the connection (`StyleId`); a node's hash takes the content of its styles, not their ids, so it
//! is the same on every connection.

use std::collections::HashMap;

use aura_layout::Style;
use aura_render::content_digest;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use crate::frame::bounded;
use crate::WireError;

/// The most children of one node, runs of one paragraph, and options of one select.
pub const MAX_CHILDREN: usize = 65_536;
/// The longest text a `Change` carries, in bytes. It leaves room for the rest of a client message.
pub const MAX_CHANGE_BYTES: usize = 60 * 1024;
/// The longest key name a `KeyDown` carries, in bytes.
pub const MAX_KEY_BYTES: usize = 64;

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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Target(pub u64);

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
            Node::Fragment(_) | Node::Measured { .. } | Node::Pointer { .. } => {}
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
            Node::Measured { child, .. } | Node::Background { child, .. } | Node::Pointer { child, .. } => {
                std::slice::from_ref(child)
            }
            Node::Span { .. } | Node::Paragraph { .. } | Node::TextInput { .. } | Node::Image(_) => &[],
        }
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
    styles: Vec<TreeStyle>,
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
        self.styles.get(id.0 as usize).map(|s| &s.style)
    }
}

/// Builds a `Tree` from the leaves up: `style` gives the id of a style, and `node` the hash of a node, which its parent
/// then names.
#[derive(Debug, Default)]
pub struct TreeBuilder {
    nodes: HashMap<NodeHash, Node>,
    styles: Vec<TreeStyle>,
    /// The id of each style by its encoding, so that a style is hashed once however many nodes use it.
    ids: HashMap<Vec<u8>, StyleId>,
    scratch: Vec<u8>,
    used: Vec<StyleId>,
}

impl TreeBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// The id of `style` in this tree: the same one for equal styles.
    pub fn style(&mut self, style: &Style) -> StyleId {
        self.scratch.clear();
        encode_into(style, &mut self.scratch);
        if let Some(id) = self.ids.get(self.scratch.as_slice()) {
            return *id;
        }
        let id = StyleId(u32::try_from(self.styles.len()).expect("a tree has at most u32::MAX styles"));
        self.styles.push(TreeStyle { hash: NodeHash::of(&self.scratch), style: style.clone() });
        self.ids.insert(self.scratch.clone(), id);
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
            self.scratch.extend_from_slice(&self.styles[id.0 as usize].hash.0);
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
    /// The `TreeUpdate::seq` of the screen the client saw the node in.
    pub frame: u64,
    /// The number of this action, so that the server runs it once.
    pub seq: u64,
    pub kind: ActKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ActKind {
    Click,
    /// The whole value of a text input after an edit.
    Change(#[serde(deserialize_with = "text::<_, MAX_CHANGE_BYTES>")] String),
    /// The name of a key pressed in a focused text input ("Enter", "ArrowUp"), as `on_key_down` takes it.
    KeyDown(#[serde(deserialize_with = "text::<_, MAX_KEY_BYTES>")] String),
    /// The index of the option chosen in a select. The server takes the value from its own options.
    Choose(u32),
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

fn text<'de, D: Deserializer<'de>, const MAX: usize>(deserializer: D) -> Result<String, D::Error> {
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

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use aura_layout::Color;

    use super::*;
    use crate::{decode, encode};

    const H: NodeHash = NodeHash([1; 16]);
    const T: Target = Target(9);

    fn red() -> Style {
        Style { background_color: Color::hex("#f00"), ..Style::default() }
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
            Node::Paragraph { style: a, runs: vec![Run { text: "r".into(), style: b, click: Some(T) }], click: Some(T) },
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
            ActKind::Click,
            ActKind::Change("a".repeat(MAX_CHANGE_BYTES)),
            ActKind::KeyDown("Enter".into()),
            ActKind::Choose(3),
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
            ActKind::Change("a".repeat(MAX_CHANGE_BYTES + 1)),
            ActKind::KeyDown("a".repeat(MAX_KEY_BYTES + 1)),
            ActKind::Pointer { kind: PointerKind::Move, x: f32::NAN, y: 0.0, target: 8 },
            ActKind::Layout { x: 0.0, y: 0.0, width: 0.0, height: 0.0, padding: [f32::INFINITY; 4], border: [0.0; 4] },
        ];
        for kind in bad {
            let bytes = encode(&Act { target: T, frame: 0, seq: 0, kind }).unwrap();
            assert!(decode::<Act>(&bytes).is_err());
        }
    }
}
