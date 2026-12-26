//! Native Windows 10/11 Platform Abstraction Layer using Microsoft's official `windows` crate.
//!
//! Features:
//! - Per-Monitor DPI Awareness v2
//! - Native Dark Mode titlebar (`DWMWA_USE_IMMERSIVE_DARK_MODE`)
//! - Windows 11 Mica / Acrylic backdrop (`DWMWA_SYSTEMBACKDROP_TYPE`)
//! - Render-on-demand Win32 message loop (0% CPU when idle)

#![cfg(target_os = "windows")]

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::num::NonZeroIsize;
use std::rc::Rc;

use aura_pal::{Backdrop, ElementState, MouseButton, PlatformWindow, WindowConfig, WindowEvent};
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle,
    RawWindowHandle, Win32WindowHandle, WindowHandle, WindowsDisplayHandle,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_CLOAK, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows::Win32::Graphics::Gdi::{GetUpdateRect, InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DisableProcessWindowsGhosting, DispatchMessageW, GetClientRect, GetMessageW,
    GetWindowLongPtrW, LoadCursorW, PostQuitMessage, RegisterClassExW, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, SetTimer, ShowWindow, TranslateMessage, CS_HREDRAW, CS_OWNDC,
    CS_VREDRAW, CW_USEDEFAULT, GWLP_USERDATA, IDC_ARROW, MSG, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOZORDER, SW_SHOW, SW_SHOWNOACTIVATE, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SIZE, WM_TIMER, WNDCLASSEXW,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_OVERLAPPEDWINDOW,
};

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn get_x_lparam(lp: LPARAM) -> i32 {
    (lp.0 & 0xFFFF) as i16 as i32
}

fn get_y_lparam(lp: LPARAM) -> i32 {
    ((lp.0 >> 16) & 0xFFFF) as i16 as i32
}

pub struct Win32Window {
    hwnd: HWND,
    hinstance: HINSTANCE,
    scale_factor: Rc<RefCell<f32>>,
    size: Rc<RefCell<(u32, u32)>>,
}

impl Win32Window {
    pub fn inner_hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl PlatformWindow for Win32Window {
    fn inner_size(&self) -> (u32, u32) {
        *self.size.borrow()
    }

    fn scale_factor(&self) -> f32 {
        *self.scale_factor.borrow()
    }

    fn request_redraw(&self) {
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    fn set_title(&self, title: &str) {
        let wide = to_wide(title);
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(wide.as_ptr()));
        }
    }
}

impl HasWindowHandle for Win32Window {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let hwnd_val = NonZeroIsize::new(self.hwnd.0 as isize)
            .ok_or(HandleError::Unavailable)?;
        let mut handle = Win32WindowHandle::new(hwnd_val);
        handle.hinstance = NonZeroIsize::new(self.hinstance.0 as isize);
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
    }
}

impl HasDisplayHandle for Win32Window {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(unsafe {
            DisplayHandle::borrow_raw(RawDisplayHandle::Windows(WindowsDisplayHandle::new()))
        })
    }
}

struct CallbackState {
    scale_factor: Rc<RefCell<f32>>,
    size: Rc<RefCell<(u32, u32)>>,
    handler: Box<dyn FnMut(WindowEvent)>,
}

pub fn run_event_loop<F>(config: WindowConfig, on_init: F) -> Result<(), String>
where
    F: FnOnce(&Win32Window) -> Box<dyn FnMut(WindowEvent)>,
{
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        let hinstance: HINSTANCE = GetModuleHandleW(None)
            .map_err(|e| format!("GetModuleHandleW failed: {e}"))?
            .into();

        let class_name = to_wide("AuraUIWindowClass");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_OWNDC,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };

        if RegisterClassExW(&wc) == 0 {
            return Err("RegisterClassExW failed".to_string());
        }

        let sys_dpi = GetDpiForSystem().max(96);
        let sys_scale = sys_dpi as f32 / 96.0;
        let title_wide = to_wide(&config.title);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: (config.width as f32 * sys_scale).round() as i32,
            bottom: (config.height as f32 * sys_scale).round() as i32,
        };
        let _ = AdjustWindowRectExForDpi(&mut rect, WS_OVERLAPPEDWINDOW, false, Default::default(), sys_dpi);

        let ex_style = if config.backdrop != Backdrop::None {
            WS_EX_NOREDIRECTIONBITMAP
        } else {
            Default::default()
        };

        // RACT_OFFSCREEN=1 (tests, the visual check) opens the window far off the desktop, never activated and out of the
        // taskbar, so a run does not get in the way of the person at the screen. It is cloaked too, so that a remote desktop
        // does not show it either. PrintWindow still captures it.
        let offscreen = std::env::var_os("RACT_OFFSCREEN").is_some_and(|v| v == "1");
        let ex_style = if offscreen { ex_style | WS_EX_NOACTIVATE } else { ex_style };
        let (x, y) = if offscreen { (-20000, -20000) } else { (CW_USEDEFAULT, CW_USEDEFAULT) };
        let hwnd = CreateWindowExW(
            ex_style,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title_wide.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            rect.right - rect.left,
            rect.bottom - rect.top,
            None,
            None,
            hinstance,
            None,
        )
        .map_err(|e| format!("CreateWindowExW failed: {e}"))?;

        if offscreen {
            // A cloaked window is not composed on any screen, wherever it is put. Not SetWindowDisplayAffinity: it blanks
            // what PrintWindow reads.
            let cloak: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_CLOAK,
                &cloak as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as u32,
            );
            // A window that stops answering would otherwise get a stand-in from the system, which is not cloaked.
            DisableProcessWindowsGhosting();
        }

        // Apply Windows 11 Dark Mode & Mica/Acrylic backdrop
        let dark: i32 = if config.dark_titlebar { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        );

        let backdrop_type: i32 = match config.backdrop {
            Backdrop::None => 1,    // DWMSBT_NONE
            Backdrop::Mica => 2,    // DWMSBT_MAINWINDOW
            Backdrop::Acrylic => 3, // DWMSBT_TRANSIENTWINDOW
        };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop_type as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        );

        let dpi = GetDpiForWindow(hwnd);
        let win_dpi = if dpi == 0 { sys_dpi } else { dpi };
        let initial_scale = win_dpi as f32 / 96.0;
        if win_dpi != sys_dpi {
            let mut adj = RECT {
                left: 0,
                top: 0,
                right: (config.width as f32 * initial_scale).round() as i32,
                bottom: (config.height as f32 * initial_scale).round() as i32,
            };
            let _ = AdjustWindowRectExForDpi(
                &mut adj,
                WS_OVERLAPPEDWINDOW,
                false,
                Default::default(),
                win_dpi,
            );
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                adj.right - adj.left,
                adj.bottom - adj.top,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }

        let mut client_rect = RECT::default();
        let _ = GetClientRect(hwnd, &mut client_rect);
        let initial_w = (client_rect.right - client_rect.left).max(1) as u32;
        let initial_h = (client_rect.bottom - client_rect.top).max(1) as u32;

        let scale_factor = Rc::new(RefCell::new(initial_scale));
        let size = Rc::new(RefCell::new((initial_w, initial_h)));

        let window = Win32Window {
            hwnd,
            hinstance,
            scale_factor: Rc::clone(&scale_factor),
            size: Rc::clone(&size),
        };

        let handler = on_init(&window);
        let state = Box::new(CallbackState {
            scale_factor,
            size,
            handler,
        });
        let state_ptr = Box::into_raw(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

        let _ = SetTimer(hwnd, 1, 16, None);
        let _ = ShowWindow(hwnd, if offscreen { SW_SHOWNOACTIVATE } else { SW_SHOW });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Clean up CallbackState
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CallbackState;
        if !ptr.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
        }
    }
    Ok(())
}

thread_local! {
    /// The client area WM_PAINT is repainting, while its RedrawRequested runs. None at any other time.
    static PAINT_RECT: Cell<Option<(i32, i32, i32, i32)>> = const { Cell::new(None) };
}

/// The client area WM_PAINT is repainting, as (left, top, right, bottom), during its RedrawRequested. None outside a
/// WM_PAINT, so a redraw the window did not ask for repaints all of it.
pub fn paint_rect() -> Option<(i32, i32, i32, i32)> {
    PAINT_RECT.with(Cell::get)
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CallbackState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut update = RECT::default();
            let has_update = GetUpdateRect(hwnd, Some(&mut update as *mut RECT), false).as_bool();
            let _ = ValidateRect(hwnd, None);
            PAINT_RECT.with(|p| p.set(has_update.then_some((update.left, update.top, update.right, update.bottom))));
            (state.handler)(WindowEvent::RedrawRequested);
            PAINT_RECT.with(|p| p.set(None));
            LRESULT(0)
        }
        WM_TIMER => {
            (state.handler)(WindowEvent::Tick);
            LRESULT(0)
        }
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as u32;
            let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if w > 0 && h > 0 {
                *state.size.borrow_mut() = (w, h);
                let dpi = GetDpiForWindow(hwnd);
                if dpi != 0 {
                    *state.scale_factor.borrow_mut() = (dpi as f32 / 96.0).max(1.0);
                }
                let scale = *state.scale_factor.borrow();
                (state.handler)(WindowEvent::Resized {
                    width: w,
                    height: h,
                    scale_factor: scale,
                });
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as f32;
            let scale = (new_dpi / 96.0).max(1.0);
            *state.scale_factor.borrow_mut() = scale;
            let suggested = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                None,
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            (state.handler)(WindowEvent::DpiChanged {
                scale_factor: scale,
            });
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let scale = *state.scale_factor.borrow();
            let x = get_x_lparam(lparam) as f32 / scale;
            let y = get_y_lparam(lparam) as f32 / scale;
            (state.handler)(WindowEvent::CursorMoved { x, y });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => emit_mouse(state, lparam, MouseButton::Left, ElementState::Pressed),
        WM_LBUTTONUP => emit_mouse(state, lparam, MouseButton::Left, ElementState::Released),
        WM_RBUTTONDOWN => emit_mouse(state, lparam, MouseButton::Right, ElementState::Pressed),
        WM_RBUTTONUP => emit_mouse(state, lparam, MouseButton::Right, ElementState::Released),
        WM_MBUTTONDOWN => emit_mouse(state, lparam, MouseButton::Middle, ElementState::Pressed),
        WM_MBUTTONUP => emit_mouse(state, lparam, MouseButton::Middle, ElementState::Released),
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as f32 / 120.0;
            (state.handler)(WindowEvent::MouseWheel {
                delta_x: 0.0,
                delta_y: delta * 40.0,
            });
            LRESULT(0)
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wparam.0 as u32) {
                (state.handler)(WindowEvent::CharInput(ch));
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            (state.handler)(WindowEvent::KeyInput {
                virtual_key: wparam.0 as u32,
                state: ElementState::Pressed,
            });
            LRESULT(0)
        }
        WM_KEYUP => {
            (state.handler)(WindowEvent::KeyInput {
                virtual_key: wparam.0 as u32,
                state: ElementState::Released,
            });
            LRESULT(0)
        }
        WM_CLOSE => {
            (state.handler)(WindowEvent::CloseRequested);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn emit_mouse(
    state: &mut CallbackState,
    lparam: LPARAM,
    button: MouseButton,
    btn_state: ElementState,
) -> LRESULT {
    let scale = *state.scale_factor.borrow();
    let x = get_x_lparam(lparam) as f32 / scale;
    let y = get_y_lparam(lparam) as f32 / scale;
    (state.handler)(WindowEvent::MouseInput {
        button,
        state: btn_state,
        x,
        y,
    });
    LRESULT(0)
}
