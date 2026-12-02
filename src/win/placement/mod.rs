//! Best-effort taskbar occupancy. UI Automation runs off the UI thread because
//! an Explorer or third-party accessibility provider can stop responding.
mod events;
mod geometry;
mod scan;

#[cfg(test)]
pub(crate) use events::taskbar_event;
pub(crate) use events::{EventTarget, TaskbarEvents, EVENT_TARGET};
pub use geometry::choose_x;
pub(crate) use geometry::overlaps;
pub use scan::OccupancyProbe;
#[cfg(test)]
pub(crate) use scan::{
    is_popup_control, is_taskbar_element, is_taskbar_rect, native_tools, optional_element, Request,
    Snapshot,
};

use std::time::{Duration, Instant};

use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

use crate::config::DisplayLayout;

/// Taskbar controls changed; request a fresh off-thread occupancy scan.
pub const WM_TASKBAR_LAYOUT_CHANGED: u32 = WM_APP + 2;
/// An occupancy scan finished; consume it without waiting for the paint timer.
pub const WM_TASKBAR_LAYOUT_READY: u32 = WM_APP + 3;
/// Minimum spacing between event-driven scans and their timer retries.
pub const LAYOUT_REFRESH_MS: u32 = 32;

/// Waits two seconds for a stable density candidate unless an immediate change is requested.
#[derive(Default)]
pub struct DensitySettler {
    pending: Option<(DisplayLayout, Instant)>,
}

impl DensitySettler {
    pub fn reset(&mut self) {
        self.pending = None;
    }

    pub fn choose(
        &mut self,
        current: DisplayLayout,
        candidate: DisplayLayout,
        immediate: bool,
        now: Instant,
    ) -> DisplayLayout {
        if current == candidate || immediate {
            self.reset();
            return candidate;
        }
        match self.pending {
            Some((pending, since)) if pending == candidate => {
                if now.duration_since(since) >= Duration::from_secs(2) {
                    self.reset();
                    candidate
                } else {
                    current
                }
            }
            _ => {
                self.pending = Some((candidate, now));
                current
            }
        }
    }
}

/// Applies available positions immediately and delays hiding for one second after layout failure.
#[derive(Default)]
pub struct PlacementSettler {
    pending: Option<(Option<RECT>, Instant)>,
}

impl PlacementSettler {
    pub fn reset(&mut self) {
        self.pending = None;
    }

    pub fn ready(&mut self, current: Option<RECT>, target: Option<RECT>, now: Instant) -> bool {
        if current == target || target.is_some() {
            self.reset();
            return true;
        }
        match self.pending {
            Some((candidate, since)) if candidate == target => {
                // Keep brief provider failures from flashing the widget off.
                now.duration_since(since) >= Duration::from_secs(1)
            }
            _ => {
                self.pending = Some((target, now));
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Accessibility::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_REORDER,
        EVENT_OBJECT_SHOW,
    };

    use crate::config::Placement;
    use crate::win::taskbar;

    #[test]
    fn density_ignores_transient_candidates_and_honors_explicit_changes() {
        use DisplayLayout::{Balanced, Compact, SingleLine};
        let mut settler = DensitySettler::default();
        let now = Instant::now();
        assert_eq!(settler.choose(Balanced, Compact, false, now), Balanced);
        assert_eq!(
            settler.choose(Balanced, Compact, false, now + Duration::from_secs(1)),
            Balanced
        );
        assert_eq!(
            settler.choose(Balanced, Balanced, false, now + Duration::from_secs(1)),
            Balanced
        );
        assert_eq!(
            settler.choose(Balanced, Compact, false, now + Duration::from_secs(2)),
            Balanced
        );
        assert_eq!(
            settler.choose(Balanced, Compact, false, now + Duration::from_secs(4)),
            Compact
        );
        assert_eq!(
            settler.choose(Compact, SingleLine, true, now + Duration::from_secs(4)),
            SingleLine
        );
    }
    fn rect(left: i32, right: i32) -> RECT {
        RECT {
            left,
            right,
            top: 1000,
            bottom: 1048,
        }
    }

    #[test]
    fn avoids_left_aligned_apps_and_other_tools() {
        assert_eq!(
            choose_x(
                rect(0, 1000),
                &[rect(0, 400), rect(900, 1000)],
                200,
                0,
                None,
                8,
                Placement::Left
            ),
            Some(408)
        );
    }

    #[test]
    fn positions_apply_immediately_but_transient_failures_do_not_hide_the_widget() {
        let mut settler = PlacementSettler::default();
        let now = Instant::now();
        let current = Some(rect(700, 900));
        let other = Some(rect(8, 208));
        assert!(settler.ready(None, current, now));
        assert!(settler.ready(current, other, now));
        assert!(!settler.ready(other, None, now));
        assert!(!settler.ready(other, None, now + Duration::from_millis(999)));
        // A usable position cancels the pending hide without a movement delay.
        assert!(settler.ready(other, current, now + Duration::from_secs(1)));
        assert!(!settler.ready(current, None, now + Duration::from_secs(2)));
        assert!(!settler.ready(current, None, now + Duration::from_millis(2999)));
        assert!(settler.ready(current, None, now + Duration::from_secs(3)));
    }

    #[test]
    fn left_returns_to_edge_even_when_current_position_is_safe() {
        let bar = rect(0, 1000);
        assert_eq!(
            choose_x(
                bar,
                &[rect(400, 700)],
                200,
                0,
                Some(100),
                8,
                Placement::Left
            ),
            Some(8)
        );
        assert_eq!(
            choose_x(
                bar,
                &[rect(250, 700)],
                200,
                0,
                Some(100),
                8,
                Placement::Left
            ),
            Some(8)
        );
    }

    #[test]
    fn left_reclaims_space_when_another_widget_shrinks_or_disappears() {
        for (offset, margin) in [(0, 8), (-1000, 16)] {
            let bar = rect(offset, offset + 1000);
            let mut current = None;
            for blocker_width in [300, 150, 0, 300] {
                let mut occupied = vec![rect(offset + 900, offset + 1000)];
                if blocker_width > 0 {
                    occupied.push(rect(offset, offset + blocker_width));
                }
                current = choose_x(
                    bar,
                    &occupied,
                    200,
                    bar.left,
                    current,
                    margin,
                    Placement::Left,
                );
                assert_eq!(current, Some(offset + blocker_width + margin));
            }
        }
    }

    #[test]
    fn left_skips_small_gaps_and_reclaims_space_without_a_movement_delay() {
        let bar = rect(0, 1000);
        let occupied = [rect(100, 300), rect(900, 1000)];
        let current_x = choose_x(bar, &occupied, 200, 0, Some(500), 8, Placement::Left);
        assert_eq!(current_x, Some(308));
        let current = current_x.map(|x| rect(x, x + 200));
        let target = choose_x(
            bar,
            &[rect(900, 1000)],
            200,
            0,
            current_x,
            8,
            Placement::Left,
        )
        .map(|x| rect(x, x + 200));
        assert_eq!(target, Some(rect(8, 208)));

        let now = Instant::now();
        let mut settler = PlacementSettler::default();
        assert!(settler.ready(current, target, now));
        assert!(settler.ready(target, current, now));
    }

    #[test]
    fn tray_reanchors_when_notification_area_shrinks_or_expands() {
        for (offset, margin) in [(0, 8), (-1000, 16)] {
            let bar = rect(offset, offset + 1000);
            let width = 200;
            let mut current = None;
            for tray_left in [800, 900, 750] {
                let anchor = offset + tray_left - width - margin;
                current = choose_x(
                    bar,
                    &[rect(offset + tray_left, offset + 1000)],
                    width,
                    anchor,
                    current,
                    margin,
                    Placement::Tray,
                );
                assert_eq!(current, Some(anchor));
            }
            assert_eq!(
                choose_x(
                    bar,
                    &[
                        rect(offset, offset + 600),
                        rect(offset + 750, offset + 1000)
                    ],
                    width,
                    offset + 750 - width - margin,
                    current,
                    margin,
                    Placement::Tray,
                ),
                None
            );
        }
    }

    #[test]
    fn tray_keeps_safe_fallback_until_anchor_blocker_clears() {
        let bar = rect(0, 1000);
        let tray = rect(900, 1000);
        let blocker = rect(750, 800);
        let anchor = 692;
        assert_eq!(
            choose_x(
                bar,
                &[tray, blocker],
                200,
                anchor,
                Some(100),
                8,
                Placement::Tray
            ),
            Some(100)
        );
        // An unsafe current position falls back to the nearest feasible gap.
        let fallback = choose_x(
            bar,
            &[tray, blocker],
            200,
            anchor,
            Some(anchor),
            8,
            Placement::Tray,
        );
        assert_eq!(fallback, Some(542));
        assert_eq!(
            choose_x(bar, &[tray], 200, anchor, fallback, 8, Placement::Tray),
            Some(anchor)
        );
    }

    #[test]
    fn tray_reanchoring_has_no_movement_delay() {
        let bar = rect(0, 1000);
        let current = Some(rect(592, 792));
        let now = Instant::now();
        let mut settler = PlacementSettler::default();
        let target = |tray_left| {
            choose_x(
                bar,
                &[rect(tray_left, 1000)],
                200,
                tray_left - 200 - 8,
                current.map(|r| r.left),
                8,
                Placement::Tray,
            )
            .map(|x| rect(x, x + 200))
        };
        let moved = target(900);
        assert_eq!(moved, Some(rect(692, 892)));
        assert!(settler.ready(current, moved, now));
        assert!(settler.ready(moved, target(800), now));
        assert!(settler.ready(moved, moved, now));
    }

    #[test]
    fn falls_back_to_other_gap_or_tray_only() {
        let bar = rect(0, 1000);
        assert_eq!(
            choose_x(bar, &[rect(100, 600)], 200, 0, None, 8, Placement::Left),
            Some(608)
        );
        assert_eq!(
            choose_x(bar, &[rect(100, 900)], 200, 0, None, 8, Placement::Left),
            None
        );
    }
    #[test]
    fn handles_negative_monitors_overlaps_and_exact_fit() {
        assert_eq!(
            choose_x(
                rect(-1000, 0),
                &[rect(-700, -400), rect(-500, -200)],
                284,
                -1000,
                None,
                8,
                Placement::Left
            ),
            Some(-992)
        );
        assert_eq!(
            choose_x(rect(0, 300), &[], 284, 0, None, 8, Placement::Left),
            Some(8)
        );
        assert_eq!(
            choose_x(rect(0, 300), &[], 285, 0, None, 8, Placement::Left),
            None
        );
    }
    #[test]
    fn ignores_controls_outside_taskbar() {
        let outside = RECT {
            top: 0,
            bottom: 40,
            ..rect(0, 1000)
        };
        assert_eq!(
            choose_x(
                rect(0, 1000),
                &[outside],
                200,
                800,
                None,
                8,
                Placement::Left
            ),
            Some(792)
        );
    }

    #[test]
    fn popup_content_does_not_change_the_taskbar_gap() {
        let bar = rect(-1000, 0);
        let embedded = rect(-1000, -700);
        let tray = rect(-100, 0);
        for popup in [
            RECT {
                top: 800,
                bottom: 1020,
                ..rect(-850, -400)
            },
            RECT {
                top: 990,
                bottom: 1050,
                ..rect(-850, -400)
            },
        ] {
            let occupied: Vec<_> = [embedded, tray, popup]
                .into_iter()
                .filter(|rect| is_taskbar_rect(*rect, bar))
                .collect();
            assert_eq!(occupied, [embedded, tray]);
            assert_eq!(
                choose_x(
                    bar,
                    &occupied,
                    200,
                    bar.left,
                    Some(-692),
                    8,
                    Placement::Left
                ),
                Some(-692)
            );
        }
        for kind in [
            UIA_MenuControlTypeId,
            UIA_MenuItemControlTypeId,
            UIA_ToolTipControlTypeId,
            UIA_WindowControlTypeId,
        ] {
            assert!(is_popup_control(kind));
        }
        assert!(!is_popup_control(UIA_ButtonControlTypeId));
        assert!(!is_popup_control(UIA_PaneControlTypeId));
    }

    #[test]
    fn right_preference_and_space_reappearing() {
        let bar = rect(0, 1000);
        assert_eq!(
            choose_x(
                bar,
                &[rect(0, 300), rect(900, 1000)],
                200,
                1000,
                None,
                8,
                Placement::Tray
            ),
            Some(692)
        );
        assert_eq!(
            choose_x(bar, &[rect(0, 1000)], 200, 0, None, 8, Placement::Left),
            None
        );
        assert_eq!(
            choose_x(bar, &[rect(0, 400)], 200, 0, None, 8, Placement::Left),
            Some(408)
        );
        let vertical = RECT {
            left: 0,
            right: 48,
            top: 0,
            bottom: 1000,
        };
        assert_eq!(
            choose_x(vertical, &[], 200, 0, None, 8, Placement::Left),
            None
        );
    }

    #[test]
    fn null_tree_nodes_are_distinct_from_provider_failures() {
        assert!(optional_element(Err(windows::core::Error::empty()))
            .unwrap()
            .is_none());
        assert!(optional_element(Err(windows::core::Error::from_hresult(
            windows::Win32::Foundation::E_POINTER
        )))
        .is_err());
    }

    #[test]
    fn probe_rejects_failed_stale_and_wrong_taskbar_snapshots_then_recovers() {
        let (requests, _incoming) = mpsc::sync_channel(1);
        let (outgoing, results) = mpsc::channel();
        let request = Request {
            taskbar: 1,
            widget: 2,
            rect: rect(0, 1000),
        };
        let bar = HWND(std::ptr::without_provenance_mut(1));
        let widget = HWND(std::ptr::without_provenance_mut(2));
        let mut probe = OccupancyProbe {
            events: TaskbarEvents::new(HWND::default()),
            requests,
            results,
            pending: false,
            last_request: Some(Instant::now()),
            snapshot: None,
            refresh: false,
        };
        let snapshot = |request, started, occupied| Snapshot {
            request,
            started,
            occupied,
        };
        outgoing
            .send(snapshot(
                request,
                Instant::now(),
                Err("provider failed".to_string()),
            ))
            .unwrap();
        assert!(probe.occupied(bar, widget, request.rect).is_none());
        outgoing
            .send(snapshot(
                request,
                Instant::now() - Duration::from_secs(4),
                Ok(vec![rect(0, 100)]),
            ))
            .unwrap();
        assert!(probe.occupied(bar, widget, request.rect).is_none());
        outgoing
            .send(snapshot(
                Request {
                    taskbar: 3,
                    ..request
                },
                Instant::now(),
                Ok(vec![rect(0, 100)]),
            ))
            .unwrap();
        assert!(probe.occupied(bar, widget, request.rect).is_none());
        outgoing
            .send(snapshot(request, Instant::now(), Ok(vec![rect(0, 100)])))
            .unwrap();
        assert_eq!(
            probe.occupied(bar, widget, request.rect),
            Some([rect(0, 100)].as_slice())
        );
        assert!(probe.occupied(bar, widget, rect(-1000, 0)).is_none());
    }

    #[test]
    fn native_slots_follow_direct_widget_bounds_and_ignore_owned_popups() {
        use windows::core::w;
        use windows::Win32::Foundation::HINSTANCE;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SetWindowPos, ShowWindow, HMENU, SWP_NOACTIVATE,
            SWP_NOZORDER, SW_HIDE, SW_SHOWNOACTIVATE, WINDOW_STYLE, WS_CHILD, WS_EX_NOACTIVATE,
            WS_POPUP, WS_VISIBLE,
        };

        struct Windows(Vec<HWND>);
        impl Windows {
            fn create(&mut self, parent: HWND, style: WINDOW_STYLE, width: i32) -> HWND {
                // SAFETY: STATIC is built in; the test thread owns every window
                // and destroys them in reverse creation order below.
                let hwnd = unsafe {
                    CreateWindowExW(
                        WS_EX_NOACTIVATE,
                        w!("STATIC"),
                        w!("native slot test"),
                        style,
                        0,
                        0,
                        width,
                        48,
                        parent,
                        HMENU::default(),
                        HINSTANCE::default(),
                        None,
                    )
                }
                .unwrap();
                self.0.push(hwnd);
                hwnd
            }
        }
        impl Drop for Windows {
            fn drop(&mut self) {
                for hwnd in self.0.iter().rev() {
                    // SAFETY: Each handle belongs to this test thread and is
                    // destroyed before its parent/owner.
                    unsafe { DestroyWindow(*hwnd) }.unwrap();
                }
            }
        }
        let mut windows = Windows(Vec::new());
        let bar = windows.create(HWND::default(), WS_POPUP | WS_VISIBLE, 1000);
        let widget = windows.create(bar, WS_CHILD | WS_VISIBLE, 224);
        let other = windows.create(bar, WS_CHILD | WS_VISIBLE, 285);
        let popup = windows.create(bar, WS_POPUP | WS_VISIBLE, 600);
        let _popup_child = windows.create(popup, WS_CHILD | WS_VISIBLE, 600);
        let bounds = taskbar::window_rect(bar).unwrap();
        let measure = || {
            let mut occupied = Vec::new();
            native_tools(bar, widget, bounds, &mut occupied).unwrap();
            occupied
        };
        for show in [SW_HIDE, SW_SHOWNOACTIVATE, SW_HIDE] {
            // SAFETY: The test owns this non-activating popup.
            let was_visible = unsafe { ShowWindow(popup, show) }.as_bool();
            assert_eq!(was_visible, show != SW_SHOWNOACTIVATE);
            let occupied = measure();
            assert_eq!(occupied, [taskbar::window_rect(other).unwrap()]);
            assert_eq!(
                choose_x(
                    bounds,
                    &occupied,
                    224,
                    bounds.left,
                    None,
                    8,
                    Placement::Left
                ),
                Some(bounds.left + 293)
            );
        }
        // Real resizing must immediately change the reserved slot.
        // SAFETY: The test owns the child; no activation or z-order changes.
        unsafe {
            SetWindowPos(
                other,
                HWND::default(),
                0,
                0,
                150,
                48,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        }
        .unwrap();
        assert_eq!(measure(), [taskbar::window_rect(other).unwrap()]);
        assert_eq!(
            choose_x(
                bounds,
                &measure(),
                224,
                bounds.left,
                None,
                8,
                Placement::Left
            ),
            Some(bounds.left + 158)
        );
        // A genuinely hidden widget no longer reserves space.
        // SAFETY: The test owns the child.
        assert!(unsafe { ShowWindow(other, SW_HIDE) }.as_bool());
        assert!(measure().is_empty());
    }

    #[test]
    fn taskbar_events_filter_unrelated_windows_and_coalesce_bursts() {
        use windows::core::w;
        use windows::Win32::Foundation::HINSTANCE;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, PeekMessageW, HMENU, MSG, PM_REMOVE, WINDOW_EX_STYLE,
            WS_CHILD, WS_POPUP,
        };

        struct TestWindow(HWND);
        impl TestWindow {
            fn new(parent: HWND) -> Self {
                Self::with_style(
                    parent,
                    if parent.is_invalid() {
                        WS_POPUP
                    } else {
                        WS_CHILD
                    },
                )
            }

            fn with_style(
                parent: HWND,
                style: windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE,
            ) -> Self {
                // SAFETY: STATIC is a built-in window class. Test windows are
                // hidden, owned by this thread, and destroyed below.
                Self(unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        w!("STATIC"),
                        w!("placement test"),
                        style,
                        0,
                        0,
                        100,
                        40,
                        parent,
                        HMENU::default(),
                        HINSTANCE::default(),
                        None,
                    )
                    .unwrap()
                })
            }
        }
        impl Drop for TestWindow {
            fn drop(&mut self) {
                // SAFETY: This value owns a window on the current test thread.
                unsafe { DestroyWindow(self.0) }.unwrap();
            }
        }
        let controller = TestWindow::new(HWND::default());
        let bar = TestWindow::new(HWND::default());
        let widget = TestWindow::new(bar.0);
        let other = TestWindow::new(bar.0);
        let unrelated = TestWindow::new(HWND::default());
        let popup = TestWindow::with_style(bar.0, WS_POPUP);
        let popup_child = TestWindow::new(popup.0);
        let widget_child = TestWindow::new(widget.0);
        let other_child = TestWindow::new(other.0);
        assert!(is_taskbar_element(bar.0, widget.0, other.0));
        assert!(is_taskbar_element(bar.0, widget.0, other_child.0));
        assert!(is_taskbar_element(bar.0, widget.0, HWND::default()));
        assert!(!is_taskbar_element(bar.0, widget.0, popup.0));
        assert!(!is_taskbar_element(bar.0, widget.0, popup_child.0));
        assert!(!is_taskbar_element(bar.0, widget.0, widget_child.0));
        assert!(!is_taskbar_element(bar.0, widget.0, unrelated.0));
        let events = TaskbarEvents::new(controller.0);
        assert!(!events.0.is_invalid());
        events.watch(bar.0, widget.0);
        let notify = |hwnd, event| {
            // SAFETY: Exercise the callback on its installing thread, using
            // only test-owned handles and no application state.
            unsafe { taskbar_event(events.0, event, hwnd, 0, 0, 0, 0) };
        };
        let take_message = || {
            let mut msg = MSG::default();
            // SAFETY: Only remove our notification from the test window's queue.
            unsafe {
                PeekMessageW(
                    &mut msg,
                    controller.0,
                    WM_TASKBAR_LAYOUT_CHANGED,
                    WM_TASKBAR_LAYOUT_CHANGED,
                    PM_REMOVE,
                )
            }
            .as_bool()
        };
        notify(widget.0, EVENT_OBJECT_LOCATIONCHANGE);
        notify(unrelated.0, EVENT_OBJECT_HIDE);
        notify(popup.0, EVENT_OBJECT_SHOW);
        notify(popup_child.0, EVENT_OBJECT_LOCATIONCHANGE);
        assert!(!take_message());
        for event in [
            EVENT_OBJECT_HIDE,
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_LOCATIONCHANGE,
        ] {
            notify(other.0, event);
        }
        assert!(take_message());
        assert!(!take_message());
        EVENT_TARGET.set(EventTarget {
            posted: false,
            ..EVENT_TARGET.get()
        });
        notify(bar.0, EVENT_OBJECT_REORDER);
        assert!(take_message());
        drop(events);
        assert_eq!(EVENT_TARGET.get().controller, 0);
    }

    #[test]
    fn event_refresh_is_throttled_and_survives_an_inflight_scan() {
        let (requests, incoming) = mpsc::sync_channel(1);
        let (outgoing, results) = mpsc::channel();
        let request = Request {
            taskbar: 1,
            widget: 2,
            rect: rect(0, 1000),
        };
        let snapshot = || Snapshot {
            request,
            started: Instant::now(),
            occupied: Ok(vec![rect(900, 1000)]),
        };
        let mut probe = OccupancyProbe {
            events: TaskbarEvents::new(HWND::default()),
            requests,
            results,
            pending: false,
            last_request: Some(Instant::now()),
            snapshot: Some(snapshot()),
            refresh: false,
        };
        let bar = HWND(std::ptr::without_provenance_mut(1));
        let widget = HWND(std::ptr::without_provenance_mut(2));
        probe.invalidate();
        probe.occupied(bar, widget, request.rect);
        assert!(incoming.try_recv().is_err()); // Rate-limited, not forgotten.
        assert!(probe.refresh);
        probe.last_request = Some(Instant::now() - Duration::from_millis(150));
        probe.occupied(bar, widget, request.rect);
        assert_eq!(incoming.try_recv().unwrap(), request);
        assert!(probe.pending);
        assert!(!probe.refresh);

        probe.invalidate(); // A second event arrives before the scan finishes.
        probe.last_request = Some(Instant::now() - Duration::from_millis(150));
        probe.occupied(bar, widget, request.rect);
        assert!(incoming.try_recv().is_err());
        outgoing.send(snapshot()).unwrap();
        probe.occupied(bar, widget, request.rect);
        assert_eq!(incoming.try_recv().unwrap(), request);
        assert!(!probe.refresh);

        outgoing.send(snapshot()).unwrap();
        probe.occupied(bar, widget, request.rect);
        assert!(incoming.try_recv().is_err()); // Idle fallback is not high-frequency.
    }

    #[test]
    #[ignore = "read-only smoke test requiring a running Explorer taskbar"]
    fn live_taskbar_occupancy() {
        let bar = taskbar::find_taskbars()
            .into_iter()
            .next()
            .expect("Explorer taskbar");
        // SAFETY: Read-only lookup of our optional, already-running child window.
        let widget = unsafe {
            FindWindowExW(
                bar.hwnd,
                HWND::default(),
                windows::core::w!("NetSpeedWidgetTaskbar"),
                windows::core::PCWSTR::null(),
            )
        }
        .unwrap_or(HWND(-1_isize as *mut _));
        let mut probe = OccupancyProbe::new(HWND::default());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(rects) = probe.occupied(bar.hwnd, widget, bar.rect) {
                eprintln!("Taskbar {:?}; occupied: {rects:?}", bar.rect);
                eprintln!(
                    "Left placement for a 224px widget: {:?}",
                    choose_x(
                        bar.rect,
                        rects,
                        224,
                        bar.rect.left,
                        None,
                        8,
                        Placement::Left
                    )
                );
                assert!(!rects.is_empty());
                break;
            }
            assert!(
                Instant::now() < deadline,
                "no usable occupancy snapshot: {:?}",
                probe.snapshot.as_ref().map(|s| &s.occupied)
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
