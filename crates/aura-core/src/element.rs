//! Declarative Element tree definitions for Aura / Ract UI.

use std::ops::Deref;
use std::rc::Rc;
use std::sync::Arc;

use aura_layout::{ComputedRect, DisplayMode, Style};

/// A closure of an element, and the key that names it. A clone is the same closure under the same key.
///
/// The key is for a server that sends the tree without its closures: the client names a closure by it. It is the same each
/// time the element is rendered, though the closure is a new one. 0 is no key, which is what a closure gets here.
pub struct Handler<F: ?Sized> {
    run: Rc<F>,
    key: u64,
}

impl<F: ?Sized> Handler<F> {
    pub fn with_key(self, key: u64) -> Self {
        Self { key, ..self }
    }

    pub fn key(&self) -> u64 {
        self.key
    }

    /// Whether both are the same closure.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.run, &other.run)
    }
}

impl<F: ?Sized> Clone for Handler<F> {
    fn clone(&self) -> Self {
        Self { run: Rc::clone(&self.run), key: self.key }
    }
}

impl<F: ?Sized> Deref for Handler<F> {
    type Target = F;

    fn deref(&self) -> &F {
        &self.run
    }
}

pub type ClickHandler = Handler<dyn Fn()>;
pub type TextChangeHandler = Handler<dyn Fn(String)>;
pub type LayoutHandler = Handler<dyn Fn(LayoutBox)>;

impl Handler<dyn Fn()> {
    pub fn new(run: impl Fn() + 'static) -> Self {
        Self { run: Rc::new(run), key: 0 }
    }

    /// The handler of a disabled control: it takes the click, so what is behind the control does not get it, and does nothing.
    pub fn inert() -> Self {
        Self::new(|| {}).with_key(u64::MAX)
    }

    pub fn is_inert(&self) -> bool {
        self.key == u64::MAX
    }
}

impl Handler<dyn Fn(String)> {
    pub fn new(run: impl Fn(String) + 'static) -> Self {
        Self { run: Rc::new(run), key: 0 }
    }
}

impl Handler<dyn Fn(LayoutBox)> {
    pub fn new(run: impl Fn(LayoutBox) + 'static) -> Self {
        Self { run: Rc::new(run), key: 0 }
    }
}

impl Handler<dyn Fn(PointerKind, f32, f32, u64) -> bool> {
    pub fn new(run: impl Fn(PointerKind, f32, f32, u64) -> bool + 'static) -> Self {
        Self { run: Rc::new(run), key: 0 }
    }
}

#[derive(Clone, Copy)]
pub struct LayoutBox {
    pub rect: ComputedRect,
    /// Top, right, bottom, left.
    pub padding: [f32; 4],
    /// Top, right, bottom, left.
    pub border: [f32; 4],
    pub scroll: crate::scrolling::ScrollMetrics,
}

/// What a pointer handler hears. The discriminant is the kind's bit index in a `PointerSpec::kinds` mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerKind {
    Enter = 0,
    Leave = 1,
    Over = 2,
    Out = 3,
    Move = 4,
}

impl PointerKind {
    /// This kind's bit in a `PointerSpec::kinds` mask.
    pub const fn bit(self) -> u8 {
        1 << (self as u8)
    }
}

/// Called with the kind, the pointer's window position in CSS pixels, and the key of the innermost box under the pointer
/// (the box itself for enter and leave). Returns whether the handler changed state, so the frame has to be drawn again.
pub type PointerHandler = Handler<dyn Fn(PointerKind, f32, f32, u64) -> bool>;

/// A box that hears the pointer: its key, which is stable across frames, the kinds it wants as a mask of `PointerKind::bit`,
/// and the handler. A box that wants no kind is not a pointer box at all.
#[derive(Clone)]
pub struct PointerSpec {
    pub key: u64,
    pub kinds: u8,
    pub handler: PointerHandler,
    /// The `:hover` styles of an inline element, for the runs of the paragraph it joins. A box outside a paragraph ignores it.
    pub hover: Option<Rc<InlineHover>>,
}

/// The `:hover` styles of one inline element: its own style with no hover, with the element hovered and with only an ancestor
/// hovered.
#[derive(PartialEq)]
pub struct InlineHover {
    pub base: Style,
    pub hovered: Option<Style>,
    pub within: Option<Style>,
}

/// The `:hover` styles of one run of a paragraph, worked out from the inline elements around it and the anchors above.
#[derive(Clone, PartialEq)]
pub struct RunHover {
    /// The elements with a `:hover` state, outermost first, each named by a number its paragraph does not give to another.
    pub keys: Vec<u64>,
    /// The run's style while the pointer is on `keys[n]` and the elements around it, one for each key.
    pub styles: Vec<Style>,
    /// The run's style while only a box above the paragraph that a `:hover` rule names is hovered.
    pub within: Option<Style>,
}

/// What a `<select>` needs to open: its options as (value, label), the selected one, and the handler a choice calls. A select
/// with no handler still opens, and a choice in it runs nothing.
#[derive(Clone)]
pub struct SelectInfo {
    pub options: Vec<(String, String)>,
    pub selected: usize,
    pub on_choose: Option<TextChangeHandler>,
}

#[derive(Clone)]
pub struct TextInputProps {
    /// What names it for the focus. An input with none is disabled: it takes no focus, so no text, and swallows its clicks.
    pub id: String,
    pub value: String,
    pub placeholder: String,
    pub multiline: bool,
    pub auto_focus: bool,
    pub focused_style: Style,
    pub placeholder_style: Style,
    pub style: Style,
    pub on_change: Option<TextChangeHandler>,
    pub on_key_down: Option<TextChangeHandler>,
}

#[derive(Clone)]
pub struct ScrollViewProps {
    pub id: String,
    pub style: Style,
    pub children: Vec<Element>,
}

#[derive(Clone)]
pub struct ImageProps {
    pub key: u64,
    pub rgba: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    pub style: Style,
    /// Hit-tested like a Div's click handler, so an image with `onClick` is clickable.
    // shortcut: an image has no hover style, unlike a Div, and aura-core has no cursor; upgrade by adding hover_style here.
    pub on_click: Option<ClickHandler>,
    /// The file in the app's folder the pixels came from, if any (see `aura_render::AssetFile`).
    pub file: Option<std::sync::Arc<aura_render::AssetFile>>,
}

/// One styled piece of an `Element::Paragraph`.
#[derive(Clone)]
pub struct InlineRun {
    pub text: String,
    /// Resolved text style: font, color, decorations, background and line height.
    pub style: Style,
    /// Handler of the nearest inline ancestor that has one.
    pub on_click: Option<ClickHandler>,
    /// The parts of `text` that inline elements with pointer handlers hold, in order.
    pub pointer: Box<[PointerSpan]>,
    /// Set when a `:hover` rule restyles this run.
    pub hover: Option<Box<RunHover>>,
    /// The inline elements around this run that the app measures or scrolls to, or that have a box, outermost first.
    pub boxes: Box<[RunBox]>,
}

/// An inline element the app measures or scrolls to, which is where its runs are, or one with a box around them.
#[derive(Clone)]
pub enum RunBox {
    Measure(LayoutHandler),
    /// The key of `Element::Anchor`.
    Anchor(u64),
    Box(Rc<InlineBox>),
}

/// The box of an inline element with padding, a border or a rounded background. Its left edge is before its first text and
/// its right one after its last, in the line; the top and bottom ones take no room, as in a browser.
#[derive(Clone)]
pub struct InlineBox {
    /// Names the element in its paragraph: the runs with a box of this key are in the same one.
    pub key: u64,
    /// Its padding, border, background and shadows, with the font that says how tall it is. A length other than px is 0.
    pub style: Style,
    /// Set when the element or one around it has a `:hover` state. The last key is the innermost of them.
    pub hover: Option<Box<RunHover>>,
    pub on_click: Option<ClickHandler>,
    /// The element and those around it that hear the pointer, outermost first.
    pub pointer: Vec<PointerSpec>,
    /// How many of the `RunBox`es right before this one are of the same element: their rect is this box.
    pub own: usize,
}

impl RunBox {
    /// Whether both are of one element.
    pub fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Measure(a), Self::Measure(b)) => a.ptr_eq(b),
            (Self::Anchor(a), Self::Anchor(b)) => a == b,
            (Self::Box(a), Self::Box(b)) => a.key == b.key,
            _ => false,
        }
    }
}

impl InlineRun {
    /// The boxes around the run, outermost first, each with its place in `boxes`.
    pub fn inline_boxes(&self) -> impl DoubleEndedIterator<Item = (usize, &Rc<InlineBox>)> {
        self.boxes.iter().enumerate().filter_map(|(at, run_box)| match run_box {
            RunBox::Box(inline) => Some((at, inline)),
            _ => None,
        })
    }
}

/// A part of a run's text that hears the pointer: its bytes in the text, and the inline elements around them that take a
/// pointer handler, outermost first.
#[derive(Clone)]
pub struct PointerSpan {
    pub range: std::ops::Range<usize>,
    pub specs: Vec<PointerSpec>,
}

#[derive(Clone)]
pub enum Element {
    Div {
        style: Style,
        hover_style: Option<Style>,
        /// The style while an ancestor is hovered, on an element that a `:hover` rule reaches from above.
        ancestor_hover_style: Option<Style>,
        /// Whether a `:hover` rule names this element as an ancestor, so a hover over its box reaches its descendants.
        hover_anchor: bool,
        on_click: Option<ClickHandler>,
        children: Vec<Element>,
    },
    Span {
        style: Style,
        text: String,
    },
    /// Text-only block content laid out as one paragraph (see `inline`).
    Paragraph {
        style: Style,
        runs: Vec<InlineRun>,
        on_click: Option<ClickHandler>,
    },
    Button {
        style: Style,
        hover_style: Option<Style>,
        ancestor_hover_style: Option<Style>,
        hover_anchor: bool,
        on_click: Option<ClickHandler>,
        children: Vec<Element>,
        /// Set on a `<select>`'s box. The server marks it for a client to open, when the frame asks for that.
        select: Option<SelectInfo>,
    },
    ScrollView(ScrollViewProps),
    TextInput(TextInputProps),
    Image(ImageProps),
    Fragment(Vec<Element>),
    Measured(Box<Element>, LayoutHandler),
    Background(Box<Element>, ImageProps),
    /// The element's box hears the pointer: its enter, leave, over, out and move, as its spec asks.
    Pointer(Box<Element>, PointerSpec),
    /// The element's box can be named by a scroll request (see `scrolling`), by this key.
    Anchor(Box<Element>, u64),
}

impl Element {
    pub fn div(style: Style, on_click: Option<ClickHandler>, children: Vec<Element>) -> Self {
        Self::Div {
            style,
            hover_style: None,
            ancestor_hover_style: None,
            hover_anchor: false,
            on_click,
            children,
        }
    }

    pub fn span(style: Style, text: impl Into<String>) -> Self {
        Self::Span {
            style,
            text: text.into(),
        }
    }

    pub fn button(style: Style, on_click: Option<ClickHandler>, children: Vec<Element>) -> Self {
        Self::Button {
            style,
            hover_style: None,
            ancestor_hover_style: None,
            hover_anchor: false,
            on_click,
            children,
            select: None,
        }
    }

    /// The levels of the tree, 1 for an element that holds no other.
    pub fn depth(&self) -> usize {
        self.levels(&|_| 1)
    }

    /// The levels its layout goes down: a table is two.
    pub(crate) fn stack_levels(&self) -> usize {
        self.levels(&|element| match element {
            Self::Div { style, .. } | Self::Button { style, .. } if style.display == DisplayMode::Table => 2,
            _ => 1,
        })
    }

    /// The most that the elements from here down to a leaf add up to.
    fn levels(&self, own: &dyn Fn(&Self) -> usize) -> usize {
        let below = match self {
            Self::Div { children, .. } | Self::Button { children, .. } | Self::Fragment(children) => children.as_slice(),
            Self::ScrollView(props) => props.children.as_slice(),
            Self::Measured(inner, _) | Self::Background(inner, _) | Self::Pointer(inner, _) | Self::Anchor(inner, _) => {
                std::slice::from_ref(&**inner)
            }
            Self::Span { .. } | Self::Paragraph { .. } | Self::TextInput(_) | Self::Image(_) => &[],
        };
        own(self) + below.iter().map(|child| child.levels(own)).max().unwrap_or(0)
    }
}

impl From<String> for Element {
    fn from(text: String) -> Self {
        Self::Span {
            style: Style::default(),
            text,
        }
    }
}

impl From<&str> for Element {
    fn from(text: &str) -> Self {
        Self::Span {
            style: Style::default(),
            text: text.to_string(),
        }
    }
}
