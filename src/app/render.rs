//! Widget painting, the frame-signature repaint skip and the details panel.
use std::time::Instant;

use netspeed_widget::commands::{CMD_EXPORT_CSV, CMD_RUN_SPEEDTEST, CMD_SETTINGS};
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    SetTimer, SetWindowPos, ShowWindow, HWND_TOP, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_SHOW,
};

use super::embed::displayed_state;
use super::{state_slot, AppState, TIMER_FAILURE_PULSE};
use crate::canvas::Canvas;
use crate::clock::now_epoch;
use crate::config;
use crate::format::{age_label, transfer_label};
use crate::history;
use crate::latency::DisplayState;
use crate::logger;
use crate::paint::{self, ResourceMeter, WidgetView};
use crate::sampler::NetSample;
use crate::speedtest;
use crate::win::appearance::Appearance;
use crate::win::details;
use crate::win::gdi::blit_layered;
use crate::win::taskbar;

/// Records that the cursor is over the widget, or has left it.
pub(crate) fn set_hovering(hovering: bool) {
    let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    let Some(state) = guard.as_mut() else {
        return;
    };
    if state.hovering == hovering {
        return;
    }
    state.hovering = hovering;
    if hovering {
        // Ask to be told when the cursor leaves again.
        unsafe {
            let mut tracking = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: state.widget,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tracking);
        }
    }
    render(state);
}

/// Draws the widget, skipping the repaint when the visible frame is unchanged.
pub(crate) fn render(state: &mut AppState) {
    sync_failure_animation(state);
    if state.widget.is_invalid() || !state.widget_visible || !state.placement_available {
        return;
    }
    let Some(fonts) = state.fonts.as_ref() else {
        return;
    };
    let samples = state.sampler.history();
    let mut meter_buf = [ResourceMeter {
        label: 'C',
        ratio: 0.0,
    }; 4];
    let meters = state.resource_meters(&mut meter_buf);
    let status = displayed_state(state);
    let intensity = state
        .failure_pulse
        .map(|start| pulse_intensity(start.elapsed().as_secs_f32()))
        .unwrap_or(1.0);
    let signature = frame_signature(state, &samples, meters, status, intensity);
    if state.last_frame == Some(signature) {
        // Nothing visible changed; the layered window keeps its last bitmap.
        return;
    }
    // Reuse the recycled buffer when its size still matches; otherwise allocate.
    // A recycled buffer must be cleared: transparent themes never paint the
    // surface, so the previous frame would otherwise show through the glyphs.
    // Canvas::new already yields a transparent buffer, so it needs no clearing.
    let mut canvas = match state.canvas_scratch.take() {
        Some(mut scratch) if scratch.width() == state.width && scratch.height() == state.height => {
            scratch.clear();
            scratch
        }
        _ => Canvas::new(state.width, state.height),
    };
    let view = WidgetView {
        down: &state.down_text,
        up: &state.up_text,
        status,
        failure_intensity: intensity,
        samples: &samples,
        layout: state.effective_layout,
        show_graph: state.show_graph,
        graph_fill: state.graph_fill && !state.appearance.high_contrast,
        resources: meters,
    };
    paint::paint(&mut canvas, fonts, &view, &state.palette, &mut state.graph);
    state.pending_canvas = Some(canvas);
    state.last_frame = Some(signature);
}

/// Hashes everything that can change the painted frame, so an unchanged frame
/// is not re-rendered and re-blitted on every timer tick.
pub(crate) fn frame_signature(
    state: &AppState,
    samples: &[NetSample],
    meters: &[ResourceMeter],
    status: DisplayState,
    intensity: f32,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    // Coarse wall-clock bucket: the graph window slides with time even when no
    // new sample arrives (e.g. a stalled sampler), so time must repaint too.
    let window = f64::from(state.graph_window_sec).max(1.0);
    ((crate::now_epoch() / (window / 8.0)) as i64).hash(&mut hasher);
    state.width.hash(&mut hasher);
    state.height.hash(&mut hasher);
    state.dpi.hash(&mut hasher);
    state.hovering.hash(&mut hasher);
    state.down_text.value.hash(&mut hasher);
    state.down_text.unit.hash(&mut hasher);
    state.up_text.value.hash(&mut hasher);
    state.up_text.unit.hash(&mut hasher);
    match status {
        DisplayState::Healthy(ms) => {
            0u8.hash(&mut hasher);
            ms.to_bits().hash(&mut hasher);
        }
        DisplayState::Slow(ms) => {
            1u8.hash(&mut hasher);
            ms.to_bits().hash(&mut hasher);
        }
        DisplayState::Check => 2u8.hash(&mut hasher),
        DisplayState::Failed => 3u8.hash(&mut hasher),
        DisplayState::Waiting => 4u8.hash(&mut hasher),
        DisplayState::Stale => 5u8.hash(&mut hasher),
        DisplayState::Testing => 6u8.hash(&mut hasher),
    }
    // Quantize the pulse so steady frames are skipped but the animation still
    // repaints when its color actually moves.
    ((intensity.clamp(0.0, 1.0) * 16.0).round() as i64).hash(&mut hasher);
    samples.len().hash(&mut hasher);
    for sample in samples {
        sample.ts.to_bits().hash(&mut hasher);
        sample.down_mbps.to_bits().hash(&mut hasher);
        sample.up_mbps.to_bits().hash(&mut hasher);
    }
    for meter in meters {
        meter.label.hash(&mut hasher);
        meter.ratio.to_bits().hash(&mut hasher);
    }
    state.effective_layout.hash(&mut hasher);
    state.show_graph.hash(&mut hasher);
    (state.graph_fill && !state.appearance.high_contrast).hash(&mut hasher);
    state.theme_name.hash(&mut hasher);
    let palette = &state.palette;
    for color in [
        palette.surface,
        palette.border,
        palette.border_hover,
        palette.fg,
        palette.fg_dim,
        palette.down,
        palette.up,
        palette.good,
        palette.warn,
        palette.bad,
        palette.bad_quiet,
    ] {
        color.r.to_bits().hash(&mut hasher);
        color.g.to_bits().hash(&mut hasher);
        color.b.to_bits().hash(&mut hasher);
        color.a.to_bits().hash(&mut hasher);
    }
    hasher.finish()
}

pub(crate) fn animate_failure(
    status: DisplayState,
    visible: bool,
    enabled: bool,
    appearance: Appearance,
) -> bool {
    status == DisplayState::Failed
        && visible
        && enabled
        && appearance.animations
        && !appearance.high_contrast
}

pub(crate) fn pulse_intensity(elapsed: f32) -> f32 {
    // Full strength on entry; a smooth two-second cycle with opaque endpoints.
    (1.0 + (elapsed * std::f32::consts::PI).cos()) * 0.5
}

pub(crate) fn sync_failure_animation(state: &mut AppState) {
    let animate = animate_failure(
        displayed_state(state),
        state.widget_shown,
        state.animate_errors,
        state.appearance,
    );
    match (animate, state.failure_pulse) {
        (true, None) => {
            // SAFETY: The UI-thread controller owns this message-only timer.
            if unsafe { SetTimer(state.controller, TIMER_FAILURE_PULSE, 50, None) } != 0 {
                state.failure_pulse = Some(Instant::now());
            } else {
                logger::warning(
                    "paint",
                    "could not start failure pulse timer; using steady red",
                );
            }
        }
        (false, Some(_)) => {
            // SAFETY: This timer belongs to the live controller on the UI thread.
            if let Err(err) = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    state.controller,
                    TIMER_FAILURE_PULSE,
                )
            } {
                logger::warning(
                    "paint",
                    &format!("could not stop failure pulse timer: {err}"),
                );
            }
            state.failure_pulse = None;
        }
        _ => {}
    }
}

/// Win32 may dispatch sent messages while waiting for Explorer. Never run these
/// effects with STATE locked, including when a nested window procedure returns.
pub(crate) fn flush_native_effects() {
    thread_local! { static FLUSHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
    if FLUSHING.with(|flag| flag.replace(true)) {
        return;
    }
    loop {
        let effects = {
            let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
            guard.as_mut().map(|state| {
                sync_failure_animation(state);
                let tip = state.pending_tray_tip.take();
                let notify = state.pending_notify.take();
                let tray = if tip.is_some() || notify.is_some() {
                    state.tray.take()
                } else {
                    None
                };
                (
                    state.widget,
                    state.width,
                    state.height,
                    state.pending_position.take(),
                    state.pending_visibility.take(),
                    state.pending_canvas.take(),
                    tip,
                    notify,
                    tray,
                )
            })
        };
        let Some((widget, width, height, position, visibility, mut canvas, tip, notify, mut tray)) =
            effects
        else {
            break;
        };
        if position.is_none()
            && visibility.is_none()
            && canvas.is_none()
            && tip.is_none()
            && notify.is_none()
        {
            break;
        }
        let positioned = position.map(|origin| unsafe {
            SetWindowPos(
                widget,
                HWND_TOP,
                origin.x,
                origin.y,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
            .is_ok()
        });
        let current = {
            let guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
            guard.as_ref().is_some_and(|state| state.widget == widget)
        };
        let mut blitted = None;
        if current {
            if positioned == Some(false) {
                unsafe {
                    let _ = ShowWindow(widget, SW_HIDE);
                }
            } else {
                if let Some(canvas_ref) = canvas.as_ref() {
                    blitted = Some(blit_layered(widget, canvas_ref));
                }
                if let Some(show) = visibility {
                    unsafe {
                        let _ = ShowWindow(widget, if show { SW_SHOW } else { SW_HIDE });
                    }
                }
            }
        }
        if let (Some(tray), Some(tip)) = (tray.as_mut(), tip) {
            tray.set_tooltip(&tip);
        }
        if let (Some(tray), Some((title, message, kind))) = (tray.as_mut(), notify) {
            tray.notify(&title, &message, kind);
        }
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        if let Some(state) = guard.as_mut() {
            if state.widget == widget {
                // Recycle the blitted buffer for the next paint instead of
                // allocating a fresh canvas every frame.
                if state.canvas_scratch.is_none() {
                    state.canvas_scratch = canvas.take();
                }
                if positioned == Some(false) {
                    state.placement_available = false;
                    state.widget_shown = false;
                    state.placed_for = None;
                }
                if let Some(ok) = blitted {
                    if ok == state.blit_failed {
                        if ok {
                            logger::info("paint", "layered rendering recovered");
                        } else {
                            logger::warning("paint", "layered rendering failed");
                        }
                    }
                    state.blit_failed = !ok;
                }
            }
            if state.tray.is_none() {
                state.tray = tray.take();
            }
        }
        drop(guard);
        drop(tray);
    }
    FLUSHING.with(|flag| flag.set(false));
}

/// Shared text for native hover details and the keyboard-accessible panel.
pub(crate) fn details_snapshot(state: &AppState) -> details::Snapshot {
    let display = displayed_state(state);
    let target = state.probe.target_label();
    let probe = format!("{}: {}", display.label(), display.explanation(&target));
    let (down, up) = state.sampler.session_totals();
    let speedtest = config::speedtest()
        .map(|test| {
            let source =
                config::speedtest_source().unwrap_or_else(|| "provider not recorded".to_string());
            format!(
                "Last measured test · {}\r\n↓ {:.1} Mbps   ↑ {:.1} Mbps\r\nSource: {} · {}",
                age_label(test.ts, now_epoch()),
                test.down_mbps,
                test.up_mbps,
                source,
                speedtest::endpoint_host(&state.speedtest_endpoint),
            )
        })
        .unwrap_or_else(|| "No measured speedtest yet".to_string());
    let samples = state.sampler.history();
    let now = now_epoch();
    let window = f64::from(state.graph_window_sec);
    let (peak_down, peak_up) = samples
        .iter()
        .filter(|sample| now - sample.ts <= window)
        .fold((0.0_f64, 0.0_f64), |(down, up), sample| {
            (down.max(sample.down_mbps), up.max(sample.up_mbps))
        });
    let sampling = if state.last_sample_ts == 0.0 {
        "Waiting for first traffic sample\r\n"
    } else if now - state.last_sample_ts > 3.0 {
        "Traffic sample unavailable\r\n"
    } else {
        ""
    };
    let testing = if state.speedtest_running {
        "Speedtest running; health held steady\r\n".to_string()
    } else if state.speedtest_summary.starts_with("Speedtest estimate")
        || state.speedtest_summary == "Speedtest failed"
    {
        format!("{}\r\n", state.speedtest_summary)
    } else {
        String::new()
    };
    let down_total = transfer_label(down);
    let up_total = transfer_label(up);
    let history_line = history::summary();
    let legend = if state.appearance.high_contrast {
        "Download: solid · Upload: dashed"
    } else {
        "Cyan ↓ download · Lavender ↑ upload"
    };
    let sys_summary = state
        .latest_system
        .as_ref()
        .map(|sys| {
            let cpu = (sys.cpu_usage * 100.0).round() as u32;
            let mem = (sys.memory_usage * 100.0).round() as u32;
            // Windows Task Manager and Explorer display binary GiB/TiB quantities labeled as "GB" / "TB".
            let mem_used_gb = sys.memory_used_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
            let mem_total_gb = sys.memory_total_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
            let disk_io = (sys.disk_activity * 100.0).round() as u32;
            let mut storage_parts = Vec::new();
            for drive in &sys.drives {
                let used_gb = drive.used_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                let total_gb = drive.total_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                let pct = (drive.used_ratio * 100.0).round() as u32;
                if total_gb >= 1000.0 {
                    storage_parts.push(format!(
                        "{}: {:.1}/{:.1} TB ({}%)",
                        drive.letter,
                        used_gb / 1024.0,
                        total_gb / 1024.0,
                        pct
                    ));
                } else {
                    storage_parts.push(format!(
                        "{}: {:.0}/{:.0} GB ({}%)",
                        drive.letter, used_gb, total_gb, pct
                    ));
                }
            }
            let storage_line = if storage_parts.is_empty() {
                String::new()
            } else {
                format!("\r\nStorage: {}", storage_parts.join(" · "))
            };
            format!(
                "\r\n\r\nSystem: CPU {}% · RAM {}% ({:.1}/{:.1} GB) · Disk I/O {}%{}",
                cpu, mem, mem_used_gb, mem_total_gb, disk_io, storage_line
            )
        })
        .unwrap_or_default();
    let update_line = state
        .available_update
        .as_ref()
        .map(|info| {
            format!(
                "\r\n\r\nUpdate available: v{} (current v{})\r\nRelease: {}",
                info.version,
                env!("CARGO_PKG_VERSION"),
                info.url
            )
        })
        .unwrap_or_default();
    details::Snapshot {
        rates: format!(
            "↓ {} {}    ↑ {} {}",
            state.down_text.value, state.down_text.unit, state.up_text.value, state.up_text.unit
        ),
        body: format!(
            "{sampling}{probe}\r\nTarget: {target} · TCP / ICMP fallback\r\n\r\n\
             Session: ↓ {down_total}   ↑ {up_total}\r\n\r\n{testing}{speedtest}\r\n\r\n\
             {window:.0} s peaks: ↓ {peak_down:.1} / ↑ {peak_up:.1} Mbps\r\n{legend}\r\n\
             Graph: shared automatic scale, not utilization.\r\nActive tests transfer data.\r\n\r\n\
             {history_line}{sys_summary}{update_line}"
        ),
        samples,
        palette: state.palette,
        fill: state.graph_fill && !state.appearance.high_contrast,
        testing: state.speedtest_running,
        graph_window_sec: window,
    }
}

pub(crate) fn toggle_details() {
    let (owner, anchor, dpi, snapshot, tooltip, widget) = {
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        let Some(state) = guard.as_mut() else {
            return;
        };
        let anchor = state
            .placed_for
            .or_else(|| {
                state
                    .taskbar
                    .and_then(|bar| taskbar::taskbar_rect(bar.hwnd))
            })
            .unwrap_or(RECT {
                left: 100,
                top: 600,
                right: 440,
                bottom: 648,
            });
        (
            state.controller,
            anchor,
            state
                .taskbar
                .map(|bar| unsafe { GetDpiForWindow(bar.hwnd) })
                .filter(|dpi| *dpi != 0)
                .unwrap_or(state.dpi)
                .max(96),
            details_snapshot(state),
            state.tooltip.take(),
            state.widget,
        )
    };
    if let Some(tooltip) = tooltip.as_ref() {
        tooltip.hide();
    }
    {
        let mut tooltip = tooltip;
        let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
        if let Some(state) = guard.as_mut() {
            if state.widget == widget {
                state.tooltip = tooltip.take();
            }
        }
        drop(guard);
        drop(tooltip);
    }
    details::toggle(
        owner,
        anchor,
        dpi,
        snapshot,
        CMD_RUN_SPEEDTEST,
        CMD_SETTINGS,
        CMD_EXPORT_CSV,
    );
}
