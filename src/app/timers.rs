//! Timer ticks: sample folding, latency health, alerts and scheduling.
use windows::core::PCWSTR;

use super::embed::{
    displayed_state, ping_text, position_widget, preferred_taskbar, recover_taskbar,
    update_tray_tooltip,
};
use super::render::{details_snapshot, render};
use super::workers::{start_speedtest, start_update_check};
use super::{
    state_slot, AppState, TIMER_BACKGROUND, TIMER_FAILURE_PULSE, TIMER_LAYOUT_RETRY, TIMER_TICK,
};
use crate::alerts::Alert;
use crate::clock::now_epoch;
use crate::config::DisplayLayout;
use crate::history;
use crate::latency::{DisplayState, LatencyResult, LATENCY_GOOD_MS};
use crate::logger;
use crate::sampler::NetSample;
use crate::theme::{self, Health};
use crate::win::appearance::Appearance;
use crate::win::details;
use crate::win::gdi::to_wide;
use crate::win::taskbar;
use crate::win::tray::Balloon;

/// Handles refresh, recovery, placement-retry and failure-pulse timers.
pub(crate) fn tick(timer: usize) {
    match timer {
        TIMER_FAILURE_PULSE => {
            let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
            if let Some(state) = guard.as_mut() {
                render(state);
            }
            return;
        }
        TIMER_LAYOUT_RETRY => {
            let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
            if let Some(state) = guard.as_mut() {
                // SAFETY: Stop this controller's retry timer after one tick.
                if unsafe {
                    windows::Win32::UI::WindowsAndMessaging::KillTimer(
                        state.controller,
                        TIMER_LAYOUT_RETRY,
                    )
                }
                .is_err()
                {
                    logger::warning("placement", "could not stop layout retry timer");
                }
                position_widget(state);
                render(state);
            }
            return;
        }
        TIMER_TICK => {}
        TIMER_BACKGROUND => {
            let preferred = preferred_taskbar();
            let now = now_epoch();
            let (attached, due, update_due) = {
                let guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
                match guard.as_ref() {
                    Some(state) => (
                        state.embedded
                            && state.taskbar.is_some_and(|bar| {
                                taskbar::is_window(bar.hwnd)
                                    && preferred.is_some_and(|wanted| wanted.hwnd == bar.hwnd)
                            }),
                        !state.speedtest_running && now >= state.speedtest_next_due,
                        // Automatic checks only run while self-updates are offered.
                        state.self_update
                            && !state.update_check_running
                            && now >= state.update_check_next_due,
                    ),
                    None => return,
                }
            };
            if !attached {
                recover_taskbar();
            }
            if due {
                start_speedtest(false);
            }
            if update_due {
                start_update_check(false);
            }
            return;
        }
        _ => return,
    }

    let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    let Some(state) = guard.as_mut() else {
        return;
    };
    state.tick_count += 1;
    if state.tick_count % 16 == 0 {
        let appearance = Appearance::current();
        if appearance != state.appearance {
            state.appearance = appearance;
            state.palette =
                theme::resolved_palette(&state.theme_name, appearance, state.subtle_background);
        }
    }

    // Captured here, persisted after the state lock is dropped below: history
    // saves do file I/O and must not run under the global STATE mutex.
    let mut history_record = None;
    if let Some(sample) = state.sampler.latest() {
        if sample.ts != state.last_sample_ts {
            state.last_sample_ts = sample.ts;
            apply_sample(state, sample);
            history_record = Some(state.sampler.session_totals_bytes());
        }
    }
    state.latest_system = state.system_sampler.latest();
    apply_latency(state);
    let available = state.last_sample_ts > 0.0 && now_epoch() - state.last_sample_ts <= 3.0;
    evaluate_alerts(state, available);
    state.down_text = state
        .down_formatter
        .format(available.then_some(state.smooth_down), state.units);
    state.up_text = state
        .up_formatter
        .format(available.then_some(state.smooth_up), state.units);
    position_widget(state);
    render(state);

    if state.tick_count % 8 == 0 {
        update_tray_tooltip(state);
    }
    let snapshot = details_snapshot(state);
    let tooltip_text = format!("NetSpeed\n{}\n\n{}", snapshot.rates, snapshot.body);
    let mut tooltip = state.tooltip.take();
    let (width, height, widget) = (state.width, state.height, state.widget);
    let accessible_name = (state.tick_count % 8 == 0).then(|| {
        let mut desc = format!(
            "NetSpeed: download {} {}, upload {} {}, probe {}",
            state.down_text.value,
            state.down_text.unit,
            state.up_text.value,
            state.up_text.unit,
            ping_text(state)
        );
        if state.show_resources && state.effective_layout != DisplayLayout::SingleLine {
            if let Some(sys) = &state.latest_system {
                for (enabled, name, ratio) in [
                    (state.show_cpu, "CPU", sys.cpu_usage),
                    (state.show_memory, "RAM", sys.memory_usage),
                    (state.show_disk_activity, "Disk I/O", sys.disk_activity),
                    (
                        state.show_disk_storage,
                        "Disk space",
                        sys.disk_storage_ratio,
                    ),
                ] {
                    if enabled {
                        desc.push_str(&format!(", {name} {}%", (ratio * 100.0).round() as u32));
                    }
                }
            }
        }
        to_wide(&desc)
    });
    drop(guard);
    if let Some((down_bytes, up_bytes)) = history_record {
        history::record_session_bytes(down_bytes, up_bytes);
    }
    if let Some(tooltip) = tooltip.as_mut() {
        tooltip.update(&tooltip_text, width, height);
    }
    if let Some(name) = accessible_name {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(
                widget,
                PCWSTR(name.as_ptr()),
            );
        }
    }
    details::update(snapshot);
    let mut guard = state_slot().lock().unwrap_or_else(|err| err.into_inner());
    if let Some(state) = guard.as_mut() {
        if state.widget == widget {
            state.tooltip = tooltip;
        }
    }
}

/// Folds a new sample into the smoothed speeds and the peak log.
pub(crate) fn apply_sample(state: &mut AppState, sample: NetSample) {
    // A true zero must not become an indefinitely decaying phantom transfer.
    state.smooth_down = if sample.down_mbps == 0.0 {
        0.0
    } else {
        state.smooth_down + (sample.down_mbps - state.smooth_down) * 0.45
    };
    state.smooth_up = if sample.up_mbps == 0.0 {
        0.0
    } else {
        state.smooth_up + (sample.up_mbps - state.smooth_up) * 0.45
    };

    if sample.up_mbps > state.max_up_seen && sample.up_mbps >= 1.0 {
        state.max_up_seen = sample.up_mbps;
        logger::info(
            "sampler",
            &format!("new upstream peak {:.2} Mb/s", sample.up_mbps),
        );
    }
    if sample.down_mbps > state.max_down_seen && sample.down_mbps >= 1.0 {
        state.max_down_seen = sample.down_mbps;
        logger::info(
            "sampler",
            &format!("new downstream peak {:.2} Mb/s", sample.down_mbps),
        );
    }
}

/// Updates display health from the latest probe, holding it steady during speedtests.
pub(crate) fn apply_latency(state: &mut AppState) {
    let result = state.probe.latest();
    if result.ts == 0.0 {
        return;
    }
    if state.speedtest_running {
        // A running speedtest saturates the connection, so the probe reports
        // artificially high values. Those must not be recorded as real health
        // transitions, or every run would stamp a false outage onto the graph.
        return;
    }
    state.health = health_for_latency(result);
}

pub(crate) fn health_for_latency(result: LatencyResult) -> Health {
    if !result.ok {
        Health::Bad
    } else {
        match result.ms {
            Some(ms) if ms < LATENCY_GOOD_MS => Health::Good,
            _ => Health::Warn,
        }
    }
}

/// Evaluates threshold alerts and queues a tray balloon when one fires.
pub(crate) fn evaluate_alerts(state: &mut AppState, sample_available: bool) {
    if !state.notifications {
        return;
    }
    let failed =
        matches!(displayed_state(state), DisplayState::Failed) && state.notify_probe_failure;
    let down = sample_available.then_some(state.smooth_down);
    let threshold = state.notify_speed_below;
    let alert = state.alerts.evaluate(now_epoch(), failed, down, threshold);
    if let Some(alert) = alert {
        let (title, message, kind) = match alert {
            Alert::ProbeFailed => (
                "NetSpeed Widget".to_string(),
                format!(
                    "Latency probe to {} failed (TCP and ICMP).",
                    state.probe.target_label()
                ),
                Balloon::Error,
            ),
            Alert::SpeedBelow(threshold) => (
                "NetSpeed Widget".to_string(),
                format!(
                    "Download speed is below {threshold:.1} Mbps ({:.1} Mbps now).",
                    state.smooth_down
                ),
                Balloon::Warning,
            ),
        };
        logger::info("alerts", &format!("notification: {message}"));
        state.pending_notify = Some((title, message, kind));
    }
}
