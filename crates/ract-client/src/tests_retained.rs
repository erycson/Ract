//! The screen kept from one update to the next against one made from nothing: the same tree, laid out and painted the same.

use aura_core::TextFonts;
use aura_layout::{Align, Color, DisplayMode, Edges, FlexDir, FloatSide, Style, TableRole, Val};
use ract_remote::tree::{Image, Node, NodeId, PointerHost, PointerSpan, Run, Target, Tree, TreeBuilder, TreeSender, TreeStore};
use ract_remote::Mirror;

use crate::tree::TreeScreen;

/// Numbers that are the same in every run (xorshift).
struct Rng(u64);

impl Rng {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    fn one_in(&mut self, times: usize) -> bool {
        self.below(times) == 0
    }

    fn of<T: Clone>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())].clone()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Box,
    Button,
    Span,
    Paragraph,
    Scroll,
    Input,
    Image,
    Fragment,
    Pointer,
    Measured,
}

#[derive(Clone)]
struct Model {
    id: u64,
    kind: Kind,
    style: Style,
    hover: Option<Style>,
    text: String,
    children: Vec<Model>,
}

const WORDS: [&str; 9] = ["", " ", "7", "8", "12", "one", "a longer text that wraps in a box", "two words", "WIDE"];

fn text(rng: &mut Rng) -> String {
    if rng.one_in(3) { rng.below(1000).to_string() } else { rng.of(&WORDS).to_string() }
}

fn length(rng: &mut Rng) -> Val {
    match rng.below(8) {
        0..=3 => Val::Auto,
        4 | 5 => Val::Px((rng.below(12) * 15) as f32),
        6 => Val::Percent(rng.of(&[25.0, 50.0, 100.0])),
        _ => Val::Calc(100.0, -(rng.below(40) as f32)),
    }
}

/// Changes one thing of `style` that the layout reads.
fn change_layout(style: &mut Style, rng: &mut Rng) {
    use DisplayMode::{Block, Contents, Flex, Grid, None as Hidden, Table, Unspecified};
    let role = DisplayMode::TableRole;
    let side = Val::Px(rng.below(12) as f32);
    match rng.below(17) {
        0 | 1 => style.width = length(rng),
        2 | 3 => style.height = length(rng),
        4 => style.max_height = length(rng),
        5 => style.min_width = length(rng),
        6 => {
            let modes = [Unspecified, Unspecified, Flex, Flex, Block, Block, Grid, Contents, Hidden, Table];
            style.display = rng.of(&modes);
        }
        7 => style.display = role(rng.of(&[TableRole::Row, TableRole::Cell, TableRole::Cell, TableRole::RowGroup])),
        8 => style.flex_direction = rng.of(&[FlexDir::Row, FlexDir::Column]),
        9 => style.flex_grow = rng.below(3) as f32,
        10 => style.padding = Edges::all(side),
        11 => style.margin = Edges::all(rng.of(&[side, side, Val::Auto])),
        12 => style.float = rng.of(&[None, Some(FloatSide::Left), Some(FloatSide::Right)]),
        13 => (style.position_absolute, style.position_fixed) = rng.of(&[(false, false), (false, false), (true, false), (true, true)]),
        14 => style.white_space_nowrap = !style.white_space_nowrap,
        15 => style.font_size = rng.of(&[12.0, 16.0, 22.0]),
        _ => (style.gap, style.flex_wrap) = (rng.below(9) as f32, rng.one_in(2)),
    }
}

/// Changes one thing of `style` that only the paint reads.
fn change_paint(style: &mut Style, rng: &mut Rng) {
    let color = Color { r: rng.below(9) as f32 / 8.0, g: 0.5, b: 0.0, a: 1.0 };
    match rng.below(10) {
        7 => style.font_italic = !style.font_italic,
        8 => (style.translate_x, style.scale_x) = (rng.below(50) as f32, 1.0 + rng.below(3) as f32),
        9 => style.text_overflow_ellipsis = !style.text_overflow_ellipsis,
        0 => style.color = color,
        1 => style.background_color = color,
        2 => style.border_radius = rng.below(9) as f32,
        3 => style.text_align = rng.of(&[Align::Start, Align::Center, Align::End]),
        4 => style.opacity = rng.of(&[1.0, 0.5, 0.0]),
        5 => style.text_uppercase = !style.text_uppercase,
        _ => style.visibility_hidden = !style.visibility_hidden,
    }
}

impl Model {
    fn random(rng: &mut Rng, depth: usize, next: &mut u64) -> Self {
        use Kind::{Box, Button, Fragment, Input, Measured, Paragraph, Pointer, Scroll, Span};
        *next += 1;
        let id = *next;
        let kind = if depth == 0 || rng.one_in(4) {
            rng.of(&[Span, Span, Span, Paragraph, Paragraph, Input, Kind::Image])
        } else {
            rng.of(&[Box, Box, Box, Box, Box, Button, Scroll, Fragment, Pointer, Measured])
        };
        let children = match kind {
            Box | Button | Scroll | Fragment => rng.below(5),
            Pointer | Measured => 1,
            _ => 0,
        };
        let mut style = Style::default();
        for _ in 0..rng.below(4) {
            change_layout(&mut style, rng);
        }
        if kind == Scroll {
            style.height = Val::Px(20.0 + rng.below(60) as f32);
        }
        if rng.one_in(3) {
            change_paint(&mut style, rng);
        }
        let hover = rng.one_in(5).then(|| Style { opacity: 0.9, ..style.clone() });
        let children = (0..children).map(|_| Self::random(rng, depth - 1, next)).collect();
        Self { id, kind, style, hover, text: text(rng), children }
    }

    fn count(&self) -> usize {
        1 + self.children.iter().map(Self::count).sum::<usize>()
    }

    /// The node `at` places after this one in the order of the tree.
    fn nth(&mut self, at: &mut usize) -> Option<&mut Self> {
        if *at == 0 {
            return Some(self);
        }
        *at -= 1;
        self.children.iter_mut().find_map(|child| child.nth(at))
    }

    fn mutate(&mut self, rng: &mut Rng, next: &mut u64) {
        let mut at = rng.below(self.count());
        let node = self.nth(&mut at).unwrap();
        let list = matches!(node.kind, Kind::Box | Kind::Button | Kind::Scroll | Kind::Fragment);
        match rng.below(20) {
            0..=8 => node.text = text(rng),
            9..=12 => change_paint(&mut node.style, rng),
            13..=15 => change_layout(&mut node.style, rng),
            16 if list => {
                let at = rng.below(node.children.len() + 1);
                node.children.insert(at, Self::random(rng, 2, next));
            }
            17 if list && !node.children.is_empty() => {
                node.children.remove(rng.below(node.children.len()));
            }
            18 if list && !node.children.is_empty() => {
                let at = rng.below(node.children.len());
                node.children.rotate_left(at);
            }
            _ => node.hover = None,
        }
    }

    fn build(&self, b: &mut TreeBuilder) {
        let style = b.style(&self.style);
        let hover_style = self.hover.as_ref().map(|hover| b.style(hover));
        // Every box takes the click, so its place is known even when it paints nothing.
        let click = Some(Target(self.id));
        let leaf = match self.kind {
            Kind::Span => Some(Node::Span { style, text: self.text.clone() }),
            Kind::Paragraph => {
                let big = b.style(&Style { font_size: 20.0, ..self.style.clone() });
                let host = PointerHost { key: self.id, kinds: 1, target: Target(self.id) };
                let end = self.text.len() as u32;
                let pointer = if end > 0 { vec![PointerSpan { start: 0, end, hosts: vec![host] }] } else { Vec::new() };
                let runs = vec![
                    Run { text: "of ".into(), style: big, click: None, pointer: Vec::new(), hover: None, anchors: Vec::new() },
                    Run { text: self.text.clone(), style, click, pointer, hover: None, anchors: Vec::new() },
                ];
                Some(Node::Paragraph { style, runs, click })
            }
            Kind::Input => Some(Node::TextInput {
                id: format!("input-{}", self.id),
                value: self.text.clone(),
                placeholder: "empty".into(),
                multiline: self.id % 3 == 0,
                auto_focus: false,
                focused_style: style,
                placeholder_style: style,
                style,
                change: click,
                key_down: None,
            }),
            Kind::Image => Some(Node::Image(Image { key: self.id, width: 20, height: 10, style, click })),
            _ => None,
        };
        if let Some(leaf) = leaf {
            b.leaf(leaf);
            return;
        }
        b.open();
        self.children.iter().for_each(|child| child.build(b));
        b.close(match self.kind {
            Kind::Button => {
                Node::Button { style, hover_style, ancestor_hover_style: None, hover_anchor: false, click, select: None }
            }
            Kind::Scroll => Node::ScrollView { id: format!("view-{}", self.id), style },
            Kind::Fragment => Node::Fragment,
            Kind::Pointer => Node::Pointer { key: self.id, kinds: 3, target: Target(self.id) },
            Kind::Measured => Node::Measured { layout: Target(self.id) },
            _ => Node::Div { style, hover_style, ancestor_hover_style: hover_style, hover_anchor: false, click },
        });
    }
}

/// A tree without the ids of its nodes and styles, which say only in what order they came.
fn contents(store: &TreeStore, id: NodeId, out: &mut Vec<String>) {
    let node = store.node(id).unwrap();
    let mut styles = Vec::new();
    match node {
        Node::Div { style, hover_style, .. } | Node::Button { style, hover_style, .. } => {
            styles.push(*style);
            styles.extend(*hover_style);
        }
        Node::Span { style, .. } | Node::ScrollView { style, .. } | Node::TextInput { style, .. } => styles.push(*style),
        Node::Paragraph { style, runs, .. } => {
            styles.push(*style);
            styles.extend(runs.iter().map(|run| run.style));
        }
        Node::Image(image) => styles.push(image.style),
        _ => {}
    }
    let named = format!("{node:?}");
    let named = named.split("StyleId(").map(|part| part.trim_start_matches(|c: char| c.is_ascii_digit())).collect::<String>();
    let styles: Vec<_> = styles.into_iter().map(|id| store.style(id).unwrap()).collect();
    out.push(format!("{} {named} {styles:?}", store.children(id).len()));
    store.children(id).iter().for_each(|child| contents(store, *child, out));
}

/// What `screen` draws, and where each box that takes a click or scrolls is.
fn drawn(screen: &mut TreeScreen, text: &mut TextFonts, size: (u32, u32)) -> Vec<String> {
    let commands = screen.draw(&mut Mirror::default(), text, size, 1.0).unwrap();
    let mut out: Vec<String> = commands.iter().map(|command| format!("{command:?}")).collect();
    out.extend(screen.frame().hits().iter().map(|hit| format!("hit {} {:?}", hit.index, hit.rect)));
    out.extend(screen.frame().scroll_limits().map(|limit| format!("{limit:?}")));
    out
}

#[test]
fn a_kept_screen_is_the_one_made_from_nothing() {
    let seeds: Vec<u64> = std::env::var("RACT_SEEDS")
        .map(|seeds| (1..=seeds.parse().unwrap()).collect())
        .unwrap_or_else(|_| (1..=3).collect());
    let (mut painted, mut updates) = (0, 0);
    for seed in seeds {
        let mut rng = Rng(seed * 7919);
        let mut next = 0;
        let mut root = Model { kind: Kind::Box, ..Model::random(&mut rng, 0, &mut next) };
        root.children = (0..6).map(|_| Model::random(&mut rng, 5, &mut next)).collect();
        let (mut sender, mut kept, mut text) = (TreeSender::default(), TreeScreen::new(), TextFonts::new());
        let mut size = (400, 300);
        for step in 0..120 {
            (0..=rng.below(2)).for_each(|_| root.mutate(&mut rng, &mut next));
            if rng.one_in(25) {
                size.0 = 300 + rng.below(5) as u32 * 50;
            }
            let mut builder = TreeBuilder::new();
            root.build(&mut builder);
            let mut tree: Tree = builder.finish();
            let whole = TreeSender::default().update(&mut tree.clone(), 0).unwrap().unwrap();
            let mut fresh = TreeScreen::new();
            fresh.apply(whole).unwrap();
            let (layouts, update) = (kept.layouts(), sender.update(&mut tree, 0).unwrap());
            let changed = update.is_some();
            update.into_iter().for_each(|update| kept.apply(update).unwrap());
            let (mut a, mut b) = (Vec::new(), Vec::new());
            contents(kept.store(), kept.store().root().unwrap(), &mut a);
            contents(fresh.store(), fresh.store().root().unwrap(), &mut b);
            assert_eq!(a, b, "the trees of seed {seed} step {step}");
            let (kept, fresh) = (&mut kept, &mut fresh);
            let (a, b) = (drawn(kept, &mut text, size), drawn(fresh, &mut text, size));
            updates += usize::from(changed);
            painted += usize::from(changed && kept.layouts() == layouts);
            if let Some(at) = (0..a.len().max(b.len())).find(|&at| a.get(at) != b.get(at)) {
                panic!("seed {seed} step {step}, item {at}:\n kept {:?}\nfresh {:?}", a.get(at), b.get(at));
            }
        }
    }
    println!("{updates} updates, {painted} with no layout");
    assert!(painted * 5 > updates, "{painted} of {updates} updates were only painted");
}