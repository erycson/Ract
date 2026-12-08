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

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GridLine {
    pub start: i16,
    pub end: i16,
    pub span: u16,
}

impl GridLine {
    pub(crate) fn to_taffy(self) -> taffy::Line<taffy::GridPlacement> {
        use taffy::prelude::*;
        let start = if self.start != 0 {
            line(self.start)
        } else {
            GridPlacement::Auto
        };
        let end = if self.span > 0 {
            span(self.span)
        } else if self.end != 0 {
            line(self.end)
        } else {
            GridPlacement::Auto
        };
        Line { start, end }
    }
}
