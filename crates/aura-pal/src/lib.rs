//! Platform Abstraction Layer (PAL) for Aura UI.
//!
//! Defines OS-agnostic windowing, input events, DPI scaling, and theme traits.
//! Backends (Win32, Wayland/X11, macOS Cocoa) implement these traits without
//! leaking OS-specific types into the core UI engine.

use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backdrop {
    /// Solid opaque background.
    None,
    /// Windows 11 Mica material (or OS-equivalent subtle translucency).
    Mica,
    /// Frosted acrylic blur.
    Acrylic,
}

#[derive(Debug, Clone)]
pub struct WindowConfig {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub min_width: Option<u32>,
    pub min_height: Option<u32>,
    pub dark_titlebar: bool,
    pub backdrop: Backdrop,
    pub custom_fonts: Vec<Vec<u8>>,
    pub sans_serif_family: Option<String>,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            title: "Aura App".to_string(),
            width: 1024,
            height: 700,
            min_width: Some(320),
            min_height: Some(240),
            dark_titlebar: true,
            backdrop: Backdrop::Mica,
            custom_fonts: Vec::new(),
            sans_serif_family: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementState {
    Pressed,
    Released,
}

#[derive(Debug, Clone)]
pub enum WindowEvent {
    Resized { width: u32, height: u32, scale_factor: f32 },
    DpiChanged { scale_factor: f32 },
    CursorMoved { x: f32, y: f32 },
    MouseInput { button: MouseButton, state: ElementState, x: f32, y: f32 },
    MouseWheel { delta_x: f32, delta_y: f32 },
    CharInput(char),
    KeyInput { virtual_key: u32, state: ElementState },
    Tick,
    CloseRequested,
    RedrawRequested,
}

pub trait PlatformWindow: HasWindowHandle + HasDisplayHandle {
    fn inner_size(&self) -> (u32, u32);
    fn scale_factor(&self) -> f32;
    fn request_redraw(&self);
    fn set_title(&self, title: &str);
}
