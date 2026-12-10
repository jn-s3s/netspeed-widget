//! Window procedures for the hidden controller and the taskbar widget.
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetSystemMetrics, PostQuitMessage, SetTimer, SM_CXDOUBLECLK, SM_CYDOUBLECLK,
    WM_CAPTURECHANGED, WM_CONTEXTMENU, WM_DESTROY, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONUP, WM_TIMER,
};

use super::embed::position_widget;
use super::menus::{
    handle_command, handle_tray_click, hide_tooltip, show_context_menu, toggle_visibility,
};
use super::render::{flush_native_effects, render, set_hovering, toggle_details};
use super::timers::tick;
use super::workers::{
    finish_speedtest, finish_update_check, finish_update_download, pending_result,
    pending_update_check, pending_update_download,
};
use super::{
    state_slot, TIMER_LAYOUT_RETRY, WM_APP_SPEEDTEST, WM_APP_UPDATE_CHECK, WM_APP_UPDATE_DOWNLOAD,
};
use crate::logger;
use crate::theme;
use crate::win::appearance::Appearance;
use crate::win::placement::{
    LAYOUT_REFRESH_MS, WM_TASKBAR_LAYOUT_CHANGED, WM_TASKBAR_LAYOUT_READY,
};
use crate::win::tray::TRAY_CALLBACK;

/// The controller window procedure.
pub(crate) unsafe extern "system" fn controller_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Windows supplies the controller's live window and message payload.
    let result = unsafe { controller_message(hwnd, msg, wparam, lparam) };
    flush_native_effects();
    result
}

pub(crate) unsafe fn controller_message(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        windows::Win32::UI::WindowsAndMessaging::WM_SETTINGCHANGE
        | windows::Win32::UI::WindowsAndMessaging::WM_THEMECHANGED
        | windows::Win32::UI::WindowsAndMessaging::WM_SYSCOLORCHANGE => {
            let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
            if let Some(state) = guard.as_mut() {
                state.appearance = Appearance::current();
                state.palette = theme::resolved_palette(
                    &state.theme_name,
                    state.appearance,
                    state.subtle_background,
                );
                render(state);
            }
            LRESULT(0)
        }
        WM_TASKBAR_LAYOUT_CHANGED | WM_TASKBAR_LAYOUT_READY => {
            let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
            if let Some(state) = guard.as_mut() {
                if msg == WM_TASKBAR_LAYOUT_CHANGED {
                    state.occupancy.invalidate();
                }
                position_widget(state);
                render(state);
                // SAFETY: The timer belongs to this controller and only posts
                // WM_TIMER. The regular UI timer remains a fallback on failure.
                if unsafe { SetTimer(hwnd, TIMER_LAYOUT_RETRY, LAYOUT_REFRESH_MS, None) } == 0 {
                    logger::warning(
                        "placement",
                        "could not schedule layout retry; using UI timer",
                    );
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            tick(wparam.0);
            LRESULT(0)
        }
        WM_HOTKEY => {
            toggle_visibility();
            LRESULT(0)
        }
        windows::Win32::UI::WindowsAndMessaging::WM_COMMAND if lparam.0 == 0 => {
            handle_command((wparam.0 & 0xffff) as u32);
            LRESULT(0)
        }
        WM_APP_SPEEDTEST => {
            let result = pending_result()
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .take();
            finish_speedtest(result);
            LRESULT(0)
        }
        WM_APP_UPDATE_CHECK => {
            let result = pending_update_check()
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .take();
            if let Some(outcome) = result {
                finish_update_check(outcome);
            }
            LRESULT(0)
        }
        WM_APP_UPDATE_DOWNLOAD => {
            let result = pending_update_download()
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .take();
            if let Some(outcome) = result {
                finish_update_download(outcome);
            }
            LRESULT(0)
        }
        TRAY_CALLBACK => {
            handle_tray_click(lparam.0 as u32);
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: This runs on the UI thread that owns the message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The widget window procedure.
pub(crate) unsafe extern "system" fn widget_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Windows supplies the widget's live window and message payload.
    let result = unsafe { widget_message(hwnd, msg, wparam, lparam) };
    flush_native_effects();
    result
}

pub(crate) unsafe fn widget_message(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
            // SAFETY: This handles WM_PAINT for hwnd and pairs the paint calls
            // with the same initialized PAINTSTRUCT before returning.
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps);
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            {
                let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
                if let Some(state) = guard.as_mut() {
                    let capture = unsafe { GetCapture() };
                    state.click_point =
                        ((lparam.0 as i16) as i32, ((lparam.0 >> 16) as i16) as i32);
                    state.click_pending =
                        !state.menu_open && (capture.is_invalid() || capture == hwnd);
                }
            }
            // Dismiss the hover tip on press so it never lingers over the click.
            hide_tooltip();
            LRESULT(0)
        }
        windows::Win32::UI::WindowsAndMessaging::WM_MOUSEACTIVATE => {
            // Do not delegate activation to Explorer or eat the first click.
            LRESULT(windows::Win32::UI::WindowsAndMessaging::MA_NOACTIVATE as isize)
        }
        WM_MOUSEMOVE => {
            if wparam.0 & 0x0001 != 0 {
                // Moving with the button held is not a click or a placement
                // action. Windows can also post a MOUSEMOVE with the button
                // flag set while the cursor has not actually moved (e.g. when
                // dismissing the hover tip on button-down changes the window
                // under the cursor), so only a real displacement beyond half
                // the double-click rect cancels the pending click.
                let x = (lparam.0 as i16) as i32;
                let y = ((lparam.0 >> 16) as i16) as i32;
                let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
                if let Some(state) = guard.as_mut() {
                    let tolerance_x = unsafe { GetSystemMetrics(SM_CXDOUBLECLK) }.max(1) / 2;
                    let tolerance_y = unsafe { GetSystemMetrics(SM_CYDOUBLECLK) }.max(1) / 2;
                    if (x - state.click_point.0).abs() > tolerance_x
                        || (y - state.click_point.1).abs() > tolerance_y
                    {
                        state.click_pending = false;
                    }
                }
            } else {
                set_hovering(true);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let click = {
                let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
                guard.as_mut().is_some_and(|state| {
                    let click = state.click_pending && !state.menu_open;
                    state.click_pending = false;
                    click
                })
            };
            if click {
                toggle_details();
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
            if let Some(state) = guard.as_mut() {
                state.click_pending = false;
            }
            LRESULT(0)
        }
        windows::Win32::UI::WindowsAndMessaging::WM_CANCELMODE => {
            {
                let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
                if let Some(state) = guard.as_mut() {
                    state.click_pending = false;
                }
            }
            let capture = unsafe { GetCapture() };
            if !capture.is_invalid() && capture != hwnd {
                LRESULT(0)
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_LBUTTONDBLCLK => {
            // Active tests are explicit actions in the panel/menu, never clicks.
            {
                let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
                if let Some(state) = guard.as_mut() {
                    state.click_pending = false;
                }
            }
            hide_tooltip();
            LRESULT(0)
        }
        WM_RBUTTONUP | WM_CONTEXTMENU => {
            show_context_menu();
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            {
                let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
                if let Some(state) = guard.as_mut() {
                    state.click_pending = false;
                }
            }
            set_hovering(false);
            LRESULT(0)
        }
        WM_DESTROY => {
            let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
            let mut tooltip = None;
            if let Some(state) = guard.as_mut() {
                // The controller survives widget destruction and the retry
                // timer can recreate the taskbar child window.
                if state.widget == hwnd {
                    tooltip = state.tooltip.take();
                    state.widget = HWND::default();
                    state.embedded = false;
                    state.widget_shown = false;
                    state.placement_available = false;
                    state.taskbar = None;
                    state.placed_for = None;
                    state.pending_canvas = None;
                    // Release the recycled buffer too; the next widget may be a
                    // different size, and nothing can blit it until rendered.
                    state.canvas_scratch = None;
                    state.pending_position = None;
                    state.pending_visibility = None;
                    state.last_frame = None;
                }
            }
            drop(guard);
            drop(tooltip);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
