//! Modular React-like declarative UI core for Aura / Ract.

pub mod depth;
pub mod element;
pub mod events;
pub mod hooks;
pub mod inline;
mod calc_tree;
mod layout_tree;
mod paint;
mod retained;
pub mod runner;
pub mod scrolling;

pub use aura_layout::{
    Align, BoxShadow, Color, ComputedRect, DisplayMode, Edges, FlexDir, Justify, OverflowMode,
    Style, Val,
};
pub use aura_pal::{Backdrop, ElementState, MouseButton, WindowConfig, WindowEvent};
pub use aura_render::{
    content_digest, decode_image_bytes, perf, rasterize_svg, rasterize_svg_intrinsic, AssetFile, DisplayCommand, TextFonts,
    TextMeasurer,
};
pub use calc_tree::Tags;
pub use element::{
    ClickHandler, Element, Handler, ImageProps, InlineBox, InlineHover, InlineRun, LayoutBox, LayoutHandler, PointerHandler, PointerKind, PointerSpan, PointerSpec, RunBox, RunHover, ScrollViewProps, SelectInfo,
    TextChangeHandler, TextInputProps,
};
pub use hooks::{use_effect, use_memo, use_ref, use_state, HookContext, StateSetter};
pub use runner::{run_app, run_app_with_tick};
