# NetSpeed Widget

A native Windows taskbar widget that shows live download/upload speed, latency,
a rolling traffic graph, and optional system resource meters for CPU, memory,
disk activity and storage space.

[![CI](https://github.com/jn-s3s/netspeed-widget/actions/workflows/ci.yml/badge.svg)](https://github.com/jn-s3s/netspeed-widget/actions/workflows/ci.yml)
[![Release](https://github.com/jn-s3s/netspeed-widget/actions/workflows/release.yml/badge.svg)](https://github.com/jn-s3s/netspeed-widget/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

![NetSpeed Widget showing live speeds, a traffic graph and system resource meters in the Windows taskbar](screenshots/taskbar-widget.svg)

## Run

Download and run the Windows x64 or ARM64 `.exe` release matching your machine.
It needs no installer or additional runtime. Releases also include a ZIP with
the executable, README and license for each architecture.

For source builds, install Rust through rustup and the Visual Studio C++ build
tools, including the Windows SDK. Run this from the repository folder; rustup
uses the MSVC toolchain pinned in `rust-toolchain.toml`:

```powershell
cargo run --locked
```

## Controls

- Choose automatic placement under **Taskbar** in the context menu. The widget cannot be dragged.
- Hover for live traffic, probe details, session totals, the last speedtest, and system resource and drive storage summaries when resource meters are enabled.
- Click (or double-click) to open or close Network details. The panel has a
  larger graph, Run speedtest, Settings, Export CSV and Close buttons; Tab
  navigates controls and Escape dismisses it. Clicking elsewhere dismisses the
  panel too. The hover tip is click-through and dismisses on click, so it never
  blocks these clicks.
- Start a manual speedtest with Run speedtest in the Network details panel.
- Right-click the widget or tray icon to open **Network details**, **Show widget** or **Quit**.
  **Appearance** contains layout, units, theme, background, graph, graph window, visual effects and resource meters (with individual toggles for CPU, memory, disk activity and storage space).
  **Taskbar** contains placement and, when multiple taskbars are available, **Display**.
  **Preferences** contains startup, the visibility shortcut, the latency probe target, the speedtest server, notifications, self-updates and **Check for updates…**. When a newer GitHub release is available, a release link also appears in the root menu and Network details, together with **Download and install** (which stages the matching x64/ARM64 executable and offers **Restart to apply**) when **Offer self-updates** is on. The Network details panel's
  **Settings** button opens this menu even when the widget has no room to appear.
- Ctrl+Shift+Alt+N toggles visibility. Change it under **Preferences → Change visibility shortcut…**.
- Click the tray icon to show or hide the widget.

Settings are stored in `%APPDATA%\NetSpeedWidget\config.json`. The log is
`log.txt` in the same folder; it rotates before a write would exceed 2 MB and
keeps two backups. The persistent traffic history is `history.json` in the same
folder (90 days of daily totals plus the last 50 speedtests). Settings are
cached, so quit the app before editing the files.
Missing or mistyped fields use defaults. If the whole file is unreadable or
invalid JSON, the app uses defaults and refuses to save changes until it can
read the file again.

Show/Hide controls your visibility preference. Automatic placement can hide the
widget temporarily when no safe space is available. The Default theme appears
as Follow Windows (transparent). It adapts its foreground to the taskbar's
light or dark setting and has no background or border, even on hover. Turn on
**Appearance → Subtle background** for more separation. The setting is disabled
for other themes, but its saved value is kept. Windows high-contrast colors
override every theme.

## Start with Windows

Enable **Preferences → Start with Windows** in the widget or tray context menu to launch at
sign-in for your Windows account. It is off by default and needs no administrator
access, service or scheduled task. Startup uses normal launch behavior, including
your saved Show widget preference (hide it to start tray-only).

The app stores the quoted executable path as `NetSpeedWidget` under
`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`. Disabling the option
removes only that Run value. The checkmark is read from the registry whenever
the menu opens, including Windows Startup Apps / Task Manager approval state.
If Windows disables the entry, enabling it here clears that disabled state.

- After moving or renaming the executable, enable the option again from its new
  location. The old registration appears unchecked and is replaced when enabled.
- All copies share one per-user startup entry; enabling another copy replaces
  the previous path. For portable or removable-drive usage, leave it disabled
  unless that path will be available at sign-in. Quit other copies before launching.
- If registry permissions or policy block an update, the app displays an error
  and records it in the rolling log. Failed approval updates restore the prior
  Run value; any failure to restore it is also reported. Organization policy can
  still prevent startup independently of this registration.

## Display

The live display uses neutral, semibold values with fixed digit cells and separate
unit columns. During normal operation, down arrows are cyan and up arrows are
lavender. Warnings turn all readout text amber; failed probes turn it red. Graph
colors stay unchanged. Fonts, spacing and placement gaps scale with the selected
taskbar's DPI.

Choose **Appearance → Layout** from the context menu:

| Layout             | Contents                                                               |
| ------------------ | ---------------------------------------------------------------------- |
| Compact            | Stacked live download/upload, probe status, optional resource meters   |
| Balanced (default) | Stacked speeds, optional graph, probe status, optional resource meters |
| Single line        | Both speeds and probe status in one row                                |

Width is measured from the selected font and DPI, with fixed space reserved for
all supported rate values, units, status labels and active resource meters.
Balanced also shows the numeric latency below `SLOW`.

Taskbars shorter than 34 logical pixels use Single line to preserve readability.
Auto-fit crowded taskbars, enabled by default, lets automatic placement switch
Balanced to Compact before falling back to the tray. Density changes settle for
two seconds; expansion also requires extra free-space margin. Numeric updates and
hovering never change the widget's width.

**Appearance → Show traffic graph** requires Balanced and is disabled with an explanation
when the selected layout or current taskbar size cannot show it. Its saved value is retained;
the Network details graph remains available in every layout.

**Appearance → Animate error indicator** is enabled by default and pulses failed-probe text between two
opaque red shades. Turn it off for steady red text. The pulse also stops while
the widget is hidden, when Windows animations are disabled, or in high contrast.
High contrast uses the system text color for all readouts.

**Appearance → Resource meters** adds full-height vertical gauges to the right of
the latency readout in Balanced and Compact layouts, separated from the network
group by a subtle vertical divider. Enable **Show resource meters** to display
the group, then toggle **CPU usage** (`CPU`), **Memory usage** (`RAM`),
**Disk activity (I/O)** (`DSK`) and **Disk storage space** (`SSD`) individually.
Each active gauge reserves a fixed column with a vertical fill bar, a live
percentage on the top row, and its three-letter label on the bottom row.

Below 75%, `CPU` uses the download cyan accent, `RAM` uses upload lavender,
`DSK` uses healthy green, and `SSD` uses muted foreground gray. Any gauge at
75% or above turns warning amber, and 90% or above turns alert red, whatever
the network status. During probe warnings and failures only the network readouts
take the uniform alert color (the system text color in high contrast), while
resource meters keep their utilization colors. The submenu is disabled
with an explanation when Single line is selected or when a short taskbar forces
Single line, while keeping your saved selections.

Under **Appearance → Units**, choose decimal bits (Kbps/Mbps/Gbps) or bytes (kB/s/MB/s/GB/s).
Prefixes adapt with hysteresis to avoid boundary flicker. Zero traffic is shown
as `0`; a missing or stale sample is `—`. Very small
nonzero readings use `<0.01` in the displayed unit. Traffic samples more than
three seconds old are treated as unavailable. Displayed rates are smoothed;
zero traffic resets the readout to zero immediately.

The graph shows a configurable time window (30 seconds, 1, 2 or 5 minutes,
chosen under **Appearance → Graph window**) with a shared automatic download/
upload scale. It uses thin lines without a grid or border; Shade download area
adds a 30%-opacity download-colored fill and is disabled in high contrast.
At idle or very low download rates, there is little area to shade, so the
difference can still be small. Per-pixel peaks preserve brief bursts,
missing intervals leave gaps, and scale decay follows sample time, not repaints.
Graph height shows relative activity, not connection-capacity utilization.

Network details includes recent peaks for the selected window, session totals,
a persistent history summary (today, yesterday, last 7 days and the saved
speedtest count), and the last measured speedtest's age, provider and server,
when available. Passive estimates are shown separately from saved measurements.
**Export CSV** writes the whole persistent history (daily totals and the
speedtest log) to a file you choose. The native,
read-only details text can be focused, scrolled and copied with the keyboard.

## Taskbar integration

The widget is a non-activating child window embedded in Explorer's taskbar. It follows the
taskbar's visibility and stacking instead of repeatedly raising a floating
topmost window. It does not reserve taskbar space or change the taskbar's styles.
Only the widget's rectangle receives its clicks.

For placement, choose Prefer left side or Next to the notification area.
Both react to taskbar layout notifications, with polling about once per second
as a fallback for controls that do not send notifications. Prefer left side moves
back to the leftmost available gap when other controls shrink or disappear.
Next to the notification area returns to its anchor, with a DPI-scaled gap, when
space allows; while the anchor is blocked, it keeps a safe current position.
In either mode, the widget moves as soon as a usable layout scan completes,
without an additional movement delay. Event-driven scans are rate-limited to
one every 32 ms; detection speed still depends on the accessibility provider.
It waits one second before temporarily hiding when no gap fits or the layout
cannot be read, so brief detection failures do not cause flicker. The tray icon
remains available, and the widget returns automatically when space is available again.

Detection uses Windows accessibility information and visible taskbar child
windows; third-party tools may not expose their occupied area reliably.
Placement is automatic; use **Taskbar** in the context menu to choose a side and display.

The widget uses square corners and fills the taskbar below its one-physical-pixel
top separator. Context menus open at the cursor using native positioning and
stay in front of the widget.

Position follows the selected taskbar, with fallback to the primary display.
Discovery retries after Explorer restarts. The tray icon is re-added if the
shell loses it. If no taskbar is available, the widget waits for one rather than
appearing as a floating window. Horizontal taskbars are the supported layout;
vertical taskbars and separate fullscreen-suppression logic are not supported.

## Network measurements

Windows IP Helper counters are sampled on a background thread once a second.
The app sums counters across all interfaces, so these rates and session totals
are not limited to one adapter or to Internet traffic. Traffic passing through
multiple interfaces, such as a VPN and its underlying adapter, can be counted
more than once. Each new sample is folded into the persistent daily history in
`history.json` (90 days kept).

Latency uses a TCP connection to the configured probe target (`1.1.1.1:443` by
default; change it under **Preferences → Latency probe target…**), followed by
a two-second wait between probes. Targets use `host:port`. Put IPv6 addresses
in brackets, such as `[::1]:443`; leave the prompt empty to restore the default.
If TCP fails, the app tries one ICMP ping
using Windows' system `ping.exe` against the same host. Every layout shows
numeric TCP latency below 80 ms, `SLOW` at 80 ms or above, `CHECK` when TCP
fails but ICMP responds, or `FAIL` when both probes fail. A failed probe does
not prove that all internet access is unavailable. Warnings use amber text and
failures use red, except in high contrast. Hover or open Network details for an
explanation.

The status is `—` before the first result or when the result is more than ten
seconds old. During speedtests, `TEST` replaces the probe status and suppresses
alert colors and animation without changing recorded probe health.

Speedtests run manually or every four hours after a measured result. On launch,
an overdue or missing result gets a 20-second grace period. The app uses a
built-in HTTPS transfer test against `https://speed.cloudflare.com` by default;
change the base URL (any HTTPS service exposing `/__down` and `/__up`) under
**Preferences → Speedtest server…** — leaving the field empty resets it to the
default. Measured results are also kept in the persistent speedtest log.

If the active test fails, the app watches system counters for ten seconds. It
reports a passive estimate only if download or upload averages at least 1 Mbps.
The estimate is not saved as a measurement. Failed tests and passive estimates
schedule another attempt after 15 minutes.

Active tests request 25 MB down and upload a 256 KiB calibration payload, then
up to 8 MiB more. Automatic tests consume data. Results estimate throughput to
that service, not guaranteed line capacity.

Release checks query `api.github.com` 30 seconds after launch and every 12 hours
after a completed check (retrying after 60 minutes on failure), or manually via
**Preferences → Check for updates…**. Draft and pre-release entries are ignored.
When a newer release is published, **Download and install** (root menu, next to
the release link) downloads the executable asset matching this machine's
architecture over HTTPS from the release page only, verifies its `MZ` and `PE`
headers, and swaps it in for the next launch: the running exe is renamed to
`netspeed-widget.old` and removed on the following start. Releases are not
code-signed, so the download is only accepted from the repository's own
`releases/download` URLs. **Restart to apply** relaunches the staged build, and
restores `netspeed-widget.old` if relaunching it fails.

## Notifications

Under **Preferences → Notifications**, tray balloon alerts can be turned off
entirely, configured to fire when the latency probe fails, and set to fire when
download speed stays below a chosen Mbps threshold. Each condition notifies at
most once every 15 minutes while it persists. An available update also raises
an informational balloon when notifications are enabled.

## System resource measurements

The background system sampler runs only while **Appearance → Resource meters → Show resource meters**
is enabled, polling once a second without blocking the UI thread. Turning resource
meters off stops the worker thread.

CPU usage (`CPU`) compares Windows kernel, user and idle system time deltas
(`GetSystemTimes`) over each one-second interval. Memory usage (`RAM`) reads
physical memory in use and total installed capacity from `GlobalMemoryStatusEx`.
Disk activity (`DSK`) queries the Windows PDH `\PhysicalDisk(_Total)\% Idle Time`
counter and reports active physical disk I/O time (`100% - idle`) across all drives.

Disk storage space (`SSD`) queries mounted fixed drives (`DRIVE_FIXED` via
`GetDiskFreeSpaceExW`) when sampling starts and refreshes every 30 seconds. The
taskbar `SSD` gauge shows `C:` utilization when `C:` is present, or combined used
space across all fixed drives otherwise.

When resource meters are enabled, the hover tooltip and Network details panel
append a `System` summary (`CPU`, `RAM` with used and total GiB labeled as `GB`,
and `Disk I/O`) and a `Storage` line listing each fixed drive's used and total
capacity (`GB`, or `TB` for drives of 1,000 GiB or more). The widget's accessible
window name also includes the active gauge percentages.

## Build and verify

```powershell
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

Check documentation with warnings treated as errors too:

```powershell
$env:RUSTDOCFLAGS = '-D warnings'
cargo doc --locked --workspace --no-deps
```

The standalone executable is `target\release\netspeed-widget.exe`, with its icon
and version embedded. Release builds do not open a console window. The release
workflow builds both `x86_64-pc-windows-msvc` (x64) and `aarch64-pc-windows-msvc`
(ARM64) executables and publishes an `.exe` plus a ZIP for each; CI also
compile-checks the ARM64 target on every run.

The Windows lifecycle test launches the real application with isolated settings,
checks taskbar parenting and child-window styles, verifies that mouse movement
does not capture or reposition the widget, and checks menus, visibility controls,
settings handling, recovery and clean shutdown.
Quit any running copy before testing. The lifecycle test reports a skip when
the current Windows session has no Explorer taskbar.

## Source layout

- `src/app/`: Win32 controller, split into `mod.rs` (state and `run`), `embed`
  (taskbar attachment and placement), `window` (window procedures), `timers`
  (refresh ticks and measurement folding), `render` (painting, repaint skipping
  and the details panel), `menus` (context menus, commands and dialogs) and
  `workers` (speedtest, update and export jobs).
- `src/win/`: taskbar discovery and attachment, occupancy scans (`win/placement/`:
  `events`, `scan`, `geometry`), startup registration, tray, menu, dialog and GDI helpers.
- `src/win/details.rs`, `src/win/tooltip.rs`, `src/win/appearance.rs`: native
  details panel, hover information and Windows appearance detection.
- `src/canvas.rs`, `src/paint.rs`, `src/graph.rs`, `src/theme.rs`: rendering.
- `src/sampler.rs`, `src/latency.rs`, `src/speedtest.rs`, `src/system.rs`, `src/update.rs`: background measurements, GitHub release checks and self-update staging.
- `src/history.rs`, `src/alerts.rs`: persistent traffic history and threshold alert decisions.
- `src/config.rs`, `src/paths.rs`, `src/logger.rs`: persistent state and logging.
- `src/format.rs`, `src/hotkey.rs`, `src/schedule.rs`, `src/clock.rs`: formatting,
  shortcut parsing, scheduling and shared time helpers.
- `src/lib.rs`, `src/commands.rs`: shared native command identifiers for tests.
- `tests/windows_lifecycle.rs`: real-window regression test.
- `Cargo.toml`, `Cargo.lock`, `build.rs`: dependencies, version and resources.

CI and release builds run the same Rust checks on Windows. Release tags must
match `Cargo.toml` and the newest dated changelog entry. The release workflow
attaches a standalone executable and a ZIP containing the executable, README
and license for both x64 and ARM64 to a draft; publication remains a maintainer
action.

See [CONTRIBUTING.md](CONTRIBUTING.md) for contribution and release conventions,
[SECURITY.md](SECURITY.md) for private vulnerability reporting, and
[LICENSE](LICENSE) for the MIT license.
