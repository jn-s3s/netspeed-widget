//! Background TCP latency probes with an ICMP fallback.
//!
//! Each cycle times a TCP connection to the configured probe target (by default
//! `1.1.1.1:443`). If it fails, one ICMP echo through the Windows system
//! `ping.exe` checks whether the host responds over ICMP. The fallback records
//! reachability, not a latency value.
//!
//! An IP literal avoids DNS lookup time; a hostname is resolved on the worker
//! thread before connecting. Results describe these probes to one destination;
//! they do not establish whether all Internet access works or measure latency
//! to the ISP alone. The worker waits for its configured interval after each
//! result.

use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::clock::sleep_until;
use crate::config::{DEFAULT_PROBE_HOST, DEFAULT_PROBE_PORT};
use crate::logger;

/// Validates a probe host and port, returning the trimmed host when usable.
///
/// Hosts may be IP literals or DNS names; they must not contain whitespace or
/// control characters, and the port must be nonzero.
///
/// # Errors
/// Returns a message describing why the target cannot be used.
pub fn validate_probe_target(host: &str, port: u16) -> Result<(String, u16), String> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Err("probe host is empty".to_string());
    }
    if trimmed.starts_with('-') {
        // Passed as the first argument to ping.exe, a leading '-' would be
        // parsed as an option instead of a destination.
        return Err("probe host must not start with '-'".to_string());
    }
    if trimmed.len() > 253 {
        return Err("probe host is too long".to_string());
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("probe host contains whitespace or control characters".to_string());
    }
    if port == 0 {
        return Err("probe port must be between 1 and 65535".to_string());
    }
    Ok((trimmed.to_string(), port))
}

/// Resolves a probe target to a socket address, preferring IP literals.
/// Bracketed IPv6 literals (`[::1]`) are unwrapped before parsing.
fn resolve_target(host: &str, port: u16) -> Option<SocketAddr> {
    let bare = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Some(SocketAddr::new(ip, port));
    }
    (bare, port).to_socket_addrs().ok()?.next()
}

/// One latency measurement.
///
/// `ms` is present only after a successful TCP connection. `ok` is true if TCP
/// or ICMP succeeded. Before the first probe, the default has `ts == 0.0`;
/// it does not describe connectivity.
#[derive(Clone, Copy, Debug)]
pub struct LatencyResult {
    pub ms: Option<f64>,
    pub ok: bool,
    pub ts: f64,
}

impl Default for LatencyResult {
    fn default() -> Self {
        Self {
            ms: None,
            ok: true,
            ts: 0.0,
        }
    }
}

/// TCP latency at or above this threshold is a warning.
pub const LATENCY_GOOD_MS: f64 = 80.0;

/// Presentation overrides never change recorded probe health.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DisplayState {
    Healthy(f64),
    Slow(f64),
    Check,
    Failed,
    Waiting,
    Stale,
    Testing,
}

impl DisplayState {
    /// Resolves testing, waiting and stale states before considering probe health.
    pub fn derive(result: LatencyResult, now: f64, testing: bool) -> Self {
        if testing {
            Self::Testing
        } else if result.ts == 0.0 {
            Self::Waiting
        } else if now - result.ts > 10.0 {
            Self::Stale
        } else if !result.ok {
            Self::Failed
        } else {
            match result.ms {
                Some(ms) if ms < LATENCY_GOOD_MS => Self::Healthy(ms),
                Some(ms) => Self::Slow(ms),
                None => Self::Check,
            }
        }
    }

    /// Short, explicit status for every widget layout.
    pub fn label(self) -> String {
        match self {
            Self::Healthy(ms) => latency_label(ms),
            Self::Slow(_) => "SLOW".to_string(),
            Self::Check => "CHECK".to_string(),
            Self::Failed => "FAIL".to_string(),
            Self::Waiting | Self::Stale => "—".to_string(),
            Self::Testing => "TEST".to_string(),
        }
    }

    /// Shared hover and details explanation; failure refers only to these probes.
    pub fn explanation(self, target: &str) -> String {
        match self {
            Self::Healthy(ms) => format!("TCP latency: {ms:.0} ms."),
            Self::Slow(ms) => {
                format!("High latency: {ms:.0} ms. Warning threshold: {LATENCY_GOOD_MS:.0} ms.")
            }
            Self::Check => {
                "TCP probe failed; ICMP responded. TCP latency is unavailable.".to_string()
            }
            Self::Failed => format!("TCP and ICMP probes to {target} failed."),
            Self::Waiting => "Waiting for a latency result".to_string(),
            Self::Stale => "Latency result is stale.".to_string(),
            Self::Testing => {
                "Speed test running; connection alerts are temporarily suppressed.".to_string()
            }
        }
    }
}

/// Bounded latency text keeps the reserved status column stable.
pub fn latency_label(ms: f64) -> String {
    if ms < 999.5 {
        format!("{ms:.0} ms")
    } else {
        ">1 s".to_string()
    }
}

/// Compact readout, independent of window state and wall-clock access.
pub fn ping_label(result: LatencyResult, now: f64, testing: bool) -> String {
    DisplayState::derive(result, now, testing).label()
}

/// Measures latency on its own thread.
pub struct LatencyProbe {
    interval: Duration,
    timeout: Duration,
    target: Arc<Mutex<(String, u16)>>,
    latest: Arc<Mutex<LatencyResult>>,
    stop: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl LatencyProbe {
    /// Creates a probe against the default target.
    pub fn new(interval: Duration, timeout: Duration) -> Self {
        Self::with_target(
            interval,
            timeout,
            DEFAULT_PROBE_HOST.to_string(),
            DEFAULT_PROBE_PORT,
        )
    }

    /// Creates a probe against an explicit target.
    pub fn with_target(interval: Duration, timeout: Duration, host: String, port: u16) -> Self {
        Self {
            interval,
            timeout,
            target: Arc::new(Mutex::new((host, port))),
            latest: Arc::new(Mutex::new(LatencyResult::default())),
            stop: Arc::new(AtomicBool::new(false)),
            worker: Mutex::new(None),
        }
    }

    /// Changes the probe target; the worker picks it up on its next cycle.
    pub fn set_target(&self, host: &str, port: u16) {
        if let Ok((host, port)) = validate_probe_target(host, port) {
            *self.target.lock().unwrap_or_else(|err| err.into_inner()) = (host, port);
        }
    }

    /// The current probe target as `host:port`.
    pub fn target_label(&self) -> String {
        let guard = self.target.lock().unwrap_or_else(|err| err.into_inner());
        format!("{}:{}", guard.0, guard.1)
    }

    /// Starts the probe thread once.
    pub fn start(&self) {
        let mut worker = self.worker.lock().unwrap_or_else(|err| err.into_inner());
        if worker.is_some() {
            return;
        }
        let interval = self.interval;
        let timeout = self.timeout;
        let target = Arc::clone(&self.target);
        let latest = Arc::clone(&self.latest);
        let stop = Arc::clone(&self.stop);
        match std::thread::Builder::new()
            .name("latency-probe".to_string())
            .spawn(move || probe_loop(interval, timeout, target, latest, stop))
        {
            Ok(handle) => *worker = Some(handle),
            Err(err) => logger::error("net", &format!("could not start latency thread: {err}")),
        }
    }

    /// Requests shutdown without waiting for an in-flight network probe to finish.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let mut worker = self.worker.lock().unwrap_or_else(|err| err.into_inner());
        // The worker owns only Arc snapshots. Do not block the UI on a network
        // timeout during process shutdown; the stop flag prevents another probe.
        worker.take();
    }

    /// Most recent measurement.
    pub fn latest(&self) -> LatencyResult {
        *self.latest.lock().unwrap_or_else(|err| err.into_inner())
    }
}

/// The probe loop, running on its own thread.
fn probe_loop(
    interval: Duration,
    timeout: Duration,
    target: Arc<Mutex<(String, u16)>>,
    latest: Arc<Mutex<LatencyResult>>,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Relaxed) {
        let (host, port) = {
            let guard = target.lock().unwrap_or_else(|err| err.into_inner());
            guard.clone()
        };
        let result = measure(&host, port, timeout, &stop);
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let was_ok = {
            let mut guard = latest.lock().unwrap_or_else(|err| err.into_inner());
            let was_ok = guard.ok;
            *guard = result;
            was_ok
        };
        // File I/O must not hold the snapshot lock read by the UI thread.
        if result.ok && !was_ok {
            logger::info(
                "net",
                &format!("connectivity restored (probe {host}:{port})"),
            );
        } else if !result.ok && was_ok {
            logger::warning("net", &format!("connectivity lost (probe {host}:{port})"));
        }
        sleep_until(&stop, interval);
    }
}

/// Takes one measurement, falling back to ICMP when the TCP probe fails.
fn measure(host: &str, port: u16, timeout: Duration, stop: &AtomicBool) -> LatencyResult {
    let start = Instant::now();
    if let Some(address) = resolve_target(host, port) {
        if let Ok(stream) = TcpStream::connect_timeout(&address, timeout) {
            drop(stream);
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            return LatencyResult {
                ms: Some(ms),
                ok: true,
                ts: crate::now_epoch(),
            };
        }
    } else {
        logger::warning("net", &format!("could not resolve probe host {host}"));
    }

    if !stop.load(Ordering::Relaxed) && icmp_ping(host) {
        return LatencyResult {
            ms: None,
            ok: true,
            ts: crate::now_epoch(),
        };
    }
    LatencyResult {
        ms: None,
        ok: false,
        ts: crate::now_epoch(),
    }
}

/// Single ICMP echo via the OS ping tool. Fallback path only.
fn icmp_ping(host: &str) -> bool {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut directory = [0_u16; 32768];
    // SAFETY: The API receives a writable UTF-16 buffer and its length.
    let length = unsafe {
        windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut directory))
    } as usize;
    if length == 0 || length >= directory.len() {
        logger::warning("net", "could not resolve the Windows system directory");
        return false;
    }
    let ping = std::path::PathBuf::from(std::ffi::OsString::from_wide(&directory[..length]))
        .join("ping.exe");
    let result = std::process::Command::new(ping)
        .args([host, "-n", "1", "-w", "1000"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    match result {
        Ok(status) => status.success(),
        Err(err) => {
            logger::warning("net", &format!("icmp fallback could not run ping: {err}"));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn display_threshold_and_overrides_are_independent_of_old_probe_health() {
        let result = |ms, ok| LatencyResult { ms, ok, ts: 100.0 };
        assert_eq!(
            DisplayState::derive(result(Some(79.9), true), 101.0, false),
            DisplayState::Healthy(79.9)
        );
        assert_eq!(
            DisplayState::derive(result(Some(80.0), true), 101.0, false),
            DisplayState::Slow(80.0)
        );
        assert_eq!(
            DisplayState::derive(result(None, true), 101.0, false),
            DisplayState::Check
        );
        assert_eq!(
            DisplayState::derive(result(None, false), 101.0, false),
            DisplayState::Failed
        );
        for probe in [
            result(Some(120.0), true),
            result(None, true),
            result(None, false),
        ] {
            assert_eq!(
                DisplayState::derive(probe, 110.0, true),
                DisplayState::Testing
            );
            assert_eq!(
                DisplayState::derive(probe, 110.001, false),
                DisplayState::Stale
            );
            assert_eq!(
                DisplayState::derive(probe, 111.0, true),
                DisplayState::Testing
            );
        }
        assert_eq!(
            DisplayState::Slow(120.0).explanation("1.1.1.1:443"),
            "High latency: 120 ms. Warning threshold: 80 ms."
        );
        assert_eq!(
            DisplayState::Check.explanation("1.1.1.1:443"),
            "TCP probe failed; ICMP responded. TCP latency is unavailable."
        );
        assert_eq!(
            DisplayState::Failed.explanation("router.local:8080"),
            "TCP and ICMP probes to router.local:8080 failed."
        );
        assert_eq!(latency_label(999.49), "999 ms");
        assert_eq!(latency_label(999.5), ">1 s");
    }

    #[test]
    fn probe_target_validation_and_resolution_share_one_host() {
        assert_eq!(
            validate_probe_target(" 1.1.1.1 ", 443).unwrap(),
            ("1.1.1.1".to_string(), 443)
        );
        assert_eq!(
            validate_probe_target("router.local", 8080).unwrap(),
            ("router.local".to_string(), 8080)
        );
        assert!(validate_probe_target("", 443).is_err());
        assert!(validate_probe_target("   ", 443).is_err());
        assert!(validate_probe_target("bad host", 443).is_err());
        assert!(validate_probe_target("a\nb", 443).is_err());
        assert!(validate_probe_target("-t", 443).is_err());
        assert!(validate_probe_target("1.1.1.1", 0).is_err());
        assert!(validate_probe_target(&"x".repeat(254), 443).is_err());
        let address = resolve_target("127.0.0.1", 8080).unwrap();
        assert_eq!(
            address,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 8080)
        );
        // Bracketed IPv6 literals resolve too.
        let v6 = resolve_target("[::1]", 443).unwrap();
        assert_eq!(
            v6,
            SocketAddr::new(IpAddr::V6(std::net::Ipv6Addr::LOCALHOST), 443)
        );
        assert!(validate_probe_target("[::1]", 443).is_ok());
    }

    #[test]
    fn the_probe_target_can_change_while_running() {
        let probe = LatencyProbe::new(Duration::from_millis(10), Duration::from_millis(10));
        assert_eq!(probe.target_label(), "1.1.1.1:443");
        probe.set_target("8.8.8.8", 53);
        assert_eq!(probe.target_label(), "8.8.8.8:53");
        // Invalid targets are refused and keep the previous one.
        probe.set_target("", 53);
        assert_eq!(probe.target_label(), "8.8.8.8:53");
        probe.start();
        probe.stop();
        assert!(probe.worker.lock().unwrap().is_none());
    }

    #[test]
    fn latency_readout_covers_results_staleness_and_testing() {
        let result = |ms, ok| LatencyResult { ms, ok, ts: 100.0 };
        assert_eq!(ping_label(result(Some(25.0), true), 101.0, false), "25 ms");
        assert_eq!(ping_label(result(Some(1000.0), true), 101.0, false), "SLOW");
        assert_eq!(ping_label(result(None, true), 101.0, false), "CHECK");
        assert_eq!(ping_label(result(None, false), 101.0, false), "FAIL");
        assert_eq!(ping_label(result(None, false), 101.0, true), "TEST");
        assert_eq!(ping_label(LatencyResult::default(), 101.0, false), "—");
        assert_eq!(ping_label(result(Some(25.0), true), 111.0, false), "—");
        assert_eq!(ping_label(result(Some(25.0), true), 110.0, false), "25 ms");
    }

    #[test]
    fn the_worker_stops_without_needing_internet_access() {
        // Exercise the worker lifecycle without depending on Internet access.
        let probe = LatencyProbe::new(Duration::from_millis(10), Duration::from_millis(10));
        probe.start();
        probe.stop();
        assert!(probe.worker.lock().unwrap().is_none());
    }
}
