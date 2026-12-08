//! Core layout, color, geometry, and gradient value types.

use taffy::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const TRANSPARENT: Self = Self { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
    pub const WHITE: Self = Self { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
    pub const BLACK: Self = Self { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };

    pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a,
        }
    }

    pub fn hex(hex: &str) -> Self {
        let s = hex.trim_start_matches('#');
        match s.len() {
            3 => {
                let r = u8::from_str_radix(&s[0..1], 16).unwrap_or(0) * 17;
                let g = u8::from_str_radix(&s[1..2], 16).unwrap_or(0) * 17;
                let b = u8::from_str_radix(&s[2..3], 16).unwrap_or(0) * 17;
                Self::rgba(r, g, b, 1.0)
            }
            4 => {
                let r = u8::from_str_radix(&s[0..1], 16).unwrap_or(0) * 17;
                let g = u8::from_str_radix(&s[1..2], 16).unwrap_or(0) * 17;
                let b = u8::from_str_radix(&s[2..3], 16).unwrap_or(0) * 17;
                let a = (u8::from_str_radix(&s[3..4], 16).unwrap_or(15) * 17) as f32 / 255.0;
                Self::rgba(r, g, b, a)
            }
            6 => {
                let r = u8::from_str_radix(&s[0..2], 16).unwrap_or(0);
                let g = u8::from_str_radix(&s[2..4], 16).unwrap_or(0);
                let b = u8::from_str_radix(&s[4..6], 16).unwrap_or(0);
                Self::rgba(r, g, b, 1.0)
            }
            8 => {
                let r = u8::from_str_radix(&s[0..2], 16).unwrap_or(0);
                let g = u8::from_str_radix(&s[2..4], 16).unwrap_or(0);
                let b = u8::from_str_radix(&s[4..6], 16).unwrap_or(0);
                let a = u8::from_str_radix(&s[6..8], 16).unwrap_or(255) as f32 / 255.0;
                Self::rgba(r, g, b, a)
            }
            _ => Self::TRANSPARENT,
        }
    }

    pub fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }
}

impl From<&str> for Color {
    fn from(s: &str) -> Self {
        Self::hex(s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Val {
    Auto,
    Px(f32),
    Percent(f32),
    /// `pct% + px_offset` (e.g. `calc(100% - 9px)` -> `Calc(100.0, -9.0)`).
    Calc(f32, f32),
    /// Viewport-relative length (`vw% + vh% + px_offset`, e.g. `100vh`, `calc(100vh - 60px)`).
    Viewport { vw: f32, vh: f32, px: f32 },
}

impl From<f32> for Val {
    fn from(v: f32) -> Self {
        Val::Px(v)
    }
}

impl From<i32> for Val {
    fn from(v: i32) -> Self {
        Val::Px(v as f32)
    }
}

impl Val {
    pub(crate) fn to_dimension_vp(self, vp_w: f32, vp_h: f32) -> Dimension {
        match self {
            Val::Auto => Dimension::auto(),
            Val::Px(v) => Dimension::length(v),
            Val::Percent(v) | Val::Calc(v, _) => Dimension::percent(v / 100.0),
            Val::Viewport { vw, vh, px } => {
                Dimension::length((vw / 100.0) * vp_w + (vh / 100.0) * vp_h + px)
            }
        }
    }

    pub(crate) fn to_length_pct_vp(self, vp_w: f32, vp_h: f32) -> LengthPercentage {
        match self {
            Val::Auto => LengthPercentage::length(0.0),
            Val::Px(v) => LengthPercentage::length(v),
            Val::Percent(v) | Val::Calc(v, _) => LengthPercentage::percent(v / 100.0),
            Val::Viewport { vw, vh, px } => {
                LengthPercentage::length((vw / 100.0) * vp_w + (vh / 100.0) * vp_h + px)
            }
        }
    }

    pub(crate) fn to_length_pct_auto_vp(self, vp_w: f32, vp_h: f32) -> LengthPercentageAuto {
        match self {
            Val::Auto => LengthPercentageAuto::auto(),
            Val::Px(v) => LengthPercentageAuto::length(v),
            Val::Percent(v) | Val::Calc(v, _) => LengthPercentageAuto::percent(v / 100.0),
            Val::Viewport { vw, vh, px } => {
                LengthPercentageAuto::length((vw / 100.0) * vp_w + (vh / 100.0) * vp_h + px)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Edges {
    pub top: Val,
    pub right: Val,
    pub bottom: Val,
    pub left: Val,
}

impl Edges {
    pub const fn all(v: Val) -> Self {
        Self { top: v, right: v, bottom: v, left: v }
    }

    pub const fn xy(x: Val, y: Val) -> Self {
        Self { top: y, right: x, bottom: y, left: x }
    }
}

impl Default for Edges {
    fn default() -> Self {
        Self::all(Val::Px(0.0))
    }
}

impl From<f32> for Edges {
    fn from(v: f32) -> Self {
        Self::all(Val::Px(v))
    }
}

impl From<i32> for Edges {
    fn from(v: i32) -> Self {
        Self::all(Val::Px(v as f32))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BoxShadow {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur_radius: f32,
    pub spread_radius: f32,
    pub color: Color,
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum GradientKind {
    Radial {
        center_x: f32,
        center_y: f32,
        radius_x: f32,
        radius_y: f32,
        stop_end: f32,
    },
    Linear {
        angle_deg: f32,
        stop_start: f32,
        stop_end: f32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BackgroundGradient {
    pub kind: GradientKind,
    pub color_start: Color,
    pub color_end: Color,
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PseudoBox {
    pub width: f32,
    pub height: f32,
    pub top: Option<f32>,
    pub right: Option<f32>,
    pub bottom: Option<f32>,
    pub left: Option<f32>,
    pub translate_x: f32,
    pub border_radius: f32,
    pub background_color: Color,
    pub blur: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum DisplayMode {
    #[default]
    Unspecified,
    Flex,
    Block,
    Grid,
    None,
    /// `display: table` and `inline-table`: a grid of cells whose rows and row groups have no box.
    Table,
    /// A table part. Its layout is decided by the table that holds it.
    TableRole(TableRole),
    /// `display: contents`: the element has no box, and its children lay out where it was.
    Contents,
}

/// `list-style-type` of a list item's marker. `Style::list_style` is None when no rule sets it, which inherits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ListStyle {
    None,
    Disc,
    Circle,
    Square,
    Decimal,
}

/// Which table part a `DisplayMode::TableRole` box is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TableRole {
    Row,
    RowGroup,
    HeaderGroup,
    FooterGroup,
    Cell,
    Caption,
    Column,
    ColumnGroup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum FlexDir {
    #[default]
    Column,
    Row,
    ColumnReverse,
    RowReverse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Justify {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Align {
    #[default]
    Stretch,
    Start,
    Center,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum OverflowMode {
    #[default]
    Visible,
    Hidden,
    Scroll,
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub struct ComputedRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl ComputedRect {
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.width && py >= self.y && py <= self.y + self.height
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FloatSide {
    None,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum GridTrack {
    Auto,
    Px(f32),
    Percent(f32),
    Fr(f32),
    MinMaxPxFr(f32, f32),
    MinMaxPx(f32, f32),
}

impl GridTrack {
    pub(crate) fn to_taffy(self) -> taffy::TrackSizingFunction {
        use taffy::{MaxTrackSizingFunction as Max, MinTrackSizingFunction as Min};
        let (min, max) = match self {
            Self::Auto => (Min::auto(), Max::auto()),
            Self::Px(v) => (Min::length(v), Max::length(v)),
            Self::Percent(v) => (Min::percent(v / 100.0), Max::percent(v / 100.0)),
            Self::Fr(v) => (Min::auto(), Max::fr(v)),
            Self::MinMaxPxFr(min_px, max_fr) => (Min::length(min_px), Max::fr(max_fr)),
            Self::MinMaxPx(min_px, max_px) => (Min::length(min_px), Max::length(max_px)),
        };
        taffy::TrackSizingFunction { min, max }
    }
}

/// One edge of a grid placement, as `grid-row-start` and its siblings write it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum GridEdge {
    Auto,
    /// A numbered line, counted from the end when negative.
    Line(i16),
    /// `span N` tracks from the other edge.
    Span(u16),
    /// A named line, or the name of a `grid-template-areas` area, which stands for that area's start or end line.
    Name(String),
}

/// A grid item's placement. An edge is None until a declaration sets it, so a longhand keeps the other edge.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct GridLine {
    pub start: Option<GridEdge>,
    pub end: Option<GridEdge>,
}

impl GridLine {
    /// The placement a table cell's colspan or rowspan makes: `span` tracks from its start.
    pub fn spanning(span: u16) -> Self {
        Self { start: None, end: Some(GridEdge::Span(span)) }
    }

    /// The tracks the placement covers, one unless an edge spans.
    pub fn span(&self) -> u16 {
        [&self.start, &self.end]
            .iter()
            .find_map(|edge| match edge {
                Some(GridEdge::Span(n)) => Some((*n).max(1)),
                _ => None,
            })
            .unwrap_or(1)
    }

    pub(crate) fn to_taffy(&self) -> taffy::Line<taffy::GridPlacement> {
        use taffy::prelude::*;
        // Index 0 is a bare `<name>`: taffy matches the start or end line of an area with that name, as CSS has it,
        // and otherwise the first line of that name.
        let place = |edge: &Option<GridEdge>| match edge {
            None | Some(GridEdge::Auto) => GridPlacement::Auto,
            Some(GridEdge::Line(n)) => line(*n),
            Some(GridEdge::Span(n)) => span(*n),
            Some(GridEdge::Name(name)) => GridPlacement::NamedLine(name.clone(), 0),
        };
        match (&self.start, &self.end) {
            // `span N` on its own is the end edge, as in `grid-row: span 2`.
            (Some(GridEdge::Span(_)), None | Some(GridEdge::Auto)) => {
                Line { start: GridPlacement::Auto, end: place(&self.start) }
            }
            _ => Line { start: place(&self.start), end: place(&self.end) },
        }
    }
}

/// The areas of `grid-template-areas` rows, as taffy places them. `.` is an empty cell. None when the rows are not
/// all the same length, or when a name does not cover one rectangle: CSS drops such a template.
pub(crate) fn grid_areas(rows: &[Vec<String>]) -> Option<taffy::style::GridTemplateAreas<String>> {
    let columns = rows.first()?.len();
    if rows.iter().any(|row| row.len() != columns) {
        return None;
    }
    let mut areas: Vec<taffy::style::GridTemplateArea<String>> = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        for (c, name) in row.iter().enumerate() {
            if name == "." {
                continue;
            }
            let (r, c) = (r as u16 + 1, c as u16 + 1);
            match areas.iter_mut().find(|area| area.name == *name) {
                Some(area) => {
                    area.row_start = area.row_start.min(r);
                    area.row_end = area.row_end.max(r + 1);
                    area.column_start = area.column_start.min(c);
                    area.column_end = area.column_end.max(c + 1);
                }
                None => areas.push(taffy::style::GridTemplateArea {
                    name: name.clone(),
                    row_start: r,
                    row_end: r + 1,
                    column_start: c,
                    column_end: c + 1,
                }),
            }
        }
    }
    let rectangles = areas.iter().all(|area| {
        let cells = rows.iter().flatten().filter(|cell| *cell == &area.name).count();
        cells == usize::from(area.row_end - area.row_start) * usize::from(area.column_end - area.column_start)
    });
    rectangles.then(|| taffy::style::GridTemplateAreas {
        areas,
        row_count: rows.len() as u16,
        column_count: columns as u16,
    })
}
