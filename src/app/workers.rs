//! Background workers: speedtests, update checks/downloads and CSV export.
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, PostQuitMessage};

use super::embed::update_tray_tooltip;
use super::menus::state_controller;
use super::render::render;
use super::{shutdown, state_slot};
use super::{
    SPEEDTEST_INTERVAL_SEC, SPEEDTEST_RETRY_SEC, UPDATE_CHECK_INTERVAL_SEC, UPDATE_CHECK_RETRY_SEC,
    WM_APP_SPEEDTEST, WM_APP_UPDATE_CHECK, WM_APP_UPDATE_DOWNLOAD,
};
use crate::clock::now_epoch;
use crate::config;
use crate::history;
use crate::logger;
use crate::speedtest::{self, SpeedtestResult};
use crate::update::{self, UpdateCheck, UpdateInfo};
use crate::win::gdi::to_wide;
use crate::win::tray::Balloon;

/// Starts a speedtest on a worker thread.
pub(crate) fn start_speedtest(manual: bool) {
    let (controller, endpoint) = {
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        let Some(state) = guard.as_mut() else {
            return;
        };
        if state.speedtest_running {
            return;
        }
        state.speedtest_running = true;
        state.speedtest_summary = "Speedtest is running...".to_string();
        render(state);
        (state.controller, state.speedtest_endpoint.clone())
    };
    logger::info(
        "speedtest",
        &format!(
            "speedtest run ({}) against {}",
            if manual { "manual" } else { "scheduled" },
            endpoint
        ),
    );

    let handle = controller.0 as isize;
    let spawned = std::thread::Builder::new()
        .name("speedtest-worker".to_string())
        .spawn(move || {
            let outcome = speedtest::measure_speed(&endpoint);
            let result = match outcome {
                Ok(result) => Some(result),
                Err(err) => {
                    logger::error("speedtest", &format!("speedtest run failed: {err}"));
                    None
                }
            };
            *pending_result()
                .lock()
                .unwrap_or_else(|err| err.into_inner()) = result;
            unsafe {
                let _ = PostMessageW(
                    HWND(handle as *mut c_void),
                    WM_APP_SPEEDTEST,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    if let Err(err) = spawned {
        logger::error("speedtest", &format!("could not start worker: {err}"));
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        if let Some(state) = guard.as_mut() {
            state.speedtest_running = false;
            state.speedtest_summary = "Speedtest failed".to_string();
            state.speedtest_next_due = now_epoch() + SPEEDTEST_RETRY_SEC;
        }
    }
}

/// Shared slot for a worker's speedtest result, read on completion notification.
pub(crate) fn pending_result() -> &'static Mutex<Option<SpeedtestResult>> {
    static RESULT: OnceLock<Mutex<Option<SpeedtestResult>>> = OnceLock::new();
    RESULT.get_or_init(|| Mutex::new(None))
}

/// Applies the result of a finished speedtest.
pub(crate) fn finish_speedtest(result: Option<SpeedtestResult>) {
    // Persist measured results before taking the state lock: config and
    // history writes do file I/O and must not run under the global STATE mutex.
    let saved = match &result {
        Some(result) if result.measured() => {
            let saved = config::set_speedtest(result.down_mbps, result.up_mbps);
            config::set_speedtest_source(result.source);
            history::record_speedtest(saved.down_mbps, saved.up_mbps, result.source);
            Some(saved)
        }
        _ => None,
    };
    let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    let Some(state) = guard.as_mut() else {
        return;
    };
    state.speedtest_running = false;
    match result {
        Some(result) => {
            let measured = result.measured();
            if measured {
                let saved = saved.expect("a measured result was persisted above");
                state.speedtest_summary = format!(
                    "Last speedtest: {:.1} D | {:.1} U Mb/s",
                    saved.down_mbps, saved.up_mbps
                );
            } else {
                state.speedtest_summary = format!(
                    "Speedtest estimate: {:.1} D | {:.1} U Mb/s",
                    result.down_mbps, result.up_mbps
                );
            }
            logger::info(
                "speedtest",
                &format!(
                    "result: {:.1} D | {:.1} U Mb/s, source={}",
                    result.down_mbps, result.up_mbps, result.source
                ),
            );
            state.speedtest_next_due = now_epoch()
                + if measured {
                    SPEEDTEST_INTERVAL_SEC
                } else {
                    SPEEDTEST_RETRY_SEC
                };
        }
        None => {
            state.speedtest_summary = "Speedtest failed".to_string();
            state.speedtest_next_due = now_epoch() + SPEEDTEST_RETRY_SEC;
        }
    }
    update_tray_tooltip(state);
    render(state);
}

/// Shared slot for a worker's update-check result, read on completion notification.
pub(crate) fn pending_update_check() -> &'static Mutex<Option<Result<UpdateCheck, String>>> {
    static RESULT: OnceLock<Mutex<Option<Result<UpdateCheck, String>>>> = OnceLock::new();
    RESULT.get_or_init(|| Mutex::new(None))
}

/// Starts a GitHub release version check on a worker thread.
pub(crate) fn start_update_check(manual: bool) {
    let controller = {
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        let Some(state) = guard.as_mut() else {
            return;
        };
        state.update_check_manual |= manual;
        if state.update_check_running {
            return;
        };
        state.update_check_running = true;
        state.controller
    };
    let handle = controller.0 as isize;
    let spawned = std::thread::Builder::new()
        .name("update-check-worker".to_string())
        .spawn(move || {
            let outcome = update::check_for_update();
            *pending_update_check()
                .lock()
                .unwrap_or_else(|err| err.into_inner()) = Some(outcome);
            // SAFETY: `handle` is the controller window created on the UI thread,
            // and `PostMessageW` safely queues a message across threads.
            unsafe {
                let _ = PostMessageW(
                    HWND(handle as *mut c_void),
                    WM_APP_UPDATE_CHECK,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    if let Err(err) = spawned {
        logger::error("update", &format!("could not start worker: {err}"));
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        if let Some(state) = guard.as_mut() {
            state.update_check_running = false;
            state.update_check_manual = false;
            state.update_check_next_due = now_epoch() + UPDATE_CHECK_RETRY_SEC;
        }
    }
}

/// Applies the result of a finished GitHub release version check.
pub(crate) fn finish_update_check(outcome: Result<UpdateCheck, String>) {
    let dialog_action = {
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        let Some(state) = guard.as_mut() else {
            return;
        };
        state.update_check_running = false;
        let manual = std::mem::take(&mut state.update_check_manual);
        let action = match outcome {
            Ok(UpdateCheck::Available(info)) => {
                logger::info(
                    "update",
                    &format!("new version available: v{} ({})", info.version, info.url),
                );
                if state.notifications {
                    state.pending_notify = Some((
                        "NetSpeed Widget".to_string(),
                        format!("Version v{} is available.", info.version),
                        Balloon::Info,
                    ));
                }
                state.available_update = Some(info.clone());
                state.update_check_next_due = now_epoch() + UPDATE_CHECK_INTERVAL_SEC;
                manual.then_some(Ok(Some(info)))
            }
            Ok(UpdateCheck::UpToDate) => {
                logger::info("update", "application is up to date");
                state.available_update = None;
                state.update_check_next_due = now_epoch() + UPDATE_CHECK_INTERVAL_SEC;
                manual.then_some(Ok(None))
            }
            Err(err) => {
                logger::warning("update", &err);
                state.update_check_next_due = now_epoch() + UPDATE_CHECK_RETRY_SEC;
                manual.then_some(Err(err))
            }
        };
        update_tray_tooltip(state);
        action
    };

    if let Some(result) = dialog_action {
        show_update_dialog(result);
    }
}

/// Shows the result of a manual update check without holding `STATE`.
pub(crate) fn show_update_dialog(result: Result<Option<UpdateInfo>, String>) {
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
        MB_YESNO,
    };
    let owner = state_controller();
    let title = to_wide("NetSpeed Widget");
    match result {
        Ok(Some(info)) => {
            let text = to_wide(&format!(
                "NetSpeed Widget v{} is available (you have v{}).\n\nOpen the release page in your browser?\n{}",
                info.version,
                env!("CARGO_PKG_VERSION"),
                info.url
            ));
            // SAFETY: Owner is the UI-thread controller and both UTF-16 buffers outlive the call.
            let choice = unsafe {
                MessageBoxW(
                    owner,
                    PCWSTR(text.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    MB_YESNO | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST,
                )
            };
            if choice == IDYES {
                open_release_page(&info.url);
            }
        }
        Ok(None) => {
            let text = to_wide(&format!(
                "NetSpeed Widget v{} is up to date.",
                env!("CARGO_PKG_VERSION")
            ));
            // SAFETY: Owner is the UI-thread controller and both UTF-16 buffers outlive the call.
            unsafe {
                MessageBoxW(
                    owner,
                    PCWSTR(text.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST,
                );
            }
        }
        Err(err) => {
            let text = to_wide(&format!("Could not check for updates.\n\n{err}"));
            // SAFETY: Owner is the UI-thread controller and both UTF-16 buffers outlive the call.
            unsafe {
                MessageBoxW(
                    owner,
                    PCWSTR(text.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    MB_OK | MB_ICONERROR | MB_SETFOREGROUND | MB_TOPMOST,
                );
            }
        }
    }
}

/// Opens a release URL in the browser and reports any shell launch failure.
pub(crate) fn open_release_page(url: &str) {
    if let Err(err) = update::open_release_url(url) {
        logger::error("update", &format!("could not open release page: {err}"));
        let text = to_wide(&format!("Could not open the release page.\n\n{err}"));
        let title = to_wide("NetSpeed Widget");
        // SAFETY: Owner is the UI-thread controller and both UTF-16 buffers outlive the call.
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
            };
            MessageBoxW(
                state_controller(),
                PCWSTR(text.as_ptr()),
                PCWSTR(title.as_ptr()),
                MB_OK | MB_ICONERROR | MB_SETFOREGROUND | MB_TOPMOST,
            );
        }
    }
}

/// The result of an update download worker.
type DownloadOutcome = Result<Vec<u8>, String>;

/// Shared slot for a worker's update download, read on completion notification.
pub(crate) fn pending_update_download() -> &'static Mutex<Option<DownloadOutcome>> {
    static RESULT: OnceLock<Mutex<Option<DownloadOutcome>>> = OnceLock::new();
    RESULT.get_or_init(|| Mutex::new(None))
}

/// Downloads the available release asset on a worker thread.
pub(crate) fn start_update_download() {
    let (controller, url, version) = {
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        let Some(state) = guard.as_mut() else {
            return;
        };
        if state.update_download_running {
            return;
        }
        let Some(info) = state.available_update.as_ref() else {
            return;
        };
        let Some(asset) = info.asset.as_ref() else {
            return;
        };
        state.update_download_running = true;
        (state.controller, asset.url.clone(), info.version.clone())
    };
    logger::info("update", &format!("downloading update v{version}"));
    let handle = controller.0 as isize;
    let spawned = std::thread::Builder::new()
        .name("update-download-worker".to_string())
        .spawn(move || {
            let outcome = update::download_file(&url, update::MAX_UPDATE_BYTES);
            *pending_update_download()
                .lock()
                .unwrap_or_else(|err| err.into_inner()) = Some(outcome);
            // SAFETY: `handle` is the UI-thread controller window.
            unsafe {
                let _ = PostMessageW(
                    HWND(handle as *mut c_void),
                    WM_APP_UPDATE_DOWNLOAD,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    if let Err(err) = spawned {
        logger::error("update", &format!("could not start download worker: {err}"));
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        if let Some(state) = guard.as_mut() {
            state.update_download_running = false;
        }
    }
}

/// Applies a finished update download, staging it for the next launch.
pub(crate) fn finish_update_download(outcome: DownloadOutcome) {
    let (version, bytes, error) = {
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        let Some(state) = guard.as_mut() else {
            return;
        };
        state.update_download_running = false;
        let version = state
            .available_update
            .as_ref()
            .map(|info| info.version.clone())
            .unwrap_or_default();
        match outcome {
            Ok(bytes) => (version, Some(bytes), None),
            Err(err) => (version, None, Some(err)),
        }
    };
    // File I/O happens without the state lock held.
    let apply_result = match (bytes, error) {
        (Some(bytes), _) => match update::current_exe_path() {
            Some(exe) => update::stage_and_swap(&exe, &bytes).map(|()| {
                let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
                if let Some(state) = guard.as_mut() {
                    state.staged_update = Some(version.clone());
                }
                format!("Update v{version} is staged for the next launch.")
            }),
            None => Err("could not locate the running executable".to_string()),
        },
        (None, Some(err)) => Err(err),
        (None, None) => Err("download failed".to_string()),
    };
    match apply_result {
        Ok(message) => {
            logger::info("update", &message);
            let text = to_wide(&format!(
                "{message}\n\nRestart NetSpeed Widget now to run v{version}?"
            ));
            let title = to_wide("NetSpeed Widget");
            // SAFETY: Owner is the UI-thread controller; both buffers outlive the call.
            let choice = unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{
                    MessageBoxW, MB_ICONINFORMATION, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO,
                };
                MessageBoxW(
                    state_controller(),
                    PCWSTR(text.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    MB_YESNO | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST,
                )
            };
            if choice == windows::Win32::UI::WindowsAndMessaging::IDYES {
                restart_for_update();
            }
        }
        Err(err) => {
            logger::error("update", &format!("update download/apply failed: {err}"));
            let text = to_wide(&format!("Could not install the update.\n\n{err}"));
            let title = to_wide("NetSpeed Widget");
            // SAFETY: Owner is the UI-thread controller; both buffers outlive the call.
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{
                    MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
                };
                MessageBoxW(
                    state_controller(),
                    PCWSTR(text.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    MB_OK | MB_ICONERROR | MB_SETFOREGROUND | MB_TOPMOST,
                );
            }
        }
    }
}

/// Relaunches the (already swapped-in) executable and quits this copy.
pub(crate) fn restart_for_update() {
    match update::current_exe_path() {
        Some(exe) => {
            // The new copy claims the single-instance mutex; release it first
            // so the relaunch is not rejected as a duplicate.
            crate::release_single_instance();
            match std::process::Command::new(&exe).spawn() {
                Ok(_) => {
                    logger::info("update", "restarting onto the staged update");
                    shutdown();
                    unsafe {
                        PostQuitMessage(0);
                    }
                }
                Err(err) => {
                    logger::error(
                        "update",
                        &format!("could not relaunch {}: {err}", exe.display()),
                    );
                    // Put the previous executable back so the install stays bootable,
                    // and re-claim the single-instance mutex released for the relaunch.
                    crate::reclaim_single_instance();
                    let backup = exe.with_extension("old");
                    if backup.exists() {
                        // Windows refuses to rename over an existing file.
                        let _ = std::fs::remove_file(&exe);
                        match std::fs::rename(&backup, &exe) {
                            Ok(()) => logger::info(
                                "update",
                                "restored the previous executable after a failed relaunch",
                            ),
                            Err(restore_err) => logger::error(
                                "update",
                                &format!("could not restore {}: {restore_err}", backup.display()),
                            ),
                        }
                    }
                }
            }
        }
        None => logger::error(
            "update",
            "could not locate the running executable to relaunch",
        ),
    }
}

/// Asks for a destination file and exports the persistent history as CSV.
pub(crate) fn export_history_csv() {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::UI::Controls::Dialogs::{
        GetSaveFileNameW, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    let mut file = [0u16; 260];
    let default_name: Vec<u16> = "netspeed-history.csv"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    file[..default_name.len()].copy_from_slice(&default_name);
    let filter: Vec<u16> = "CSV files\0*.csv\0All files\0*.*\0\0"
        .encode_utf16()
        .collect();
    let dialog_title = to_wide("Export history as CSV");
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: state_controller(),
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrTitle: PCWSTR(dialog_title.as_ptr()),
        Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    // SAFETY: ofn points at live buffers owned by this call; the dialog is modal.
    let chosen = unsafe { GetSaveFileNameW(&mut ofn) }.as_bool();
    if !chosen {
        return;
    }
    let end = file.iter().position(|&c| c == 0).unwrap_or(file.len());
    let path = std::path::PathBuf::from(String::from_utf16_lossy(&file[..end]));
    history::flush();
    match history::export_csv(&path) {
        Ok(()) => {
            logger::info(
                "history",
                &format!("exported history to {}", path.display()),
            );
            let text = to_wide(&format!("History exported to\n{}", path.display()));
            let title = to_wide("NetSpeed Widget");
            // SAFETY: Owner is the UI-thread controller; both buffers outlive the call.
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{
                    MessageBoxW, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
                };
                MessageBoxW(
                    state_controller(),
                    PCWSTR(text.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST,
                );
            }
        }
        Err(err) => {
            logger::error("history", &err);
            let text = to_wide(&format!("Could not export the history.\n\n{err}"));
            let title = to_wide("NetSpeed Widget");
            // SAFETY: Owner is the UI-thread controller; both buffers outlive the call.
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{
                    MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
                };
                MessageBoxW(
                    state_controller(),
                    PCWSTR(text.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    MB_OK | MB_ICONERROR | MB_SETFOREGROUND | MB_TOPMOST,
                );
            }
        }
    }
}
