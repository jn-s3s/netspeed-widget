//! Background workers: speedtests, update checks/downloads and CSV export.
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, PostQuitMessage};

use super::embed::update_tray_tooltip;
use super::menus::state_controller;
use super::render::render;
use super::{shutdown, state_slot};
use super::{
    update_check_jitter, SPEEDTEST_INTERVAL_SEC, SPEEDTEST_RETRY_SEC, UPDATE_CHECK_INTERVAL_SEC,
    UPDATE_CHECK_RETRY_SEC, WM_APP_SPEEDTEST, WM_APP_UPDATE_CHECK, WM_APP_UPDATE_DOWNLOAD,
};
use crate::clock::now_epoch;
use crate::config;
use crate::history;
use crate::logger;
use crate::speedtest::{self, SpeedtestResult};
use crate::update::{self, UpdateCheck, UpdateInfo};
use crate::win::gdi::to_wide;
use crate::win::tray::Balloon;

/// How long a relaunched update must stay alive before the swap is trusted.
const UPDATE_LAUNCH_GRACE_SEC: u64 = 8;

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
            // A panicking worker must still publish a result, or the UI would
            // wait forever with `speedtest_running` stuck on.
            let outcome = catch_unwind(AssertUnwindSafe(|| speedtest::measure_speed(&endpoint)));
            let result = match outcome {
                Ok(Ok(result)) => Some(result),
                Ok(Err(err)) => {
                    logger::error("speedtest", &format!("speedtest run failed: {err}"));
                    None
                }
                Err(_) => {
                    logger::error("speedtest", "the speedtest worker panicked");
                    None
                }
            };
            *pending_result()
                .lock()
                .unwrap_or_else(|err| err.into_inner()) = result;
            // SAFETY: `handle` is the controller window created on the UI thread,
            // and `PostMessageW` safely queues a message across threads.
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
            // A panicking worker must still publish a result, or the UI would
            // wait forever with `update_check_running` stuck on.
            let outcome = catch_unwind(AssertUnwindSafe(update::check_for_update));
            let outcome = match outcome {
                Ok(outcome) => outcome,
                Err(_) => Err("the update check worker panicked".to_string()),
            };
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
            state.update_check_next_due =
                now_epoch() + UPDATE_CHECK_RETRY_SEC + update_check_jitter(now_epoch());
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
                state.update_check_next_due =
                    now_epoch() + UPDATE_CHECK_INTERVAL_SEC + update_check_jitter(now_epoch());
                manual.then_some(Ok(Some(info)))
            }
            Ok(UpdateCheck::UpToDate) => {
                logger::info("update", "application is up to date");
                state.available_update = None;
                state.update_check_next_due =
                    now_epoch() + UPDATE_CHECK_INTERVAL_SEC + update_check_jitter(now_epoch());
                manual.then_some(Ok(None))
            }
            Err(err) => {
                logger::warning("update", &err);
                state.update_check_next_due =
                    now_epoch() + UPDATE_CHECK_RETRY_SEC + update_check_jitter(now_epoch());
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
pub(crate) enum DownloadOutcome {
    /// The payload was checksum-verified and swapped in; it runs on next launch.
    Staged { version: String },
    /// Anything that went wrong, as a user-presentable message.
    Failed(String),
}

/// Shared slot for a worker's update download, read on completion notification.
pub(crate) fn pending_update_download() -> &'static Mutex<Option<DownloadOutcome>> {
    static RESULT: OnceLock<Mutex<Option<DownloadOutcome>>> = OnceLock::new();
    RESULT.get_or_init(|| Mutex::new(None))
}

/// What the download worker needs, captured before the thread starts.
struct DownloadJob {
    url: String,
    sha256: Option<String>,
    version: String,
}

/// Downloads the available release asset on a worker thread. The checksum
/// verification and the file swap also run on that worker, so the UI thread
/// never blocks on network or disk I/O.
pub(crate) fn start_update_download() {
    let (controller, job) = {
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
        (
            state.controller,
            DownloadJob {
                url: asset.url.clone(),
                sha256: asset.sha256.clone(),
                version: info.version.clone(),
            },
        )
    };
    let exe = update::current_exe_path();
    logger::info("update", &format!("downloading update v{}", job.version));
    let handle = controller.0 as isize;
    let spawned = std::thread::Builder::new()
        .name("update-download-worker".to_string())
        .spawn(move || {
            // A panicking worker must still publish a result, or the UI would
            // wait forever with `update_download_running` stuck on.
            let outcome = catch_unwind(AssertUnwindSafe(|| download_and_stage(&exe, &job)))
                .unwrap_or_else(|_| {
                    DownloadOutcome::Failed("the update download worker panicked".to_string())
                });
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

/// Downloads the asset, verifies its published SHA-256 and swaps it into
/// place. Runs on the download worker thread, never on the UI thread.
fn download_and_stage(exe: &Option<PathBuf>, job: &DownloadJob) -> DownloadOutcome {
    let Some(exe) = exe else {
        return DownloadOutcome::Failed("could not locate the running executable".to_string());
    };
    let Some(sha256) = &job.sha256 else {
        return DownloadOutcome::Failed(
            "the release asset has no published checksum; refusing to download it".to_string(),
        );
    };
    let bytes = match update::download_file(&job.url, update::MAX_UPDATE_BYTES) {
        Ok(bytes) => bytes,
        Err(err) => return DownloadOutcome::Failed(err),
    };
    if let Err(err) = update::verify_sha256(&bytes, sha256) {
        return DownloadOutcome::Failed(err);
    }
    match update::stage_and_swap(exe, &bytes) {
        Ok(()) => DownloadOutcome::Staged {
            version: job.version.clone(),
        },
        Err(err) => DownloadOutcome::Failed(err),
    }
}

/// Applies a finished update download: only state and dialogs happen here.
pub(crate) fn finish_update_download(outcome: DownloadOutcome) {
    let (version, apply_result) = {
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        let Some(state) = guard.as_mut() else {
            return;
        };
        state.update_download_running = false;
        match &outcome {
            DownloadOutcome::Staged { version } => {
                state.staged_update = Some(version.clone());
                (
                    version.clone(),
                    Ok(format!("Update v{version} is staged for the next launch.")),
                )
            }
            DownloadOutcome::Failed(err) => (String::new(), Err(err.clone())),
        }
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
///
/// The relaunch is watched for a short grace window: if the new copy exits
/// during startup, the swap is rolled back and this (working) copy keeps
/// running instead of quitting.
pub(crate) fn restart_for_update() {
    match update::current_exe_path() {
        Some(exe) => {
            // The new copy claims the single-instance mutex; release it first
            // so the relaunch is not rejected as a duplicate.
            crate::release_single_instance();
            match std::process::Command::new(&exe).spawn() {
                Ok(child) => {
                    if wait_for_update_launch(child) {
                        logger::info("update", "restarting onto the staged update");
                        shutdown();
                        unsafe {
                            PostQuitMessage(0);
                        }
                    } else {
                        // The updated copy died during startup: undo the swap
                        // and keep this copy running.
                        rollback_failed_update();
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

/// Waits for the relaunched update to survive its startup grace window.
///
/// Returns `true` when the new copy is still alive after
/// [`UPDATE_LAUNCH_GRACE_SEC`], meaning the swap can be trusted. Runs on the
/// UI thread while the app is restarting anyway, so the brief wait is free.
fn wait_for_update_launch(mut child: std::process::Child) -> bool {
    let deadline = Instant::now() + Duration::from_secs(UPDATE_LAUNCH_GRACE_SEC);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                logger::warning(
                    "update",
                    &format!("the updated executable exited during startup ({status})"),
                );
                return false;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(err) => {
                // The child cannot be watched; trust the swap — the backup is
                // cleaned up on the new copy's next successful start anyway.
                logger::warning(
                    "update",
                    &format!("could not watch the relaunched process: {err}"),
                );
                return true;
            }
        }
    }
}

/// Restores the previous executable after the updated copy failed to start.
pub(crate) fn rollback_failed_update() {
    let Some(exe) = update::current_exe_path() else {
        return;
    };
    let backup = exe.with_extension("old");
    if !backup.exists() {
        return;
    }
    logger::warning("update", "rolling back to the previous executable");
    crate::reclaim_single_instance();
    // Windows refuses to rename over an existing file.
    let _ = std::fs::remove_file(&exe);
    match std::fs::rename(&backup, &exe) {
        Ok(()) => logger::info(
            "update",
            "restored the previous executable after a failed update",
        ),
        Err(err) => logger::error(
            "update",
            &format!("could not restore {}: {err}", backup.display()),
        ),
    }
    let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    if let Some(state) = guard.as_mut() {
        state.staged_update = None;
    }
}

/// Asks for a destination file and exports the persistent history as CSV.
pub(crate) fn export_history_csv() {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::UI::Controls::Dialogs::{
        GetSaveFileNameW, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    // Long paths are supported; a MAX_PATH buffer would silently fail them.
    let mut file = [0u16; 4096];
    let default_name: Vec<u16> = "netspeed-history.csv"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    file[..default_name.len()].copy_from_slice(&default_name);
    let filter: Vec<u16> = "CSV files\0*.csv\0All files\0*.*\0\0"
        .encode_utf16()
        .collect();
    let dialog_title = to_wide("Export history as CSV");
    let def_ext: Vec<u16> = "csv".encode_utf16().chain(Some(0)).collect();
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: state_controller(),
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrTitle: PCWSTR(dialog_title.as_ptr()),
        // The dialog appends this extension when the user leaves it off.
        lpstrDefExt: PCWSTR(def_ext.as_ptr()),
        Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    // SAFETY: ofn points at live buffers owned by this call; the dialog is modal.
    let chosen = unsafe { GetSaveFileNameW(&mut ofn) }.as_bool();
    if !chosen {
        return;
    }
    let end = file.iter().position(|&c| c == 0).unwrap_or(file.len());
    let mut path = std::path::PathBuf::from(String::from_utf16_lossy(&file[..end]));
    // Belt and braces: never write an extensionless export.
    if path.extension().is_none() {
        path.set_extension("csv");
    }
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
