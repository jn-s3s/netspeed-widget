//! Taskbar attachment, placement and the tray icon.
use std::time::Instant;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;

use super::render::render;
use super::{create_widget, state_slot, AppState};
use crate::clock::now_epoch;
use crate::config::{self, DisplayLayout, Placement};
use crate::format::speedtest_label;
use crate::latency::DisplayState;
use crate::logger;
use crate::paint::{self, Fonts};
use crate::win::gdi::to_wide;
use crate::win::placement::choose_x;
use crate::win::taskbar::{self, TaskbarWindow};
use crate::win::tray::TrayIcon;

/// Re-evaluates the saved monitor preference even while a fallback remains valid.
pub(crate) fn preferred_taskbar() -> Option<TaskbarWindow> {
    let taskbars = taskbar::find_taskbars();
    let wanted = config::taskbar_monitor();
    let mut chosen: Option<TaskbarWindow> = None;
    if let Some(device) = wanted.as_deref() {
        chosen = taskbars
            .iter()
            .find(|taskbar| taskbar::monitor_device(taskbar).as_deref() == Some(device))
            .copied();
    }
    if chosen.is_none() {
        chosen = taskbars
            .iter()
            .find(|taskbar| taskbar.is_primary)
            .copied()
            .or_else(|| taskbars.first().copied());
    }
    chosen
}

/// Attaches the widget to the best matching taskbar.
pub(crate) fn attach_to_taskbar() {
    let Some(chosen) = preferred_taskbar() else {
        log_attach_failure("no taskbar found yet".to_string());
        return;
    };

    let widget = {
        let guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        let Some(state) = guard.as_ref() else {
            return;
        };
        state.widget
    };
    if widget.is_invalid() {
        return;
    }
    // Parenting can synchronously dispatch window messages. Do not hold STATE.
    if let Err(err) = taskbar::embed_widget(widget, chosen.hwnd) {
        log_attach_failure(format!("could not embed widget: {err}"));
        return;
    }
    let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    let Some(state) = guard.as_mut() else {
        return;
    };
    state.taskbar = Some(chosen);
    if state.attach_failure.take().is_some() {
        logger::info("app", "taskbar attachment recovered");
    }
    state.embedded = true;
    state.placement_available = false;
    state.placed_for = None;
    logger::info(
        "app",
        &format!("embedded in the taskbar at {:?}", chosen.rect),
    );
    position_widget(state);
}

pub(crate) fn log_attach_failure(message: String) {
    let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    if let Some(state) = guard.as_mut() {
        if state.attach_failure.is_none() {
            logger::warning("app", &message);
        }
        state.attach_failure = Some(message);
    }
}

/// Places the child widget using taskbar client coordinates.
pub(crate) fn position_widget(state: &mut AppState) {
    if state.menu_open {
        return;
    }
    if !state.widget_visible {
        sync_widget_visibility(state);
        return;
    }
    let Some(taskbar) = state.taskbar else {
        state.placement_available = false;
        sync_widget_visibility(state);
        return;
    };
    let Some(rect) = taskbar::taskbar_rect(taskbar.hwnd) else {
        state.placement_available = false;
        sync_widget_visibility(state);
        return;
    };
    let Some(widget_rect) = taskbar::widget_rect(rect) else {
        state.placement_available = false;
        sync_widget_visibility(state);
        return;
    };
    let height = widget_rect.bottom - widget_rect.top;
    let dpi = unsafe { GetDpiForWindow(taskbar.hwnd) }.max(96);
    let desired = paint::effective_layout(state.layout, height, dpi);
    let geometry_changed = dpi != state.dpi || height != state.height;
    let font_layout_changed = (desired == DisplayLayout::SingleLine)
        != (state.effective_layout == DisplayLayout::SingleLine);
    if geometry_changed || font_layout_changed || state.fonts.is_none() {
        state.fonts = Fonts::for_dpi(dpi, desired == DisplayLayout::SingleLine, height);
    }
    let Some(fonts) = state.fonts.as_ref() else {
        state.placement_available = false;
        sync_widget_visibility(state);
        return;
    };
    let occupied = state
        .occupancy
        .occupied(taskbar.hwnd, state.widget, rect)
        .map(|areas| areas.to_vec());
    let gap = (8.0 * dpi as f32 / 96.0).round() as i32;
    let tray_left = taskbar::tray_left(taskbar.hwnd, rect);
    let res_count = state.active_resource_count();
    let can_fit = |layout, margin| {
        let width = paint::widget_width(layout, state.show_graph, res_count, fonts) + margin;
        occupied
            .as_ref()
            .and_then(|areas| {
                choose_x(
                    rect,
                    areas,
                    width,
                    tray_left - width - gap,
                    None,
                    gap,
                    state.placement,
                )
            })
            .is_some()
    };
    let mut candidate = desired;
    if state.auto_fit && desired == DisplayLayout::Balanced && occupied.is_some() {
        let expansion_margin = if state.effective_layout == DisplayLayout::Compact {
            gap * 2
        } else {
            0
        };
        if !can_fit(desired, expansion_margin) {
            candidate = DisplayLayout::Compact;
        }
    } else if state.auto_fit
        && desired == DisplayLayout::Balanced
        && state.effective_layout == DisplayLayout::Compact
        && occupied.is_none()
    {
        // Unknown occupancy is not evidence that there is room to expand.
        candidate = DisplayLayout::Compact;
    }
    state.effective_layout = state.density_settler.choose(
        state.effective_layout,
        candidate,
        geometry_changed || state.placed_for.is_none(),
        Instant::now(),
    );
    let width = paint::widget_width(
        state.effective_layout,
        state.show_graph,
        state.active_resource_count(),
        fonts,
    );
    if state.width != width || geometry_changed {
        state.width = width;
        state.height = height;
        state.dpi = dpi;
        state.placed_for = None;
    }
    let preferred = match state.placement {
        Placement::Left => rect.left,
        Placement::Tray => (tray_left - width - gap).max(rect.left),
    };
    let x = occupied.as_ref().and_then(|occupied| {
        choose_x(
            rect,
            occupied,
            width,
            preferred,
            state.placed_for.map(|r| r.left),
            gap,
            state.placement,
        )
    });
    let target = x.map(|x| RECT {
        left: x,
        top: widget_rect.top,
        right: x + width,
        bottom: widget_rect.bottom,
    });
    // Explicit placement changes clear placed_for and take effect immediately.
    let same_geometry = state.placed_for.is_some_and(|r| {
        r.top == widget_rect.top
            && r.bottom == widget_rect.bottom
            && r.left >= rect.left
            && r.right <= rect.right
    });
    if same_geometry {
        if !state
            .placement_settler
            .ready(state.placed_for, target, Instant::now())
        {
            return;
        }
    } else {
        state.placement_settler.reset();
    }
    let Some(target) = target else {
        state.placement_available = false;
        sync_widget_visibility(state);
        return;
    };
    let x = target.left;
    if state.placed_for == Some(target) {
        state.placement_available = true;
        sync_widget_visibility(state);
        return;
    }
    let y = target.top;
    let Some(origin) = taskbar::client_point(taskbar.hwnd, POINT { x, y }) else {
        state.placed_for = None;
        state.placement_available = false;
        sync_widget_visibility(state);
        return;
    };

    state.pending_position = Some(origin);
    state.placed_for = Some(target);
    state.placement_available = true;
    sync_widget_visibility(state);
}

/// Automatic tray-only fallback must not overwrite the user's visibility setting.
pub(crate) fn sync_widget_visibility(state: &mut AppState) {
    let show = state.widget_visible && state.embedded && state.placement_available;
    if state.widget_shown != show {
        state.widget_shown = show;
        state.pending_visibility = Some(show);
    }
}

/// Adds the tray icon.
pub(crate) fn add_tray_icon() {
    let (controller, icon) = {
        let guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        let Some(state) = guard.as_ref() else {
            return;
        };
        if state.tray.is_some() {
            return;
        }
        (state.controller, state.icon.handle)
    };
    let tray = TrayIcon::add(controller, 1, icon, "NetSpeed Widget");
    if !tray.is_visible() {
        logger::warning("tray", "the notification area refused the icon");
    }
    let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    if let Some(state) = guard.as_mut() {
        state.tray = Some(tray);
        update_tray_tooltip(state);
    } else {
        drop(guard);
        drop(tray);
    }
}

/// Refreshes the tray tooltip with the live readout.
pub(crate) fn update_tray_tooltip(state: &mut AppState) {
    let ping = ping_text(state);
    let version_line = match &state.available_update {
        Some(info) => format!(
            "NetSpeed Widget v{} → v{}",
            env!("CARGO_PKG_VERSION"),
            info.version
        ),
        None => format!("NetSpeed Widget v{}", env!("CARGO_PKG_VERSION")),
    };
    let tooltip = format!(
        "{}\n{}\nD {} {} | U {} {} | {}",
        version_line,
        speedtest_label(&state.speedtest_summary),
        state.down_text.value,
        state.down_text.unit,
        state.up_text.value,
        state.up_text.unit,
        ping
    );
    state.pending_tray_tip = Some(tooltip);
}

/// The latency readout for the current probe result.
pub(crate) fn ping_text(state: &AppState) -> String {
    crate::latency::ping_label(state.probe.latest(), now_epoch(), state.speedtest_running)
}

pub(crate) fn displayed_state(state: &AppState) -> DisplayState {
    DisplayState::derive(state.probe.latest(), now_epoch(), state.speedtest_running)
}

/// Rebuilds the widget after the taskbar came back.
pub(crate) fn recover_taskbar() {
    let needs_widget = {
        let guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        match guard.as_ref() {
            Some(state) => state.widget.is_invalid(),
            None => false,
        }
    };
    if needs_widget {
        if let Ok(hinstance) = unsafe { GetModuleHandleW(PCWSTR::null()) } {
            let class = to_wide("NetSpeedWidgetTaskbar");
            create_widget(hinstance.into(), &class);
        }
    }
    attach_to_taskbar();
    let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    if let Some(state) = guard.as_mut() {
        position_widget(state);
        render(state);
    }
}
