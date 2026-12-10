//! Stable native menu/control identifiers, shared with lifecycle tests.

/// Starts a speedtest with the built-in HTTPS test and passive fallback.
pub const CMD_RUN_SPEEDTEST: u32 = 1001;
/// Toggles the taskbar traffic graph.
pub const CMD_TOGGLE_GRAPH: u32 = 1002;
/// Places the widget beside the notification area.
pub const CMD_PLACEMENT_TRAY: u32 = 1003;
/// Places the widget in an available left-side taskbar gap.
pub const CMD_PLACEMENT_LEFT: u32 = 1004;
/// Opens the global hotkey capture dialog.
pub const CMD_CHANGE_HOTKEY: u32 = 1005;
/// Toggles widget visibility without removing the tray icon.
pub const CMD_TOGGLE_VISIBILITY: u32 = 1007;
/// Shuts down the application.
pub const CMD_QUIT: u32 = 1009;
/// Opens the live traffic details panel.
pub const CMD_DETAILS: u32 = 1012;
/// Opens the settings menu.
pub const CMD_SETTINGS: u32 = 1013;
/// Toggles per-user Windows sign-in startup for the current executable.
pub const CMD_TOGGLE_AUTOSTART: u32 = 1014;
/// Checks GitHub for a newer release or opens the available release page.
pub const CMD_CHECK_UPDATES: u32 = 1015;
/// Opens the latest available GitHub release in the user's browser.
pub const CMD_OPEN_UPDATE_URL: u32 = 1016;
/// Selects the compact taskbar layout.
pub const CMD_LAYOUT_COMPACT: u32 = 1100;
/// Selects the balanced taskbar layout.
pub const CMD_LAYOUT_BALANCED: u32 = 1101;
/// Selects the single-line taskbar layout.
pub const CMD_LAYOUT_SINGLE_LINE: u32 = 1102;
/// Displays throughput in bits per second.
pub const CMD_UNITS_BITS: u32 = 1110;
/// Displays throughput in decimal bytes per second.
pub const CMD_UNITS_BYTES: u32 = 1111;
/// Toggles automatic layout fitting.
pub const CMD_AUTO_FIT: u32 = 1112;
/// Toggles the subtle background preference for the Default theme.
pub const CMD_SUBTLE_BACKGROUND: u32 = 1113;
/// Toggles the traffic graph fill.
pub const CMD_GRAPH_FILL: u32 = 1114;
/// Toggles the failed-probe text pulse.
pub const CMD_ANIMATE_ERRORS: u32 = 1115;
/// Toggles the taskbar system resource meters group.
pub const CMD_TOGGLE_RESOURCES: u32 = 1116;
/// Toggles the CPU usage meter.
pub const CMD_TOGGLE_RESOURCE_CPU: u32 = 1117;
/// Toggles the Memory usage meter.
pub const CMD_TOGGLE_RESOURCE_MEM: u32 = 1118;
/// Toggles the Disk activity (I/O) meter.
pub const CMD_TOGGLE_RESOURCE_DISK_IO: u32 = 1119;
/// Toggles the Disk storage space meter.
pub const CMD_TOGGLE_RESOURCE_DISK_SPACE: u32 = 1120;
/// Opens a dialog to set the latency probe target (host and port).
pub const CMD_SET_PROBE_TARGET: u32 = 1017;
/// Opens a dialog to set the speedtest endpoint.
pub const CMD_SET_SPEEDTEST_ENDPOINT: u32 = 1018;
/// Toggles all alert notifications.
pub const CMD_TOGGLE_NOTIFICATIONS: u32 = 1019;
/// Toggles failed-probe notifications.
pub const CMD_TOGGLE_NOTIFY_PROBE_FAILURE: u32 = 1020;
/// Opens a dialog to set the download-speed notification threshold.
pub const CMD_SET_SPEED_THRESHOLD: u32 = 1021;
/// Toggles offering in-app self-updates.
pub const CMD_TOGGLE_SELF_UPDATE: u32 = 1022;
/// Downloads the available update and stages it for the next launch.
pub const CMD_DOWNLOAD_UPDATE: u32 = 1023;
/// Restarts the app onto the staged update.
pub const CMD_RESTART_FOR_UPDATE: u32 = 1024;
/// Exports the persistent history to a CSV file chosen by the user.
pub const CMD_EXPORT_CSV: u32 = 1025;
/// First command ID reserved for graph windows, indexed by `GRAPH_WINDOWS_SEC`.
pub const CMD_GRAPH_WINDOW_BASE: u32 = 1200;
/// First command ID reserved for theme presets, indexed by preset order.
pub const CMD_THEME_BASE: u32 = 2000;
/// First command ID reserved for taskbar monitors, indexed by menu order.
pub const CMD_TASKBAR_BASE: u32 = 4000;
/// Native control ID of the details panel's read-only text body.
pub const DETAILS_BODY_ID: i32 = 10;
