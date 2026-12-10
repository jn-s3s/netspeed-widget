//! NetSpeed Widget: live network speed, latency, traffic and resource meters in the Windows taskbar.
//!
//! The widget is a child of Explorer's taskbar. It shows download and upload
//! rates, probe status, an optional rolling graph, and optional CPU, memory,
//! disk activity and storage gauges. Hover or click for session totals,
//! system resource summaries and the last measured speedtest. The tray menu
//! stays available when the widget is hidden.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod alerts;
mod app;
mod canvas;
mod clock;
mod config;
mod format;
mod graph;
mod history;
mod hotkey;
mod latency;
mod logger;
mod paint;
mod paths;
mod sampler;
mod schedule;
mod speedtest;
mod system;
mod theme;
mod update;
mod win;

use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::{Mutex, OnceLock};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::CreateMutexW;

pub use clock::now_epoch;

/// Name of the mutex that keeps a second copy from starting.
const INSTANCE_MUTEX: &str = "Local\\NetSpeedWidgetSingleInstance";

/// The claimed single-instance handle, kept alive until shutdown.
static INSTANCE_LOCK: OnceLock<Mutex<Option<OwnedHandle>>> = OnceLock::new();

/// Releases the single-instance mutex so a relaunched copy can start.
///
/// Only used when restarting onto a staged self-update; the current process
/// is about to exit anyway.
pub fn release_single_instance() {
    if let Some(slot) = INSTANCE_LOCK.get() {
        let _ = slot.lock().unwrap_or_else(|err| err.into_inner()).take();
    }
}

/// Re-claims the single-instance mutex after a failed update relaunch, so a
/// second copy still cannot start while this one keeps running.
pub fn reclaim_single_instance() {
    match claim_single_instance() {
        Ok(mutex) => {
            INSTANCE_LOCK
                .get_or_init(|| Mutex::new(None))
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .replace(mutex);
        }
        Err(err) => {
            logger::warning(
                "app",
                &format!("could not re-claim the single-instance mutex: {err}"),
            );
        }
    }
}

fn main() {
    let mutex = match claim_single_instance() {
        Ok(mutex) => mutex,
        Err(message) => {
            logger::error("app", &message);
            startup_message(&message);
            std::process::exit(1);
        }
    };
    INSTANCE_LOCK
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .replace(mutex);

    if let Err(err) = app::run() {
        logger::error("app", &format!("fatal startup error: {err}"));
        startup_message(&format!("NetSpeed Widget failed to start: {err}"));
        std::process::exit(1);
    }
}

fn startup_message(message: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let text = win::gdi::to_wide(message);
    let title = win::gdi::to_wide("NetSpeed Widget");
    // SAFETY: Both strings are terminated UTF-16 buffers that outlive this
    // synchronous call, and the message box has no owner window.
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Claims the single-instance mutex.
///
/// The returned handle keeps the mutex alive until shutdown.
///
/// # Errors
/// Returns an error if another copy is running in this session or mutex creation fails.
fn claim_single_instance() -> Result<OwnedHandle, String> {
    // SAFETY: The mutex name remains terminated and live throughout creation.
    // A successful call returns a unique owned kernel handle, transferred once
    // to OwnedHandle so every returning path closes it through RAII.
    unsafe {
        let name: Vec<u16> = INSTANCE_MUTEX
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        match CreateMutexW(None, true, PCWSTR(name.as_ptr())) {
            Ok(handle) => {
                let already_exists = GetLastError() == ERROR_ALREADY_EXISTS;
                let handle = OwnedHandle::from_raw_handle(handle.0);
                if already_exists {
                    return Err("another copy of NetSpeed Widget is already running".to_string());
                }
                Ok(handle)
            }
            Err(err) => Err(format!("could not create the single-instance mutex: {err}")),
        }
    }
}
