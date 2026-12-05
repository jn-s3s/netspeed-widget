//! UI controller for the taskbar widget, tray icon and background measurements.
//!
//! The controller owns timers, the global hotkey and the tray icon. The widget
//! is a non-activating child of Explorer's taskbar. Application state and widget
//! window calls stay on the UI thread. Measurement workers publish messages or
//! snapshots; taskbar occupancy queries run on a separate worker.
//!
//! Split into submodules: `embed` (taskbar attachment and placement), `window`
//! (window procedures), `timers` (refresh and measurement folding), `render`
//! (painting and the details panel), `menus` (context menus and commands) and
//! `workers` (background speedtest / update / export jobs).

mod embed;
mod menus;
mod render;
mod timers;
mod window;
mod workers;

use self::embed::{add_tray_icon, attach_to_taskbar};
use self::menus::apply_hotkey;
use self::render::flush_native_effects;
use self::window::{controller_proc, widget_proc};

use crate::clock::now_epoch;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, LoadCursorW, LoadIconW, RegisterClassExW, SetTimer, CS_DBLCLKS, IDC_ARROW,
    IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTSIZE, LR_LOADFROMFILE, MSG, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::alerts::AlertTracker;
use crate::canvas::Canvas;
use crate::config::{self, DisplayLayout, Placement, SpeedUnits};
use crate::format::{RateFormatter, RateText};
use crate::graph::TrafficGraph;
use crate::history;
use crate::latency::LatencyProbe;
use crate::logger;
use crate::paint::{self, Fonts, ResourceMeter};
use crate::sampler::NetSampler;
use crate::schedule::next_speedtest_due;
use crate::system::{SystemSampler, SystemSnapshot};
use crate::theme::{self, Health, Palette};
use crate::update::{self, UpdateInfo};
use crate::win::gdi::to_wide;
use crate::win::placement::{DensitySettler, OccupancyProbe, PlacementSettler};
use crate::win::taskbar::TaskbarWindow;
use crate::win::tray::{Balloon, TrayIcon};
use crate::win::{appearance::Appearance, details, tooltip::Tooltip};

/// Notifies the UI thread that the speedtest result slot is ready to read.
const WM_APP_SPEEDTEST: u32 = WM_APP + 1;
/// Notifies the UI thread that the version check result slot is ready to read.
const WM_APP_UPDATE_CHECK: u32 = WM_APP + 4;
/// Notifies the UI thread that the update download slot is ready to read.
const WM_APP_UPDATE_DOWNLOAD: u32 = WM_APP + 5;

/// Timer that refreshes the widget.
const TIMER_TICK: usize = 1;
/// Slow timer for taskbar recovery and scheduled speedtests.
const TIMER_BACKGROUND: usize = 2;
/// One-shot retry for a rate-limited event-driven layout scan.
const TIMER_LAYOUT_RETRY: usize = 3;
/// Repaints failure text only; never samples traffic or starts probes.
const TIMER_FAILURE_PULSE: usize = 4;

/// How often the widget refreshes, in milliseconds.
const UI_TICK_MS: u32 = 250;
/// Interval for taskbar recovery and speedtest scheduling.
const BACKGROUND_TICK_MS: u32 = 2000;
/// How many one-second samples the sampler keeps; covers the largest graph window.
const SAMPLER_HISTORY: usize = 300;
/// Seconds between automatic speedtests.
const SPEEDTEST_INTERVAL_SEC: f64 = 4.0 * 60.0 * 60.0;
/// Delay before the first automatic speedtest after a fresh start.
const SPEEDTEST_STARTUP_GRACE_SEC: f64 = 20.0;
/// Delay before retrying a failed speedtest or a passive estimate.
const SPEEDTEST_RETRY_SEC: f64 = 15.0 * 60.0;
/// Seconds between automatic GitHub release checks.
const UPDATE_CHECK_INTERVAL_SEC: f64 = 12.0 * 60.0 * 60.0;
/// Delay before the first automatic GitHub release check after startup.
const UPDATE_CHECK_STARTUP_GRACE_SEC: f64 = 30.0;
/// Delay before retrying a failed automatic GitHub release check.
const UPDATE_CHECK_RETRY_SEC: f64 = 60.0 * 60.0;
/// Upper bound of the random jitter added to every update-check schedule, so
/// all installs do not phone home at the same moment.
const UPDATE_CHECK_JITTER_SEC: f64 = 10.0 * 60.0;

/// A small per-process jitter for the update-check schedule, in seconds.
pub(crate) fn update_check_jitter(now: f64) -> f64 {
    let mix = (now as u64) ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    ((mix >> 58) as f64 / 64.0) * UPDATE_CHECK_JITTER_SEC
}
/// Identifier of the global hotkey registration.
const HOTKEY_ID: i32 = 1;

/// The whole application state.
pub(crate) struct AppState {
    /// Hidden top-level controller, also used as the popup menu owner.
    pub(crate) controller: HWND,
    /// The widget window embedded in the taskbar.
    pub(crate) widget: HWND,
    /// The taskbar the widget lives in.
    pub(crate) taskbar: Option<TaskbarWindow>,
    /// Whether the widget is attached to a taskbar.
    pub(crate) embedded: bool,
    /// The theme preset in use.
    pub(crate) theme_name: String,
    pub(crate) palette: Palette,
    pub(crate) appearance: Appearance,
    pub(crate) dpi: u32,
    pub(crate) layout: DisplayLayout,
    pub(crate) effective_layout: DisplayLayout,
    pub(crate) units: SpeedUnits,
    pub(crate) auto_fit: bool,
    pub(crate) subtle_background: bool,
    pub(crate) graph_fill: bool,
    pub(crate) animate_errors: bool,
    pub(crate) failure_pulse: Option<Instant>,
    pub(crate) density_settler: DensitySettler,
    pub(crate) down_formatter: RateFormatter,
    pub(crate) up_formatter: RateFormatter,
    pub(crate) down_text: RateText,
    pub(crate) up_text: RateText,
    pub(crate) tooltip: Option<Tooltip>,
    pub(crate) sampler: NetSampler,
    pub(crate) probe: LatencyProbe,
    pub(crate) health: Health,
    pub(crate) smooth_down: f64,
    pub(crate) smooth_up: f64,
    pub(crate) max_down_seen: f64,
    pub(crate) max_up_seen: f64,
    pub(crate) speedtest_running: bool,
    pub(crate) speedtest_next_due: f64,
    pub(crate) speedtest_summary: String,
    pub(crate) update_check_running: bool,
    pub(crate) update_check_manual: bool,
    pub(crate) update_check_next_due: f64,
    pub(crate) available_update: Option<UpdateInfo>,
    pub(crate) graph: TrafficGraph,
    pub(crate) fonts: Option<Fonts>,
    pub(crate) width: i32,
    pub(crate) height: i32,
    /// Whether the cursor is over the widget.
    pub(crate) hovering: bool,
    /// Whether our popup menu is already open.
    pub(crate) menu_open: bool,
    pub(crate) menu_devices: Vec<Option<String>>,
    pub(crate) click_pending: bool,
    /// Client point where the pending click was pressed.
    pub(crate) click_point: (i32, i32),
    pub(crate) placement: Placement,
    pub(crate) widget_visible: bool,
    pub(crate) placement_available: bool,
    pub(crate) widget_shown: bool,
    pub(crate) occupancy: OccupancyProbe,
    pub(crate) placement_settler: PlacementSettler,
    pub(crate) show_graph: bool,
    pub(crate) show_resources: bool,
    pub(crate) show_cpu: bool,
    pub(crate) show_memory: bool,
    pub(crate) show_disk_activity: bool,
    pub(crate) show_disk_storage: bool,
    pub(crate) system_sampler: SystemSampler,
    pub(crate) latest_system: Option<Arc<SystemSnapshot>>,
    pub(crate) hotkey_combo: String,
    pub(crate) hotkey_ok: bool,
    pub(crate) hotkey_id: i32,
    pub(crate) last_sample_ts: f64,
    pub(crate) tick_count: u64,
    pub(crate) tray: Option<TrayIcon>,
    pub(crate) icon: AppIcon,
    /// The widget's last successfully placed screen rectangle.
    pub(crate) placed_for: Option<RECT>,
    /// Native effects are prepared under STATE and executed after releasing it.
    pub(crate) pending_position: Option<POINT>,
    pub(crate) pending_visibility: Option<bool>,
    pub(crate) pending_canvas: Option<Canvas>,
    /// Recycled pixel buffer for the next paint, kept between blits.
    pub(crate) canvas_scratch: Option<Canvas>,
    pub(crate) pending_tray_tip: Option<String>,
    pub(crate) pending_notify: Option<(String, String, Balloon)>,
    pub(crate) blit_failed: bool,
    pub(crate) attach_failure: Option<String>,
    /// Traffic graph time window in seconds.
    pub(crate) graph_window_sec: u32,
    /// Current speedtest base endpoint.
    pub(crate) speedtest_endpoint: String,
    /// Notification preferences.
    pub(crate) notifications: bool,
    pub(crate) notify_probe_failure: bool,
    pub(crate) notify_speed_below: Option<f64>,
    /// Whether in-app self-updates are offered.
    pub(crate) self_update: bool,
    /// Alert episode tracker for notifications.
    pub(crate) alerts: AlertTracker,
    /// Whether an update download worker is running.
    pub(crate) update_download_running: bool,
    /// A staged update version waiting for a restart.
    pub(crate) staged_update: Option<String>,
    /// Signature of the last painted frame, to skip redundant repaints.
    pub(crate) last_frame: Option<u64>,
}

// Only the UI thread accesses this slot. Workers use their own snapshots or
// post a completion message; they never use these handles or GDI resources.
unsafe impl Send for AppState {}

fn enabled_resource_count(show_resources: bool, flags: [bool; 4]) -> usize {
    if show_resources {
        flags.into_iter().filter(|&enabled| enabled).count()
    } else {
        0
    }
}

/// Human-readable label for a graph window in seconds.
fn graph_window_label(seconds: u32) -> String {
    match seconds {
        60 => "1 minute".to_string(),
        120 => "2 minutes".to_string(),
        300 => "5 minutes".to_string(),
        other => format!("{other} seconds"),
    }
}

impl AppState {
    fn active_resource_count(&self) -> usize {
        enabled_resource_count(
            self.show_resources,
            [
                self.show_cpu,
                self.show_memory,
                self.show_disk_activity,
                self.show_disk_storage,
            ],
        )
    }

    /// Fills `out` with the enabled meters and returns the filled prefix.
    fn resource_meters<'a>(&self, out: &'a mut [ResourceMeter; 4]) -> &'a [ResourceMeter] {
        let sys = self.latest_system.as_deref();
        let candidates = [
            (
                self.show_resources && self.show_cpu,
                'C',
                sys.map_or(0.0, |s| s.cpu_usage),
            ),
            (
                self.show_resources && self.show_memory,
                'M',
                sys.map_or(0.0, |s| s.memory_usage),
            ),
            (
                self.show_resources && self.show_disk_activity,
                'D',
                sys.map_or(0.0, |s| s.disk_activity),
            ),
            (
                self.show_resources && self.show_disk_storage,
                'S',
                sys.map_or(0.0, |s| s.disk_storage_ratio),
            ),
        ];
        let mut count = 0;
        for (enabled, label, ratio) in candidates {
            if enabled {
                out[count] = ResourceMeter { label, ratio };
                count += 1;
            }
        }
        &out[..count]
    }
}

/// The global application state.
static STATE: OnceLock<Mutex<Option<AppState>>> = OnceLock::new();

/// The state slot.
pub(crate) fn state_slot() -> &'static Mutex<Option<AppState>> {
    STATE.get_or_init(|| Mutex::new(None))
}

/// Runs the application.
pub fn run() -> Result<(), String> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let hinstance = unsafe { GetModuleHandleW(PCWSTR::null()) }.map_err(|err| err.to_string())?;
    let hinstance: HINSTANCE = hinstance.into();
    let controller_class = to_wide("NetSpeedWidgetController");
    let widget_class = to_wide("NetSpeedWidgetTaskbar");
    unsafe {
        register_class(hinstance, &controller_class, controller_proc);
        register_class(hinstance, &widget_class, widget_proc);
    }

    let controller = unsafe {
        CreateWindowExW(
            // This hidden top-level window owns the settings menus, not the
            // taskbar child. Keep its popups in front of Explorer's taskbar.
            WS_EX_TOOLWINDOW | windows::Win32::UI::WindowsAndMessaging::WS_EX_TOPMOST,
            PCWSTR(controller_class.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            HWND::default(),
            windows::Win32::UI::WindowsAndMessaging::HMENU::default(),
            hinstance,
            None,
        )
    }
    .map_err(|err| format!("could not create the controller window: {err}"))?;

    let icon = load_icon();
    let theme_name = config::theme();
    let config::DisplayPreferences {
        layout,
        units,
        auto_fit,
        subtle_background,
        graph_fill,
        animate_errors,
    } = config::display_preferences();
    let appearance = Appearance::current();
    let palette = theme::resolved_palette(&theme_name, appearance, subtle_background);
    let show_graph = config::show_graph();
    let show_resources = config::show_resources();
    let show_cpu = config::show_cpu();
    let show_memory = config::show_memory();
    let show_disk_activity = config::show_disk_activity();
    let show_disk_storage = config::show_disk_storage();
    let initial_resource_count = enabled_resource_count(
        show_resources,
        [show_cpu, show_memory, show_disk_activity, show_disk_storage],
    );
    let system_sampler = SystemSampler::new(Duration::from_secs(1));
    let widget_visible = config::widget_visible();
    let placement = config::placement();
    let hotkey_combo = config::hotkey();
    let sampler = NetSampler::new(Duration::from_secs(1), SAMPLER_HISTORY);
    let (probe_host, probe_port) = config::probe_target();
    let probe = LatencyProbe::new(Duration::from_secs(2), Duration::from_millis(1500));
    probe.set_target(&probe_host, probe_port);
    let graph_window_sec = config::graph_window_sec();
    let speedtest_endpoint = config::speedtest_endpoint();
    let notifications = config::notifications_enabled();
    let notify_probe_failure = config::notify_probe_failure();
    let notify_speed_below = config::notify_speed_below_mbps();
    let self_update = config::self_update_enabled();
    // Recover from an interrupted update swap and clear leftovers from a
    // previous self-update now that this executable is running.
    update::cleanup_after_update();

    let height = 48;
    let fonts = Fonts::for_dpi(96, layout == DisplayLayout::SingleLine, height)
        .ok_or("could not create widget fonts")?;
    let width = paint::widget_width(layout, show_graph, initial_resource_count, &fonts);
    let next_due = next_speedtest_due(
        config::speedtest().as_ref(),
        now_epoch(),
        SPEEDTEST_INTERVAL_SEC,
        SPEEDTEST_STARTUP_GRACE_SEC,
    );

    let saved_test = config::speedtest();
    let state = AppState {
        controller,
        widget: HWND::default(),
        taskbar: None,
        embedded: false,
        theme_name,
        palette,
        appearance,
        dpi: 96,
        layout,
        effective_layout: layout,
        units,
        auto_fit,
        subtle_background,
        graph_fill,
        animate_errors,
        failure_pulse: None,
        density_settler: DensitySettler::default(),
        down_formatter: RateFormatter::default(),
        up_formatter: RateFormatter::default(),
        down_text: RateFormatter::default().format(None, units),
        up_text: RateFormatter::default().format(None, units),
        tooltip: None,
        sampler,
        probe,
        health: Health::Good,
        smooth_down: 0.0,
        smooth_up: 0.0,
        max_down_seen: 0.0,
        max_up_seen: 0.0,
        speedtest_running: false,
        speedtest_next_due: next_due,
        speedtest_summary: saved_test
            .map(|test| {
                format!(
                    "Last speedtest: {:.1} D | {:.1} U Mb/s",
                    test.down_mbps, test.up_mbps
                )
            })
            .unwrap_or_default(),
        update_check_running: false,
        update_check_manual: false,
        update_check_next_due: now_epoch()
            + UPDATE_CHECK_STARTUP_GRACE_SEC
            + update_check_jitter(now_epoch()),
        available_update: None,
        graph: TrafficGraph::new(f64::from(graph_window_sec)),
        fonts: Some(fonts),
        width,
        height,
        hovering: false,
        menu_open: false,
        menu_devices: Vec::new(),
        click_pending: false,
        click_point: (0, 0),
        placement,
        widget_visible,
        placement_available: false,
        widget_shown: false,
        occupancy: OccupancyProbe::new(controller),
        placement_settler: PlacementSettler::default(),
        show_graph,
        show_resources,
        show_cpu,
        show_memory,
        show_disk_activity,
        show_disk_storage,
        system_sampler,
        latest_system: None,
        hotkey_combo,
        hotkey_ok: false,
        hotkey_id: HOTKEY_ID,
        last_sample_ts: 0.0,
        tick_count: 0,
        tray: None,
        icon,
        placed_for: None,
        pending_position: None,
        pending_visibility: None,
        pending_canvas: None,
        canvas_scratch: None,
        pending_tray_tip: None,
        pending_notify: None,
        blit_failed: false,
        attach_failure: None,
        graph_window_sec,
        speedtest_endpoint,
        notifications,
        notify_probe_failure,
        notify_speed_below,
        self_update,
        alerts: AlertTracker::default(),
        update_download_running: false,
        staged_update: None,
        last_frame: None,
    };
    *state_slot().lock().unwrap_or_else(|err| err.into_inner()) = Some(state);

    create_widget(hinstance, &widget_class);
    attach_to_taskbar();
    add_tray_icon();
    flush_native_effects();

    {
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        let state = guard.as_mut().expect("the state was just installed");
        state.sampler.start();
        if state.show_resources {
            state.system_sampler.start();
        }
        state.probe.start();
        apply_hotkey(state);
    }

    unsafe {
        SetTimer(controller, TIMER_TICK, UI_TICK_MS, None);
        SetTimer(controller, TIMER_BACKGROUND, BACKGROUND_TICK_MS, None);
    }

    logger::startup(&format!("NetSpeed Widget v{}", env!("CARGO_PKG_VERSION")));

    unsafe {
        let mut message = MSG::default();
        loop {
            let result = windows::Win32::UI::WindowsAndMessaging::GetMessageW(
                &mut message,
                HWND::default(),
                0,
                0,
            );
            if result.0 <= 0 {
                break;
            }
            if details::translate(&message) {
                continue;
            }
            let _ = windows::Win32::UI::WindowsAndMessaging::TranslateMessage(&message);
            windows::Win32::UI::WindowsAndMessaging::DispatchMessageW(&message);
        }
    }

    shutdown();
    Ok(())
}

/// Registers a window class.
unsafe fn register_class(
    hinstance: HINSTANCE,
    name: &[u16],
    proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) {
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(proc),
        hInstance: hinstance,
        // SAFETY: IDC_ARROW is a predefined system cursor and needs no instance.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        lpszClassName: PCWSTR(name.as_ptr()),
        ..Default::default()
    };
    // SAFETY: The caller provides a live instance, a terminated class name and
    // a system-ABI window procedure; RegisterClassExW copies the class data.
    let _ = unsafe { RegisterClassExW(&wc) };
}

/// Only file-loaded icons are owned; LoadIconW returns shared resources.
pub(crate) struct AppIcon {
    handle: windows::Win32::UI::WindowsAndMessaging::HICON,
    owned: bool,
}

impl Drop for AppIcon {
    fn drop(&mut self) {
        if self.owned {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(self.handle);
            }
        }
    }
}

/// Loads the application icon.
pub(crate) fn load_icon() -> AppIcon {
    // winres embeds the icon as resource 1, including in standalone builds.
    if let Ok(module) = unsafe { GetModuleHandleW(PCWSTR::null()) } {
        if let Ok(icon) =
            unsafe { LoadIconW(HINSTANCE(module.0), PCWSTR(std::ptr::without_provenance(1))) }
        {
            return AppIcon {
                handle: icon,
                owned: false,
            };
        }
    }
    let path = crate::paths::icon_path();
    let wide = to_wide(&path.to_string_lossy());
    unsafe {
        if path.is_file() {
            if let Ok(handle) = windows::Win32::UI::WindowsAndMessaging::LoadImageW(
                None,
                PCWSTR(wide.as_ptr()),
                IMAGE_ICON,
                0,
                0,
                LR_LOADFROMFILE | LR_DEFAULTSIZE,
            ) {
                return AppIcon {
                    handle: windows::Win32::UI::WindowsAndMessaging::HICON(handle.0),
                    owned: true,
                };
            }
        }
        AppIcon {
            handle: LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
            owned: false,
        }
    }
}

/// Creates the widget window, if it does not exist yet.
fn create_widget(hinstance: HINSTANCE, class: &[u16]) {
    let (width, height) = {
        let guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        let Some(state) = guard.as_ref() else {
            return;
        };
        if !state.widget.is_invalid() {
            return;
        }
        (state.width, state.height)
    };
    let title = to_wide("NetSpeed Widget");
    let widget = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_LAYERED.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0),
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WINDOW_STYLE(WS_POPUP.0),
            0,
            0,
            width,
            height,
            HWND::default(),
            windows::Win32::UI::WindowsAndMessaging::HMENU::default(),
            hinstance,
            None,
        )
    };
    let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    let Some(state) = guard.as_mut() else {
        return;
    };
    match widget {
        Ok(widget) => state.widget = widget,
        Err(err) => {
            logger::error("app", &format!("could not create the widget window: {err}"));
        }
    }
    let widget = state.widget;
    let (width, height) = (state.width, state.height);
    drop(guard);
    if !widget.is_invalid() {
        let tooltip = Tooltip::new(widget, width, height);
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        if let Some(state) = guard.as_mut() {
            state.tooltip = tooltip;
        }
    }
}

/// Stops the services and removes the tray icon.
fn shutdown() {
    let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    let Some(mut state) = guard.take() else {
        return;
    };
    drop(guard);
    logger::section("App exit");
    details::close();
    // Fold the latest counters into today's totals before saving, so the last
    // sampler interval is not lost.
    let (down_bytes, up_bytes) = state.sampler.session_totals_bytes();
    history::record_session_bytes(down_bytes, up_bytes);
    history::flush();
    state.tooltip = None;
    state.sampler.stop();
    state.system_sampler.stop();
    state.probe.stop();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(
            state.controller,
            TIMER_FAILURE_PULSE,
        );
        let _ = UnregisterHotKey(state.controller, state.hotkey_id);
        let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(state.controller, TIMER_TICK);
        let _ =
            windows::Win32::UI::WindowsAndMessaging::KillTimer(state.controller, TIMER_BACKGROUND);
        let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(
            state.controller,
            TIMER_LAYOUT_RETRY,
        );
    }
    if let Some(tray) = state.tray.as_mut() {
        tray.remove();
    }
    state.tray = None;
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(state.widget);
        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(state.controller);
    }
}

#[cfg(test)]
mod tests {
    use super::render::{animate_failure, pulse_intensity};
    use super::timers::health_for_latency;
    use super::*;
    use crate::latency::{DisplayState, LatencyResult};

    #[test]
    fn animation_only_runs_for_visible_failures_with_all_preferences_enabled() {
        let appearance = Appearance {
            animations: true,
            ..Default::default()
        };
        assert!(animate_failure(
            DisplayState::Failed,
            true,
            true,
            appearance
        ));
        for status in [
            DisplayState::Healthy(7.0),
            DisplayState::Slow(80.0),
            DisplayState::Check,
            DisplayState::Waiting,
            DisplayState::Stale,
            DisplayState::Testing,
        ] {
            assert!(!animate_failure(status, true, true, appearance));
        }
        assert!(!animate_failure(
            DisplayState::Failed,
            false,
            true,
            appearance
        ));
        assert!(!animate_failure(
            DisplayState::Failed,
            true,
            false,
            appearance
        ));
        assert!(!animate_failure(
            DisplayState::Failed,
            true,
            true,
            Appearance {
                animations: false,
                ..appearance
            }
        ));
        assert!(!animate_failure(
            DisplayState::Failed,
            true,
            true,
            Appearance {
                high_contrast: true,
                ..appearance
            }
        ));
        assert_eq!(pulse_intensity(0.0), 1.0);
        assert!(pulse_intensity(1.0).abs() < 0.0001);
        assert!((pulse_intensity(2.0) - 1.0).abs() < 0.0001);
    }

    #[test]
    fn latency_health_covers_tcp_icmp_and_failure() {
        let result = |ms, ok| LatencyResult { ms, ok, ts: 100.0 };
        assert_eq!(health_for_latency(result(Some(79.9), true)), Health::Good);
        assert_eq!(health_for_latency(result(Some(80.0), true)), Health::Warn);
        assert_eq!(health_for_latency(result(Some(1500.0), true)), Health::Warn);
        assert_eq!(health_for_latency(result(None, true)), Health::Warn);
        assert_eq!(health_for_latency(result(None, false)), Health::Bad);
    }
}
