//! A rendered `Element` tree as a client gets it: the nodes of `ract_remote::tree`, without the closures, and a table that
//! finds each closure again by the `Target` its node carries.

use std::collections::HashMap;

use aura_core::events::HitTarget;
use aura_core::scrolling::{ScrollAction, ScrollAlign, ScrollRequest};
use aura_core::{
    ClickHandler, ComputedRect, Element, Handler, ImageProps, InlineRun, RunBox, PointerHandler, PointerKind, PointerSpec, SelectInfo, Style,
    TextChangeHandler,
};
use ract_remote::tree::{self, ActKind, RunHover, Image, Node, PointerHost, PointerSpan, Run, Select, Target, Tree, TreeBuilder};
use ract_remote::tree::{PointerKind as WireKind, Scroll, ScrollAction as WireAction, ScrollAlign as WireAlign, StyleId};
use ract_remote::{AssetPolicy, ImageSender, ServerMsg};

// The deepest screen drawn is the deepest tree a client takes.
const _: () = assert!(aura_core::depth::MAX_DEPTH == ract_remote::tree::MAX_TREE_DEPTH as usize);

/// A closure of the screen, with what its call needs from the server's side.
enum Action {
    Click(ClickHandler),
    /// The handler of a text input, and the text the app gives it.
    Change(TextChangeHandler, String),
    KeyDown(TextChangeHandler),
    /// The handler of a select, and the value of each of its options.
    Choose(TextChangeHandler, Vec<String>),
    /// A pointer handler, and the mask of the kinds it hears.
    Pointer(PointerHandler, u8),
    /// The server lays a measured node out itself, so its closure is not called from here.
    Layout(aura_core::LayoutHandler),
}

/// The closures of the last screen rendered. The runtime numbers its callbacks anew in each render, so a closure of an
/// earlier screen would run another callback: only the last screen's are kept.
#[derive(Default)]
pub(crate) struct Handlers {
    actions: HashMap<Target, Action>,
}

impl Handlers {
    /// Runs the closure of `target` with what `kind` carries. A target the screen does not have, or one whose closure takes
    /// something else, runs nothing: the screen may have changed since the client saw it.
    pub(crate) fn run(&self, target: Target, kind: &ActKind) {
        match (self.actions.get(&target), kind) {
            (Some(Action::Click(handler)), &ActKind::Click { x, y, width, height }) => {
                // As the window clicks it, so the app reads the box clicked as the event's target.
                HitTarget { index: 0, rect: ComputedRect { x, y, width, height }, on_click: handler.clone() }.click();
            }
            (Some(Action::Change(handler, value)), ActKind::Change(edit)) => {
                let new = edit.apply(value);
                if new != *value {
                    handler(new);
                }
            }
            (Some(Action::KeyDown(handler)), ActKind::KeyDown(key)) => handler(key.clone()),
            (Some(Action::Choose(handler, values)), ActKind::Choose { index, value }) => {
                if values.get(*index as usize) == Some(value) {
                    handler(value.clone());
                }
            }
            (Some(Action::Pointer(handler, kinds)), &ActKind::Pointer { kind, x, y, target }) => {
                let kind = match kind {
                    WireKind::Enter => PointerKind::Enter,
                    WireKind::Leave => PointerKind::Leave,
                    WireKind::Over => PointerKind::Over,
                    WireKind::Out => PointerKind::Out,
                    WireKind::Move => PointerKind::Move,
                };
                if kinds & kind.bit() != 0 {
                    // The app says itself when the call changed its state, and the next render asks it.
                    let _ = handler(kind, x, y, target);
                }
            }
            _ => {}
        }
    }

    /// The target of a closure, which `make` puts in the table. It is the closure's key, which is the same in every render.
    /// A key that another closure of this screen has taken is hashed again until it is free. The walk meets the closures in
    /// the order of the tree, so the outcome is the same in every render of the same tree.
    fn add<F: ?Sized>(&mut self, handler: &Handler<F>, same: impl Fn(&Action) -> bool, make: impl FnOnce() -> Action) -> Target {
        let mut target = Target(handler.key());
        loop {
            match self.actions.get(&target) {
                // 0 is the key of a closure that has none, and `NOTHING` is no closure's.
                None if target.0 != 0 && target != Target::NOTHING => {
                    self.actions.insert(target, make());
                    return target;
                }
                Some(taken) if same(taken) => return target,
                _ => target = Target(ract_js::fnv1a64(&target.0.to_le_bytes())),
            }
        }
    }
}

/// One rendered screen.
pub(crate) struct Screen {
    pub(crate) tree: Tree,
    pub(crate) handlers: Handlers,
    /// The images the connection has not had, which go before the tree.
    pub(crate) images: Vec<ServerMsg>,
    /// The ids of its scroll views.
    pub(crate) views: Vec<String>,
    /// Whether the app reads the box of a node, so the server has to lay the screen out.
    pub(crate) measured: bool,
}

/// The screen of `root`. `last` is the tree of the screen before, whose styles are used again.
///
/// What `display: none` hides is left out where the engine makes no box of it either. The engine does keep an empty box for a
/// hidden scroll view, span or image, so those stay, without their children, text or pixels.
pub(crate) fn screen_of(root: &Element, last: Option<Tree>, images: &mut ImageSender, assets: &AssetPolicy) -> Screen {
    let builder = last.map_or_else(TreeBuilder::new, TreeBuilder::after);
    let mut walk =
        Walk { builder, handlers: Handlers::default(), images, assets, new_images: Vec::new(), views: Vec::new(), measured: false };
    if !walk.node(root) {
        walk.builder.leaf(Node::Fragment);
    }
    Screen {
        tree: walk.builder.finish(),
        handlers: walk.handlers,
        images: walk.new_images,
        views: walk.views,
        measured: walk.measured,
    }
}

struct Walk<'a> {
    builder: TreeBuilder,
    handlers: Handlers,
    images: &'a mut ImageSender,
    assets: &'a AssetPolicy,
    new_images: Vec<ServerMsg>,
    views: Vec<String>,
    measured: bool,
}

fn hidden(style: &Style) -> bool {
    style.display == aura_core::DisplayMode::None
}

/// Whether a replaced element has no box: `display: contents` leaves it none, as `none` does.
fn contents(style: &Style) -> bool {
    style.display == aura_core::DisplayMode::Contents
}

/// A scroll of the app's as the client gets it. An offset may be any number of the app's: one that is none is 0 to a browser,
/// and an infinite one is past the end.
pub(crate) fn wire_scroll(request: &ScrollRequest) -> Scroll {
    let offset = |v: f32| if v.is_nan() { 0.0 } else { v.clamp(f32::MIN, f32::MAX) };
    let align = |align| match align {
        ScrollAlign::Start => WireAlign::Start,
        ScrollAlign::Center => WireAlign::Center,
        ScrollAlign::End => WireAlign::End,
        ScrollAlign::Nearest => WireAlign::Nearest,
    };
    let action = match request.action {
        ScrollAction::To { top, left } => WireAction::To { top: top.map(offset), left: left.map(offset) },
        ScrollAction::IntoView { block, inline } => WireAction::IntoView { block: align(block), inline: align(inline) },
    };
    Scroll { seq: request.seq, key: request.key, action }
}

impl Walk<'_> {
    /// Adds `el` and all it holds. False, and nothing added, when the engine makes no box of it.
    fn node(&mut self, el: &Element) -> bool {
        self.builder.open();
        let node = self.content(el);
        let made = node.is_some();
        match node {
            Some(node) => self.builder.close(node),
            None => self.builder.cancel(),
        }
        made
    }

    /// Adds what `el` holds, and gives the node of `el` itself.
    fn content(&mut self, el: &Element) -> Option<Node> {
        let node = match el {
            Element::Div { style, hover_style, ancestor_hover_style, hover_anchor, on_click, children } => {
                if hidden(style) {
                    return None;
                }
                let node = Node::Div {
                    style: self.builder.style(style),
                    hover_style: self.optional(hover_style),
                    ancestor_hover_style: self.optional(ancestor_hover_style),
                    hover_anchor: *hover_anchor,
                    click: self.click(on_click),
                };
                self.nodes(children);
                node
            }
            Element::Button { style, hover_style, ancestor_hover_style, hover_anchor, on_click, children, select } => {
                if hidden(style) {
                    return None;
                }
                let node = Node::Button {
                    style: self.builder.style(style),
                    hover_style: self.optional(hover_style),
                    ancestor_hover_style: self.optional(ancestor_hover_style),
                    hover_anchor: *hover_anchor,
                    click: self.click(on_click),
                    select: select.as_ref().map(|select| self.select(select)),
                };
                self.nodes(children);
                node
            }
            Element::Span { style, text } => {
                Node::Span { style: self.builder.style(style), text: if hidden(style) { String::new() } else { text.clone() } }
            }
            Element::Paragraph { style, runs, on_click } => {
                if hidden(style) {
                    return None;
                }
                Node::Paragraph {
                    style: self.builder.style(style),
                    runs: runs.iter().map(|run| self.run(run)).collect(),
                    click: self.click(on_click),
                }
            }
            Element::ScrollView(props) => {
                if !contents(&props.style) {
                    self.views.push(props.id.clone());
                }
                if !hidden(&props.style) {
                    self.nodes(&props.children);
                }
                Node::ScrollView { id: props.id.clone(), style: self.builder.style(&props.style) }
            }
            Element::TextInput(props) => {
                if hidden(&props.style) || contents(&props.style) {
                    return None;
                }
                Node::TextInput {
                    id: props.id.clone(),
                    value: props.value.clone(),
                    placeholder: props.placeholder.clone(),
                    multiline: props.multiline,
                    auto_focus: props.auto_focus,
                    focused_style: self.builder.style(&props.focused_style),
                    placeholder_style: self.builder.style(&props.placeholder_style),
                    style: self.builder.style(&props.style),
                    change: props.on_change.as_ref().map(|h| {
                        self.handlers.add(h, |a| matches!(a, Action::Change(o, _) if o.ptr_eq(h)), || {
                            Action::Change(h.clone(), props.value.clone())
                        })
                    }),
                    key_down: props.on_key_down.as_ref().map(|h| {
                        self.handlers.add(h, |a| matches!(a, Action::KeyDown(o) if o.ptr_eq(h)), || Action::KeyDown(h.clone()))
                    }),
                }
            }
            Element::Image(props) => {
                if contents(&props.style) {
                    return None;
                }
                Node::Image(self.image(props, !hidden(&props.style)))
            }
            Element::Fragment(items) => {
                self.nodes(items);
                Node::Fragment
            }
            Element::Measured(inner, handler) => {
                self.wrapped(inner)?;
                self.measured = true;
                let same = |a: &Action| matches!(a, Action::Layout(other) if other.ptr_eq(handler));
                Node::Measured { layout: self.handlers.add(handler, same, || Action::Layout(handler.clone())) }
            }
            Element::Background(inner, image) => {
                self.wrapped(inner)?;
                Node::Background { image: self.image(image, true) }
            }
            // A wrapper for hover styles alone is no box: inside a paragraph its runs carry them.
            Element::Pointer(inner, spec) if spec.kinds == 0 => return self.content(inner),
            Element::Pointer(inner, spec) => {
                self.wrapped(inner)?;
                Node::Pointer { key: spec.key, kinds: spec.kinds, target: self.pointer(spec) }
            }
            Element::Anchor(inner, key) => {
                self.wrapped(inner)?;
                Node::Anchor { key: *key }
            }
        };
        Some(node)
    }

    /// Adds the child of a wrapper, which has no node when the child has none.
    fn wrapped(&mut self, inner: &Element) -> Option<()> {
        self.node(inner).then_some(())
    }

    fn nodes(&mut self, children: &[Element]) {
        for child in children {
            self.node(child);
        }
    }

    fn optional(&mut self, style: &Option<Style>) -> Option<StyleId> {
        style.as_ref().map(|style| self.builder.style(style))
    }

    fn run(&mut self, run: &InlineRun) -> Run {
        let mut pointer = Vec::with_capacity(run.pointer.len());
        for span in run.pointer.iter() {
            let hosts = self.hosts(&span.specs);
            // A run's text is far shorter than 4 GiB: a message that carries it is at most 8 MiB.
            pointer.push(PointerSpan { start: span.range.start as u32, end: span.range.end as u32, hosts });
        }
        let hover = self.run_hover(run.hover.as_deref());
        // The server lays the runs out and calls the measured ones itself, as for a measured node: the client hears only of
        // the keys it may have to scroll to, and of the boxes it paints.
        let mut boxes = Vec::new();
        for (at, run_box) in run.boxes.iter().enumerate() {
            match run_box {
                RunBox::Measure(_) => self.measured = true,
                RunBox::Anchor(key) => boxes.push(tree::RunBox::Anchor(*key)),
                RunBox::Box(inline) => {
                    let own = &run.boxes[at.saturating_sub(inline.own)..at];
                    boxes.push(tree::RunBox::Box(tree::InlineBox {
                        key: inline.key,
                        style: self.builder.style(&inline.style),
                        hover: self.run_hover(inline.hover.as_deref()),
                        click: self.click(&inline.on_click),
                        pointer: self.hosts(&inline.pointer),
                        own: own.iter().filter(|run_box| matches!(run_box, RunBox::Anchor(_))).count() as u32,
                    }));
                }
            }
        }
        Run { text: run.text.clone(), style: self.builder.style(&run.style), click: self.click(&run.on_click), pointer, hover, boxes }
    }

    fn run_hover(&mut self, hover: Option<&aura_core::RunHover>) -> Option<RunHover> {
        hover.map(|hover| RunHover {
            keys: hover.keys.clone(),
            styles: hover.styles.iter().map(|style| self.builder.style(style)).collect(),
            within: self.optional(&hover.within),
        })
    }

    fn hosts(&mut self, specs: &[PointerSpec]) -> Vec<PointerHost> {
        specs.iter().map(|spec| PointerHost { key: spec.key, kinds: spec.kinds, target: self.pointer(spec) }).collect()
    }

    fn pointer(&mut self, spec: &PointerSpec) -> Target {
        let same = |a: &Action| matches!(a, Action::Pointer(other, _) if other.ptr_eq(&spec.handler));
        let make = || Action::Pointer(spec.handler.clone(), spec.kinds);
        self.handlers.add(&spec.handler, same, make)
    }

    fn click(&mut self, handler: &Option<ClickHandler>) -> Option<Target> {
        let handler = handler.as_ref()?;
        if handler.is_inert() {
            return Some(Target::NOTHING);
        }
        let same = |a: &Action| matches!(a, Action::Click(other) if other.ptr_eq(handler));
        Some(self.handlers.add(handler, same, || Action::Click(handler.clone())))
    }

    fn select(&mut self, select: &SelectInfo) -> Select {
        let choose = select.on_choose.as_ref().map(|handler| {
            let same = |a: &Action| matches!(a, Action::Choose(other, _) if other.ptr_eq(handler));
            let values = || select.options.iter().map(|(value, _)| value.clone()).collect();
            self.handlers.add(handler, same, || Action::Choose(handler.clone(), values()))
        });
        Select { options: select.options.clone(), selected: select.selected as u64, choose }
    }

    /// An image's node. Its pixels, or the reference to its file, go ahead of the tree if `shown` and the connection has not
    /// had them.
    fn image(&mut self, props: &ImageProps, shown: bool) -> Image {
        if shown {
            let size = (props.width, props.height);
            self.new_images.extend(self.images.take(props.key, size, &props.rgba, props.file.as_deref(), self.assets));
        }
        Image {
            key: props.key,
            width: props.width,
            height: props.height,
            style: self.builder.style(&props.style),
            click: self.click(&props.on_click),
        }
    }
}
