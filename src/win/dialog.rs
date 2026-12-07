//! Modal dialogs for hotkey capture and single-line text prompts.
//!
//! The capture dialog listens for the next key combination, so the user does
//! not have to know the names of the virtual keys. A combo without Ctrl or Alt
//! is refused to avoid intercepting normal typing in other applications.
//!
//! Text prompts draw a visible bordered input, an example placeholder, an
//! optional unit and a help line, with Save and Cancel buttons.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, DrawEdge, DrawTextW, EndPaint, FillRect, GetMonitorInfoW, GetSysColor,
    GetSysColorBrush, InvalidateRect, MonitorFromWindow, SelectObject, SetBkMode, SetTextColor,
    BF_RECT, COLOR_GRAYTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, DRAW_TEXT_FORMAT, DT_END_ELLIPSIS,
    DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_TOP, DT_VCENTER, DT_WORDBREAK, EDGE_SUNKEN, HDC,
    HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{EM_SETCUEBANNER, EM_SETMARGINS, EM_SETSEL};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, GetKeyState, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetDlgItem,
    GetMessageW, GetWindowRect, GetWindowTextW, IsChild, IsWindow, LoadCursorW, PostQuitMessage,
    RegisterClassExW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    TranslateMessage, BN_CLICKED, BS_DEFPUSHBUTTON, EC_LEFTMARGIN, EC_RIGHTMARGIN, EN_CHANGE,
    ES_AUTOHSCROLL, GWLP_USERDATA, HMENU, HWND_TOPMOST, IDC_ARROW, MSG, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CHAR, WM_CLOSE, WM_COMMAND,
    WM_DESTROY, WM_KEYDOWN, WM_PAINT, WM_SYSKEYDOWN, WNDCLASSEXW, WS_CAPTION, WS_CHILD,
    WS_CLIPCHILDREN, WS_EX_CLIENTEDGE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_OVERLAPPED, WS_SYSMENU,
    WS_TABSTOP, WS_VISIBLE,
};

use crate::hotkey;
use crate::win::gdi::{to_wide, Font, WEIGHT_BOLD, WEIGHT_NORMAL};

/// Virtual key code of the escape key.
const VK_ESCAPE: u32 = 0x1B;
/// Virtual key code of the enter key.
const VK_RETURN: u32 = 0x0D;
/// Virtual key code of the tab key.
const VK_TAB: u32 = 0x09;
/// Virtual key code of the control modifier (either side).
const VK_CONTROL: u32 = 0x11;
/// Virtual key code of the shift modifier (either side).
const VK_SHIFT: u32 = 0x10;
/// Virtual key code of the alt modifier (either side).
const VK_MENU: u32 = 0x12;
/// Bit set in a key state when the key is down.
const KEY_DOWN: i16 = -32768;

const CLASS_NAME: &str = "NetSpeedHotkeyDialog";
const DIALOG_WIDTH: i32 = 460;
const DIALOG_HEIGHT: i32 = 250;

/// Dark red used for validation errors on the dialog background.
const ERROR_TEXT: COLORREF = COLORREF(0x0000_00C0);

/// Returns the validation error color, using normal text in high contrast.
fn error_text_color(text_color: COLORREF) -> COLORREF {
    if crate::win::appearance::Appearance::current().high_contrast {
        text_color
    } else {
        ERROR_TEXT
    }
}

/// The state the capture dialog carries.
struct DialogState {
    current: String,
    active: bool,
    captured: Option<String>,
    message: String,
    message_error: bool,
    result: Option<String>,
    accept: fn(&str) -> Result<(), String>,
}

/// Opens the capture dialog and returns the chosen combo.
///
/// `active` says whether `current` is currently registered, which decides how
/// the footer describes it. Returns `None` when the user cancelled or the
/// capture was refused.
pub fn capture(
    parent: HWND,
    current: &str,
    active: bool,
    accept: fn(&str) -> Result<(), String>,
) -> Option<String> {
    let mut state = Box::new(DialogState {
        current: current.to_string(),
        active,
        captured: None,
        message: "Use Ctrl or Alt. Enter saves, Esc cancels.".to_string(),
        message_error: false,
        result: None,
        accept,
    });

    // SAFETY: A null module name returns this process's module handle.
    let hinstance = unsafe { GetModuleHandleW(PCWSTR::null()) }
        .map_err(|err| {
            crate::logger::error("hotkey", &format!("could not load dialog module: {err}"));
        })
        .ok()?;
    register_class(hinstance);
    let title = to_wide("Set visibility shortcut");
    let class = to_wide(CLASS_NAME);
    let state_pointer = &mut *state as *mut DialogState;
    // SAFETY: parent is a live window handle (or null, which is allowed).
    let dpi = unsafe { GetDpiForWindow(parent) }.max(96) as i32;

    unsafe {
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0),
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_VISIBLE.0),
            0,
            0,
            DIALOG_WIDTH * dpi / 96,
            DIALOG_HEIGHT * dpi / 96,
            HWND::default(),
            windows::Win32::UI::WindowsAndMessaging::HMENU::default(),
            hinstance,
            None,
        )
        .map_err(|err| crate::logger::error("hotkey", &format!("could not create dialog: {err}")))
        .ok()?;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_pointer as isize);
        center_on(hwnd, parent);
        let _ = SetForegroundWindow(hwnd);

        // A nested loop keeps the dialog modal without a dialog template.
        let mut msg = MSG::default();
        while IsWindow(hwnd).as_bool() {
            let result = GetMessageW(&mut msg, HWND::default(), 0, 0);
            if result.0 <= 0 {
                if result.0 == 0 {
                    PostQuitMessage(msg.wParam.0 as i32);
                }
                let _ = DestroyWindow(hwnd);
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    state.result.take()
}

/// Registers the dialog class once per process.
fn register_class(hinstance: HMODULE) {
    unsafe {
        let class = to_wide(CLASS_NAME);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(dialog_proc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR(class.as_ptr()),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    }
}

/// Centres the dialog on its owner, keeping it inside that monitor's work area.
fn center_on(hwnd: HWND, parent: HWND) {
    unsafe {
        let mut rect = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rect);
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        let (mut x, mut y) = (100, 100);
        if !parent.is_invalid() {
            let mut owner = RECT::default();
            if GetWindowRect(parent, &mut owner).is_ok() {
                x = owner.left + (owner.right - owner.left - width) / 2;
                y = owner.top + (owner.bottom - owner.top - height) / 2;
            }
        }
        let monitor = MonitorFromWindow(
            if parent.is_invalid() { hwnd } else { parent },
            MONITOR_DEFAULTTONEAREST,
        );
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            (x, y) = clamp_to_work_area(x, y, width, height, info.rcWork);
        }
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
    }
}

fn clamp_to_work_area(x: i32, y: i32, width: i32, height: i32, area: RECT) -> (i32, i32) {
    (
        x.clamp(area.left, (area.right - width).max(area.left)),
        y.clamp(area.top, (area.bottom - height).max(area.top)),
    )
}

/// The dialog window procedure.
unsafe extern "system" fn dialog_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        windows::Win32::UI::WindowsAndMessaging::WM_DPICHANGED => {
            // SAFETY: WM_DPICHANGED supplies a RECT valid for this callback.
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
            // SAFETY: hwnd is the dialog on its UI thread and suggested is the
            // Windows-provided rectangle. No Rust state borrow spans the call.
            let _ = unsafe {
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER,
                )
            };
            // SAFETY: Invalidate the live dialog's entire client area.
            let _ = unsafe { InvalidateRect(hwnd, None, false) };
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: WM_PAINT supplies hwnd; ps is writable and paired below.
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rect = RECT::default();
            // SAFETY: hdc belongs to the active paint; rect is writable, and
            // system color constants identify borrowed, non-owned resources.
            unsafe {
                let _ = GetClientRect(hwnd, &mut rect);
                let _ = FillRect(hdc, &rect, GetSysColorBrush(COLOR_WINDOW));
            }
            // SAFETY: hwnd is the live dialog supplied to this procedure.
            let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as i32;
            let text_color = unsafe { COLORREF(GetSysColor(COLOR_WINDOWTEXT)) };
            let gray = unsafe { COLORREF(GetSysColor(COLOR_GRAYTEXT)) };
            let label_font = Font::native("Segoe UI", scaled(14, dpi), WEIGHT_NORMAL);
            let combo_font = Font::native("Segoe UI", scaled(16, dpi), WEIGHT_BOLD);
            let body_font = Font::native("Segoe UI", scaled(13, dpi), WEIGHT_NORMAL);
            let footer_font = Font::native("Segoe UI", scaled(12, dpi), WEIGHT_NORMAL);
            let margin = scaled(24, dpi);

            let (captured, current, active, message, message_error) = with_state(hwnd, |state| {
                (
                    state.captured.clone(),
                    hotkey::format_hotkey(&state.current),
                    state.active,
                    state.message.clone(),
                    state.message_error,
                )
            })
            .unwrap_or_default();
            let error = error_text_color(text_color);

            if let Some(font) = label_font.as_ref() {
                let area = RECT {
                    left: margin,
                    top: scaled(20, dpi),
                    right: rect.right - margin,
                    bottom: scaled(44, dpi),
                };
                // SAFETY: The paint DC and font remain live through drawing.
                unsafe {
                    draw_text(
                        hdc,
                        area,
                        "Press the new shortcut",
                        font,
                        text_color,
                        DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_TOP.0 | DT_SINGLELINE.0),
                    );
                }
            }

            // A sunken box makes the captured key combination look like the
            // input it is, instead of a floating line of text.
            let mut key_box = RECT {
                left: margin,
                top: scaled(50, dpi),
                right: rect.right - margin,
                bottom: scaled(96, dpi),
            };
            // SAFETY: The paint DC and rectangle remain valid for the call.
            let _ = unsafe { DrawEdge(hdc, &mut key_box, EDGE_SUNKEN, BF_RECT) };
            let (display, display_color) = match captured {
                Some(combo) => (hotkey::format_hotkey(&combo), text_color),
                None => ("Press a key combination".to_string(), gray),
            };
            if let Some(font) = combo_font.as_ref() {
                let area = RECT {
                    left: key_box.left + scaled(12, dpi),
                    top: key_box.top,
                    right: key_box.right - scaled(12, dpi),
                    bottom: key_box.bottom,
                };
                // SAFETY: The paint DC and font remain live through drawing.
                unsafe {
                    draw_text(
                        hdc,
                        area,
                        &display,
                        font,
                        display_color,
                        DRAW_TEXT_FORMAT(
                            DT_LEFT.0
                                | DT_VCENTER.0
                                | DT_SINGLELINE.0
                                | DT_END_ELLIPSIS.0
                                | DT_NOPREFIX.0,
                        ),
                    );
                }
            }

            let footer_top = rect.bottom - scaled(38, dpi);
            if let Some(font) = body_font.as_ref() {
                let area = RECT {
                    left: margin,
                    top: scaled(108, dpi),
                    right: rect.right - margin,
                    bottom: footer_top - scaled(8, dpi),
                };
                // SAFETY: The paint DC and font remain live through drawing.
                unsafe {
                    draw_text(
                        hdc,
                        area,
                        &message,
                        font,
                        if message_error { error } else { gray },
                        DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_TOP.0 | DT_WORDBREAK.0 | DT_NOPREFIX.0),
                    );
                }
            }
            if let Some(font) = footer_font.as_ref() {
                let area = RECT {
                    left: margin,
                    top: footer_top,
                    right: rect.right - margin,
                    bottom: footer_top + scaled(22, dpi),
                };
                let footer = if active {
                    format!("Current shortcut: {current}")
                } else {
                    format!("Configured shortcut: {current} (not active)")
                };
                // SAFETY: The paint DC and font remain live through drawing.
                unsafe {
                    draw_text(
                        hdc,
                        area,
                        &footer,
                        font,
                        gray,
                        DRAW_TEXT_FORMAT(
                            DT_LEFT.0
                                | DT_VCENTER.0
                                | DT_SINGLELINE.0
                                | DT_END_ELLIPSIS.0
                                | DT_NOPREFIX.0,
                        ),
                    );
                }
            }
            // SAFETY: ps is the PAINTSTRUCT initialized by BeginPaint above.
            let _ = unsafe { EndPaint(hwnd, &ps) };
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            handle_key(hwnd, wparam.0 as u32);
            LRESULT(0)
        }
        WM_CHAR => {
            // Swallow the characters so the combo is not typed anywhere.
            LRESULT(0)
        }
        WM_CLOSE => {
            with_state(hwnd, |state| {
                state.result = None;
            });
            // SAFETY: This procedure runs on the dialog's owning UI thread;
            // with_state has released its borrow before destruction re-enters.
            if let Err(err) = unsafe { DestroyWindow(hwnd) } {
                crate::logger::warning("hotkey", &format!("could not close capture dialog: {err}"));
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: hwnd is the dialog being destroyed on its owning thread;
            // clearing the userdata stops the procedure from dereferencing the
            // boxed state after the caller drops it. Closing a dialog must not
            // terminate the application's message loop.
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Scales a 96-DPI pixel count to the given DPI.
fn scaled(value: i32, dpi: i32) -> i32 {
    value * dpi / 96
}

/// Draws `text` in `area`.
///
/// # Safety
/// `hdc` must be a live device context, `font` must stay alive for the call,
/// and `area` must be in that context's coordinate space.
unsafe fn draw_text(
    hdc: HDC,
    mut area: RECT,
    text: &str,
    font: &Font,
    color: COLORREF,
    format: DRAW_TEXT_FORMAT,
) {
    // SAFETY: The caller provides a live paint DC and font; the previous font
    // is restored below before the borrowed font can be dropped.
    let old = unsafe { SelectObject(hdc, HGDIOBJ(font.handle().0)) };
    // SAFETY: hdc is the same live paint DC.
    let _ = unsafe { SetBkMode(hdc, TRANSPARENT) };
    // SAFETY: hdc is the same live paint DC.
    let _ = unsafe { SetTextColor(hdc, color) };
    let mut wide = to_wide(text);
    let text_len = wide.len() - 1;
    // SAFETY: The text slice and output rectangle remain valid for drawing.
    let _ = unsafe { DrawTextW(hdc, &mut wide[..text_len], &mut area, format) };
    // SAFETY: old is the previous object returned for this DC above.
    let _ = unsafe { SelectObject(hdc, old) };
}

/// Reacts to a key press in the dialog.
fn handle_key(hwnd: HWND, vk: u32) {
    let (ctrl, shift, alt) = modifier_state();
    handle_key_with_modifiers(hwnd, vk, ctrl, shift, alt);
}

/// Applies a key press with explicit modifier state.
fn handle_key_with_modifiers(hwnd: HWND, vk: u32, ctrl: bool, shift: bool, alt: bool) {
    if vk == VK_ESCAPE {
        with_state(hwnd, |state| {
            state.result = None;
        });
        // SAFETY: hwnd is the live capture dialog on its owning UI thread.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return;
    }
    if vk == VK_RETURN {
        let accepted = with_state(hwnd, |state| state.captured.clone()).flatten();
        if let Some(combo) = accepted {
            let accept = with_state(hwnd, |state| state.accept);
            if let Some(Err(reason)) = accept.map(|accept| accept(&combo)) {
                with_state(hwnd, |state| {
                    state.message = format!("Unavailable: {reason}");
                    state.message_error = true;
                });
                // SAFETY: hwnd is the live capture dialog on its owning UI thread.
                unsafe {
                    let _ = InvalidateRect(hwnd, None, false);
                }
                return;
            }
            with_state(hwnd, |state| {
                state.result = Some(combo);
            });
            // SAFETY: hwnd is the live capture dialog on its owning UI thread.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return;
        }
        // Ctrl/Alt+Enter is a valid shortcut; only bare Enter is reserved for
        // the "press a key combination first" hint.
        if !(ctrl || alt) {
            with_state(hwnd, |state| {
                state.message = "Press a key combination first.".to_string();
                state.message_error = false;
            });
            // SAFETY: hwnd is the live capture dialog on its owning UI thread.
            unsafe {
                let _ = InvalidateRect(hwnd, None, false);
            }
            return;
        }
    }
    if hotkey::ignored_capture_key(vk) {
        return;
    }
    with_state(hwnd, |state| {
        match hotkey::combo_from_capture(vk, ctrl, shift, alt) {
            Ok(combo) => {
                state.message = format!("Press Enter to save {}.", hotkey::format_hotkey(&combo));
                state.message_error = false;
                state.captured = Some(combo);
            }
            Err(reason) => {
                state.captured = None;
                state.message = reason;
                state.message_error = true;
            }
        }
    });
    // SAFETY: hwnd is the live capture dialog on its owning UI thread.
    unsafe {
        let _ = InvalidateRect(hwnd, None, false);
    }
}

/// The current state of the modifier keys.
fn modifier_state() -> (bool, bool, bool) {
    unsafe {
        let down = |key: u32| GetKeyState(key as i32) & KEY_DOWN != 0;
        (down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU))
    }
}

/// Borrows state only for a data-only operation. Callbacks must not call Win32
/// or re-enter this helper; `capture` owns the box until the window is destroyed.
fn with_state<R>(hwnd: HWND, operation: impl FnOnce(&mut DialogState) -> R) -> Option<R> {
    unsafe {
        let pointer =
            windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if pointer == 0 {
            None
        } else {
            Some(operation(&mut *(pointer as *mut DialogState)))
        }
    }
}

const TEXT_CLASS: &str = "NetSpeedTextDialog";
const TEXT_DIALOG_WIDTH: i32 = 520;
const TEXT_DIALOG_HEIGHT: i32 = 270;
const EDIT_ID: usize = 1;
const PUSH_SAVE: usize = 2;
const PUSH_CANCEL: usize = 3;

/// Texts for a single-line prompt.
#[derive(Debug)]
pub struct TextPrompt<'a> {
    /// Window title.
    pub title: &'a str,
    /// The question shown above the input box.
    pub label: &'a str,
    /// A faint example shown inside an empty box.
    pub placeholder: &'a str,
    /// Help shown below the box; restored when the user edits after an error.
    pub hint: &'a str,
    /// Unit drawn to the right of the box, such as `Mbps`.
    pub unit: &'a str,
    /// The value initially in the box.
    pub value: &'a str,
}

/// State carried by the text-input dialog window.
struct TextDialogState {
    label: String,
    hint: String,
    message: String,
    message_error: bool,
    unit: String,
    result: Option<String>,
    validate: fn(&str) -> Result<String, String>,
    edit: HWND,
    save: HWND,
    cancel: HWND,
    /// Keeps the edit and button font alive while the controls can paint.
    font: Option<Font>,
}

/// Client-area positions for the text prompt, in pixels.
struct TextLayout {
    margin: i32,
    label_top: i32,
    field_top: i32,
    field_height: i32,
    field_width: i32,
    unit_left: i32,
    hint_top: i32,
    button_top: i32,
    button_height: i32,
    button_width: i32,
    save_left: i32,
    cancel_left: i32,
}

impl TextLayout {
    fn new(client: RECT, dpi: i32, has_unit: bool) -> Self {
        let margin = scaled(24, dpi);
        let field_top = scaled(54, dpi);
        let field_height = scaled(32, dpi);
        let button_height = scaled(30, dpi);
        let button_width = scaled(92, dpi);
        let gap = scaled(10, dpi);
        let unit_space = if has_unit { scaled(56, dpi) } else { 0 };
        let cancel_left = client.right - margin - button_width;
        Self {
            margin,
            label_top: scaled(22, dpi),
            field_top,
            field_height,
            field_width: (client.right - 2 * margin - unit_space).max(scaled(120, dpi)),
            unit_left: client.right - margin - unit_space + scaled(10, dpi),
            hint_top: field_top + field_height + scaled(12, dpi),
            button_top: client.bottom - scaled(22, dpi) - button_height,
            button_height,
            button_width,
            save_left: cancel_left - gap - button_width,
            cancel_left,
        }
    }
}

/// Opens a modal single-line text dialog and returns the validated input.
///
/// `validate` returns the normalized value to store, or an error message shown
/// in red below the input box. Returns `None` when the user cancels with Esc,
/// presses Cancel or closes the window. An empty input is passed to `validate`
/// as-is, so validators can treat it as "reset to default" or "turn off".
pub fn prompt_text(
    parent: HWND,
    prompt: TextPrompt<'_>,
    validate: fn(&str) -> Result<String, String>,
) -> Option<String> {
    let mut state = Box::new(TextDialogState {
        label: prompt.label.to_string(),
        hint: prompt.hint.to_string(),
        message: prompt.hint.to_string(),
        message_error: false,
        unit: prompt.unit.to_string(),
        result: None,
        validate,
        edit: HWND::default(),
        save: HWND::default(),
        cancel: HWND::default(),
        font: None,
    });

    // SAFETY: A null module name returns this process's module handle.
    let Ok(hinstance) = (unsafe { GetModuleHandleW(PCWSTR::null()) }) else {
        return None;
    };
    register_text_class(hinstance);
    let title_wide = to_wide(prompt.title);
    let class = to_wide(TEXT_CLASS);
    let state_pointer = &mut *state as *mut TextDialogState;
    // Use the owner's DPI for the provisional creation size; the window may
    // land on a different monitor, so the real DPI is applied after centering.
    // SAFETY: parent is a live window handle (or null, which is allowed).
    let initial_dpi = unsafe { GetDpiForWindow(parent) }.max(96) as i32;

    unsafe {
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0),
            PCWSTR(class.as_ptr()),
            PCWSTR(title_wide.as_ptr()),
            WINDOW_STYLE(
                WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_VISIBLE.0 | WS_CLIPCHILDREN.0,
            ),
            0,
            0,
            scaled(TEXT_DIALOG_WIDTH, initial_dpi),
            scaled(TEXT_DIALOG_HEIGHT, initial_dpi),
            HWND::default(),
            HMENU::default(),
            hinstance,
            None,
        )
        .ok()?;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_pointer as isize);
        center_on(hwnd, parent);
        let _ = SetForegroundWindow(hwnd);

        // The dialog may have been created on the primary monitor and moved
        // onto the owner's monitor. Size it for its actual DPI before laying
        // out the child controls.
        // SAFETY: hwnd is the live dialog created above (covered by this block).
        let dpi = GetDpiForWindow(hwnd).max(96) as i32;
        let width = scaled(TEXT_DIALOG_WIDTH, dpi);
        let height = scaled(TEXT_DIALOG_HEIGHT, dpi);
        let mut window = RECT::default();
        let _ = GetWindowRect(hwnd, &mut window);
        if window.right - window.left != width || window.bottom - window.top != height {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                width,
                height,
                SWP_NOMOVE | SWP_NOZORDER,
            );
            center_on(hwnd, parent);
        }

        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let layout = TextLayout::new(client, dpi, !prompt.unit.is_empty());

        // A client-edge border makes the editable area obvious. The edit
        // control receives keyboard focus; Enter/Esc/Tab are intercepted in
        // the loop below before dispatching.
        let edit_class = to_wide("EDIT");
        let initial = to_wide(prompt.value);
        let edit = match CreateWindowExW(
            WS_EX_CLIENTEDGE,
            PCWSTR(edit_class.as_ptr()),
            PCWSTR(initial.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32),
            layout.margin,
            layout.field_top,
            layout.field_width,
            layout.field_height,
            hwnd,
            HMENU(std::ptr::without_provenance_mut(EDIT_ID)),
            None,
            None,
        ) {
            Ok(edit) => edit,
            Err(err) => {
                crate::logger::error(
                    "dialog",
                    &format!("could not create the edit control: {err}"),
                );
                // SAFETY: hwnd is the dialog created above on this thread (the outer
                // unsafe block covers these calls). Clearing GWLP_USERDATA before
                // destroying the window keeps the procedure from dereferencing the
                // boxed state once this function returns and drops it.
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
                return None;
            }
        };
        let padding = scaled(8, dpi);
        // SAFETY: edit is a live child of this dialog; the message only sets
        // the control's own margins and cue text.
        let _ = SendMessageW(
            edit,
            EM_SETMARGINS,
            WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize),
            LPARAM(((padding as isize) << 16) | padding as isize),
        );
        let placeholder = to_wide(prompt.placeholder);
        // SAFETY: The cue-banner text stays alive through this synchronous call.
        let _ = SendMessageW(
            edit,
            EM_SETCUEBANNER,
            WPARAM(1),
            LPARAM(placeholder.as_ptr() as isize),
        );

        let mut control_font = Font::native("Segoe UI", scaled(13, dpi), WEIGHT_NORMAL);
        if let Some(font) = &control_font {
            font.apply_to(edit);
        }

        let save_area = RECT {
            left: layout.save_left,
            top: layout.button_top,
            right: layout.save_left + layout.button_width,
            bottom: layout.button_top + layout.button_height,
        };
        let cancel_area = RECT {
            left: layout.cancel_left,
            top: layout.button_top,
            right: layout.cancel_left + layout.button_width,
            bottom: layout.button_top + layout.button_height,
        };
        // SAFETY: hwnd is the live dialog created above; create_button keeps
        // its own string buffers alive and returns idle controls.
        let save = match create_button(hwnd, "Save", PUSH_SAVE, save_area, true) {
            Ok(button) => button,
            Err(err) => {
                crate::logger::error("dialog", &format!("could not create Save button: {err}"));
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
                return None;
            }
        };
        // SAFETY: Same as the Save button above.
        let cancel = match create_button(hwnd, "Cancel", PUSH_CANCEL, cancel_area, false) {
            Ok(button) => button,
            Err(err) => {
                crate::logger::error("dialog", &format!("could not create Cancel button: {err}"));
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
                return None;
            }
        };
        if let Some(font) = &control_font {
            font.apply_to(save);
            font.apply_to(cancel);
        }
        let attached = with_text_state(hwnd, |state| {
            state.edit = edit;
            state.save = save;
            state.cancel = cancel;
            state.font = control_font.take();
        });
        if attached.is_none() {
            // The state pointer was not installed; destroy the controls before
            // the local font can drop so no control keeps a stale HFONT.
            // SAFETY: hwnd is the dialog created above, and no state borrow is
            // held here. Clearing userdata prevents re-entry from using it.
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
            return None;
        }

        // Select the current value so typing replaces it.
        // SAFETY: edit is the live input control created above.
        let _ = SendMessageW(edit, EM_SETSEL, WPARAM(0), LPARAM(-1));
        // SAFETY: edit belongs to this dialog and runs on the calling thread.
        let _ = SetFocus(edit);

        let mut msg = MSG::default();
        while IsWindow(hwnd).as_bool() {
            let result = GetMessageW(&mut msg, HWND::default(), 0, 0);
            if result.0 <= 0 {
                if result.0 == 0 {
                    PostQuitMessage(msg.wParam.0 as i32);
                }
                let _ = DestroyWindow(hwnd);
                break;
            }
            // Only intercept keys for the dialog itself or its children, never
            // for another window on this thread.
            // SAFETY: hwnd is the dialog created above; msg.hwnd is a live window
            // handle supplied by GetMessageW. The outer unsafe block covers the call.
            let to_dialog = msg.hwnd == hwnd || IsChild(hwnd, msg.hwnd).as_bool();
            if to_dialog && (msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN) {
                match msg.wParam.0 as u32 {
                    VK_RETURN => {
                        let focused = GetFocus();
                        let cancel_button =
                            GetDlgItem(hwnd, PUSH_CANCEL as i32).unwrap_or_default();
                        if !cancel_button.is_invalid() && focused == cancel_button {
                            cancel_text_dialog(hwnd);
                        } else {
                            apply_text_input(hwnd);
                        }
                        continue;
                    }
                    VK_ESCAPE => {
                        cancel_text_dialog(hwnd);
                        continue;
                    }
                    VK_TAB => {
                        // Move focus through the controls ourselves; this is
                        // not a DefDlgProc dialog, so WM_NEXTDLGCTL is not handled.
                        let shift = GetKeyState(VK_SHIFT as i32) & KEY_DOWN != 0;
                        let controls = [edit, save, cancel];
                        let next = match controls.iter().position(|control| *control == GetFocus())
                        {
                            Some(index) if shift => (index + controls.len() - 1) % controls.len(),
                            Some(index) => (index + 1) % controls.len(),
                            None if shift => controls.len() - 1,
                            None => 0,
                        };
                        // SAFETY: controls are live children of this dialog.
                        let _ = SetFocus(controls[next]);
                        continue;
                    }
                    _ => {}
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    state.result.take()
}

/// What applying the edit content produced.
enum TextOutcome {
    Applied,
    Rejected,
    /// The edit control was already gone; just close.
    Gone,
}

/// Creates one native push button in a dialog.
///
/// # Safety
/// `parent` must be a live window on the calling thread.
unsafe fn create_button(
    parent: HWND,
    text: &str,
    id: usize,
    area: RECT,
    default: bool,
) -> windows::core::Result<HWND> {
    let class = to_wide("BUTTON");
    let label = to_wide(text);
    let extra = if default { BS_DEFPUSHBUTTON as u32 } else { 0 };
    // SAFETY: parent is live on this thread; both strings stay alive through
    // this synchronous call, and the integer child ID is not an owned menu.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            PCWSTR(class.as_ptr()),
            PCWSTR(label.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | extra),
            area.left,
            area.top,
            area.right - area.left,
            area.bottom - area.top,
            parent,
            HMENU(std::ptr::without_provenance_mut(id)),
            None,
            None,
        )
    }
}

/// Repositions the text prompt's controls for the window's current DPI.
fn relayout_text_dialog(hwnd: HWND) {
    let Some((edit, save, cancel, has_unit)) = with_text_state(hwnd, |state| {
        (state.edit, state.save, state.cancel, !state.unit.is_empty())
    }) else {
        return;
    };
    if edit.is_invalid() || save.is_invalid() || cancel.is_invalid() {
        return;
    }
    // SAFETY: hwnd is the live dialog on its owning UI thread.
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as i32;
    let mut client = RECT::default();
    // SAFETY: hwnd is the live dialog on its owning UI thread.
    let _ = unsafe { GetClientRect(hwnd, &mut client) };
    let layout = TextLayout::new(client, dpi, has_unit);
    let controls = [
        (
            edit,
            RECT {
                left: layout.margin,
                top: layout.field_top,
                right: layout.margin + layout.field_width,
                bottom: layout.field_top + layout.field_height,
            },
        ),
        (
            save,
            RECT {
                left: layout.save_left,
                top: layout.button_top,
                right: layout.save_left + layout.button_width,
                bottom: layout.button_top + layout.button_height,
            },
        ),
        (
            cancel,
            RECT {
                left: layout.cancel_left,
                top: layout.button_top,
                right: layout.cancel_left + layout.button_width,
                bottom: layout.button_top + layout.button_height,
            },
        ),
    ];
    for (control, area) in controls {
        // SAFETY: Each control is a live child of this dialog; moving it does
        // not destroy it or touch the boxed state.
        let _ = unsafe {
            SetWindowPos(
                control,
                HWND::default(),
                area.left,
                area.top,
                area.right - area.left,
                area.bottom - area.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }
    let padding = scaled(8, dpi);
    // SAFETY: edit is a live child of this dialog; this changes only its
    // internal text margins.
    let _ = unsafe {
        SendMessageW(
            edit,
            EM_SETMARGINS,
            WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize),
            LPARAM(((padding as isize) << 16) | padding as isize),
        )
    };
    if let Some(font) = Font::native("Segoe UI", scaled(13, dpi), WEIGHT_NORMAL) {
        font.apply_to(edit);
        font.apply_to(save);
        font.apply_to(cancel);
        // Keep the new font alive for as long as the controls can paint. The
        // old font drops after the controls have switched to the new one.
        with_text_state(hwnd, |state| state.font = Some(font));
    }
    // SAFETY: hwnd is the live dialog on its owning UI thread.
    let _ = unsafe { InvalidateRect(hwnd, None, false) };
}

/// Closes the text dialog without applying its input.
fn cancel_text_dialog(hwnd: HWND) {
    with_text_state(hwnd, |state| state.result = None);
    // SAFETY: This runs on the dialog's owning UI thread, and with_text_state
    // has released its borrow before destruction re-enters the procedure.
    if let Err(err) = unsafe { DestroyWindow(hwnd) } {
        crate::logger::warning("dialog", &format!("could not close text dialog: {err}"));
    }
}

/// Applies the edit content through the validator, or shows the error.
fn apply_text_input(hwnd: HWND) {
    let outcome = with_text_state(hwnd, |state| {
        let edit = state.edit;
        let validate = state.validate;
        if edit.is_invalid() {
            return TextOutcome::Gone;
        }
        let mut buffer = [0u16; 1024];
        // SAFETY: buffer is a writable UTF-16 buffer of its own length.
        let len = unsafe { GetWindowTextW(edit, &mut buffer) };
        let input = String::from_utf16_lossy(&buffer[..len.max(0) as usize]);
        match validate(input.trim()) {
            Ok(normalized) => {
                state.result = Some(normalized);
                TextOutcome::Applied
            }
            Err(message) => {
                state.message = message;
                state.message_error = true;
                TextOutcome::Rejected
            }
        }
    });
    match outcome {
        Some(TextOutcome::Applied) | Some(TextOutcome::Gone) | None => {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
        Some(TextOutcome::Rejected) => {
            let edit = with_text_state(hwnd, |state| state.edit).unwrap_or_default();
            // SAFETY: edit is the live input control of this dialog.
            if !edit.is_invalid() {
                let _ = unsafe { SetFocus(edit) };
            }
            // SAFETY: hwnd is the live dialog on its owning UI thread.
            unsafe {
                let _ = InvalidateRect(hwnd, None, false);
            }
        }
    }
}

/// Registers the text dialog class once per process.
fn register_text_class(hinstance: HMODULE) {
    unsafe {
        let class = to_wide(TEXT_CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(text_dialog_proc),
            hInstance: hinstance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    }
}

/// The text dialog window procedure: paints label and message, forwards the rest.
unsafe extern "system" fn text_dialog_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: WM_PAINT supplies hwnd; ps is writable and paired below.
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rect = RECT::default();
            // SAFETY: hdc belongs to the active paint; rect is writable, and
            // system color constants identify borrowed, non-owned resources.
            unsafe {
                let _ = GetClientRect(hwnd, &mut rect);
                let _ = FillRect(hdc, &rect, GetSysColorBrush(COLOR_WINDOW));
            }
            // SAFETY: hwnd is the live dialog supplied to this procedure.
            let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as i32;
            let text_color = unsafe { COLORREF(GetSysColor(COLOR_WINDOWTEXT)) };
            let gray = unsafe { COLORREF(GetSysColor(COLOR_GRAYTEXT)) };
            let error = error_text_color(text_color);
            let label_font = Font::native("Segoe UI", scaled(14, dpi), WEIGHT_NORMAL);
            let body_font = Font::native("Segoe UI", scaled(13, dpi), WEIGHT_NORMAL);
            let (label, unit, message, message_error) = with_text_state(hwnd, |state| {
                (
                    state.label.clone(),
                    state.unit.clone(),
                    state.message.clone(),
                    state.message_error,
                )
            })
            .unwrap_or_default();
            let layout = TextLayout::new(rect, dpi, !unit.is_empty());

            if let Some(font) = label_font.as_ref() {
                let area = RECT {
                    left: layout.margin,
                    top: layout.label_top,
                    right: rect.right - layout.margin,
                    bottom: layout.field_top - scaled(4, dpi),
                };
                // SAFETY: The paint DC and font remain live through drawing.
                unsafe {
                    draw_text(
                        hdc,
                        area,
                        &label,
                        font,
                        text_color,
                        DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_TOP.0 | DT_WORDBREAK.0 | DT_NOPREFIX.0),
                    );
                }
            }
            if let Some(font) = body_font.as_ref() {
                if !unit.is_empty() {
                    let area = RECT {
                        left: layout.unit_left,
                        top: layout.field_top,
                        right: rect.right - layout.margin,
                        bottom: layout.field_top + layout.field_height,
                    };
                    // SAFETY: The paint DC and font remain live through drawing.
                    unsafe {
                        draw_text(
                            hdc,
                            area,
                            &unit,
                            font,
                            gray,
                            DRAW_TEXT_FORMAT(
                                DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
                            ),
                        );
                    }
                }
                let area = RECT {
                    left: layout.margin,
                    top: layout.hint_top,
                    right: rect.right - layout.margin,
                    bottom: layout.button_top - scaled(10, dpi),
                };
                // SAFETY: The paint DC and font remain live through drawing.
                unsafe {
                    draw_text(
                        hdc,
                        area,
                        &message,
                        font,
                        if message_error { error } else { gray },
                        DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_TOP.0 | DT_WORDBREAK.0 | DT_NOPREFIX.0),
                    );
                }
            }
            // SAFETY: ps is the PAINTSTRUCT initialized by BeginPaint above.
            let _ = unsafe { EndPaint(hwnd, &ps) };
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let notification = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if id == EDIT_ID as i32 && notification == EN_CHANGE {
                // Editing clears a previous validation error so stale red text
                // does not sit under a value the user is already fixing.
                with_text_state(hwnd, |state| {
                    if state.message_error {
                        state.message = state.hint.clone();
                        state.message_error = false;
                    }
                });
                // SAFETY: hwnd is the live dialog on its owning UI thread.
                let _ = unsafe { InvalidateRect(hwnd, None, false) };
                return LRESULT(0);
            }
            if notification == BN_CLICKED {
                if id == PUSH_SAVE as i32 {
                    apply_text_input(hwnd);
                    return LRESULT(0);
                }
                if id == PUSH_CANCEL as i32 {
                    cancel_text_dialog(hwnd);
                    return LRESULT(0);
                }
            }
            // SAFETY: Forward the unchanged Windows-supplied message tuple.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CLOSE => {
            cancel_text_dialog(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: hwnd is the dialog being destroyed on its owning thread;
            // clearing the userdata stops the procedure from dereferencing the
            // boxed state after the caller drops it.
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
            LRESULT(0)
        }
        windows::Win32::UI::WindowsAndMessaging::WM_DPICHANGED => {
            // SAFETY: WM_DPICHANGED supplies a RECT valid for this callback.
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
            // SAFETY: hwnd is the live dialog on its UI thread and suggested is
            // the Windows-provided rectangle. No Rust state borrow spans the call.
            let _ = unsafe {
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER,
                )
            };
            relayout_text_dialog(hwnd);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Borrows the text dialog state only for a data-only operation.
fn with_text_state<R>(hwnd: HWND, operation: impl FnOnce(&mut TextDialogState) -> R) -> Option<R> {
    unsafe {
        let pointer =
            windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if pointer == 0 {
            None
        } else {
            Some(operation(&mut *(pointer as *mut TextDialogState)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GetWindowThreadProcessId, PeekMessageW, PostMessageW, PostThreadMessageW,
        SetWindowTextW, PM_REMOVE, WM_QUIT,
    };

    #[test]
    fn dialog_stays_inside_top_bottom_and_negative_monitor_work_areas() {
        let area = RECT {
            left: 0,
            top: 48,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(clamp_to_work_area(-156, -76, 440, 200, area), (0, 48));
        assert_eq!(clamp_to_work_area(1800, 1000, 440, 200, area), (1480, 880));
        let area = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1032,
        };
        assert_eq!(
            clamp_to_work_area(-2050, 1000, 440, 200, area),
            (-1920, 832)
        );
    }

    #[test]
    fn text_layout_keeps_controls_inside_the_client() {
        for dpi in [96, 120, 144, 192] {
            let client = RECT {
                left: 0,
                top: 0,
                right: scaled(504, dpi),
                bottom: scaled(239, dpi),
            };
            for has_unit in [false, true] {
                let layout = TextLayout::new(client, dpi, has_unit);
                assert!(layout.field_width > 0);
                assert!(layout.field_top + layout.field_height < layout.hint_top);
                assert!(layout.hint_top < layout.button_top);
                assert!(layout.save_left > layout.margin);
                assert!(layout.cancel_left >= layout.save_left + layout.button_width);
                assert_eq!(
                    layout.cancel_left + layout.button_width,
                    client.right - layout.margin
                );
                assert!(layout.button_top + layout.button_height <= client.bottom);
                assert!(layout.unit_left >= layout.margin + layout.field_width);
            }
        }
    }

    /// Waits for the prompt's child controls to exist and be inside the window.
    fn control_in_window(control: HWND, window: RECT) -> bool {
        let mut rect = RECT::default();
        // SAFETY: control is a live child window; GetWindowRect only reads its
        // screen rectangle.
        if unsafe { GetWindowRect(control, &mut rect) }.is_err() {
            return false;
        }
        rect.left >= window.left
            && rect.top >= window.top
            && rect.right <= window.right
            && rect.bottom <= window.bottom
    }

    /// Releases a prompt that the watcher could not close normally.
    fn fail_prompt(hwnd: HWND, thread: u32) -> bool {
        // SAFETY: hwnd may already be gone; posting to an invalid handle only
        // returns an error.
        let _ = unsafe { PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
        // Prefer a clean close so a later modal-loop test does not consume a
        // stale quit message. Only post WM_QUIT if the dialog remains.
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            // SAFETY: hwnd is only queried for existence.
            if !unsafe { IsWindow(hwnd) }.as_bool() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: WM_QUIT is posted to this test thread so the modal loop
        // cannot keep the test blocked.
        let _ = unsafe { PostThreadMessageW(thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
        false
    }

    fn run_text_prompt(
        value: &str,
        action: impl FnOnce(HWND, HWND, HWND, HWND) -> bool + Send + 'static,
    ) -> Option<String> {
        // SAFETY: GetCurrentThreadId has no preconditions.
        let thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let watcher = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let class = to_wide(TEXT_CLASS);
            let mut dialog = None;
            while Instant::now() < deadline {
                // SAFETY: class is a terminated UTF-16 buffer alive for the call.
                if let Ok(candidate) =
                    unsafe { FindWindowW(PCWSTR(class.as_ptr()), PCWSTR::null()) }
                {
                    // The class is shared with any running widget copy; only
                    // accept the dialog created by this test thread.
                    // SAFETY: candidate is a live window handle.
                    if unsafe { GetWindowThreadProcessId(candidate, None) } == thread {
                        dialog = Some(candidate);
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let Some(hwnd) = dialog else {
                // SAFETY: post a quit so prompt_text cannot remain blocked.
                let _ = unsafe { PostThreadMessageW(thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
                return false;
            };

            // The window becomes visible before prompt_text creates its
            // controls, so wait for all three instead of sleeping once.
            let mut controls = None;
            while Instant::now() < deadline {
                // SAFETY: hwnd is live; GetDlgItem only queries child windows.
                let edit = unsafe { GetDlgItem(hwnd, EDIT_ID as i32) }.ok();
                let save = unsafe { GetDlgItem(hwnd, PUSH_SAVE as i32) }.ok();
                let cancel = unsafe { GetDlgItem(hwnd, PUSH_CANCEL as i32) }.ok();
                if let (Some(edit), Some(save), Some(cancel)) = (edit, save, cancel) {
                    controls = Some((edit, save, cancel));
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let Some((edit, save, cancel)) = controls else {
                return fail_prompt(hwnd, thread);
            };

            std::thread::sleep(Duration::from_millis(20));
            let mut window = RECT::default();
            // SAFETY: hwnd is the live prompt dialog.
            if unsafe { GetWindowRect(hwnd, &mut window) }.is_err()
                || ![edit, save, cancel]
                    .iter()
                    .all(|control| control_in_window(*control, window))
            {
                return fail_prompt(hwnd, thread);
            }
            if !action(hwnd, edit, save, cancel) {
                return fail_prompt(hwnd, thread);
            }

            // The action must close the dialog. Force it if a routing
            // regression leaves the prompt open.
            let close_deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < close_deadline {
                // SAFETY: hwnd is only queried for existence.
                if !unsafe { IsWindow(hwnd) }.as_bool() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            fail_prompt(hwnd, thread)
        });
        let result = prompt_text(
            HWND::default(),
            TextPrompt {
                title: "Prompt test",
                label: "Enter a test value",
                placeholder: "0",
                hint: "Test hint.",
                unit: "",
                value,
            },
            |input| Ok(input.to_string()),
        );
        assert!(watcher.join().unwrap(), "text prompt test failed");
        result
    }

    #[test]
    fn text_prompt_routes_save_cancel_escape_and_close() {
        let _ui = crate::win::UI_TEST_LOCK.lock().unwrap();

        let saved = run_text_prompt("2", |hwnd, edit, _, _| {
            let text = to_wide("42");
            // SAFETY: edit is the live input control; the buffer stays alive
            // for the synchronous call.
            let set = unsafe { SetWindowTextW(edit, PCWSTR(text.as_ptr())) }.is_ok();
            let command = ((BN_CLICKED as usize) << 16) | PUSH_SAVE;
            // SAFETY: hwnd is the live prompt dialog on its UI thread.
            set && unsafe { PostMessageW(hwnd, WM_COMMAND, WPARAM(command), LPARAM(0)) }.is_ok()
        });
        assert_eq!(saved.as_deref(), Some("42"));

        let cancelled = run_text_prompt("2", |hwnd, _, _, _| {
            let command = ((BN_CLICKED as usize) << 16) | PUSH_CANCEL;
            // SAFETY: hwnd is the live prompt dialog on its UI thread.
            unsafe { PostMessageW(hwnd, WM_COMMAND, WPARAM(command), LPARAM(0)) }.is_ok()
        });
        assert!(cancelled.is_none());

        let escaped = run_text_prompt("2", |_, edit, _, _| {
            // SAFETY: edit is a live child; PostMessageW only queues the key.
            unsafe { PostMessageW(edit, WM_KEYDOWN, WPARAM(VK_ESCAPE as usize), LPARAM(0)) }.is_ok()
        });
        assert!(escaped.is_none());

        let entered = run_text_prompt("2", |hwnd, _, _, _| {
            // Enter from the edit control saves the current value.
            // SAFETY: hwnd is the live prompt dialog on its UI thread.
            unsafe { PostMessageW(hwnd, WM_KEYDOWN, WPARAM(VK_RETURN as usize), LPARAM(0)) }.is_ok()
        });
        assert_eq!(entered.as_deref(), Some("2"));

        let tabbed_to_cancel = run_text_prompt("2", |hwnd, _, _, _| {
            let tab = || {
                // SAFETY: hwnd is the live prompt dialog on its UI thread.
                unsafe { PostMessageW(hwnd, WM_KEYDOWN, WPARAM(VK_TAB as usize), LPARAM(0)) }
                    .is_ok()
            };
            let enter = || {
                // SAFETY: hwnd is the live prompt dialog on its UI thread.
                unsafe { PostMessageW(hwnd, WM_KEYDOWN, WPARAM(VK_RETURN as usize), LPARAM(0)) }
                    .is_ok()
            };
            // Edit -> Save -> Cancel, then Enter must activate Cancel.
            tab() && tab() && enter()
        });
        assert!(tabbed_to_cancel.is_none());

        let relaid = run_text_prompt("2", |hwnd, edit, save, cancel| {
            // SAFETY: hwnd is the live prompt dialog.
            let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as i32;
            let mut current = RECT::default();
            let mut before_edit = RECT::default();
            let mut before_save = RECT::default();
            let mut before_cancel = RECT::default();
            // SAFETY: all handles are live; these calls only read rectangles.
            let read_before = unsafe { GetWindowRect(hwnd, &mut current) }.is_ok()
                && unsafe { GetWindowRect(edit, &mut before_edit) }.is_ok()
                && unsafe { GetWindowRect(save, &mut before_save) }.is_ok()
                && unsafe { GetWindowRect(cancel, &mut before_cancel) }.is_ok();
            if !read_before {
                return false;
            }
            // Grow the window relative to its real size and DPI so the test is
            // portable across 100%-200% displays.
            let mut suggested = RECT {
                left: current.left,
                top: current.top,
                right: current.right + scaled(80, dpi),
                bottom: current.bottom + scaled(50, dpi),
            };
            // SAFETY: SendMessageW blocks until the UI thread has processed the
            // message, so the suggested rectangle is alive for the entire call.
            unsafe {
                SendMessageW(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::WM_DPICHANGED,
                    WPARAM((dpi | (dpi << 16)) as usize),
                    LPARAM(&mut suggested as *mut RECT as isize),
                );
            }
            let mut after_edit = RECT::default();
            let mut after_save = RECT::default();
            let mut after_cancel = RECT::default();
            let mut window = RECT::default();
            // SAFETY: all handles are live; these calls only read rectangles.
            let read_after = unsafe { GetWindowRect(edit, &mut after_edit) }.is_ok()
                && unsafe { GetWindowRect(save, &mut after_save) }.is_ok()
                && unsafe { GetWindowRect(cancel, &mut after_cancel) }.is_ok()
                && unsafe { GetWindowRect(hwnd, &mut window) }.is_ok();
            let edit_grew =
                (after_edit.right - after_edit.left) > (before_edit.right - before_edit.left);
            let buttons_moved =
                after_save.top > before_save.top && after_cancel.top > before_cancel.top;
            let inside = [edit, save, cancel]
                .iter()
                .all(|control| control_in_window(*control, window));
            // SAFETY: hwnd is the live prompt dialog on its UI thread.
            let closed = unsafe { PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok();
            read_after && edit_grew && buttons_moved && inside && closed
        });
        assert!(relaid.is_none());

        let closed = run_text_prompt("2", |hwnd, _, _, _| {
            // SAFETY: hwnd is the live prompt dialog on its UI thread.
            unsafe { PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok()
        });
        assert!(closed.is_none());
    }

    fn state_window(state: &mut DialogState) -> HWND {
        let class = to_wide("STATIC");
        // SAFETY: STATIC is a system class; the temporary class name is alive
        // for the call and no creation data is passed.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                PCWSTR(class.as_ptr()),
                PCWSTR::null(),
                WINDOW_STYLE::default(),
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        // SAFETY: hwnd is live and state outlives the window in these tests.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as *mut DialogState as isize) };
        hwnd
    }

    #[test]
    fn modifier_and_lock_keys_preserve_a_pending_capture() {
        let _ui = crate::win::UI_TEST_LOCK.lock().unwrap();
        let mut state = Box::new(DialogState {
            current: "ctrl+alt+n".to_string(),
            active: true,
            captured: Some("ctrl+shift+n".to_string()),
            message: "Press Enter to save Ctrl+Shift+N.".to_string(),
            message_error: false,
            result: None,
            accept: |_| Ok(()),
        });
        let hwnd = state_window(&mut state);
        for vk in [
            0x10, 0x11, 0x12, 0x14, 0x5B, 0x5C, 0x90, 0x91, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5,
        ] {
            handle_key(hwnd, vk);
        }
        // Release the native window before inspecting (and dropping) its state.
        unsafe { DestroyWindow(hwnd) }.unwrap();
        assert_eq!(state.captured.as_deref(), Some("ctrl+shift+n"));
        assert_eq!(state.message, "Press Enter to save Ctrl+Shift+N.");
    }

    #[test]
    fn modified_enter_is_captured_but_bare_enter_only_hints() {
        let _ui = crate::win::UI_TEST_LOCK.lock().unwrap();
        let mut state = Box::new(DialogState {
            current: "ctrl+alt+n".to_string(),
            active: true,
            captured: None,
            message: "Use Ctrl or Alt. Enter saves, Esc cancels.".to_string(),
            message_error: false,
            result: None,
            accept: |_| Ok(()),
        });
        let hwnd = state_window(&mut state);
        handle_key_with_modifiers(hwnd, VK_RETURN, true, false, false);
        // Release the native window before inspecting its state.
        unsafe { DestroyWindow(hwnd) }.unwrap();
        assert_eq!(state.captured.as_deref(), Some("ctrl+enter"));
        assert_eq!(state.message, "Press Enter to save Ctrl+Enter.");

        let mut bare = Box::new(DialogState {
            current: "ctrl+alt+n".to_string(),
            active: true,
            captured: None,
            message: "Use Ctrl or Alt. Enter saves, Esc cancels.".to_string(),
            message_error: false,
            result: None,
            accept: |_| Ok(()),
        });
        let hwnd = state_window(&mut bare);
        handle_key_with_modifiers(hwnd, VK_RETURN, false, false, false);
        // Release the native window before inspecting its state.
        unsafe { DestroyWindow(hwnd) }.unwrap();
        assert!(bare.captured.is_none());
        assert_eq!(bare.message, "Press a key combination first.");
    }

    #[test]
    fn cancelling_capture_does_not_post_application_quit() {
        let _ui = crate::win::UI_TEST_LOCK.lock().unwrap();
        let thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let closer = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let class = to_wide(CLASS_NAME);
            while Instant::now() < deadline {
                if let Ok(hwnd) = unsafe { FindWindowW(PCWSTR(class.as_ptr()), PCWSTR::null()) } {
                    // Only close the dialog created by this test thread.
                    // SAFETY: hwnd is a live window handle.
                    if unsafe { GetWindowThreadProcessId(hwnd, None) } == thread {
                        // SAFETY: hwnd is the live capture dialog on this thread.
                        if unsafe { PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok() {
                            return true;
                        }
                        let _ =
                            unsafe { PostThreadMessageW(thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
                        return false;
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            // Bound failure time if creation failed or the dialog was never found.
            let _ = unsafe { PostThreadMessageW(thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
            false
        });
        assert!(capture(HWND::default(), "ctrl+alt+n", true, |_| Ok(())).is_none());
        assert!(closer.join().unwrap(), "capture window did not appear");
        let mut msg = MSG::default();
        assert!(
            !unsafe { PeekMessageW(&mut msg, HWND::default(), WM_QUIT, WM_QUIT, PM_REMOVE) }
                .as_bool()
        );
    }
}
