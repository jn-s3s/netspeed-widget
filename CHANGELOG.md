# Changelog

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). The project uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

Pushing a `v*` tag runs the release workflow, which builds the app and drafts a GitHub release with the packaged executable and zip for each architecture (x64 and ARM64). Release notes use the matching entry here. Describe what changed for people running or building the app rather than listing pull requests.

## [Unreleased]

## [2.3.0] - 2026-12-10

### Added

- Configurable latency probe target (`host:port`) under Preferences, applied live to the TCP/ICMP probes
- Probe targets accept bracketed IPv6 literals such as `[::1]:443`; clearing the probe target prompt restores the default
- Configurable traffic graph window (30 s / 1 / 2 / 5 min) under Appearance > Graph window
- Configurable speedtest server (any HTTPS base exposing `/__down` and `/__up`) under Preferences; empty input resets to the default
- Persistent traffic history (`history.json`: 90 days of daily totals, 50 speedtest results) with a summary in Network details and an Export CSV button
- Tray balloon notifications for failed probes and download-below-threshold alerts, rate-limited and disableable under Preferences > Notifications
- Self-update: Download and install fetches the architecture-matching release executable, swaps it in for the next launch and offers Restart to apply
- ARM64 (`aarch64-pc-windows-msvc`) release artifacts and a CI compile check for the ARM64 target
- Skip redundant widget repaints by hashing the visible frame signature
- More unit tests for the pure logic (rate formatting, hotkey parsing, scheduling, graph windows, history, alerts, update asset selection)

### Changed

- Split `src/app.rs` into `src/app/` (`embed`, `window`, `timers`, `render`, `menus`, `workers`) and `src/win/placement.rs` into `src/win/placement/` (`events`, `scan`, `geometry`)
- Network details panel is wider and has an Export CSV button; graph label follows the selected window
- Preferences prompts use a bordered input with an example placeholder, optional unit, help line and Save/Cancel buttons; the visibility shortcut dialog shows the captured combo in a bordered box and the active shortcut; validation errors appear in red and respect high-contrast mode
- Recycle the canvas pixel buffer between frames instead of allocating a fresh canvas every paint
- Bound latency label measurement with per-digit widths instead of per-character GDI calls

### Fixed

- Hover tooltip no longer breaks click/double-click on the widget: the tip is click-through (`WS_EX_TRANSPARENT`) and dismisses on mouse-down, and a `WM_MOUSEMOVE` with the button held but no actual movement (posted when the tip is dismissed under the cursor) no longer cancels the pending click - only a real drag does
- Ctrl/Alt+Enter can be assigned as the visibility shortcut again
- Prompt dialogs reposition their input and buttons when moved between monitors with different scaling
- Scope alert colors to the network readouts so resource meters keep their utilization colors during probe warnings and failures
- Traffic history no longer double-counts traffic at midnight rollover
- The download-below-threshold alert waits for a sustained streak before firing
- Fix a use-after-free in the text dialog when its edit control fails to create
- fsync config and history staging files before rename and back up a corrupt history file
- Roll back the staged executable when the relaunched update exits during startup
- Move the update swap off the UI thread with a crash marker and startup recovery

### Security

- Verify self-update downloads against the published SHA-256 digest and refuse assets without one; pin update downloads and checks to HTTPS GitHub hosts, including across redirects
- Bump rustls-webpki to 0.103.16 and url to 2.5.9 for RUSTSEC-2026-0382 and RUSTSEC-2026-0592

## [2.2.1] - 2026-11-10

### Changed

- Document system resource meters in README, CONTRIBUTING and crate docs, and update the taskbar widget preview SVG
- Bump softprops/action-gh-release from 3.0.3 to 3.0.4 in the CI release workflow

## [2.2.0] - 2026-11-10

### Added

- System resource gauges in Balanced and Compact taskbar layouts for CPU, memory, disk activity and storage space
- Resource meter toggles under Appearance > Resource meters to control individual gauges
- System resource and fixed-drive storage summaries in the Network details panel and tray tooltip
- Automatic and manual update checks for GitHub releases, with update notices in menus, tooltips and Network details

## [2.1.0] - 2026-10-26

### Added

- Start the widget with Windows from Preferences, with status and errors reported from the startup setting
- Connection alerts that distinguish slow latency, failed probes, stale results and speedtests

### Changed

- Taskbar placement responds to layout changes and waits briefly before hiding when no safe space is available
- Reorganized widget and tray menus into Appearance, Taskbar and Preferences sections
- Smoothed widget text, arrows and graph joins, and improved text rendering in Network details

## [2.0.0] - 2026-10-21

### Added

- Native Windows taskbar widget with adaptive placement, compact layouts, and a tray fallback when no safe space is available
- Configurable themes, units, traffic graph, global hotkey, and Network details panel with session totals and speedtest results
- Built-in HTTPS speedtests and Windows network counter sampling without an external runtime

### Changed

- Replaced the Python/Tkinter application with a standalone Rust/Win32 app that embeds in Explorer's taskbar
- Updated development and release workflows for Rust, including Windows x64 executable and ZIP release packages

## [1.1.1] - 2026-10-03

### Fixed

- High latency only tints the widget warning; red is reserved for a probe that never reached its target
- Latency timed with a high resolution clock, since the Windows monotonic clock only advances every 15.6 ms and snapped readings to that step

### Changed

- Latency is measured against a nearby anycast address instead of the fast.com CDN, so the reading reflects your own connection rather than one CDN's routing

## [1.1.0] - 2026-09-28

### Added

- Pill-shaped widget with integrated speed graph and tray status indicators
- Theme system with 20 named color palettes, selectable from widget and tray menus
- Health-tinted visualization: graph segments and speed rows reflect connection latency status
- Multi-backend speedtest engine with provider fallback
- Global hotkey to show/hide the widget (replaces per-key opacity controls)
- Persisted configuration: position, hover-hide state, hotkey, and theme preferences saved across sessions
- Dedicated sampler thread for network monitoring with counter reset handling
- Background latency probe with health status tracking
- Pyright type checking integrated into CI and development workflow

### Changed

- Switched to onedir PyInstaller packaging; release artifacts are now zipped directories
- Consolidated CI workflows into `ci.yml` (lint/test) and `release.yml` (build/publish)
- All GitHub Actions pinned to commit SHAs for supply-chain security
- Dependencies pinned with SHA256 hashes; vendored fast-cli tree includes committed lockfile
- Extracted modules: `graph`, `monitors`, `schedule`, `theme`, `version`, `hotkey_dialog`, `menu_labels`
- Narrowed config exception handling and made save errors visible
- Shared speed formatter extracted to `utils/format.py`
- Dynamic menu layout with ellipsization for constrained widths
- Tray menu mirrors widget context menu structure

### Fixed

- UI tick rescheduled from `finally` block so render failures no longer freeze updates
- Tray icon properly stopped on shutdown
- UI callbacks dropped after window destroyed to prevent post-exit errors
- Speedtest runs serialized on Tk thread to prevent race conditions
- Menu entries use dynamic indexes instead of hardcoded positions
- Sampler clamps negative deltas on counter resets and seeds baseline on first reading
- Startup monitor lookup hardened with fallback to safe position
- Thread-safe config saves via temp file and `os.replace`
- RegisterHotKey binds new combo before releasing old one
- Correct pystray icon type annotation

## [1.0.0] - 2025-09-03

Initial release of NetSpeed Widget, a small always-on-top Windows widget that shows live network speed, latency and a rolling traffic graph.

### Added

- Live download and upload speed display
- Rolling traffic graph that rescales to recent peaks
- Latency probe with color-coded health indicator
- System tray integration with context menu (widget lives in the tray, no taskbar icon)
- Periodic background speedtest using a vendored fast-cli backend
- Opacity controls accessible from the tray menu
- Persistent settings across sessions (position, opacity, last speedtest result)
- Logger for diagnostics and troubleshooting
- Modular code structure with separated concerns

[Unreleased]: https://github.com/jn-s3s/netspeed-widget/compare/v2.3.0...HEAD
[2.3.0]: https://github.com/jn-s3s/netspeed-widget/compare/v2.2.1...v2.3.0
[2.2.1]: https://github.com/jn-s3s/netspeed-widget/compare/v2.2.0...v2.2.1
[2.2.0]: https://github.com/jn-s3s/netspeed-widget/compare/v2.1.0...v2.2.0
[2.1.0]: https://github.com/jn-s3s/netspeed-widget/compare/v2.0.0...v2.1.0
[2.0.0]: https://github.com/jn-s3s/netspeed-widget/compare/v1.1.1...v2.0.0
[1.1.1]: https://github.com/jn-s3s/netspeed-widget/compare/v1.1.0...v1.1.1
[1.1.0]: https://github.com/jn-s3s/netspeed-widget/compare/v1.0.0...v1.1.0
[1.0.0]: https://github.com/jn-s3s/netspeed-widget/releases/tag/v1.0.0
