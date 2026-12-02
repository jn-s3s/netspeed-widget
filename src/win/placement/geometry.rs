//! Gap geometry: which x positions fit the widget in the taskbar.
use windows::Win32::Foundation::RECT;

use crate::config::Placement;

pub(crate) fn overlaps(a: RECT, b: RECT) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

/// Choose the gap closest to the preferred coordinate. Tray placement keeps a
/// safe current position only while its anchor is blocked; left placement always
/// returns toward the left edge. Half-open occupied intervals allow an exact fit.
pub fn choose_x(
    bar: RECT,
    occupied: &[RECT],
    width: i32,
    preferred: i32,
    current: Option<i32>,
    margin: i32,
    placement: Placement,
) -> Option<i32> {
    if width <= 0 || bar.bottom - bar.top > bar.right - bar.left {
        return None; // Vertical taskbars are not supported by this widget.
    }
    let left = bar.left + margin;
    let right = bar.right - margin;
    let mut spans: Vec<_> = occupied
        .iter()
        .filter(|r| overlaps(**r, bar))
        .map(|r| ((r.left - margin).max(left), (r.right + margin).min(right)))
        .filter(|(l, r)| l < r)
        .collect();
    spans.sort_unstable();
    let mut gaps = Vec::new();
    let mut start = left;
    for (l, r) in spans {
        if l - start >= width {
            gaps.push((start, l - width));
        }
        start = start.max(r);
    }
    if right - start >= width {
        gaps.push((start, right - width));
    }
    if placement == Placement::Tray {
        if gaps.iter().any(|(l, r)| preferred >= *l && preferred <= *r) {
            return Some(preferred);
        }
        if let Some(x) = current.filter(|x| gaps.iter().any(|(l, r)| x >= l && x <= r)) {
            return Some(x);
        }
    }
    gaps.iter()
        .map(|(l, r)| preferred.clamp(*l, *r))
        .min_by_key(|x| (i64::from(*x) - i64::from(preferred)).abs())
}
