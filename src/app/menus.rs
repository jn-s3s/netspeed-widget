//! Context menus, command handling and preference dialogs.
use netspeed_widget::commands::*;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, PostQuitMessage, WM_CONTEXTMENU, WM_LBUTTONUP, WM_RBUTTONUP,
};

use super::embed::{attach_to_taskbar, position_widget, sync_widget_visibility};
use super::render::{render, toggle_details};
use super::workers::{
    export_history_csv, open_release_page, restart_for_update, start_speedtest, start_update_check,
    start_update_download,
};
use super::{graph_window_label, shutdown, state_slot, AppState, HOTKEY_ID};
use crate::config::{self, DisplayLayout, Placement, SpeedUnits};
use crate::format::{hotkey_label, RateFormatter};
use crate::graph::TrafficGraph;
use crate::hotkey;
use crate::logger;
use crate::speedtest;
use crate::theme;
use crate::update;
use crate::win::dialog;
use crate::win::gdi::to_wide;
use crate::win::menu::{self, MenuEntry};
use crate::win::startup;
use crate::win::taskbar;
use crate::win::tooltip::Tooltip;

/// Registers the global hotkey.
pub(crate) fn apply_hotkey(state: &mut AppState) {
    if state.hotkey_ok {
        unsafe {
            let _ = UnregisterHotKey(state.controller, state.hotkey_id);
        }
        state.hotkey_ok = false;
    }
    match hotkey::parse_hotkey(&state.hotkey_combo) {
        Ok((mods, vk)) => {
            let flags = HOT_KEY_MODIFIERS(mods | hotkey::MOD_NOREPEAT);
            let result = unsafe { RegisterHotKey(state.controller, state.hotkey_id, flags, vk) };
            if result.is_ok() {
                state.hotkey_ok = true;
                logger::info(
                    "hotkey",
                    &format!("global hotkey set to {}", state.hotkey_combo),
                );
            } else if let Err(err) = result {
                logger::warning(
                    "hotkey",
                    &format!(
                        "could not register '{}': {err} ({:?})",
                        state.hotkey_combo,
                        err.code()
                    ),
                );
            }
        }
        Err(err) => {
            logger::warning("hotkey", &format!("invalid hotkey: {err}"));
        }
    }
}

/// Shows or hides the widget.
pub(crate) fn toggle_visibility() {
    let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    let Some(state) = guard.as_mut() else {
        return;
    };
    let visible = state.widget_visible;
    state.widget_visible = !visible;
    config::set_widget_visible(!visible);
    position_widget(state);
    sync_widget_visibility(state);
    logger::info("app", &format!("widget visible: {}", !visible));
}

/// Opens the probe-target dialog and applies a valid `host:port`.
pub(crate) fn change_probe_target() {
    let (owner, current) = {
        let guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        match guard.as_ref() {
            Some(state) => (state.widget, state.probe.target_label()),
            None => return,
        }
    };
    let accepted = dialog::prompt_text(
        owner,
        dialog::TextPrompt {
            title: "Latency probe target",
            label: "Probe this server (host and port)",
            placeholder: "1.1.1.1:443",
            hint: "Enter host:port, or [IPv6]:port for an IPv6 address. Leave the box empty to use the default.",
            unit: "",
            value: &current,
        },
        |input| {
            if input.is_empty() {
                return Ok(String::new());
            }
            let (host, port) = crate::latency::parse_probe_target(input)?;
            Ok(format!("{host}:{port}"))
        },
    );
    let Some(combo) = accepted else {
        return;
    };
    let (host, port) = if combo.is_empty() {
        (
            config::DEFAULT_PROBE_HOST.to_string(),
            config::DEFAULT_PROBE_PORT,
        )
    } else {
        match crate::latency::parse_probe_target(&combo) {
            Ok(target) => target,
            Err(err) => {
                logger::warning(
                    "net",
                    &format!("could not read back probe target '{combo}': {err}"),
                );
                return;
            }
        }
    };
    config::set_probe_target(&host, port);
    let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    if let Some(state) = guard.as_mut() {
        state.probe.set_target(&host, port);
    }
    drop(guard);
    logger::info("net", &format!("latency probe target set to {host}:{port}"));
}

/// Opens the speedtest-endpoint dialog and applies a valid HTTPS base URL.
pub(crate) fn change_speedtest_endpoint() {
    let (owner, current) = {
        let guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        match guard.as_ref() {
            Some(state) => (state.widget, state.speedtest_endpoint.clone()),
            None => return,
        }
    };
    let accepted = dialog::prompt_text(
        owner,
        dialog::TextPrompt {
            title: "Speedtest server",
            label: "Speedtest server address",
            placeholder: "https://speed.cloudflare.com",
            hint: "An HTTPS address that serves /__down and /__up. Leave the box empty to use the default.",
            unit: "",
            value: &current,
        },
        |input| {
            if input.is_empty() {
                return Ok(config::DEFAULT_SPEEDTEST_ENDPOINT.to_string());
            }
            speedtest::normalize_endpoint(input)
        },
    );
    let Some(endpoint) = accepted else {
        return;
    };
    config::set_speedtest_endpoint(&endpoint);
    let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    if let Some(state) = guard.as_mut() {
        state.speedtest_endpoint = endpoint.clone();
    }
    drop(guard);
    logger::info(
        "speedtest",
        &format!("speedtest endpoint set to {endpoint}"),
    );
}

/// Opens the download-threshold dialog and applies a Mbps value (empty = off).
pub(crate) fn change_speed_threshold() {
    let (owner, current) = {
        let guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        match guard.as_ref() {
            Some(state) => (
                state.widget,
                state
                    .notify_speed_below
                    .map(|value| format!("{value:.1}"))
                    .unwrap_or_default(),
            ),
            None => return,
        }
    };
    let accepted = dialog::prompt_text(
        owner,
        dialog::TextPrompt {
            title: "Download speed alert",
            label: "Notify me when the download speed drops below",
            placeholder: "e.g. 10",
            hint: "Leave the box empty to turn the alert off.",
            unit: "Mbps",
            value: &current,
        },
        |input| {
            if input.is_empty() {
                return Ok(String::new());
            }
            match input.parse::<f64>() {
                // Keep the raw text so the persisted threshold is not rounded
                // to one decimal; the menu label rounds only for display.
                Ok(value)
                    if value.is_finite()
                        && value > 0.0
                        && value <= config::MAX_NOTIFY_SPEED_MBPS =>
                {
                    Ok(input.to_string())
                }
                _ => Err(format!(
                    "Enter a positive number of Mbps up to {:.0}, or leave the box empty to turn the alert off.",
                    config::MAX_NOTIFY_SPEED_MBPS
                )),
            }
        },
    );
    let Some(text) = accepted else {
        return;
    };
    let value = if text.is_empty() {
        None
    } else {
        text.parse::<f64>().ok()
    };
    config::set_notify_speed_below_mbps(value);
    let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    if let Some(state) = guard.as_mut() {
        state.notify_speed_below = value;
    }
    drop(guard);
    logger::info(
        "alerts",
        &format!(
            "download speed alert {}",
            value
                .map(|v| format!("below {v:.1} Mbps"))
                .unwrap_or_else(|| "off".to_string())
        ),
    );
}

/// Builds the context menu.
pub(crate) fn build_menu(state: &mut AppState) -> Vec<MenuEntry> {
    let mut entries: Vec<MenuEntry> = Vec::new();
    entries.push(MenuEntry::Command {
        id: CMD_DETAILS,
        label: "Network details".to_string(),
    });
    entries.push(MenuEntry::Check {
        id: CMD_TOGGLE_VISIBILITY,
        label: "Show widget".to_string(),
        checked: state.widget_visible,
    });
    if state.widget_visible && !state.placement_available {
        entries.push(MenuEntry::Disabled {
            label: "Taskbar space unavailable—tray only".to_string(),
        });
    }
    if let Some(info) = &state.available_update {
        entries.push(MenuEntry::Command {
            id: CMD_OPEN_UPDATE_URL,
            label: format!("Update available: v{}…", info.version),
        });
        if let Some(version) = &state.staged_update {
            entries.push(MenuEntry::Command {
                id: CMD_RESTART_FOR_UPDATE,
                label: format!("Restart to apply v{version}"),
            });
        } else if state.self_update
            && info
                .asset
                .as_ref()
                .is_some_and(|asset| asset.sha256.is_some())
        {
            if state.update_download_running {
                entries.push(MenuEntry::Disabled {
                    label: "Downloading update…".to_string(),
                });
            } else {
                entries.push(MenuEntry::Command {
                    id: CMD_DOWNLOAD_UPDATE,
                    label: format!("Download and install v{}", info.version),
                });
            }
        }
    }
    entries.push(MenuEntry::Separator);
    let mut appearance = Vec::new();
    let themes: Vec<MenuEntry> = theme::theme_names()
        .iter()
        .enumerate()
        .map(|(index, name)| MenuEntry::Radio {
            id: CMD_THEME_BASE + index as u32,
            label: if *name == theme::DEFAULT_THEME {
                "Follow Windows (transparent)".to_string()
            } else {
                (*name).to_string()
            },
            checked: *name == state.theme_name,
        })
        .collect();
    appearance.push(MenuEntry::Submenu {
        label: "Layout".to_string(),
        items: [
            DisplayLayout::Compact,
            DisplayLayout::Balanced,
            DisplayLayout::SingleLine,
        ]
        .iter()
        .map(|layout| MenuEntry::Radio {
            id: match layout {
                DisplayLayout::Compact => CMD_LAYOUT_COMPACT,
                DisplayLayout::Balanced => CMD_LAYOUT_BALANCED,
                DisplayLayout::SingleLine => CMD_LAYOUT_SINGLE_LINE,
            },
            label: match layout {
                DisplayLayout::Compact => "Compact",
                DisplayLayout::Balanced => "Balanced",
                DisplayLayout::SingleLine => "Single line",
            }
            .to_string(),
            checked: state.layout == *layout,
        })
        .chain(std::iter::once(MenuEntry::Separator))
        .chain(std::iter::once(MenuEntry::Check {
            id: CMD_AUTO_FIT,
            label: "Auto-fit crowded taskbars".to_string(),
            checked: state.auto_fit,
        }))
        .collect(),
    });
    appearance.push(MenuEntry::Submenu {
        label: "Units".to_string(),
        items: vec![
            MenuEntry::Radio {
                id: CMD_UNITS_BITS,
                label: "Bits (Kbps / Mbps / Gbps)".to_string(),
                checked: state.units == SpeedUnits::Bits,
            },
            MenuEntry::Radio {
                id: CMD_UNITS_BYTES,
                label: "Bytes (kB/s / MB/s / GB/s)".to_string(),
                checked: state.units == SpeedUnits::Bytes,
            },
        ],
    });
    appearance.push(MenuEntry::Submenu {
        label: "Theme".to_string(),
        items: themes,
    });
    appearance.push(MenuEntry::DependentCheck {
        id: CMD_SUBTLE_BACKGROUND,
        label: "Subtle background".to_string(),
        checked: state.subtle_background,
        enabled: state.theme_name == theme::DEFAULT_THEME,
    });
    appearance.push(MenuEntry::Separator);
    appearance.push(MenuEntry::DependentCheck {
        id: CMD_TOGGLE_GRAPH,
        label: if state.layout != DisplayLayout::Balanced {
            "Show traffic graph (requires Balanced layout)"
        } else if state.effective_layout != DisplayLayout::Balanced {
            "Show traffic graph (unavailable at current taskbar size)"
        } else {
            "Show traffic graph"
        }
        .to_string(),
        checked: state.show_graph,
        enabled: state.layout == DisplayLayout::Balanced
            && state.effective_layout == DisplayLayout::Balanced,
    });
    appearance.push(MenuEntry::Check {
        id: CMD_GRAPH_FILL,
        label: "Shade download area".to_string(),
        checked: state.graph_fill,
    });
    appearance.push(MenuEntry::Submenu {
        label: "Graph window".to_string(),
        items: config::GRAPH_WINDOWS_SEC
            .iter()
            .enumerate()
            .map(|(index, seconds)| MenuEntry::Radio {
                id: CMD_GRAPH_WINDOW_BASE + index as u32,
                label: graph_window_label(*seconds),
                checked: state.graph_window_sec == *seconds,
            })
            .collect(),
    });
    appearance.push(MenuEntry::Check {
        id: CMD_ANIMATE_ERRORS,
        label: "Animate error indicator".to_string(),
        checked: state.animate_errors,
    });
    appearance.push(MenuEntry::Separator);
    let resources_available = state.layout != DisplayLayout::SingleLine
        && state.effective_layout != DisplayLayout::SingleLine;
    let resources_subitems_enabled = state.show_resources && resources_available;
    appearance.push(MenuEntry::Submenu {
        label: "Resource meters".to_string(),
        items: vec![
            MenuEntry::DependentCheck {
                id: CMD_TOGGLE_RESOURCES,
                label: if state.layout == DisplayLayout::SingleLine {
                    "Show resource meters (requires Balanced or Compact layout)"
                } else if state.effective_layout == DisplayLayout::SingleLine {
                    "Show resource meters (unavailable at current taskbar size)"
                } else {
                    "Show resource meters"
                }
                .to_string(),
                checked: state.show_resources,
                enabled: resources_available,
            },
            MenuEntry::Separator,
            MenuEntry::DependentCheck {
                id: CMD_TOGGLE_RESOURCE_CPU,
                label: "CPU usage".to_string(),
                checked: state.show_cpu,
                enabled: resources_subitems_enabled,
            },
            MenuEntry::DependentCheck {
                id: CMD_TOGGLE_RESOURCE_MEM,
                label: "Memory usage".to_string(),
                checked: state.show_memory,
                enabled: resources_subitems_enabled,
            },
            MenuEntry::DependentCheck {
                id: CMD_TOGGLE_RESOURCE_DISK_IO,
                label: "Disk activity (I/O)".to_string(),
                checked: state.show_disk_activity,
                enabled: resources_subitems_enabled,
            },
            MenuEntry::DependentCheck {
                id: CMD_TOGGLE_RESOURCE_DISK_SPACE,
                label: "Disk storage space".to_string(),
                checked: state.show_disk_storage,
                enabled: resources_subitems_enabled,
            },
        ],
    });

    entries.push(MenuEntry::Submenu {
        label: "Appearance".to_string(),
        items: appearance,
    });
    let mut taskbar_items = vec![
        MenuEntry::Radio {
            id: CMD_PLACEMENT_TRAY,
            label: "Next to notification area".to_string(),
            checked: state.placement == Placement::Tray,
        },
        MenuEntry::Radio {
            id: CMD_PLACEMENT_LEFT,
            label: "Prefer left side".to_string(),
            checked: state.placement == Placement::Left,
        },
    ];

    let taskbars = taskbar::find_taskbars();
    state.menu_devices = taskbars.iter().map(taskbar::monitor_device).collect();
    if taskbars.len() > 1 {
        let current = config::taskbar_monitor();
        let items: Vec<MenuEntry> = taskbars
            .iter()
            .enumerate()
            .map(|(index, taskbar)| {
                let device = taskbar::monitor_device(taskbar);
                let label = match &device {
                    Some(device) => format!("Display {device}"),
                    None => format!("Display {}", index + 1),
                };
                MenuEntry::Radio {
                    id: CMD_TASKBAR_BASE + index as u32,
                    label,
                    checked: if current.is_some() {
                        current == device
                    } else {
                        state.taskbar.is_some_and(|bar| bar.hwnd == taskbar.hwnd)
                    },
                }
            })
            .collect();
        taskbar_items.push(MenuEntry::Separator);
        taskbar_items.push(MenuEntry::Submenu {
            label: "Display".to_string(),
            items,
        });
    }

    entries.push(MenuEntry::Submenu {
        label: "Taskbar".to_string(),
        items: taskbar_items,
    });
    let startup = match startup::enabled() {
        Ok(checked) => MenuEntry::Check {
            id: CMD_TOGGLE_AUTOSTART,
            label: "Start with Windows".to_string(),
            checked,
        },
        Err(err) => {
            logger::error("startup", &err);
            MenuEntry::Disabled {
                label: "Start with Windows (registry unavailable)".to_string(),
            }
        }
    };
    let update_entry = if state.update_check_running {
        MenuEntry::Disabled {
            label: "Checking for updates…".to_string(),
        }
    } else {
        MenuEntry::Command {
            id: CMD_CHECK_UPDATES,
            label: format!("Check for updates… (v{})", env!("CARGO_PKG_VERSION")),
        }
    };
    let notifications_items = vec![
        MenuEntry::Check {
            id: CMD_TOGGLE_NOTIFICATIONS,
            label: "Enable notifications".to_string(),
            checked: state.notifications,
        },
        MenuEntry::DependentCheck {
            id: CMD_TOGGLE_NOTIFY_PROBE_FAILURE,
            label: "Notify when the probe fails".to_string(),
            checked: state.notify_probe_failure,
            enabled: state.notifications,
        },
        MenuEntry::Command {
            id: CMD_SET_SPEED_THRESHOLD,
            label: format!(
                "Notify when download is below… ({})",
                match state.notify_speed_below {
                    Some(value) => format!("{value:.1} Mbps"),
                    None => "off".to_string(),
                }
            ),
        },
    ];
    entries.push(MenuEntry::Submenu {
        label: "Preferences".to_string(),
        items: vec![
            startup,
            MenuEntry::Command {
                id: CMD_CHANGE_HOTKEY,
                label: hotkey_label(state.hotkey_ok, &state.hotkey_combo),
            },
            MenuEntry::Separator,
            MenuEntry::Command {
                id: CMD_SET_PROBE_TARGET,
                label: format!("Latency probe target… ({})", state.probe.target_label()),
            },
            MenuEntry::Command {
                id: CMD_SET_SPEEDTEST_ENDPOINT,
                label: format!(
                    "Speedtest server… ({})",
                    speedtest::endpoint_host(&state.speedtest_endpoint)
                ),
            },
            MenuEntry::Submenu {
                label: "Notifications".to_string(),
                items: notifications_items,
            },
            MenuEntry::Check {
                id: CMD_TOGGLE_SELF_UPDATE,
                label: "Offer self-updates".to_string(),
                checked: state.self_update,
            },
            MenuEntry::Separator,
            update_entry,
        ],
    });
    entries.push(MenuEntry::Separator);
    entries.push(MenuEntry::Command {
        id: CMD_QUIT,
        label: "Quit".to_string(),
    });
    entries
}

/// Shows the context menu at the cursor.
pub(crate) fn show_context_menu() {
    let (entries, owner) = {
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        let Some(state) = guard.as_mut() else {
            return;
        };
        if state.menu_open {
            return;
        }
        (build_menu(state), state.controller)
    };
    if owner.is_invalid() {
        return;
    }
    let mut cursor = POINT::default();
    unsafe {
        if GetCursorPos(&mut cursor).is_err() {
            return;
        }
    }
    show_popup_menu(owner, &entries, cursor);
}

/// Shows the tray menu at the cursor.
pub(crate) fn show_tray_menu() {
    let (entries, owner) = {
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        let Some(state) = guard.as_mut() else {
            return;
        };
        if state.menu_open {
            return;
        }
        (build_menu(state), state.controller)
    };
    let mut cursor = POINT::default();
    unsafe {
        if GetCursorPos(&mut cursor).is_err() {
            return;
        }
    }
    let owner = if owner.is_invalid() {
        state_controller()
    } else {
        owner
    };
    show_popup_menu(owner, &entries, cursor);
}

/// Guard against opening another menu inside the nested message loop.
pub(crate) fn show_popup_menu(owner: HWND, entries: &[MenuEntry], cursor: POINT) {
    {
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        let Some(state) = guard.as_mut() else {
            return;
        };
        if state.menu_open {
            return;
        }
        state.menu_open = true;
    }
    set_tooltip_active(false);
    let selected = menu::show(owner, entries, cursor.x, cursor.y);
    {
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        if let Some(state) = guard.as_mut() {
            state.menu_open = false;
        }
    }
    set_tooltip_active(true);
    if let Some(id) = selected {
        handle_command(id);
    }
}

/// Runs `action` on the widget's tooltip with the state lock released, because
/// native tooltip messages can reenter the widget window procedure. The tooltip
/// is put back unless the widget was recreated in the meantime. Returns `None`
/// when there is no tooltip to act on.
pub(crate) fn with_widget_tooltip<R>(action: impl FnOnce(&Tooltip) -> R) -> Option<R> {
    let (mut tooltip, widget) = {
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        let state = guard.as_mut()?;
        (state.tooltip.take(), state.widget)
    };
    let result = tooltip.as_ref().map(action);
    {
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        if let Some(state) = guard.as_mut() {
            if state.widget == widget {
                state.tooltip = tooltip.take();
            }
        }
    }
    result
}

/// Disables or re-enables hover tracking, e.g. while a menu is open.
pub(crate) fn set_tooltip_active(active: bool) {
    let _ = with_widget_tooltip(|tooltip| tooltip.set_active(active));
}

/// Dismisses a visible hover tip, e.g. when a press on the widget is about to
/// open the details panel.
pub(crate) fn hide_tooltip() {
    let _ = with_widget_tooltip(|tooltip| tooltip.hide());
}

/// The controller window, used as a menu owner when the widget is gone.
pub(crate) fn state_controller() -> HWND {
    let guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    match guard.as_ref() {
        Some(state) => state.controller,
        None => HWND::default(),
    }
}

/// Reacts to a click on the tray icon.
pub(crate) fn handle_tray_click(event: u32) {
    match event {
        x if x == WM_LBUTTONUP => toggle_visibility(),
        x if x == WM_RBUTTONUP || x == WM_CONTEXTMENU => show_tray_menu(),
        _ => {}
    }
}

/// Runs the command behind a menu entry.
pub(crate) fn handle_command(id: u32) {
    if id == 0 {
        return;
    }
    if (CMD_THEME_BASE..CMD_THEME_BASE + 500).contains(&id) {
        let index = (id - CMD_THEME_BASE) as usize;
        if let Some((name, _)) = theme::THEMES.get(index) {
            set_theme(name);
        }
        return;
    }
    if (CMD_GRAPH_WINDOW_BASE..CMD_GRAPH_WINDOW_BASE + config::GRAPH_WINDOWS_SEC.len() as u32)
        .contains(&id)
    {
        let index = (id - CMD_GRAPH_WINDOW_BASE) as usize;
        if let Some(&seconds) = config::GRAPH_WINDOWS_SEC.get(index) {
            config::set_graph_window_sec(seconds);
            let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
            if let Some(state) = guard.as_mut() {
                state.graph_window_sec = seconds;
                state.graph = TrafficGraph::new(f64::from(seconds));
                state.last_frame = None;
                render(state);
            }
        }
        return;
    }
    if (CMD_TASKBAR_BASE..CMD_TASKBAR_BASE + 100).contains(&id) {
        let index = (id - CMD_TASKBAR_BASE) as usize;
        let device = {
            let guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
            guard
                .as_ref()
                .and_then(|state| state.menu_devices.get(index).cloned().flatten())
        };
        if let Some(device) = device {
            config::set_taskbar_monitor(Some(device));
            let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
            if let Some(state) = guard.as_mut() {
                state.taskbar = None;
                state.embedded = false;
                state.placed_for = None;
            }
            drop(guard);
            attach_to_taskbar();
        }
        return;
    }

    match id {
        CMD_DETAILS => toggle_details(),
        CMD_SETTINGS => show_context_menu(),
        CMD_LAYOUT_COMPACT
        | CMD_LAYOUT_BALANCED
        | CMD_LAYOUT_SINGLE_LINE
        | CMD_UNITS_BITS
        | CMD_UNITS_BYTES
        | CMD_AUTO_FIT
        | CMD_SUBTLE_BACKGROUND
        | CMD_GRAPH_FILL
        | CMD_ANIMATE_ERRORS => {
            let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
            if let Some(state) = guard.as_mut() {
                match id {
                    CMD_LAYOUT_COMPACT => state.layout = DisplayLayout::Compact,
                    CMD_LAYOUT_BALANCED => state.layout = DisplayLayout::Balanced,
                    CMD_LAYOUT_SINGLE_LINE => state.layout = DisplayLayout::SingleLine,
                    CMD_UNITS_BITS | CMD_UNITS_BYTES => {
                        state.units = if id == CMD_UNITS_BITS {
                            SpeedUnits::Bits
                        } else {
                            SpeedUnits::Bytes
                        };
                        state.down_formatter = RateFormatter::default();
                        state.up_formatter = RateFormatter::default();
                    }
                    CMD_AUTO_FIT => state.auto_fit = !state.auto_fit,
                    CMD_SUBTLE_BACKGROUND => state.subtle_background = !state.subtle_background,
                    CMD_GRAPH_FILL => state.graph_fill = !state.graph_fill,
                    CMD_ANIMATE_ERRORS => state.animate_errors = !state.animate_errors,
                    _ => {}
                }
                use config::DisplayPreference;
                config::set_display_preference(match id {
                    CMD_LAYOUT_COMPACT | CMD_LAYOUT_BALANCED | CMD_LAYOUT_SINGLE_LINE => {
                        DisplayPreference::Layout(state.layout)
                    }
                    CMD_UNITS_BITS | CMD_UNITS_BYTES => DisplayPreference::Units(state.units),
                    CMD_AUTO_FIT => DisplayPreference::AutoFit(state.auto_fit),
                    CMD_SUBTLE_BACKGROUND => DisplayPreference::Background(state.subtle_background),
                    CMD_GRAPH_FILL => DisplayPreference::Fill(state.graph_fill),
                    CMD_ANIMATE_ERRORS => DisplayPreference::AnimateErrors(state.animate_errors),
                    _ => unreachable!("display command was matched above"),
                });
                state.palette = theme::resolved_palette(
                    &state.theme_name,
                    state.appearance,
                    state.subtle_background,
                );
                state.placed_for = None;
                state.density_settler.reset();
                render(state);
            }
        }
        CMD_RUN_SPEEDTEST => start_speedtest(true),
        CMD_TOGGLE_GRAPH => {
            let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
            if let Some(state) = guard.as_mut() {
                state.show_graph = !state.show_graph;
                config::set_show_graph(state.show_graph);
                state.placed_for = None;
            }
        }
        CMD_TOGGLE_RESOURCES
        | CMD_TOGGLE_RESOURCE_CPU
        | CMD_TOGGLE_RESOURCE_MEM
        | CMD_TOGGLE_RESOURCE_DISK_IO
        | CMD_TOGGLE_RESOURCE_DISK_SPACE => {
            let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
            if let Some(state) = guard.as_mut() {
                match id {
                    CMD_TOGGLE_RESOURCES => {
                        state.show_resources = !state.show_resources;
                        config::set_show_resources(state.show_resources);
                        if state.show_resources {
                            state.system_sampler.start();
                            state.latest_system = state.system_sampler.latest();
                        } else {
                            state.system_sampler.stop();
                            state.latest_system = None;
                        }
                    }
                    CMD_TOGGLE_RESOURCE_CPU => {
                        state.show_cpu = !state.show_cpu;
                        config::set_show_cpu(state.show_cpu);
                    }
                    CMD_TOGGLE_RESOURCE_MEM => {
                        state.show_memory = !state.show_memory;
                        config::set_show_memory(state.show_memory);
                    }
                    CMD_TOGGLE_RESOURCE_DISK_IO => {
                        state.show_disk_activity = !state.show_disk_activity;
                        config::set_show_disk_activity(state.show_disk_activity);
                    }
                    CMD_TOGGLE_RESOURCE_DISK_SPACE => {
                        state.show_disk_storage = !state.show_disk_storage;
                        config::set_show_disk_storage(state.show_disk_storage);
                    }
                    _ => unreachable!("resource command was matched above"),
                }
                state.placed_for = None;
                state.density_settler.reset();
                position_widget(state);
                render(state);
            }
        }
        CMD_PLACEMENT_TRAY => {
            config::set_placement(Placement::Tray);
            let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
            if let Some(state) = guard.as_mut() {
                state.placement = Placement::Tray;
                state.placed_for = None;
            }
        }
        CMD_PLACEMENT_LEFT => {
            config::set_placement(Placement::Left);
            let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
            if let Some(state) = guard.as_mut() {
                state.placement = Placement::Left;
                state.placed_for = None;
            }
        }
        CMD_CHANGE_HOTKEY => change_hotkey(),
        CMD_TOGGLE_VISIBILITY => toggle_visibility(),
        CMD_TOGGLE_AUTOSTART => toggle_autostart(),
        CMD_CHECK_UPDATES => start_update_check(true),
        CMD_SET_PROBE_TARGET => change_probe_target(),
        CMD_SET_SPEEDTEST_ENDPOINT => change_speedtest_endpoint(),
        CMD_TOGGLE_NOTIFICATIONS => {
            let value = {
                let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
                guard.as_mut().is_some_and(|state| {
                    state.notifications = !state.notifications;
                    state.notifications
                })
            };
            config::set_notifications_enabled(value);
        }
        CMD_TOGGLE_NOTIFY_PROBE_FAILURE => {
            let value = {
                let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
                guard.as_mut().is_some_and(|state| {
                    state.notify_probe_failure = !state.notify_probe_failure;
                    state.notify_probe_failure
                })
            };
            config::set_notify_probe_failure(value);
        }
        CMD_SET_SPEED_THRESHOLD => change_speed_threshold(),
        CMD_TOGGLE_SELF_UPDATE => {
            let value = {
                let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
                guard.as_mut().is_some_and(|state| {
                    state.self_update = !state.self_update;
                    state.self_update
                })
            };
            config::set_self_update_enabled(value);
        }
        CMD_DOWNLOAD_UPDATE => start_update_download(),
        CMD_RESTART_FOR_UPDATE => restart_for_update(),
        CMD_EXPORT_CSV => export_history_csv(),
        CMD_OPEN_UPDATE_URL => {
            let url = {
                let guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
                guard
                    .as_ref()
                    .and_then(|state| state.available_update.as_ref().map(|info| info.url.clone()))
            }
            .unwrap_or_else(|| update::RELEASES_PAGE_URL.to_string());
            open_release_page(&url);
        }
        CMD_QUIT => {
            shutdown();
            unsafe {
                PostQuitMessage(0);
            }
        }
        _ => {}
    }
}

pub(crate) fn toggle_autostart() {
    let result = startup::enabled().and_then(|enabled| {
        startup::set_enabled(!enabled)?;
        logger::info("startup", &format!("start with Windows: {}", !enabled));
        Ok(())
    });
    if let Err(err) = result {
        logger::error("startup", &err);
        let text = to_wide(&format!("Could not change Start with Windows.\n\n{err}"));
        let title = to_wide("NetSpeed Widget");
        // SAFETY: The owner is the UI-thread controller; both terminated strings
        // remain live throughout the synchronous call. STATE is not locked.
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
            MessageBoxW(
                state_controller(),
                PCWSTR(text.as_ptr()),
                PCWSTR(title.as_ptr()),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

/// Switches to another theme preset.
pub(crate) fn set_theme(name: &str) {
    config::set_theme(name);
    let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    if let Some(state) = guard.as_mut() {
        state.theme_name = name.to_string();
        state.palette = theme::resolved_palette(name, state.appearance, state.subtle_background);
        render(state);
    }
    logger::info("app", &format!("theme set to {name}"));
}

/// Opens the hotkey capture dialog and applies the result.
pub(crate) fn change_hotkey() {
    let (owner, current, active) = {
        let guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        match guard.as_ref() {
            Some(state) => (state.widget, state.hotkey_combo.clone(), state.hotkey_ok),
            None => return,
        }
    };
    dialog::capture(owner, &current, active, try_change_hotkey);
}

pub(crate) fn try_change_hotkey(combo: &str) -> Result<(), String> {
    let (mods, vk) = hotkey::parse_hotkey(combo)?;
    let controller = state_controller();
    let old_id = {
        let guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        let Some(state) = guard.as_ref() else {
            return Err("application is shutting down".to_string());
        };
        if state.hotkey_ok && state.hotkey_combo == combo {
            return Ok(());
        }
        state.hotkey_id
    };
    let new_id = if old_id == HOTKEY_ID {
        HOTKEY_ID + 1
    } else {
        HOTKEY_ID
    };
    // Bind the new combo before releasing the old one, so a combo the system
    // refuses cannot leave the user with nothing bound.
    if let Err(err) = unsafe {
        RegisterHotKey(
            controller,
            new_id,
            HOT_KEY_MODIFIERS(mods | hotkey::MOD_NOREPEAT),
            vk,
        )
    } {
        let reason = format!("{err} ({:?})", err.code());
        logger::warning("hotkey", &format!("could not register '{combo}': {reason}"));
        return Err(reason);
    }
    unsafe {
        let _ = UnregisterHotKey(controller, old_id);
    }
    let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    if let Some(state) = guard.as_mut() {
        state.hotkey_combo = combo.to_string();
        state.hotkey_ok = true;
        state.hotkey_id = new_id;
    }
    config::set_hotkey(combo);
    Ok(())
}
