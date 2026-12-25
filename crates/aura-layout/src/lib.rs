//! CSS-compatible Style model and pure-Rust Flexbox layout engine (`taffy`).

use taffy::prelude::*;

mod types;
pub use types::*;

/// `line-height: normal` as a `Style::line_height`, in place of a ratio. The renderer takes the leading from the face's
/// own metrics when it measures and draws, so the value is resolved there. Every ratio is clamped to at least 0.85, so 0 never is one.
pub const LINE_HEIGHT_NORMAL: f32 = 0.0;

/// CSS-compatible style struct for Aura UI components.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Style {
    pub display: DisplayMode,
    pub flex_direction: FlexDir,
    pub justify_content: Justify,
    pub align_items: Align,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_wrap: bool,
    pub flex_basis: Val,
    pub align_self: Option<Align>,
    pub z_index: i32,
    pub gap: f32,
    pub width: Val,
    pub height: Val,
    pub min_width: Val,
    pub min_height: Val,
    pub max_width: Val,
    pub max_height: Val,
    pub float: Option<FloatSide>,
    pub content_box: Option<bool>,
    pub padding: Edges,
    pub margin: Edges,
    pub overflow: OverflowMode,
    pub inline: bool,
    /// An inline box that ract-js lays out as a wrapping row of its children. Unlike CSS inline-block, its text can
    /// still join a paragraph, so the flag tells the two apart; both are display Flex.
    #[serde(default)]
    pub inline_row: bool,
    pub position_absolute: bool,
    /// position: fixed. Laid out against the window, see `layout_frame`.
    pub position_fixed: bool,
    pub inset: Edges,
    pub grid_cols_fr: Vec<f32>,
    pub grid_template_columns: Vec<GridTrack>,
    pub grid_template_rows: Vec<GridTrack>,
    pub grid_column: Option<GridLine>,
    pub grid_row: Option<GridLine>,
    /// `grid-template-areas`: each row of cell names, with `.` for an empty cell.
    pub grid_template_areas: Vec<Vec<String>>,
    pub row_gap: Option<f32>,
    pub column_gap: Option<f32>,
    /// `vertical-align` of a table cell. None is the baseline, which lays out as top.
    pub vertical_align: Option<Align>,
    /// `border-spacing` of a table. None is the browser default of 2px.
    pub border_spacing: Option<f32>,
    pub border_collapse: bool,
    /// `table-layout: fixed`.
    pub table_fixed: bool,
    /// `caption-side: bottom`.
    pub caption_bottom: bool,

    // Visual properties
    pub background_color: Color,
    pub background_image: Option<String>,
    pub background_position: Option<(Val, Val)>,
    pub background_size: Option<(f32, f32)>,
    /// `background-size: cover`: the image scales until it covers the box, and the box crops the rest.
    pub background_cover: bool,
    pub gradients: Vec<BackgroundGradient>,
    pub generated_content: Option<Option<String>>,
    pub before_style: Option<Box<Style>>,
    pub after_box: Option<PseudoBox>,
    pub border_radius: f32,
    pub border_width: f32,
    pub border_widths: [f32; 4],
    pub border_color: Color,
    /// The sides (top, right, bottom, left) whose colour differs from `border_color`.
    pub border_side_colors: [Option<Color>; 4],
    /// An inset box-shadow ring (`inset 0 0 0 Npx`). It is painted inside the box like a border but takes no layout space.
    pub inset_ring: f32,
    pub box_shadow: Option<BoxShadow>,
    pub additional_shadows: Vec<BoxShadow>,
    pub color: Color,
    pub font_size: f32,
    pub font_weight: u16,
    pub line_height: f32,
    pub letter_spacing: f32,
    pub text_align: Align,
    pub white_space_nowrap: bool,
    pub text_overflow_ellipsis: bool,
    pub text_uppercase: bool,
    pub font_italic: bool,
    pub text_underline: bool,
    pub text_line_through: bool,
    pub opacity: f32,
    /// `backdrop-filter: blur()` radius in CSS px: the pixels under the box are blurred before it paints. 0 is none.
    pub backdrop_blur: f32,
    pub rotate_deg: f32,
    pub translate_x: f32,
    pub translate_y: f32,
    pub scale_x: f32,
    pub scale_y: f32,
    pub transition_ms: f32,
    pub visibility_hidden: bool,
    /// `visibility: visible` was set, so a hidden ancestor does not hide this box. With neither flag, the box takes its
    /// parent's visibility when it paints.
    pub visibility_visible: bool,
    /// `list-style-type`. None is unset, so an item takes its list's value.
    pub list_style: Option<ListStyle>,
    /// `list-style-position: inside`. False is outside, the browser default: a marker hangs in its list's indent.
    pub list_inside: bool,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            display: DisplayMode::Unspecified,
            flex_direction: FlexDir::Column,
            justify_content: Justify::Start,
            align_items: Align::Stretch,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_wrap: false,
            flex_basis: Val::Auto,
            align_self: None,
            z_index: 0,
            gap: 0.0,
            width: Val::Auto,
            height: Val::Auto,
            min_width: Val::Auto,
            min_height: Val::Auto,
            max_width: Val::Auto,
            max_height: Val::Auto,
            float: None,
            content_box: None,
            padding: Edges::default(),
            margin: Edges::default(),
            overflow: OverflowMode::Visible,
            inline: false,
            inline_row: false,
            position_absolute: false,
            position_fixed: false,
            inset: Edges::all(Val::Auto),
            grid_cols_fr: Vec::new(),
            grid_template_columns: Vec::new(),
            grid_template_rows: Vec::new(),
            grid_column: None,
            grid_row: None,
            grid_template_areas: Vec::new(),
            row_gap: None,
            column_gap: None,
            vertical_align: None,
            border_spacing: None,
            border_collapse: false,
            table_fixed: false,
            caption_bottom: false,
            background_color: Color::TRANSPARENT,
            background_image: None,
            background_position: None,
            background_size: None,
            background_cover: false,
            gradients: Vec::new(),
            generated_content: None,
            before_style: None,
            after_box: None,
            border_radius: 0.0,
            border_width: 0.0,
            border_widths: [0.0; 4],
            border_color: Color::TRANSPARENT,
            border_side_colors: [None; 4],
            inset_ring: 0.0,
            box_shadow: None,
            additional_shadows: Vec::new(),
            color: Color::WHITE,
            font_size: 16.0,
            font_weight: 400,
            line_height: LINE_HEIGHT_NORMAL,
            letter_spacing: 0.0,
            // Stretch represents an unspecified text alignment during the cascade.
            text_align: Align::Stretch,
            white_space_nowrap: false,
            text_overflow_ellipsis: false,
            text_uppercase: false,
            font_italic: false,
            text_underline: false,
            text_line_through: false,
            opacity: 1.0,
            backdrop_blur: 0.0,
            rotate_deg: 0.0,
            translate_x: 0.0,
            translate_y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            transition_ms: 0.0,
            visibility_hidden: false,
            visibility_visible: false,
            list_style: None,
            list_inside: false,
        }
    }
}

impl Style {
    pub fn shadows_in_paint_order(&self) -> impl Iterator<Item = &BoxShadow> {
        self.additional_shadows.iter().rev().chain(self.box_shadow.iter())
    }

    /// The colour of a border side, numbered top, right, bottom, left.
    pub fn side_color(&self, side: usize) -> Color {
        self.border_side_colors[side].unwrap_or(self.border_color)
    }

    pub fn to_taffy(&self) -> taffy::Style {
        self.to_taffy_with_viewport(1280.0, 800.0)
    }

    pub fn to_taffy_with_viewport(&self, vp_w: f32, vp_h: f32) -> taffy::Style {
        // A border takes layout space as in CSS. A side with no width of its own is drawn at the uniform width.
        let [bt, br, bb, bl] = self.border_widths.map(|w| w.max(self.border_width));
        taffy::Style {
            box_sizing: if self.content_box == Some(true) { BoxSizing::ContentBox } else { BoxSizing::BorderBox },
            display: match self.display {
                DisplayMode::Unspecified | DisplayMode::Flex => Display::Flex,
                DisplayMode::Block => Display::Block,
                DisplayMode::Grid => Display::Grid,
                DisplayMode::None => Display::None,
                // A table is laid out by the layout tree, which turns its cells into grid items.
                DisplayMode::Table => Display::Grid,
                // shortcut: a table part outside a table lays out as a plain flex box, not inside an anonymous table, upgrade when anonymous table boxes are generated.
                DisplayMode::TableRole(_) => Display::Flex,
                // build_taffy_node flattens or drops every element kind with display:contents before it gets here.
                // This flex box only serves a style that is handed to Taffy directly.
                DisplayMode::Contents => Display::Flex,
            },
            position: if self.position_absolute { Position::Absolute } else { Position::Relative },
            inset: Rect {
                top: self.inset.top.to_length_pct_auto_vp(vp_w, vp_h),
                right: self.inset.right.to_length_pct_auto_vp(vp_w, vp_h),
                bottom: self.inset.bottom.to_length_pct_auto_vp(vp_w, vp_h),
                left: self.inset.left.to_length_pct_auto_vp(vp_w, vp_h),
            },
            flex_direction: match self.flex_direction {
                FlexDir::Column => FlexDirection::Column,
                FlexDir::Row => FlexDirection::Row,
                FlexDir::ColumnReverse => FlexDirection::ColumnReverse,
                FlexDir::RowReverse => FlexDirection::RowReverse,
            },
            justify_content: match self.justify_content {
                Justify::Start => JustifyContent::FLEX_START,
                Justify::Center => JustifyContent::CENTER,
                Justify::End => JustifyContent::FLEX_END,
                Justify::SpaceBetween => JustifyContent::SPACE_BETWEEN,
                Justify::SpaceAround => JustifyContent::SPACE_AROUND,
                Justify::SpaceEvenly => JustifyContent::SPACE_EVENLY,
            },
            align_items: match self.align_items {
                Align::Stretch => AlignItems::STRETCH,
                Align::Start => AlignItems::FLEX_START,
                Align::Center => AlignItems::CENTER,
                Align::End => AlignItems::FLEX_END,
            },
            align_self: match self.align_self {
                Some(Align::Start) => Some(AlignSelf::FLEX_START),
                Some(Align::Center) => Some(AlignSelf::CENTER),
                Some(Align::End) => Some(AlignSelf::FLEX_END),
                Some(Align::Stretch) => Some(AlignSelf::STRETCH),
                None => None,
            },
            flex_wrap: if self.flex_wrap { FlexWrap::Wrap } else { FlexWrap::NoWrap },
            flex_basis: self.flex_basis.to_dimension_vp(vp_w, vp_h),
            flex_grow: self.flex_grow,
            flex_shrink: self.flex_shrink,
            gap: Size {
                width: LengthPercentage::length(self.column_gap.unwrap_or(self.gap)),
                height: LengthPercentage::length(self.row_gap.unwrap_or(self.gap)),
            },
            grid_template_columns: self.grid_template_columns.iter().map(|t| GridTemplateComponent::Single(t.to_taffy())).collect(),
            grid_template_rows: self.grid_template_rows.iter().map(|t| GridTemplateComponent::Single(t.to_taffy())).collect(),
            grid_template_areas: types::grid_areas(&self.grid_template_areas),
            grid_column: self.grid_column.as_ref().map(GridLine::to_taffy).unwrap_or_default(),
            grid_row: self.grid_row.as_ref().map(GridLine::to_taffy).unwrap_or_default(),
            size: Size {
                width: self.width.to_dimension_vp(vp_w, vp_h),
                height: self.height.to_dimension_vp(vp_w, vp_h),
            },
            min_size: Size {
                width: if matches!(self.min_width, Val::Auto) {
                    LengthPercentageAuto::length(0.0)
                } else {
                    self.min_width.to_length_pct_auto_vp(vp_w, vp_h)
                },
                height: self.min_height.to_length_pct_auto_vp(vp_w, vp_h),
            },
            max_size: Size {
                width: self.max_width.to_length_pct_auto_vp(vp_w, vp_h),
                height: self.max_height.to_length_pct_auto_vp(vp_w, vp_h),
            },
            padding: Rect {
                top: self.padding.top.to_length_pct_vp(vp_w, vp_h),
                right: self.padding.right.to_length_pct_vp(vp_w, vp_h),
                bottom: self.padding.bottom.to_length_pct_vp(vp_w, vp_h),
                left: self.padding.left.to_length_pct_vp(vp_w, vp_h),
            },
            border: Rect {
                top: LengthPercentage::length(bt),
                right: LengthPercentage::length(br),
                bottom: LengthPercentage::length(bb),
                left: LengthPercentage::length(bl),
            },
            margin: Rect {
                top: self.margin.top.to_length_pct_auto_vp(vp_w, vp_h),
                right: self.margin.right.to_length_pct_auto_vp(vp_w, vp_h),
                bottom: self.margin.bottom.to_length_pct_auto_vp(vp_w, vp_h),
                left: self.margin.left.to_length_pct_auto_vp(vp_w, vp_h),
            },
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flex_column_layout_computes_expected_rects() {
        let mut tree: TaffyTree<()> = TaffyTree::new();
        let child1 = tree
            .new_leaf(Style { height: Val::Px(40.0), ..Default::default() }.to_taffy())
            .unwrap();
        let child2 = tree
            .new_leaf(Style { flex_grow: 1.0, ..Default::default() }.to_taffy())
            .unwrap();
        let root = tree
            .new_with_children(
                Style {
                    width: Val::Px(300.0),
                    height: Val::Px(200.0),
                    padding: Edges::all(Val::Px(10.0)),
                    gap: 10.0,
                    ..Default::default()
                }
                .to_taffy(),
                &[child1, child2],
            )
            .unwrap();

        tree.compute_layout(root, Size::MAX_CONTENT).unwrap();
        let l1 = tree.layout(child1).unwrap();
        let l2 = tree.layout(child2).unwrap();
        assert_eq!(l1.location.x, 10.0);
        assert_eq!(l1.location.y, 10.0);
        assert_eq!(l1.size.width, 280.0);
        assert_eq!(l1.size.height, 40.0);
        assert_eq!(l2.location.y, 60.0);
        assert_eq!(l2.size.height, 130.0);
    }

    #[test]
    fn grid_layout_computes_columns_rows_and_spans() {
        let mut tree: TaffyTree<()> = TaffyTree::new();
        let c1 = tree.new_leaf(Style {
            grid_column: Some(GridLine { start: Some(GridEdge::Line(1)), end: Some(GridEdge::Span(2)) }),
            height: Val::Px(50.0),
            ..Default::default()
        }.to_taffy()).unwrap();
        let c2 = tree.new_leaf(Style { height: Val::Px(40.0), ..Default::default() }.to_taffy()).unwrap();
        let c3 = tree.new_leaf(Style { height: Val::Px(40.0), ..Default::default() }.to_taffy()).unwrap();
        let root = tree.new_with_children(
            Style {
                display: DisplayMode::Grid,
                width: Val::Px(210.0),
                grid_template_columns: vec![GridTrack::Fr(1.0), GridTrack::Fr(1.0)],
                column_gap: Some(10.0),
                row_gap: Some(10.0),
                ..Default::default()
            }.to_taffy(),
            &[c1, c2, c3],
        ).unwrap();
        tree.compute_layout(root, Size::MAX_CONTENT).unwrap();
        let l1 = tree.layout(c1).unwrap();
        let l2 = tree.layout(c2).unwrap();
        let l3 = tree.layout(c3).unwrap();
        assert!((l1.size.width - 210.0).abs() < 0.1);
        assert!((l2.size.width - 100.0).abs() < 0.1);
        assert!((l3.location.x - 110.0).abs() < 0.1);
        assert!((l2.location.y - 60.0).abs() < 0.1);
    }

    #[test]
    fn border_box_is_default_for_root_width_with_padding() {
        let mut tree: TaffyTree<()> = TaffyTree::new();
        let root = tree.new_leaf(
            Style {
                width: Val::Percent(100.0),
                height: Val::Px(100.0),
                padding: Edges::all(Val::Px(24.0)),
                border_width: 1.0,
                ..Default::default()
            }
            .to_taffy_with_viewport(804.0, 600.0),
        ).unwrap();
        tree.compute_layout(
            root,
            Size {
                width: AvailableSpace::Definite(804.0),
                height: AvailableSpace::Definite(600.0),
            },
        ).unwrap();
        let l = tree.layout(root).unwrap();
        assert!((l.size.width - 804.0).abs() < 0.1);
    }
}
