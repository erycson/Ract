//! Builds the Taffy layout tree from declarative `Element` nodes.

use std::rc::Rc;
use std::sync::Arc;

use aura_layout::{DisplayMode, Style, Val};
use taffy::prelude::*;

use crate::element::{ClickHandler, Element, ImageProps, InlineRun, LayoutHandler, TextChangeHandler};

pub(crate) enum BuiltKind {
    Quad {
        style: Style,
        hover_style: Option<Style>,
        on_click: Option<ClickHandler>,
    },
    Text {
        text: String,
        style: Style,
    },
    Paragraph {
        style: Style,
        runs: Rc<Vec<InlineRun>>,
        on_click: Option<ClickHandler>,
    },
    Scroll {
        id: String,
        style: Style,
    },
    TextInput {
        id: String,
        value: String,
        placeholder: String,
        multiline: bool,
        auto_focus: bool,
        focused_style: Style,
        placeholder_style: Style,
        style: Style,
        on_change: Option<TextChangeHandler>,
        on_key_down: Option<TextChangeHandler>,
    },
    Image {
        key: u64,
        rgba: Arc<Vec<u8>>,
        width: u32,
        height: u32,
        style: Style,
        on_click: Option<ClickHandler>,
    },
}

pub(crate) struct BuiltNode {
    pub taffy_id: NodeId,
    pub on_layout: Option<LayoutHandler>,
    pub background: Option<ImageProps>,
    pub kind: BuiltKind,
    pub children: Vec<BuiltNode>,
}

pub(crate) struct TextMeasure {
    pub text: String,
    pub font_size: f32,
    pub font_weight: u16,
    pub line_height: f32,
    pub white_space_nowrap: bool,
    /// Set for a paragraph leaf, which measures its runs instead of `text`.
    pub paragraph: Option<Rc<Vec<InlineRun>>>,
}

pub(crate) fn build_taffy_node(tree: &mut TaffyTree<TextMeasure>, el: &Element, vp: (f32, f32)) -> Vec<BuiltNode> {
    match el {
        Element::Background(element, background) => {
            let mut nodes = build_taffy_node(tree, element, vp);
            if let [node] = nodes.as_mut_slice() {
                node.background = Some(background.clone());
            }
            nodes
        }
        Element::Measured(element, handler) => {
            let mut nodes = build_taffy_node(tree, element, vp);
            if let [node] = nodes.as_mut_slice() {
                node.on_layout = Some(handler.clone());
            }
            nodes
        }
        Element::Fragment(items) => items.iter().flat_map(|c| build_taffy_node(tree, c, vp)).collect(),
        Element::Div {
            style,
            hover_style,
            on_click,
            children,
        }
        | Element::Button {
            style,
            hover_style,
            on_click,
            children,
        } => {
            if style.display == DisplayMode::None {
                return Vec::new();
            }
            let built_children: Vec<BuiltNode> =
                children.iter().flat_map(|c| build_taffy_node(tree, c, vp)).collect();
            let child_ids: Vec<NodeId> = built_children.iter().map(|c| c.taffy_id).collect();
            let mut container_taffy = style.to_taffy_with_viewport(vp.0, vp.1);
            let row_has_auto_left = style.flex_direction == aura_layout::FlexDir::Row
                && style.gap > 0.0
                && child_ids.iter().skip(1).any(|cid| {
                    tree.style(*cid)
                        .map(|s| s.margin.left == taffy::style::LengthPercentageAuto::Auto)
                        .unwrap_or(false)
                });
            if row_has_auto_left {
                container_taffy.gap.width = taffy::style::LengthPercentage::Length(0.0);
                for cid in child_ids.iter().skip(1) {
                    if let Ok(mut cs) = tree.style(*cid).cloned() {
                        if cs.margin.left == taffy::style::LengthPercentageAuto::Length(0.0) {
                            cs.margin.left = taffy::style::LengthPercentageAuto::Length(style.gap);
                            let _ = tree.set_style(*cid, cs);
                        }
                    }
                }
            }
            // A block containing only floats and positioned children can place its
            // left and right floats on one row. Keep DOM paint and hit-test order.
            let mut layout_ids = child_ids;
            if matches!(style.display, DisplayMode::Unspecified | DisplayMode::Block)
                && style.height != Val::Auto
            {
                let mut left = Vec::new();
                let mut right = Vec::new();
                let mut positioned = Vec::new();
                for child in &built_children {
                    let child_style = match &child.kind {
                        BuiltKind::Quad { style, .. } | BuiltKind::Text { style, .. }
                        | BuiltKind::Paragraph { style, .. } | BuiltKind::Scroll { style, .. }
                        | BuiltKind::TextInput { style, .. } | BuiltKind::Image { style, .. } => style,
                    };
                    if child_style.position_absolute {
                        positioned.push(child.taffy_id);
                    } else {
                        match child_style.float {
                            Some(aura_layout::FloatSide::Left) => left.push(child.taffy_id),
                            Some(aura_layout::FloatSide::Right) => right.push(child.taffy_id),
                            _ => break,
                        }
                    }
                }
                if left.len() + right.len() > 0
                    && left.len() + right.len() + positioned.len() == built_children.len()
                {
                    container_taffy.display = Display::Flex;
                    container_taffy.flex_direction = FlexDirection::Row;
                    container_taffy.align_items = Some(AlignItems::FlexStart);
                    let spacer = tree.new_leaf(taffy::Style { flex_grow: 1.0, ..Default::default() }).unwrap();
                    left.push(spacer);
                    left.extend(right.into_iter().rev());
                    left.extend(positioned);
                    layout_ids = left;
                }
            }
            let taffy_id = tree.new_with_children(container_taffy, &layout_ids).unwrap();
            vec![BuiltNode {
                taffy_id,
                on_layout: None,
                background: None,
                kind: BuiltKind::Quad {
                    style: style.clone(),
                    hover_style: hover_style.clone(),
                    on_click: on_click.clone(),
                },
                children: built_children,
            }]
        }
        Element::ScrollView(props) => {
            let built_children: Vec<BuiltNode> = props
                .children
                .iter()
                .flat_map(|c| build_taffy_node(tree, c, vp))
                .collect();
            let child_ids: Vec<NodeId> = built_children.iter().map(|c| c.taffy_id).collect();
            let taffy_id = tree.new_with_children(props.style.to_taffy_with_viewport(vp.0, vp.1), &child_ids).unwrap();
            vec![BuiltNode {
                taffy_id,
                on_layout: None,
                background: None,
                kind: BuiltKind::Scroll {
                    id: props.id.clone(),
                    style: props.style.clone(),
                },
                children: built_children,
            }]
        }
        Element::TextInput(props) => {
            if props.style.display == DisplayMode::None {
                return Vec::new();
            }
            let mut taffy_style = props.style.to_taffy_with_viewport(vp.0, vp.1);
            if matches!(props.style.height, Val::Auto) {
                let h = if props.multiline {
                    180.0
                } else {
                    props.style.font_size * 1.5 + 16.0
                };
                taffy_style.size.height = Dimension::Length(h);
            }
            if matches!(props.style.width, Val::Auto) {
                taffy_style.size.width = if props.multiline {
                    Dimension::Percent(1.0)
                } else {
                    Dimension::Length(240.0)
                };
            }
            let taffy_id = tree.new_leaf(taffy_style).unwrap();
            vec![BuiltNode {
                taffy_id,
                on_layout: None,
                background: None,
                kind: BuiltKind::TextInput {
                    id: props.id.clone(),
                    value: props.value.clone(),
                    placeholder: props.placeholder.clone(),
                    multiline: props.multiline,
                    auto_focus: props.auto_focus,
                    focused_style: props.focused_style.clone(),
                    placeholder_style: props.placeholder_style.clone(),
                    style: props.style.clone(),
                    on_change: props.on_change.clone(),
                    on_key_down: props.on_key_down.clone(),
                },
                children: Vec::new(),
            }]
        }
        Element::Image(props) => {
            let mut taffy_style = props.style.to_taffy_with_viewport(vp.0, vp.1);
            taffy_style.flex_shrink = 0.0;
            if matches!(props.style.width, Val::Auto) {
                taffy_style.size.width = Dimension::Length(props.width as f32);
                taffy_style.min_size.width = Dimension::Length(props.width as f32);
            }
            if matches!(props.style.height, Val::Auto) {
                taffy_style.size.height = Dimension::Length(props.height as f32);
            }
            let taffy_id = tree.new_leaf(taffy_style).unwrap();
            vec![BuiltNode {
                taffy_id,
                on_layout: None,
                background: None,
                kind: BuiltKind::Image {
                    key: props.key,
                    rgba: Arc::clone(&props.rgba),
                    width: props.width,
                    height: props.height,
                    style: props.style.clone(),
                    on_click: props.on_click.clone(),
                },
                children: Vec::new(),
            }]
        }
        Element::Paragraph { style, runs, on_click } => {
            if style.display == DisplayMode::None {
                return Vec::new();
            }
            let mut taffy_style = style.to_taffy_with_viewport(vp.0, vp.1);
            if style.white_space_nowrap {
                taffy_style.flex_shrink = 0.0;
            } else {
                taffy_style.flex_shrink = 1.0;
                taffy_style.min_size.width = Dimension::Length(0.0);
            }
            let runs = Rc::new(runs.clone());
            let taffy_id = tree
                .new_leaf_with_context(
                    taffy_style,
                    TextMeasure {
                        text: String::new(),
                        font_size: style.font_size,
                        font_weight: style.font_weight,
                        line_height: style.line_height,
                        white_space_nowrap: style.white_space_nowrap,
                        paragraph: Some(Rc::clone(&runs)),
                    },
                )
                .unwrap();
            vec![BuiltNode {
                taffy_id,
                on_layout: None,
                background: None,
                kind: BuiltKind::Paragraph {
                    style: style.clone(),
                    runs,
                    on_click: on_click.clone(),
                },
                children: Vec::new(),
            }]
        }
        Element::Span { style, text } => {
            let mut taffy_style = style.to_taffy_with_viewport(vp.0, vp.1);
            if style.white_space_nowrap {
                taffy_style.flex_shrink = 0.0;
            } else {
                taffy_style.flex_shrink = 1.0;
                taffy_style.min_size.width = Dimension::Length(0.0);
            }
            let taffy_id = if style.font_size <= 0.0 {
                tree.new_leaf(taffy_style)
            } else {
                tree.new_leaf_with_context(
                    taffy_style,
                    TextMeasure {
                        text: text.clone(),
                        font_size: style.font_size,
                        font_weight: style.font_weight,
                        line_height: style.line_height,
                        white_space_nowrap: style.white_space_nowrap,
                        paragraph: None,
                    },
                )
            }.unwrap();
            vec![BuiltNode {
                taffy_id,
                on_layout: None,
                background: None,
                kind: BuiltKind::Text {
                    text: text.clone(),
                    style: style.clone(),
                },
                children: Vec::new(),
            }]
        }
    }
}
