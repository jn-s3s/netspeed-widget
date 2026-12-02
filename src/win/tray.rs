//! The notification area icon.
//!
//! The icon provides the same menu as the widget, including when taskbar
//! placement is unavailable or the user has hidden the widget.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO,
    NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, NOTIFY_ICON_INFOTIP_FLAGS,
};
use windows::Win32::UI::WindowsAndMessaging::{HICON, WM_USER};

/// Message the shell sends when the tray icon is clicked.
pub const TRAY_CALLBACK: u32 = WM_USER + 20;

/// The severity of a tray balloon notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Balloon {
    /// Informational balloon.
    Info,
    /// Warning balloon.
    Warning,
    /// Error balloon.
    Error,
}

/// A live notification area icon.
pub struct TrayIcon {
    data: NOTIFYICONDATAW,
    visible: bool,
}

impl TrayIcon {
    /// Adds the icon to the notification area.
    pub fn add(hwnd: HWND, id: u32, icon: HICON, tip: &str) -> Self {
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: id,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: TRAY_CALLBACK,
            hIcon: icon,
            ..Default::default()
        };
        set_tip(&mut data, tip);
        let visible = unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool();
        Self { data, visible }
    }

    /// Shows a balloon notification anchored to the icon.
    ///
    /// Balloons are transient; the icon's tooltip is restored afterwards.
    pub fn notify(&mut self, title: &str, message: &str, kind: Balloon) {
        if !self.visible {
            return;
        }
        let flags = match kind {
            Balloon::Info => NIIF_INFO,
            Balloon::Warning => NIIF_WARNING,
            Balloon::Error => NIIF_ERROR,
        };
        copy_fixed(&mut self.data.szInfoTitle, title);
        copy_fixed(&mut self.data.szInfo, message);
        self.data.dwInfoFlags = flags;
        self.data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_INFO;
        // SAFETY: data is this icon's live NOTIFYICONDATAW on the UI thread.
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &self.data) };
        // Restore the plain icon flags so the next tooltip update is not
        // mistaken for another balloon with stale text.
        self.data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        self.data.dwInfoFlags = NOTIFY_ICON_INFOTIP_FLAGS(0);
        self.data.szInfo = [0u16; 256];
        self.data.szInfoTitle = [0u16; 64];
    }

    /// Whether the icon was accepted by the shell.
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Replaces the tooltip.
    pub fn set_tooltip(&mut self, tip: &str) {
        let was_visible = self.visible;
        set_tip(&mut self.data, tip);
        // Explorer can restart without notifying our message-only controller.
        // A failed modify means the icon needs to be registered again.
        unsafe {
            if !self.visible || !Shell_NotifyIconW(NIM_MODIFY, &self.data).as_bool() {
                self.visible = Shell_NotifyIconW(NIM_ADD, &self.data).as_bool();
            }
        }
        if self.visible != was_visible {
            if self.visible {
                crate::logger::info("tray", "notification icon recovered");
            } else {
                crate::logger::warning("tray", "notification icon unavailable");
            }
        }
    }

    /// Removes the icon from the notification area.
    pub fn remove(&mut self) {
        if self.visible {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &self.data);
            }
            self.visible = false;
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.remove();
    }
}

/// Copies a tooltip into the fixed-size shell buffer.
fn set_tip(data: &mut NOTIFYICONDATAW, tip: &str) {
    copy_fixed(&mut data.szTip, tip);
}

/// Copies text into a fixed-size NUL-terminated UTF-16 shell buffer.
fn copy_fixed<const N: usize>(buffer: &mut [u16; N], text: &str) {
    let wide: Vec<u16> = text.encode_utf16().take(N - 1).collect();
    *buffer = [0u16; N];
    buffer[..wide.len()].copy_from_slice(&wide);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_buffers_are_truncated_and_terminated() {
        let mut buffer = [0xFFFFu16; 8];
        copy_fixed(&mut buffer, "abcdefghijklmnop");
        assert_eq!(&buffer[..7], "abcdefg".encode_utf16().collect::<Vec<_>>());
        assert_eq!(buffer[7], 0);
        let mut small = [0u16; 4];
        copy_fixed(&mut small, "");
        assert_eq!(small, [0u16; 4]);
    }
}
