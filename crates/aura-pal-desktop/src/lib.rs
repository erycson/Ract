//! Cross-platform Platform Abstraction Layer (Linux X11/Wayland & macOS Cocoa) via `winit`.
//!
//! On Windows, `aura-pal-win32` is used directly so Windows builds stay zero-`winit` and minimal.

#[cfg(not(target_os = "windows"))]
mod imp {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use aura_pal::{ElementState, MouseButton, PlatformWindow, WindowConfig, WindowEvent};
    use raw_window_handle::{
        DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle,
    };
    use winit::application::ApplicationHandler;
    use winit::dpi::LogicalSize;
    use winit::event::{ElementState as WState, MouseButton as WButton, MouseScrollDelta, WindowEvent as WEvent};
    use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
    use winit::keyboard::{Key, NamedKey};
    use winit::window::{Window, WindowAttributes, WindowId};

    thread_local! {
        static CURRENT_WINDOW: RefCell<Option<Arc<Window>>> = const { RefCell::new(None) };
    }
    static EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);

    pub fn request_redraw_current() {
        CURRENT_WINDOW.with(|w| {
            if let Some(win) = w.borrow().as_ref() {
                win.request_redraw();
            }
        });
    }

    pub fn request_exit_current() {
        EXIT_REQUESTED.store(true, Ordering::SeqCst);
        request_redraw_current();
    }

    pub struct DesktopWindow {
        window: Arc<Window>,
    }

    impl HasWindowHandle for DesktopWindow {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            self.window.window_handle()
        }
    }

    impl HasDisplayHandle for DesktopWindow {
        fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
            self.window.display_handle()
        }
    }

    impl PlatformWindow for DesktopWindow {
        fn inner_size(&self) -> (u32, u32) {
            let s = self.window.inner_size();
            (s.width.max(1), s.height.max(1))
        }

        fn scale_factor(&self) -> f32 {
            self.window.scale_factor() as f32
        }

        fn request_redraw(&self) {
            self.window.request_redraw();
        }

        fn set_title(&self, title: &str) {
            self.window.set_title(title);
        }
    }

    struct App<F> {
        config: WindowConfig,
        on_init: Option<F>,
        window: Option<Arc<Window>>,
        handler: Option<Box<dyn FnMut(WindowEvent)>>,
        cursor: (f32, f32),
        last_tick: Instant,
    }

    fn named_key_to_vk(key: &NamedKey) -> u32 {
        match key {
            NamedKey::Backspace => 0x08,
            NamedKey::Tab => 0x09,
            NamedKey::Enter => 0x0D,
            NamedKey::Escape => 0x1B,
            NamedKey::Space => 0x20,
            NamedKey::PageUp => 0x21,
            NamedKey::PageDown => 0x22,
            NamedKey::End => 0x23,
            NamedKey::Home => 0x24,
            NamedKey::ArrowLeft => 0x25,
            NamedKey::ArrowUp => 0x26,
            NamedKey::ArrowRight => 0x27,
            NamedKey::ArrowDown => 0x28,
            NamedKey::Delete => 0x2E,
            NamedKey::F12 => 0x7B,
            _ => 0,
        }
    }

    impl<F> ApplicationHandler for App<F>
    where
        F: FnOnce(&DesktopWindow) -> Box<dyn FnMut(WindowEvent)>,
    {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.window.is_some() {
                return;
            }
            let mut attrs = WindowAttributes::default()
                .with_title(self.config.title.clone())
                .with_inner_size(LogicalSize::new(self.config.width, self.config.height));
            if let (Some(mw), Some(mh)) = (self.config.min_width, self.config.min_height) {
                attrs = attrs.with_min_inner_size(LogicalSize::new(mw, mh));
            }
            let win = Arc::new(event_loop.create_window(attrs).expect("create_window failed"));
            CURRENT_WINDOW.with(|w| *w.borrow_mut() = Some(Arc::clone(&win)));
            let dw = DesktopWindow {
                window: Arc::clone(&win),
            };
            if let Some(init) = self.on_init.take() {
                self.handler = Some(init(&dw));
            }
            win.request_redraw();
            self.window = Some(win);
            self.last_tick = Instant::now();
        }

        fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
            if EXIT_REQUESTED.swap(false, Ordering::SeqCst) {
                event_loop.exit();
                return;
            }
            let now = Instant::now();
            if now.duration_since(self.last_tick) >= Duration::from_millis(16) {
                self.last_tick = now;
                if let Some(h) = self.handler.as_mut() {
                    h(WindowEvent::Tick);
                }
            }
            event_loop.set_control_flow(ControlFlow::WaitUntil(now + Duration::from_millis(16)));
        }

        fn window_event(
            &mut self,
            event_loop: &ActiveEventLoop,
            _id: WindowId,
            event: WEvent,
        ) {
            let Some(win) = self.window.as_ref() else { return };
            let Some(h) = self.handler.as_mut() else { return };
            let scale = win.scale_factor() as f32;
            match event {
                WEvent::CloseRequested => {
                    h(WindowEvent::CloseRequested);
                    event_loop.exit();
                }
                WEvent::Resized(size) => {
                    if size.width > 0 && size.height > 0 {
                        h(WindowEvent::Resized {
                            width: size.width,
                            height: size.height,
                            scale_factor: scale,
                        });
                    }
                }
                WEvent::ScaleFactorChanged { scale_factor, .. } => {
                    h(WindowEvent::DpiChanged {
                        scale_factor: scale_factor as f32,
                    });
                }
                WEvent::CursorMoved { position, .. } => {
                    let x = position.x as f32 / scale;
                    let y = position.y as f32 / scale;
                    self.cursor = (x, y);
                    h(WindowEvent::CursorMoved { x, y });
                }
                WEvent::MouseInput { state, button, .. } => {
                    let btn = match button {
                        WButton::Left => MouseButton::Left,
                        WButton::Right => MouseButton::Right,
                        WButton::Middle => MouseButton::Middle,
                        _ => return,
                    };
                    let st = match state {
                        WState::Pressed => ElementState::Pressed,
                        WState::Released => ElementState::Released,
                    };
                    h(WindowEvent::MouseInput {
                        button: btn,
                        state: st,
                        x: self.cursor.0,
                        y: self.cursor.1,
                    });
                }
                WEvent::MouseWheel { delta, .. } => {
                    let (dx, dy) = match delta {
                        MouseScrollDelta::LineDelta(x, y) => (x * 40.0, y * 40.0),
                        MouseScrollDelta::PixelDelta(p) => (p.x as f32 / scale, p.y as f32 / scale),
                    };
                    h(WindowEvent::MouseWheel {
                        delta_x: dx,
                        delta_y: dy,
                    });
                }
                WEvent::KeyboardInput { event, .. } => {
                    let st = match event.state {
                        WState::Pressed => ElementState::Pressed,
                        WState::Released => ElementState::Released,
                    };
                    let vk = match &event.logical_key {
                        Key::Named(nk) => named_key_to_vk(nk),
                        Key::Character(s) => s
                            .chars()
                            .next()
                            .map(|c| c.to_ascii_uppercase() as u32)
                            .unwrap_or(0),
                        _ => 0,
                    };
                    if vk != 0 {
                        h(WindowEvent::KeyInput {
                            virtual_key: vk,
                            state: st,
                        });
                    }
                    if st == ElementState::Pressed {
                        if let Some(txt) = event.text {
                            for ch in txt.chars() {
                                if !ch.is_control() {
                                    h(WindowEvent::CharInput(ch));
                                }
                            }
                        }
                    }
                }
                WEvent::RedrawRequested => {
                    h(WindowEvent::RedrawRequested);
                }
                _ => {}
            }
        }
    }

    pub fn run_event_loop<F>(config: WindowConfig, on_init: F) -> Result<(), String>
    where
        F: FnOnce(&DesktopWindow) -> Box<dyn FnMut(WindowEvent)>,
    {
        EXIT_REQUESTED.store(false, Ordering::SeqCst);
        let event_loop = EventLoop::new().map_err(|e| format!("EventLoop::new failed: {e}"))?;
        let mut app = App {
            config,
            on_init: Some(on_init),
            window: None,
            handler: None,
            cursor: (0.0, 0.0),
            last_tick: Instant::now(),
        };
        event_loop
            .run_app(&mut app)
            .map_err(|e| format!("run_app failed: {e}"))?;
        CURRENT_WINDOW.with(|w| *w.borrow_mut() = None);
        Ok(())
    }
}

#[cfg(not(target_os = "windows"))]
pub use imp::{request_exit_current, request_redraw_current, run_event_loop, DesktopWindow};
