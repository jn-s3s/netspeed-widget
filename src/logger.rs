//! Rotating file logs for windowed builds.
//!
//! Messages go to `log.txt` under the app data directory. Before an append would
//! exceed 2 MB, the file rotates through two backups. Rotation and write errors
//! are reported to stderr when available; they are not returned to callers.
//!
//! Message entries include a UTC timestamp, severity and subsystem tag.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use crate::paths::config_path;

/// Name of the log file inside the app data directory.
pub const LOG_FILE: &str = "log.txt";
/// Size at which the log rolls over.
const MAX_LOG_BYTES: u64 = 2_000_000;
/// How many rolled-over copies are kept.
const ROTATED_FILES: u32 = 2;

/// Guards the file so two threads cannot interleave a block.
static LOCK: Mutex<()> = Mutex::new(());
static LOG_PATH: LazyLock<PathBuf> = LazyLock::new(|| config_path(LOG_FILE));

/// Records a routine event.
pub fn info(subsystem: &str, message: &str) {
    write("INFO", subsystem, message);
}

/// Records a warning with its subsystem tag.
pub fn warning(subsystem: &str, message: &str) {
    write("WARN", subsystem, message);
}

/// Records an error with its subsystem tag.
pub fn error(subsystem: &str, message: &str) {
    write("ERROR", subsystem, message);
}

/// Writes a separator block that groups the lines that follow it.
pub fn section(title: &str) {
    let stamp = now_iso();
    let rule = "-".repeat(59);
    let block = format!("{rule}\n------  {title}\n------  {stamp}\n{rule}\n");
    append(&block);
}

/// Writes a startup banner with the app name, package name and debug-build flag.
pub fn startup(app_name: &str) {
    section(&format!(
        "Startup - {app_name} | exe={} | debug={}",
        env!("CARGO_PKG_NAME"),
        cfg!(debug_assertions)
    ));
}

fn write(level: &str, subsystem: &str, message: &str) {
    append(&format!(
        "[{}] - [{level}] [{}] {}\n",
        now_iso(),
        subsystem.to_uppercase(),
        sanitize_message(message)
    ));
}

/// Escapes control characters so logged text (which may contain externally
/// sourced values such as a release tag) cannot forge log lines.
fn sanitize_message(message: &str) -> String {
    message
        .chars()
        .map(|c| {
            if c.is_control() {
                format!("\\u{{{:04X}}}", c as u32)
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// Appends one block, rotating first if it would exceed the size cap.
fn append(block: &str) {
    let _guard = LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let path = &*LOG_PATH;
    if should_rotate(path, block.len() as u64) {
        if let Err(err) = rotate(path) {
            eprintln!("[ERROR] [LOG] rotation failed: {err}");
        }
    }
    if let Err(err) = append_block(path, block) {
        eprintln!("[ERROR] [LOG] write failed: {err} | dropped: {block}");
    }
}

/// Opens the log in append mode and writes one block.
fn append_block(path: &Path, block: &str) -> std::io::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(block.as_bytes())
}

/// True when appending `incoming` bytes would pass the size cap.
fn should_rotate(path: &Path, incoming: u64) -> bool {
    match fs::metadata(path) {
        Ok(meta) => meta.len() + incoming > MAX_LOG_BYTES,
        Err(_) => false, // no file yet, nothing to roll
    }
}

/// Shifts the log through the numbered backups, dropping the oldest.
fn rotate(path: &Path) -> std::io::Result<()> {
    for index in (1..ROTATED_FILES).rev() {
        rename_if_present(&backup_path(path, index), &backup_path(path, index + 1))?;
    }
    rename_if_present(path, &backup_path(path, 1))
}

fn backup_path(path: &Path, index: u32) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}

fn rename_if_present(from: &Path, to: &Path) -> std::io::Result<()> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// Returns the current UTC time as an ISO 8601 timestamp with milliseconds.
fn now_iso() -> String {
    crate::clock::iso_utc(crate::clock::now_epoch())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollover_obeys_cap_and_shifts_backups() {
        let directory =
            std::env::temp_dir().join(format!("netspeed-log-test-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("log.txt");
        let file = fs::File::create(&path).unwrap();
        file.set_len(MAX_LOG_BYTES - 1).unwrap();
        drop(file);
        assert!(!should_rotate(&path, 1));
        assert!(should_rotate(&path, 2));
        fs::write(&path, "first").unwrap();
        rotate(&path).unwrap();
        fs::write(&path, "second").unwrap();
        rotate(&path).unwrap();
        fs::write(&path, "third").unwrap();
        rotate(&path).unwrap();
        assert_eq!(
            fs::read_to_string(directory.join("log.txt.1")).unwrap(),
            "third"
        );
        assert_eq!(
            fs::read_to_string(directory.join("log.txt.2")).unwrap(),
            "second"
        );
        fs::remove_file(directory.join("log.txt.1")).unwrap();
        fs::remove_file(directory.join("log.txt.2")).unwrap();
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn backup_names_preserve_non_unicode_paths() {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        let name = std::ffi::OsString::from_wide(&[0xD800, b'.' as u16, b'l' as u16]);
        let backup = backup_path(Path::new(&name), 2);
        let mut expected: Vec<u16> = name.encode_wide().collect();
        expected.extend(".2".encode_utf16());
        assert_eq!(
            backup.as_os_str().encode_wide().collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn rollover_reports_failures_without_removing_the_log() {
        use std::os::windows::fs::OpenOptionsExt;

        let directory =
            std::env::temp_dir().join(format!("netspeed-log-failure-test-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("log.txt");
        fs::write(&path, "preserved").unwrap();
        let locked = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();

        assert!(rotate(&path).is_err());
        drop(locked);
        assert_eq!(fs::read_to_string(&path).unwrap(), "preserved");

        fs::remove_file(&path).unwrap();
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn messages_sanitize_control_characters() {
        assert_eq!(sanitize_message("plain"), "plain");
        assert_eq!(
            sanitize_message("bad\n[ERROR] forged\ttag"),
            "bad\\u{000A}[ERROR] forged\\u{0009}tag"
        );
        assert_eq!(sanitize_message("v2.3.0-rc.1"), "v2.3.0-rc.1");
    }

    #[test]
    fn civil_dates_match_known_days() {
        use crate::clock::civil_from_days;
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(civil_from_days(20_746), (2026, 10, 20));
    }

    #[test]
    fn utc_helpers_format_known_instants() {
        use crate::clock::{date_utc, iso_utc};
        assert_eq!(iso_utc(0.0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_utc(1_796_083_200.5), "2026-12-01T00:00:00.500Z");
        assert_eq!(date_utc(1_796_083_200.0), "2026-12-01");
        assert_eq!(date_utc(1_796_169_599.0), "2026-12-01");
        assert_eq!(date_utc(1_796_169_600.0), "2026-12-02");
    }
}
