//! WinEvent hook that coalesces taskbar layout changes into posted messages.
use std::cell::Cell;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    IsChild, PostMessageW, EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE,
    EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_REORDER, EVENT_OBJECT_SHOW, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS,
};

use super::WM_TASKBAR_LAYOUT_CHANGED;

#[derive(Clone, Copy, Default)]
pub(crate) struct EventTarget {
    pub(crate) controller: isize,
    pub(crate) taskbar: isize,
    pub(crate) widget: isize,
    pub(crate) posted: bool,
}

thread_local! {
    // Out-of-context WinEvent callbacks run on the installing UI thread. They
    // never acquire application locks or query accessibility providers.
    pub(crate) static EVENT_TARGET: Cell<EventTarget> = Cell::new(EventTarget::default());
}

pub(crate) struct TaskbarEvents(pub(crate) HWINEVENTHOOK);

impl TaskbarEvents {
    pub(crate) fn new(controller: HWND) -> Self {
        if controller.is_invalid() {
            return Self(HWINEVENTHOOK::default());
        }
        EVENT_TARGET.set(EventTarget {
            controller: controller.0 as isize,
            ..EventTarget::default()
        });
        // SAFETY: The callback has the required ABI and outlives the hook. This
        // UI thread pumps messages until the hook is unregistered in Drop.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_CREATE,
                EVENT_OBJECT_LOCATIONCHANGE,
                None,
                Some(taskbar_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        if hook.is_invalid() {
            crate::logger::warning(
                "placement",
                "taskbar event hook unavailable; using layout polling",
            );
        }
        Self(hook)
    }

    pub(crate) fn watch(&self, taskbar: HWND, widget: HWND) {
        if !self.0.is_invalid() {
            EVENT_TARGET.set(EventTarget {
                taskbar: taskbar.0 as isize,
                widget: widget.0 as isize,
                ..EVENT_TARGET.get()
            });
        }
    }
}

impl Drop for TaskbarEvents {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            EVENT_TARGET.set(EventTarget::default());
            // SAFETY: This is the hook owned by this value, on its installing thread.
            if !unsafe { UnhookWinEvent(self.0) }.as_bool() {
                crate::logger::warning("placement", "could not remove taskbar event hook");
            }
        }
    }
}

pub(crate) unsafe extern "system" fn taskbar_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    if !matches!(
        event,
        EVENT_OBJECT_CREATE
            | EVENT_OBJECT_DESTROY
            | EVENT_OBJECT_SHOW
            | EVENT_OBJECT_HIDE
            | EVENT_OBJECT_REORDER
            | EVENT_OBJECT_LOCATIONCHANGE
    ) || hwnd.is_invalid()
    {
        return;
    }
    let target = EVENT_TARGET.get();
    if target.controller == 0
        || target.taskbar == 0
        || target.posted
        || hwnd.0 as isize == target.widget
    {
        return;
    }
    let taskbar = HWND(target.taskbar as *mut _);
    // SAFETY: IsChild accepts window handles from event delivery and safely
    // returns false if a window has already been destroyed.
    if hwnd == taskbar || unsafe { IsChild(taskbar, hwnd) }.as_bool() {
        // SAFETY: Posting does not invoke application code or dereference state.
        if unsafe {
            PostMessageW(
                HWND(target.controller as *mut _),
                WM_TASKBAR_LAYOUT_CHANGED,
                WPARAM(0),
                LPARAM(0),
            )
        }
        .is_ok()
        {
            EVENT_TARGET.set(EventTarget {
                posted: true,
                ..target
            });
        }
    }
}
