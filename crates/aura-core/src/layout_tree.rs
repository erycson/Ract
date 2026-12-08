//! Builds the Taffy layout tree from declarative `Element` nodes.

use std::rc::Rc;
use std::sync::Arc;

use aura_layout::{Align, DisplayMode, FlexDir, GridLine, Style, TableRole, Val};
use taffy::prelude::*;
use taffy::TrackSizingFunction;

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
            if style.display == DisplayMode::Table {
                return vec![build_table(tree, style, hover_style, on_click, children, vp)];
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
                    let child_style = built_style(&child.kind);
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

fn track_auto() -> TrackSizingFunction {
    auto()
}

fn track_px(px: f32) -> TrackSizingFunction {
    length(px)
}

fn track_fr() -> TrackSizingFunction {
    fr(1.0_f32)
}

fn built_style(kind: &BuiltKind) -> &Style {
    match kind {
        BuiltKind::Quad { style, .. } | BuiltKind::Text { style, .. }
        | BuiltKind::Paragraph { style, .. } | BuiltKind::Scroll { style, .. }
        | BuiltKind::TextInput { style, .. } | BuiltKind::Image { style, .. } => style,
    }
}

/// The style of an element's box, looking through its wrappers. None for a fragment, which has no box.
fn element_style(el: &Element) -> Option<&Style> {
    match el {
        Element::Div { style, .. }
        | Element::Button { style, .. }
        | Element::Paragraph { style, .. }
        | Element::Span { style, .. } => Some(style),
        Element::ScrollView(props) => Some(&props.style),
        Element::TextInput(props) => Some(&props.style),
        Element::Image(props) => Some(&props.style),
        Element::Measured(inner, _) | Element::Background(inner, _) => element_style(inner),
        Element::Fragment(_) => None,
    }
}

fn children_of(el: &Element) -> &[Element] {
    match el {
        Element::Div { children, .. } | Element::Button { children, .. } => children,
        Element::Measured(inner, _) | Element::Background(inner, _) => children_of(inner),
        _ => &[],
    }
}

fn flatten_children<'a>(children: &'a [Element], out: &mut Vec<&'a Element>) {
    for child in children {
        match child {
            Element::Fragment(items) => flatten_children(items, out),
            other => out.push(other),
        }
    }
}

/// A child of a table or row that is not a table part and holds only whitespace. CSS drops it.
fn is_blank_text(el: &Element) -> bool {
    matches!(el, Element::Span { text, .. } if text.trim().is_empty())
}

/// A table cell, or consecutive stray children of a row that share one anonymous cell (CSS 2.1 17.2.1).
enum TableCell<'a> {
    Element(&'a Element),
    Anonymous(Vec<&'a Element>),
}

struct TableRowIn<'a> {
    /// 0 for a header group, 1 for the body and 2 for a footer group.
    section: u8,
    height: Option<f32>,
    cells: Vec<TableCell<'a>>,
}

#[derive(Default)]
struct TableParts<'a> {
    rows: Vec<TableRowIn<'a>>,
    top_captions: Vec<&'a Element>,
    bottom_captions: Vec<&'a Element>,
}

fn push_table_cell<'a>(cells: &mut Vec<TableCell<'a>>, el: &'a Element, is_cell: bool) {
    if is_cell {
        cells.push(TableCell::Element(el));
    } else if let Some(TableCell::Anonymous(items)) = cells.last_mut() {
        items.push(el);
    } else {
        cells.push(TableCell::Anonymous(vec![el]));
    }
}

/// The cells of a row. Fragments and display:none children are skipped, and the rest are cells or strays.
fn row_cells<'a>(row: &'a Element) -> Vec<TableCell<'a>> {
    let mut items = Vec::new();
    flatten_children(children_of(row), &mut items);
    let mut cells = Vec::new();
    for el in items {
        let Some(style) = element_style(el) else { continue };
        match style.display {
            DisplayMode::None | DisplayMode::TableRole(TableRole::Column | TableRole::ColumnGroup) => continue,
            _ if is_blank_text(el) => continue,
            _ => {}
        }
        let is_cell = style.display == DisplayMode::TableRole(TableRole::Cell);
        push_table_cell(&mut cells, el, is_cell);
    }
    cells
}

/// Collects the rows of a table or row group, in document order. Loose cells form anonymous rows.
fn collect_table_parts<'a>(children: &'a [Element], section: u8, parts: &mut TableParts<'a>) {
    let mut items = Vec::new();
    flatten_children(children, &mut items);
    let mut loose: Option<TableRowIn<'a>> = None;
    for el in items {
        let Some(style) = element_style(el) else { continue };
        if is_blank_text(el) {
            continue;
        }
        match style.display {
            // shortcut: col and colgroup widths are not applied to their columns, upgrade when a column takes its width from its col element.
            DisplayMode::None | DisplayMode::TableRole(TableRole::Column | TableRole::ColumnGroup) => {}
            // shortcut: a row and a row group have no box, so their background, border, size and click handler do not paint or hit-test, upgrade when Taffy gains display: contents or the rows get boxes of their own.
            DisplayMode::TableRole(TableRole::Row) => {
                parts.rows.extend(loose.take());
                let height = match style.height {
                    Val::Px(px) => Some(px),
                    _ => None,
                };
                parts.rows.push(TableRowIn { section, height, cells: row_cells(el) });
            }
            DisplayMode::TableRole(TableRole::RowGroup) => {
                parts.rows.extend(loose.take());
                collect_table_parts(children_of(el), section, parts);
            }
            DisplayMode::TableRole(TableRole::HeaderGroup) => {
                parts.rows.extend(loose.take());
                collect_table_parts(children_of(el), 0, parts);
            }
            DisplayMode::TableRole(TableRole::FooterGroup) => {
                parts.rows.extend(loose.take());
                collect_table_parts(children_of(el), 2, parts);
            }
            DisplayMode::TableRole(TableRole::Caption) => {
                if style.caption_bottom {
                    parts.bottom_captions.push(el);
                } else {
                    parts.top_captions.push(el);
                }
            }
            _ => {
                let is_cell = style.display == DisplayMode::TableRole(TableRole::Cell);
                let row = loose.get_or_insert_with(|| TableRowIn { section, height: None, cells: Vec::new() });
                push_table_cell(&mut row.cells, el, is_cell);
            }
        }
    }
    parts.rows.extend(loose);
}

/// Places a laid-out table part on the table's grid, 1-based as Taffy counts lines.
fn place_in_grid(
    tree: &mut TaffyTree<TextMeasure>,
    id: NodeId,
    (row, col): (usize, usize),
    (cols, rows): (usize, usize),
    align: Option<Align>,
) {
    let Ok(mut style) = tree.style(id).cloned() else { return };
    style.grid_row = Line { start: line(row as i16), end: span(rows as u16) };
    style.grid_column = Line { start: line(col as i16), end: span(cols as u16) };
    if let Some(align) = align {
        style.align_self = Some(match align {
            Align::Center => AlignSelf::Center,
            Align::End => AlignSelf::FlexEnd,
            _ => AlignSelf::FlexStart,
        });
    }
    let _ = tree.set_style(id, style);
}

/// A `display: table` box with no table cells is a block that shrinks to its content, so a clearfix or a
/// centring wrapper takes no more space than its content needs.
fn block_table(
    tree: &mut TaffyTree<TextMeasure>,
    style: &Style,
    hover_style: &Option<Style>,
    on_click: &Option<ClickHandler>,
    children: &[Element],
    vp: (f32, f32),
) -> BuiltNode {
    // shortcut: children of a cell-less table stack as block boxes, not as one anonymous cell of inline content, upgrade when inline text in it flows.
    let kids: Vec<BuiltNode> = children.iter().flat_map(|c| build_taffy_node(tree, c, vp)).collect();
    let child_ids: Vec<NodeId> = kids.iter().map(|k| k.taffy_id).collect();
    let mut container = style.to_taffy_with_viewport(vp.0, vp.1);
    container.display = Display::Flex;
    if style.width == Val::Auto && style.align_self.is_none() {
        // shortcut: a block parent stretches this box to its width, since Taffy's block layout ignores align-self, upgrade with a fit-content width.
        container.align_self = Some(AlignSelf::FlexStart);
    }
    let taffy_id = tree.new_with_children(container, &child_ids).unwrap();
    BuiltNode {
        taffy_id,
        on_layout: None,
        background: None,
        kind: BuiltKind::Quad {
            style: style.clone(),
            hover_style: hover_style.clone(),
            on_click: on_click.clone(),
        },
        children: kids,
    }
}

/// Lays out a `display: table` box as a CSS grid of its cells. Rows and row groups have no box, so
/// their cells become grid items of the table. Every row shares the column tracks, as table columns do.
fn build_table<'a>(
    tree: &mut TaffyTree<TextMeasure>,
    style: &Style,
    hover_style: &Option<Style>,
    on_click: &Option<ClickHandler>,
    children: &'a [Element],
    vp: (f32, f32),
) -> BuiltNode {
    let mut parts = TableParts::default();
    collect_table_parts(children, 1, &mut parts);
    parts.rows.sort_by_key(|row| row.section);
    if !parts.rows.iter().any(|row| row.cells.iter().any(|cell| matches!(cell, TableCell::Element(_)))) {
        return block_table(tree, style, hover_style, on_click, children, vp);
    }
    let row_heights: Vec<Option<f32>> = parts.rows.iter().map(|row| row.height).collect();
    let row_count = parts.rows.len();

    // Each cell takes the first column its row has free, after rowspans from earlier rows. Its colspan
    // and rowspan come from `grid-column: span N` and `grid-row: span N`, which the bridge sets from the
    // colspan and rowspan attributes.
    let mut occupied: Vec<Vec<bool>> = vec![Vec::new(); row_count];
    let mut placed: Vec<(usize, usize, usize, usize, TableCell<'a>)> = Vec::new();
    let mut ncols = 0;
    for (r, row) in parts.rows.into_iter().enumerate() {
        let mut col = 0;
        for cell in row.cells {
            let (cs, rs) = match &cell {
                TableCell::Element(el) => element_style(el).map_or((1, 1), |s| {
                    let span_of = |grid: Option<GridLine>| grid.map_or(1, |g| usize::from(g.span.max(1)));
                    (span_of(s.grid_column), span_of(s.grid_row))
                }),
                TableCell::Anonymous(_) => (1, 1),
            };
            let rs = rs.min(row_count - r);
            while (col..col + cs).any(|c| occupied[r].get(c).copied().unwrap_or(false)) {
                col += 1;
            }
            for occ in occupied.iter_mut().skip(r).take(rs) {
                if occ.len() < col + cs {
                    occ.resize(col + cs, false);
                }
                occ[col..col + cs].iter_mut().for_each(|slot| *slot = true);
            }
            ncols = ncols.max(col + cs);
            placed.push((r, col, cs, rs, cell));
            col += cs;
        }
    }

    let top = parts.top_captions.len();
    let bottom = parts.bottom_captions.len();
    let ncols = ncols.max(1);

    // table-layout: fixed with a set width takes the first row's cell widths, and the rest of the width
    // is split equally. Otherwise each auto column is sized by its cells.
    let fixed = style.table_fixed && style.width != Val::Auto;
    let column_tracks: Vec<TrackSizingFunction> = (0..ncols)
        .map(|c| {
            if !fixed {
                return track_auto();
            }
            let first_row_width = placed.iter().find_map(|(r, col, cs, _, cell)| match cell {
                TableCell::Element(el) if *r == 0 && *col == c && *cs == 1 => match element_style(el)?.width {
                    Val::Px(px) => Some(px),
                    _ => None,
                },
                _ => None,
            });
            first_row_width.map_or_else(track_fr, track_px)
        })
        .collect();
    let row_tracks: Vec<TrackSizingFunction> = (0..top)
        .map(|_| track_auto())
        .chain(row_heights.iter().map(|h| h.map_or_else(track_auto, track_px)))
        .chain((0..bottom).map(|_| track_auto()))
        .collect();

    let mut container = style.to_taffy_with_viewport(vp.0, vp.1);
    // to_taffy aligns the tracks to the start, which would stop the columns from sharing the table width.
    container.justify_content = None;
    container.display = Display::Grid;
    // shortcut: border-collapse only drops the spacing, not the merging of cell borders, upgrade when cells have borders.
    let spacing = if style.border_collapse { 0.0 } else { style.border_spacing.unwrap_or(2.0) };
    container.gap = Size {
        width: LengthPercentage::Length(spacing),
        height: LengthPercentage::Length(spacing),
    };
    container.grid_template_columns = column_tracks;
    container.grid_template_rows = row_tracks;
    if style.width == Val::Auto && style.align_self.is_none() {
        // A table without a width shrinks to fit its columns, and auto margins still centre it.
        // shortcut: in a block parent the table stretches instead, see block_table, upgrade with a fit-content width.
        container.align_self = Some(AlignSelf::FlexStart);
    }

    let mut kids: Vec<BuiltNode> = Vec::new();
    for (i, caption) in parts.top_captions.iter().enumerate() {
        for node in build_taffy_node(tree, caption, vp) {
            place_in_grid(tree, node.taffy_id, (i + 1, 1), (ncols, 1), None);
            kids.push(node);
        }
    }
    for (r, col, cs, rs, cell) in placed {
        let nodes = match cell {
            TableCell::Element(el) => build_taffy_node(tree, el, vp),
            TableCell::Anonymous(items) => {
                // shortcut: stray content lays out as wrapping flex items, not as inline text, upgrade when cells hold inline content.
                let anon = Element::Div {
                    style: Style {
                        display: DisplayMode::TableRole(TableRole::Cell),
                        flex_direction: FlexDir::Row,
                        flex_wrap: true,
                        ..Default::default()
                    },
                    hover_style: None,
                    on_click: None,
                    children: items.into_iter().cloned().collect(),
                };
                build_taffy_node(tree, &anon, vp)
            }
        };
        for node in nodes {
            // A cell's vertical-align sets its alignment. td and th default to middle, other cells to top.
            // shortcut: align-self shrinks a cell's box to its content, so a cell's background or border does not fill its row, upgrade with a stretched cell box whose content is aligned.
            let align = built_style(&node.kind).vertical_align.unwrap_or(Align::Start);
            place_in_grid(tree, node.taffy_id, (top + r + 1, col + 1), (cs, rs), Some(align));
            kids.push(node);
        }
    }
    for (i, caption) in parts.bottom_captions.iter().enumerate() {
        for node in build_taffy_node(tree, caption, vp) {
            place_in_grid(tree, node.taffy_id, (top + row_count + i + 1, 1), (ncols, 1), None);
            kids.push(node);
        }
    }

    let child_ids: Vec<NodeId> = kids.iter().map(|k| k.taffy_id).collect();
    let taffy_id = tree.new_with_children(container, &child_ids).unwrap();
    BuiltNode {
        taffy_id,
        on_layout: None,
        background: None,
        kind: BuiltKind::Quad {
            style: style.clone(),
            hover_style: hover_style.clone(),
            on_click: on_click.clone(),
        },
        children: kids,
    }
}

#[cfg(test)]
mod table_tests {
    use super::*;
    use crate::runner::layout_frame;

    fn measure(text: &str) -> (f32, f32) {
        (text.chars().count() as f32 * 10.0, 20.0)
    }

    fn text(s: &str) -> Element {
        Element::span(Style::default(), s)
    }

    fn cell(children: Vec<Element>) -> Element {
        Element::div(Style { display: DisplayMode::TableRole(TableRole::Cell), ..Default::default() }, None, children)
    }

    fn spanning_cell(children: Vec<Element>, grid_column: Option<GridLine>, grid_row: Option<GridLine>) -> Element {
        let style = Style { display: DisplayMode::TableRole(TableRole::Cell), grid_column, grid_row, ..Default::default() };
        Element::div(style, None, children)
    }

    fn row(cells: Vec<Element>) -> Element {
        Element::div(Style { display: DisplayMode::TableRole(TableRole::Row), ..Default::default() }, None, cells)
    }

    fn table(style: Style, parts: Vec<Element>) -> Element {
        Element::div(Style { display: DisplayMode::Table, ..style }, None, parts)
    }

    /// The table's laid out root, and the (x, y, width, height) of each of its direct taffy children in order.
    fn laid_out(el: &Element) -> (TaffyTree<TextMeasure>, BuiltNode, Vec<(f32, f32, f32, f32)>) {
        let (taffy, root) = layout_frame(el, 400.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: Option<f32>| measure(t))
            .expect("the table has content");
        let rects = root
            .children
            .iter()
            .map(|c| {
                let l = taffy.layout(c.taffy_id).unwrap();
                (l.location.x, l.location.y, l.size.width, l.size.height)
            })
            .collect();
        (taffy, root, rects)
    }

    #[test]
    fn cells_of_a_row_sit_side_by_side_with_the_spacing_between() {
        // Modernizr's displaytable probe: two table-cell children of a table are two columns.
        let el = table(Style::default(), vec![row(vec![cell(vec![text("A")]), cell(vec![text("B")])])]);
        let (_, _, rects) = laid_out(&el);
        let (a, b) = (rects[0], rects[1]);
        assert!(b.0 > a.0, "the second cell is to the right of the first");
        assert_eq!(a.1, b.1, "the cells share a row");
        assert_eq!(b.0, a.0 + a.2 + 2.0, "the cells are separated by the default 2px border-spacing");
    }

    #[test]
    fn colspan_cell_spans_the_columns_it_covers() {
        let wide = spanning_cell(
            vec![text("xxxxxxxxxxxxxxxxxxxx")],
            Some(GridLine { start: 0, end: 0, span: 2 }),
            None,
        );
        let el = table(Style::default(), vec![row(vec![wide]), row(vec![cell(vec![text("a")]), cell(vec![text("b")])])]);
        let (_, _, rects) = laid_out(&el);
        let (wide, a, b) = (rects[0], rects[1], rects[2]);
        assert!(wide.1 < a.1, "the spanning cell is in the first row");
        assert_eq!(wide.0, a.0, "the spanning cell starts in the first column");
        assert_eq!(wide.2, b.0 + b.2 - a.0, "the spanning cell covers both columns");
    }

    #[test]
    fn rowspan_cell_keeps_its_column_in_the_next_row() {
        let tall = spanning_cell(vec![text("R")], None, Some(GridLine { start: 0, end: 0, span: 2 }));
        let el = table(Style::default(), vec![row(vec![tall, cell(vec![text("a")])]), row(vec![cell(vec![text("b")])])]);
        let (_, _, rects) = laid_out(&el);
        let (tall, a, b) = (rects[0], rects[1], rects[2]);
        assert_eq!(b.0, a.0, "the cell after a rowspan starts in the column after the spanned one");
        assert!(b.1 > a.1, "the cell is in the second row");
        assert_eq!(tall.0, 0.0, "the spanning cell is in the first column");
    }

    #[test]
    fn fixed_layout_splits_the_width_equally_when_no_first_row_width_is_set() {
        let style = Style { width: Val::Px(300.0), table_fixed: true, ..Default::default() };
        let el = table(style, vec![row(vec![cell(vec![text("a")]), cell(vec![text("b")])])]);
        let (_, _, rects) = laid_out(&el);
        let (a, b) = (rects[0], rects[1]);
        assert!((a.2 - b.2).abs() < 0.01, "both columns are the same width");
        assert!((b.0 - (a.0 + a.2 + 2.0)).abs() < 0.01, "the second column starts after the first and the spacing");
    }

    #[test]
    fn caption_is_a_full_row_above_the_cells() {
        let caption = Element::div(
            Style { display: DisplayMode::TableRole(TableRole::Caption), ..Default::default() },
            None,
            vec![text("Caption")],
        );
        let el = table(Style::default(), vec![caption, row(vec![cell(vec![text("a")])])]);
        let (_, _, rects) = laid_out(&el);
        let (caption, a) = (rects[0], rects[1]);
        assert_eq!(caption.1, 0.0, "the caption is the first row");
        assert!(a.1 > caption.1 + caption.3 - 0.01, "the cells start below the caption");
    }

    #[test]
    fn table_without_cells_takes_no_height() {
        // The clearfix and centring wrappers are display:table boxes with nothing in them.
        let empty = table(Style::default(), Vec::new());
        let below = Element::span(Style::default(), "Hello");
        let el = Element::div(Style { display: DisplayMode::Flex, ..Default::default() }, None, vec![empty, below]);
        let (_, _, rects) = laid_out(&el);
        assert_eq!(rects[0].3, 0.0, "the empty table has no height");
        assert_eq!(rects[1].1, 0.0, "the content after it starts at the top");
    }
}
