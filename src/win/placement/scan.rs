//! Off-thread taskbar occupancy scans through UI Automation and native children.
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetParent, IsChild, IsWindowVisible, PostMessageW,
};

use super::{
    overlaps, EventTarget, TaskbarEvents, EVENT_TARGET, LAYOUT_REFRESH_MS, WM_TASKBAR_LAYOUT_READY,
};
use crate::win::taskbar;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Request {
    pub(crate) taskbar: isize,
    pub(crate) widget: isize,
    pub(crate) rect: RECT,
}

pub(crate) struct Snapshot {
    pub(crate) request: Request,
    pub(crate) started: Instant,
    pub(crate) occupied: Result<Vec<RECT>, String>,
}

/// One worker, at most one outstanding scan, and no waits on the UI thread.
pub struct OccupancyProbe {
    pub(crate) events: TaskbarEvents,
    pub(crate) requests: SyncSender<Request>,
    pub(crate) results: Receiver<Snapshot>,
    pub(crate) pending: bool,
    pub(crate) last_request: Option<Instant>,
    pub(crate) snapshot: Option<Snapshot>,
    pub(crate) refresh: bool,
}

impl OccupancyProbe {
    pub fn new(controller: HWND) -> Self {
        let events = TaskbarEvents::new(controller);
        let controller = controller.0 as isize;
        let (requests, incoming) = mpsc::sync_channel::<Request>(1);
        let (outgoing, results) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("taskbar-layout".to_string())
            .spawn(move || {
                // COM objects are created, used and released on this thread.
                if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
                    crate::logger::warning("placement", "could not initialize taskbar accessibility; widget will remain tray-only");
                    return;
                }
                {
                    let automation: windows::core::Result<IUIAutomation> =
                        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) };
                    if let Ok(automation) = automation {
                        let mut failed = false;
                        while let Ok(request) = incoming.recv() {
                            let started = Instant::now();
                            let occupied = scan(&automation, request).map_err(|err| err.to_string());
                            if let Err(err) = &occupied {
                                if !failed {
                                    crate::logger::warning("placement", &format!("taskbar layout unavailable: {err}; keeping tray icon only"));
                                }
                            } else if failed {
                                crate::logger::info("placement", "taskbar layout is available again");
                            }
                            failed = occupied.is_err();
                            if outgoing
                                .send(Snapshot {
                                    request,
                                    started,
                                    occupied,
                                })
                                .is_err()
                            {
                                break;
                            }
                            if controller != 0 {
                                // SAFETY: Only a notification is posted; the UI
                                // owns the window and drains the result channel.
                                if unsafe { PostMessageW(HWND(controller as *mut _), WM_TASKBAR_LAYOUT_READY, WPARAM(0), LPARAM(0)) }.is_err() {
                                    crate::logger::warning("placement", "could not notify controller of taskbar scan; using timer fallback");
                                }
                            }
                        }
                    } else {
                        crate::logger::warning("placement", "could not create taskbar accessibility client; widget will remain tray-only");
                    }
                }
                unsafe { CoUninitialize() };
            });
        if let Err(err) = spawned {
            crate::logger::warning(
                "placement",
                &format!("could not start taskbar layout worker: {err}"),
            );
        }
        Self {
            events,
            requests,
            results,
            pending: false,
            last_request: None,
            snapshot: None,
            refresh: false,
        }
    }

    /// Coalesces native event bursts, including changes arriving during a scan.
    pub fn invalidate(&mut self) {
        EVENT_TARGET.set(EventTarget {
            posted: false,
            ..EVENT_TARGET.get()
        });
        self.refresh = true;
    }

    /// Unknown, failed or stale layouts are not treated as empty space.
    pub fn occupied(&mut self, bar: HWND, widget: HWND, rect: RECT) -> Option<&[RECT]> {
        self.events.watch(bar, widget);
        let request = Request {
            taskbar: bar.0 as isize,
            widget: widget.0 as isize,
            rect,
        };
        while let Ok(snapshot) = self.results.try_recv() {
            self.pending = false;
            self.snapshot = Some(snapshot);
        }
        let changed = self.snapshot.as_ref().is_none_or(|s| s.request != request);
        let interval = if self.refresh {
            Duration::from_millis(u64::from(LAYOUT_REFRESH_MS))
        } else {
            Duration::from_secs(1)
        };
        if !self.pending && (changed || self.last_request.is_none_or(|t| t.elapsed() >= interval)) {
            if self.requests.try_send(request).is_ok() {
                self.pending = true;
                self.refresh = false;
            }
            self.last_request = Some(Instant::now());
        }
        self.snapshot
            .as_ref()
            .filter(|s| s.request == request && s.started.elapsed() < Duration::from_secs(3))?
            .occupied
            .as_deref()
            .ok()
    }
}

pub(crate) fn scan(
    automation: &IUIAutomation,
    request: Request,
) -> windows::core::Result<Vec<RECT>> {
    unsafe {
        let bar = HWND(request.taskbar as *mut _);
        let root = automation.ElementFromHandle(bar)?;
        let walker = automation.ControlViewWalker()?;
        let mut occupied = Vec::new();
        let mut budget = 2048;
        walk(&walker, &root, request, &mut occupied, &mut budget, 0)?;
        // No exposed controls means the provider is unavailable/unsupported,
        // not that the entire taskbar is safe to cover.
        if occupied.is_empty() {
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_FAIL,
                "Taskbar exposes no occupied controls",
            ));
        }
        native_tools(
            bar,
            HWND(request.widget as *mut _),
            request.rect,
            &mut occupied,
        )?;
        if taskbar::taskbar_rect(bar) != Some(request.rect) {
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_FAIL,
                "Taskbar moved during layout scan",
            ));
        }
        Ok(occupied)
    }
}

pub(crate) unsafe fn walk(
    walker: &IUIAutomationTreeWalker,
    parent: &IUIAutomationElement,
    request: Request,
    occupied: &mut Vec<RECT>,
    budget: &mut usize,
    depth: usize,
) -> windows::core::Result<()> {
    if depth > 32 || *budget == 0 {
        return Err(windows::core::Error::new(
            windows::Win32::Foundation::E_FAIL,
            "Taskbar accessibility tree exceeds scan limits",
        ));
    }
    // UIA reports a null child/sibling as an error at the end of a branch.
    // SAFETY: The caller keeps the UIA walker and parent on the initialized COM
    // thread. Returned elements remain owned COM references during recursion.
    let mut child = optional_element(unsafe { walker.GetFirstChildElement(parent) })?;
    while let Some(element) = child {
        if *budget == 0 {
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_FAIL,
                "Taskbar accessibility tree exceeds scan limits",
            ));
        }
        *budget -= 1;
        // SAFETY: element is a live UIA reference on this COM thread.
        let handle = unsafe { element.CurrentNativeWindowHandle() }?;
        let bar = HWND(request.taskbar as *mut _);
        // UIA can attach owned popup windows to the taskbar's accessibility
        // tree even though they are not embedded taskbar children.
        if is_taskbar_element(bar, HWND(request.widget as *mut _), handle) {
            // SAFETY: element remains a live UIA reference on this COM thread.
            let kind = unsafe { element.CurrentControlType() }?;
            if is_popup_control(kind) {
                // Skip the entire transient subtree, including handle-less items.
                // SAFETY: walker and element are live on this COM thread.
                child = optional_element(unsafe { walker.GetNextSiblingElement(&element) })?;
                continue;
            }
            // Container rectangles often span the whole taskbar. Only reserve
            // actual controls, not the XAML host or task-list background.
            if [
                UIA_ButtonControlTypeId,
                UIA_CheckBoxControlTypeId,
                UIA_RadioButtonControlTypeId,
                UIA_ListItemControlTypeId,
                UIA_HyperlinkControlTypeId,
                UIA_EditControlTypeId,
                UIA_SliderControlTypeId,
                UIA_TextControlTypeId,
                UIA_ImageControlTypeId,
                UIA_SplitButtonControlTypeId,
            ]
            .contains(&kind)
            {
                // SAFETY: element remains a live UIA reference on this COM thread.
                let rect = unsafe { element.CurrentBoundingRectangle() }?;
                // IsOffscreen may reflect occlusion by Start or a flyout. Native
                // child visibility is independent of those temporary overlays.
                // SAFETY: These queries use the same live element/window.
                let visible = if handle.is_invalid() {
                    !unsafe { element.CurrentIsOffscreen() }?.as_bool()
                } else {
                    unsafe { IsWindowVisible(handle) }.as_bool()
                };
                if visible && is_taskbar_rect(rect, request.rect) {
                    occupied.push(rect);
                }
            }
            // Do not prune offscreen containers: providers can mark a host
            // occluded while its embedded taskbar controls remain in place.
            // SAFETY: Recursion uses the same COM thread and live references.
            unsafe { walk(walker, &element, request, occupied, budget, depth + 1) }?;
        }
        // SAFETY: walker and element are live on the initialized COM thread.
        child = optional_element(unsafe { walker.GetNextSiblingElement(&element) })?;
    }
    Ok(())
}

pub(crate) fn is_taskbar_element(bar: HWND, widget: HWND, handle: HWND) -> bool {
    if handle.is_invalid() {
        return true; // XAML controls often have no native window of their own.
    }
    // SAFETY: IsChild accepts handles from UIA and returns false for stale ones.
    handle != widget
        && !unsafe { IsChild(widget, handle) }.as_bool()
        && (handle == bar || unsafe { IsChild(bar, handle) }.as_bool())
}

pub(crate) fn is_popup_control(kind: UIA_CONTROLTYPE_ID) -> bool {
    [
        UIA_MenuControlTypeId,
        UIA_MenuItemControlTypeId,
        UIA_ToolTipControlTypeId,
        UIA_WindowControlTypeId,
    ]
    .contains(&kind)
}

pub(crate) fn is_taskbar_rect(rect: RECT, bar: RECT) -> bool {
    // Overlapping the taskbar is not enough: flyouts and previews can extend
    // into it without taking a slot in its horizontal layout.
    overlaps(rect, bar) && rect.top >= bar.top && rect.bottom <= bar.bottom
}

pub(crate) fn optional_element(
    result: windows::core::Result<IUIAutomationElement>,
) -> windows::core::Result<Option<IUIAutomationElement>> {
    match result {
        Ok(element) => Ok(Some(element)),
        // windows-rs 0.58 maps a successful null COM pointer to Error::empty()
        // (S_OK), not E_POINTER. Real provider failures must abort the scan.
        Err(err) if err.code() == windows::Win32::Foundation::S_OK => Ok(None),
        Err(err) => Err(err),
    }
}

/// Third-party child windows may not implement UIA. Reserve their full bounds,
/// but don't mistake Explorer's full-width host windows for occupied controls.
pub(crate) fn native_tools(
    bar: HWND,
    widget: HWND,
    bar_rect: RECT,
    occupied: &mut Vec<RECT>,
) -> windows::core::Result<()> {
    let mut after = HWND::default();
    // EnumChildWindows can omit embedded widgets on customized Explorer taskbars
    // even while FindWindowEx reports their live, visible child windows. Walk the
    // direct siblings instead; nested host windows are handled by UIA above.
    for _ in 0..2048 {
        // SAFETY: Only window handles are queried, with no cross-process pointers
        // or synchronous messages. Null class/title match every direct child.
        let hwnd = match unsafe {
            FindWindowExW(
                bar,
                after,
                windows::core::PCWSTR::null(),
                windows::core::PCWSTR::null(),
            )
        } {
            Ok(hwnd) => hwnd,
            // No next child is normal; FindWindowEx need not set last-error.
            Err(_) => return Ok(()),
        };
        after = hwnd;
        if hwnd != widget
            // SAFETY: These queries accept live or stale handles from lookup.
            && unsafe { GetParent(hwnd) }.is_ok_and(|parent| parent == bar)
            && unsafe { IsChild(bar, hwnd) }.as_bool()
            && unsafe { IsWindowVisible(hwnd) }.as_bool()
        {
            let class = taskbar::class_name(hwnd);
            if !matches!(
                class.as_str(),
                "ReBarWindow32"
                    | "MSTaskSwWClass"
                    | "MSTaskListWClass"
                    | "Windows.UI.Composition.DesktopWindowContentBridge"
                    | "Windows.UI.Input.InputSite.WindowClass"
                    | "WorkerW"
            ) {
                if let Some(rect) = taskbar::window_rect(hwnd) {
                    if is_taskbar_rect(rect, bar_rect) {
                        occupied.push(rect);
                    }
                }
            }
        }
    }
    Err(windows::core::Error::new(
        windows::Win32::Foundation::E_FAIL,
        "Taskbar child windows exceed scan limits",
    ))
}
