//! With `RACT_OFFSCREEN=1` no window of the process is on a monitor, and each is cloaked, so that neither a person nor a
//! screen capturer sees it.
#![cfg(windows)]

use std::cell::RefCell;
use std::rc::Rc;

use aura_pal::{WindowConfig, WindowEvent};
use aura_pal_win32::run_event_loop;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{MonitorFromRect, MONITOR_DEFAULTTONULL};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, PostQuitMessage,
};

/// A visible top-level window of this process.
struct Shown {
    on_a_monitor: bool,
    cloaked: bool,
}

unsafe extern "system" fn note(hwnd: HWND, found: LPARAM) -> BOOL {
    let mut owner = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut owner));
    if owner == GetCurrentProcessId() && IsWindowVisible(hwnd).as_bool() {
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).expect("the window's rectangle");
        let mut cloaked = 0u32;
        DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4).expect("whether it is cloaked");
        let on_a_monitor = !MonitorFromRect(&rect, MONITOR_DEFAULTTONULL).is_invalid();
        (*(found.0 as *mut Vec<Shown>)).push(Shown { on_a_monitor, cloaked: cloaked != 0 });
    }
    true.into()
}

#[test]
fn an_offscreen_window_is_on_no_monitor_and_is_cloaked() {
    // The only test of this binary, so no other thread reads the environment meanwhile.
    std::env::set_var("RACT_OFFSCREEN", "1");
    let found = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&found);
    run_event_loop(WindowConfig::default(), move |_| {
        Box::new(move |event| {
            if matches!(event, WindowEvent::Tick) && seen.borrow().is_empty() {
                let mut windows: Vec<Shown> = Vec::new();
                // SAFETY: the callback gets the vector's address only while the enumeration runs.
                unsafe {
                    EnumWindows(Some(note), LPARAM(std::ptr::from_mut(&mut windows) as isize)).expect("the windows");
                    PostQuitMessage(0);
                }
                *seen.borrow_mut() = windows;
            }
        })
    })
    .expect("a window");

    let found = found.borrow();
    assert!(!found.is_empty(), "the window was not found");
    for window in found.iter() {
        assert!(!window.on_a_monitor, "a window is within a monitor");
        assert!(window.cloaked, "a window is not cloaked");
    }
}
