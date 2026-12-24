//! The window of `ract-client`: it draws the display list the server sends, with the `aura-render` renderer, and sends the
//! window's input back. The window is created as the runner creates its own. A dropped connection does not close it: the
//! client reconnects, and the overlay says so over the last frame.

use std::net::SocketAddr;
use std::time::Instant;

use aura_core::runner::device_rect;
use aura_layout::Color;
use aura_pal::{Backdrop, ElementState, MouseButton, PlatformWindow, WindowConfig, WindowEvent};
use aura_pal_win32::{paint_rect, run_event_loop};
use aura_render::{damage, perf, Renderer};
use ract_client::{Assets, Client, ClientOptions};
use ract_remote::{Button, Event};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::InvalidateRect;

/// Opens the window and runs it until it is closed. The app's files come from `assets` (see `Assets`).
pub fn run(addr: SocketAddr, assets: Assets, options: ClientOptions) -> Result<(), String> {
    let config = WindowConfig {
        title: "Ract Remote".to_string(),
        width: 1280,
        height: 800,
        dark_titlebar: false,
        backdrop: Backdrop::None,
        ..Default::default()
    };
    run_event_loop(config, move |window| {
        let (mut width, mut height) = window.inner_size();
        let mut scale = window.scale_factor();
        let hwnd = window.inner_hwnd();
        let mut client = Client::start(addr, width, height, scale, options);
        client.set_assets(assets).unwrap_or_else(|e| fatal(&e));
        let mut renderer = Renderer::new(window).unwrap_or_else(|e| fatal(&format!("the renderer: {e}")));

        Box::new(move |event| {
            // A screen the client runs itself takes the input as a local window does, and repaints only what the input changed.
            if let Some((redraw, hint)) = client.window_event(&event).unwrap_or_else(|e| fatal(&e)) {
                if redraw {
                    invalidate_area(hwnd, hint.map(|rect| device_rect(rect, scale)));
                }
                if !matches!(event, WindowEvent::Tick | WindowEvent::RedrawRequested | WindowEvent::Resized { .. } | WindowEvent::DpiChanged { .. }) {
                    return;
                }
            }
            match event {
                WindowEvent::Tick => {
                    client.poll().unwrap_or_else(|e| fatal(&e));
                    if client.tree().is_some() {
                        // The draw registers the fonts, so that it also lays out again with them.
                        let changed = client.take_tree_changed();
                        if client.take_state_changed() || changed {
                            invalidate(hwnd);
                        }
                        return;
                    }
                    let mirror = client.mirror_mut();
                    // Fonts are registered in the order the server sent them, before the frame that draws with them.
                    for font in mirror.take_fonts() {
                        renderer.register_font_bytes(font);
                    }
                    if let Some(family) = mirror.take_sans() {
                        renderer.set_sans_serif_family(&family);
                    }
                    let frame_changed = mirror.take_frame_changed();
                    let state_changed = client.take_state_changed();
                    if frame_changed || state_changed {
                        invalidate(hwnd);
                    }
                }
                WindowEvent::RedrawRequested => {
                    let frame_start = Instant::now();
                    let invalid = paint_rect().map(|(left, top, right, bottom)| damage::Rect::new(left, top, right, bottom));
                    // The overlay is in CSS pixels, as the display list is.
                    let overlay = client.overlay(width as f32 / scale, height as f32 / scale);
                    if let Some(mut list) = client.draw_tree(&mut renderer).unwrap_or_else(|e| fatal(&e)) {
                        list.extend(overlay);
                        renderer.present(&list, Color::WHITE, invalid);
                        perf::end_frame("tree", frame_start);
                        return;
                    }
                    if overlay.is_empty() {
                        renderer.present(client.mirror().display(), Color::WHITE, invalid);
                    } else {
                        let mut list = client.mirror().display().to_vec();
                        list.extend(overlay);
                        renderer.present(&list, Color::WHITE, invalid);
                    }
                    perf::end_frame("commands", frame_start);
                }
                WindowEvent::Resized { width: w, height: h, scale_factor } => {
                    width = w;
                    height = h;
                    scale = scale_factor;
                    renderer.resize(width, height, scale_factor);
                    send(&mut client, Event::Resize { width, height, scale: scale_factor });
                    invalidate(hwnd);
                }
                WindowEvent::DpiChanged { scale_factor } => {
                    scale = scale_factor;
                    send(&mut client, Event::Resize { width, height, scale: scale_factor });
                    if client.tree().is_some() {
                        renderer.resize(width, height, scale_factor);
                        invalidate(hwnd);
                    }
                }
                WindowEvent::CursorMoved { x, y } => {
                    // The hover states the client resolves change here, at once. The server hears the pointer only if it must.
                    client.move_pointer(x, y).unwrap_or_else(|e| fatal(&e));
                    if client.mirror_mut().take_frame_changed() {
                        invalidate(hwnd);
                    }
                }
                WindowEvent::MouseInput { button, state, x, y } => {
                    if let Some(button) = button_of(button) {
                        let event = match state {
                            ElementState::Pressed => Event::PointerDown { button, x, y },
                            ElementState::Released => Event::PointerUp { button, x, y },
                        };
                        input(&mut client, hwnd, event);
                    }
                }
                WindowEvent::MouseWheel { delta_x, delta_y } => {
                    // The wheel carries the pointer, which the server may not have heard.
                    let (x, y) = client.pointer().unwrap_or((0.0, 0.0));
                    input(&mut client, hwnd, Event::Wheel { x, y, dx: delta_x, dy: delta_y });
                }
                WindowEvent::CharInput(ch) => input(&mut client, hwnd, Event::Char { ch }),
                WindowEvent::KeyInput { virtual_key, state } => {
                    input(&mut client, hwnd, Event::Key { virtual_key, down: state == ElementState::Pressed });
                }
                WindowEvent::CloseRequested => {}
            }
        })
    })
}

/// Sends one input event. While the connection is down the client discards it, or queues it, as its options say. Only a
/// failure to encode the event is fatal.
fn send(client: &mut Client, event: Event) {
    client.send(event).map(|_| ()).unwrap_or_else(|e| fatal(&e));
}

/// Takes one input event. An open select's popup takes what is its own, with no message to the server, and the rest is sent.
/// The window is repainted when the popup changed.
fn input(client: &mut Client, hwnd: HWND, event: Event) {
    client.input(event).map(|_| ()).unwrap_or_else(|e| fatal(&e));
    if client.mirror_mut().take_frame_changed() {
        invalidate(hwnd);
    }
}

fn button_of(button: MouseButton) -> Option<Button> {
    match button {
        MouseButton::Left => Some(Button::Left),
        MouseButton::Right => Some(Button::Right),
        MouseButton::Middle => Some(Button::Middle),
    }
}

/// Asks the window to paint again, as the runner does when a frame changes.
fn invalidate(hwnd: HWND) {
    invalidate_area(hwnd, None);
}

/// `invalidate` for the box `area`, in device pixels, or for the whole window.
fn invalidate_area(hwnd: HWND, area: Option<RECT>) {
    // SAFETY: the handle belongs to the window this closure runs for, which lives for the whole event loop.
    unsafe {
        let _ = InvalidateRect(hwnd, area.as_ref().map(std::ptr::from_ref), false);
    }
}

fn fatal(message: &str) -> ! {
    eprintln!("ract-client: {message}");
    std::process::exit(1)
}
