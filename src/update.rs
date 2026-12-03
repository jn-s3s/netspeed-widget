//! GitHub release version checking, update downloads and URL opening.
//!
//! Compares the running package version against the latest release from the
//! GitHub Releases API (`https://api.github.com/repos/jn-s3s/netspeed-widget/releases/latest`).
//! When a newer version is published, callers can display the tag, open its
//! release page in the user's default browser, or download the matching
//! executable asset, verify its published SHA-256 checksum and swap it into
//! place for the next launch.

use std::cmp::Ordering;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::SystemInformation::{
    GetNativeSystemInfo, PROCESSOR_ARCHITECTURE_ARM64, SYSTEM_INFO,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::logger;
use crate::win::gdi::to_wide;

/// API endpoint returning the latest published GitHub release.
pub const LATEST_RELEASE_API_URL: &str =
    "https://api.github.com/repos/jn-s3s/netspeed-widget/releases/latest";

/// Fallback web page for the repository's releases.
pub const RELEASES_PAGE_URL: &str = "https://github.com/jn-s3s/netspeed-widget/releases";

/// Trusted URL prefix for opening a specific release tag page in the browser.
const ALLOWED_TAG_URL_PREFIX: &str = "https://github.com/jn-s3s/netspeed-widget/releases/tag/";

/// Trusted URL prefix for release asset downloads from this repository only.
const ALLOWED_DOWNLOAD_URL_PREFIX: &str =
    "https://github.com/jn-s3s/netspeed-widget/releases/download/";

/// Maximum bytes read from a GitHub release response body.
const MAX_RELEASE_BODY_BYTES: usize = 256 * 1024;

/// Maximum bytes accepted for a downloaded update executable.
pub const MAX_UPDATE_BYTES: usize = 64 * 1024 * 1024;

/// Parsed semantic version (`major.minor.patch` with optional pre-release).
#[derive(Clone, Debug, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl SemVer {
    /// Parses a version string or release tag (with optional leading `v` or `V`).
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let stripped = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        // Ignore build metadata (+...) for version precedence, but reject
        // malformed metadata instead of leaking arbitrary bytes into URLs.
        let without_build = match stripped.split_once('+') {
            Some((core, build)) => {
                if build.is_empty()
                    || !build
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
                {
                    return None;
                }
                core
            }
            None => stripped,
        };
        let (core, pre) = match without_build.split_once('-') {
            Some((core, pre)) => {
                if !is_valid_prerelease(pre) {
                    return None;
                }
                (core, Some(pre.to_string()))
            }
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next()?.parse::<u64>().ok()?;
        let patch = parts.next()?.parse::<u64>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

fn is_valid_prerelease(pre: &str) -> bool {
    if pre.is_empty() {
        return false;
    }
    for segment in pre.split('.') {
        if segment.is_empty()
            || !segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
        if segment.bytes().all(|b| b.is_ascii_digit())
            && segment.len() > 1
            && segment.starts_with('0')
        {
            return false;
        }
    }
    true
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.pre {
            Some(pre) => write!(f, "{}.{}.{}-{pre}", self.major, self.minor, self.patch),
            None => write!(f, "{}.{}.{}", self.major, self.minor, self.patch),
        }
    }
}

impl PartialEq for SemVer {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)) {
            Ordering::Equal => match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                // A normal release has higher precedence than a pre-release.
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => compare_prerelease(a, b),
            },
            ord => ord,
        }
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut a_parts = a.split('.');
    let mut b_parts = b.split('.');
    loop {
        match (a_parts.next(), b_parts.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(a_id), Some(b_id)) => {
                let ord = match (a_id.parse::<u64>(), b_id.parse::<u64>()) {
                    (Ok(a_num), Ok(b_num)) => a_num.cmp(&b_num),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => a_id.cmp(b_id),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// A release asset that can be downloaded for self-update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateAsset {
    /// File name of the asset, e.g. `NetSpeedWidget-v2.3.0-windows-x64.exe`.
    pub name: String,
    /// Validated HTTPS download URL restricted to this repository's releases.
    pub url: String,
    /// The asset's published SHA-256 checksum as lowercase hex, when the API
    /// provides one; downloads are refused without it.
    pub sha256: Option<String>,
}

/// Information about a newer release available on GitHub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    /// Clean version string without a leading `v`, e.g. `"2.2.0"`.
    pub version: String,
    /// Validated HTTPS URL to the GitHub release page.
    pub url: String,
    /// The downloadable executable asset matching this machine, if published.
    pub asset: Option<UpdateAsset>,
}

/// Outcome of comparing the running version with the latest GitHub release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheck {
    /// The running version is at or ahead of the latest published release.
    UpToDate,
    /// A newer version is available on GitHub.
    Available(UpdateInfo),
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

/// The architecture suffix used in release asset names for this machine.
pub fn native_asset_arch() -> &'static str {
    // SAFETY: GetNativeSystemInfo fills the caller-provided struct, and the
    // union field is read only after that call initialized it.
    let mut info = SYSTEM_INFO::default();
    unsafe { GetNativeSystemInfo(&mut info) };
    let arch = unsafe { info.Anonymous.Anonymous.wProcessorArchitecture };
    if arch == PROCESSOR_ARCHITECTURE_ARM64 {
        "arm64"
    } else {
        "x64"
    }
}

/// The asset file name the release workflow publishes for a tag and architecture.
pub fn asset_name_for(tag: &str, arch: &str) -> String {
    format!("NetSpeedWidget-{tag}-windows-{arch}.exe")
}

/// Picks the release asset matching the release `tag` and `arch`, sanitizing its URL.
fn select_asset(assets: &[GithubAsset], tag: &str, arch: &str) -> Option<UpdateAsset> {
    let expected = asset_name_for(tag, arch);
    assets
        .iter()
        .find(|asset| asset.name == expected)
        .and_then(|asset| {
            let url = sanitize_download_url(&asset.browser_download_url, &expected)?;
            let sha256 = asset
                .digest
                .as_deref()
                .and_then(|digest| {
                    digest
                        .trim()
                        .to_ascii_lowercase()
                        .strip_prefix("sha256:")
                        .map(str::to_string)
                })
                .filter(|hex| parse_sha256_hex(hex).is_some());
            Some(UpdateAsset {
                name: expected.clone(),
                url,
                sha256,
            })
        })
}

/// Parses 64 hex characters (either case) into a SHA-256 digest.
pub fn parse_sha256_hex(hex: &str) -> Option<[u8; 32]> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out[index] = ((hi << 4) | lo) as u8;
    }
    Some(out)
}

/// Verifies a downloaded payload against a published SHA-256 hex digest.
///
/// # Errors
/// Returns a message when the digest is malformed or does not match.
pub fn verify_sha256(bytes: &[u8], hex: &str) -> Result<(), String> {
    let expected = parse_sha256_hex(hex)
        .ok_or_else(|| "the release asset has a malformed checksum".to_string())?;
    let actual = ring::digest::digest(&ring::digest::SHA256, bytes);
    if actual.as_ref() == expected {
        Ok(())
    } else {
        Err("the downloaded update does not match the published SHA-256 checksum".to_string())
    }
}

/// Ensures an asset download URL is a single file under this repository's
/// release-download path on GitHub over HTTPS.
pub fn sanitize_download_url(candidate: &str, expected_name: &str) -> Option<String> {
    let trimmed = candidate.trim();
    let rest = trimmed.strip_prefix(ALLOWED_DOWNLOAD_URL_PREFIX)?;
    // The remainder is `<tag>/<file>`; require exactly one extra segment that
    // is the expected file name, with no traversal or control characters.
    let (tag, file) = rest.split_once('/')?;
    if file != expected_name
        || tag.is_empty()
        || tag.contains("..")
        || !tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
    {
        return None;
    }
    Some(trimmed.to_string())
}

/// Returns whether `url` is HTTPS and its host is GitHub or its release CDN.
///
/// Release-download URLs 302 to `*.githubusercontent.com`; those hosts are the
/// only ones a download may be redirected to.
pub fn is_allowed_download_host(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or(authority);
    // Strip a port, keeping a bracketed IPv6 literal intact.
    let host = if let Some(bracket_end) = host.find(']') {
        &host[..=bracket_end]
    } else {
        host.split(':').next().unwrap_or(host)
    };
    host == "github.com"
        || host.ends_with(".githubusercontent.com")
        || host.ends_with(".githubassets.com")
}

/// Downloads `url` into memory, refusing anything beyond `max_bytes`.
///
/// The agent refuses to downgrade HTTPS to HTTP on redirects, and the final
/// post-redirect URL must stay on GitHub or its release CDN: GitHub's
/// release-download URLs 302 there, and TLS still protects the payload.
///
/// # Errors
/// Returns a message when the request fails or is redirected to an untrusted
/// host, the body exceeds the cap, or the received body does not match the
/// advertised `Content-Length`.
pub fn download_file(url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .timeout(Duration::from_secs(300))
        .https_only(true)
        .build();
    let response = agent
        .get(url)
        .set(
            "User-Agent",
            concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")),
        )
        .call()
        .map_err(|err| format!("update download failed: {err}"))?;
    let final_url = response.get_url().to_string();
    if !is_allowed_download_host(&final_url) {
        return Err(format!(
            "update download redirected to an untrusted host: {final_url}"
        ));
    }
    let content_length = response
        .header("Content-Length")
        .and_then(|value| value.parse::<u64>().ok());
    if let Some(length) = content_length {
        if length > max_bytes as u64 {
            return Err("update download exceeded the size limit".to_string());
        }
    }
    let mut body = Vec::new();
    response
        .into_reader()
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut body)
        .map_err(|err| format!("could not read update download: {err}"))?;
    if body.len() > max_bytes {
        return Err("update download exceeded the size limit".to_string());
    }
    if let Some(length) = content_length {
        if body.len() as u64 != length {
            return Err("update download was truncated".to_string());
        }
    }
    Ok(body)
}

/// Returns whether `bytes` look like a complete PE executable: `MZ` DOS header
/// plus the `PE\0\0` signature at the `e_lfanew` offset.
fn looks_like_pe(bytes: &[u8]) -> bool {
    if bytes.len() < 0x40 || &bytes[..2] != b"MZ" {
        return false;
    }
    let pe_offset =
        u32::from_le_bytes([bytes[0x3C], bytes[0x3D], bytes[0x3E], bytes[0x3F]]) as usize;
    pe_offset
        .checked_add(4)
        .is_some_and(|end| end <= bytes.len())
        && &bytes[pe_offset..pe_offset + 4] == b"PE\0\0"
}

/// Swaps a freshly downloaded executable into place beside the running one.
///
/// The running executable is renamed to `<name>.old` (a running exe can be
/// renamed on Windows) and the downloaded bytes take its path. The payload
/// must carry a valid `MZ` + `PE\0\0` header, and the staged file is fsync'd
/// before the renames so a crash cannot leave a half-written executable. A
/// `<name>.swap` marker spans the two renames so [`cleanup_after_update`] can
/// restore `<name>.old` if the process dies between them.
///
/// # Errors
/// Returns a message when the payload is not a PE candidate or a file step fails.
pub fn stage_and_swap(exe: &Path, bytes: &[u8]) -> Result<(), String> {
    if !looks_like_pe(bytes) {
        return Err("downloaded update is not a Windows executable".to_string());
    }
    let staged = exe.with_extension("new");
    let backup = exe.with_extension("old");
    let marker = exe.with_extension("swap");
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&staged)
            .map_err(|err| format!("could not write {}: {err}", staged.display()))?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|err| format!("could not write {}: {err}", staged.display()))?;
    }
    // Best effort: without the marker the crash window between the renames
    // cannot be detected, but the swap itself must not fail because of it.
    if let Err(err) = std::fs::write(&marker, b"swap") {
        logger::warning(
            "update",
            &format!("could not write swap marker {}: {err}", marker.display()),
        );
    }
    if backup.exists() {
        std::fs::remove_file(&backup)
            .map_err(|err| format!("could not remove old backup {}: {err}", backup.display()))?;
    }
    if let Err(err) = std::fs::rename(exe, &backup) {
        let _ = std::fs::remove_file(&marker);
        return Err(format!("could not move the running exe aside: {err}"));
    }
    if let Err(err) = std::fs::rename(&staged, exe) {
        // Try to leave the user with a working executable again.
        let _ = std::fs::remove_file(&marker);
        let _ = std::fs::remove_file(&staged);
        if let Err(restore_err) = std::fs::rename(&backup, exe) {
            logger::error(
                "update",
                &format!(
                    "could not restore {} after a failed install: {restore_err}",
                    backup.display()
                ),
            );
        }
        return Err(format!("could not install the update: {err}"));
    }
    let _ = std::fs::remove_file(&marker);
    Ok(())
}

/// Recovers from an interrupted swap and removes leftovers, best effort.
///
/// Called at startup: if the swap marker exists but the executable path does
/// not while `<exe>.old` does, the process died between the two renames and
/// the previous executable is restored. A stale `<exe>.new` from a failed
/// swap is deleted, and a `<exe>.old` is removed once the current executable
/// is known to be running.
pub fn cleanup_after_update() {
    match std::env::current_exe() {
        Ok(exe) => cleanup_after_update_at(&exe),
        Err(err) => logger::warning("update", &format!("could not locate the executable: {err}")),
    }
}

/// The file-level half of [`cleanup_after_update`], testable with any path.
fn cleanup_after_update_at(exe: &Path) {
    let backup = exe.with_extension("old");
    let staged = exe.with_extension("new");
    let marker = exe.with_extension("swap");
    if marker.exists() {
        if !exe.exists() && backup.exists() {
            match std::fs::rename(&backup, exe) {
                Ok(()) => logger::warning(
                    "update",
                    "recovered the previous executable after an interrupted update",
                ),
                Err(err) => logger::error(
                    "update",
                    &format!(
                        "could not restore {} after an interrupted update: {err}",
                        backup.display()
                    ),
                ),
            }
        }
        if let Err(err) = std::fs::remove_file(&marker) {
            logger::warning(
                "update",
                &format!("could not remove swap marker {}: {err}", marker.display()),
            );
        }
    }
    if staged.exists() {
        match std::fs::remove_file(&staged) {
            Ok(()) => logger::info("update", "removed a leftover staged update payload"),
            Err(err) => logger::warning(
                "update",
                &format!("could not remove {}: {err}", staged.display()),
            ),
        }
    }
    if exe.exists() && backup.exists() {
        match std::fs::remove_file(&backup) {
            Ok(()) => logger::info("update", "removed the previous update backup"),
            Err(err) => logger::warning(
                "update",
                &format!("could not remove {}: {err}", backup.display()),
            ),
        }
    }
}

/// The directory to relaunch from, for restarting after an update.
pub fn current_exe_path() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

/// Queries the GitHub Releases API and compares the latest release with the running version.
///
/// # Errors
/// Returns an error if the request fails, the JSON payload is invalid, or the
/// release tag cannot be parsed as a semantic version.
pub fn check_for_update() -> Result<UpdateCheck, String> {
    let current = env!("CARGO_PKG_VERSION");
    logger::info(
        "update",
        &format!("checking for updates (current v{current})"),
    );
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(15))
        .timeout(Duration::from_secs(20))
        // Refuse to follow any redirect that would downgrade to plain HTTP.
        .https_only(true)
        .build();
    let user_agent = format!("{}/{}", env!("CARGO_PKG_NAME"), current);
    let response = agent
        .get(LATEST_RELEASE_API_URL)
        .set("Accept", "application/vnd.github+json")
        .set("User-Agent", &user_agent)
        .call()
        .map_err(|err| format!("release query failed: {err}"))?;
    let mut body = String::new();
    response
        .into_reader()
        .take((MAX_RELEASE_BODY_BYTES + 1) as u64)
        .read_to_string(&mut body)
        .map_err(|err| format!("could not read release response: {err}"))?;
    if body.len() > MAX_RELEASE_BODY_BYTES {
        return Err("release response exceeded size limit".to_string());
    }
    evaluate_release_json(current, &body)
}

/// Parses a GitHub release JSON payload and compares it against `current_version`.
///
/// Draft and pre-release entries are treated as [`UpdateCheck::UpToDate`].
/// If `html_url` does not point to the repository's GitHub releases page,
/// [`RELEASES_PAGE_URL`] is used instead.
///
/// # Errors
/// Returns an error if `current_version` or `tag_name` is not valid SemVer, or
/// if `json` is not a valid release object.
pub fn evaluate_release_json(current_version: &str, json: &str) -> Result<UpdateCheck, String> {
    let current = SemVer::parse(current_version)
        .ok_or_else(|| format!("invalid current version '{current_version}'"))?;
    let release: GithubRelease =
        serde_json::from_str(json).map_err(|err| format!("invalid release JSON payload: {err}"))?;
    if release.draft || release.prerelease {
        return Ok(UpdateCheck::UpToDate);
    }
    let latest = SemVer::parse(&release.tag_name)
        .ok_or_else(|| format!("invalid release tag '{}'", release.tag_name))?;
    if latest.pre.is_some() {
        return Ok(UpdateCheck::UpToDate);
    }
    if latest > current {
        let url = sanitize_release_url(&release.html_url);
        let asset = select_asset(&release.assets, &release.tag_name, native_asset_arch());
        Ok(UpdateCheck::Available(UpdateInfo {
            version: latest.to_string(),
            url,
            asset,
        }))
    } else {
        Ok(UpdateCheck::UpToDate)
    }
}

/// Ensures the release URL points to the repository's HTTPS GitHub releases page.
pub fn sanitize_release_url(candidate: &str) -> String {
    let trimmed = candidate.trim();
    if trimmed == RELEASES_PAGE_URL {
        return trimmed.to_string();
    }
    if let Some(tag) = trimmed.strip_prefix(ALLOWED_TAG_URL_PREFIX) {
        if !tag.is_empty()
            && tag != "."
            && tag != ".."
            && !tag.contains("..")
            && tag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
        {
            return trimmed.to_string();
        }
    }
    RELEASES_PAGE_URL.to_string()
}

/// Opens a validated release URL in the user's default browser.
///
/// # Errors
/// Returns an error if the shell refuses to launch the URL.
pub fn open_release_url(url: &str) -> Result<(), String> {
    let safe_url = sanitize_release_url(url);
    let operation = to_wide("open");
    let target = to_wide(&safe_url);
    // SAFETY: Both UTF-16 strings are NUL-terminated and live across the call;
    // no parent window or directory borrow is needed.
    let result = unsafe {
        ShellExecuteW(
            HWND::default(),
            PCWSTR(operation.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize <= 32 {
        return Err(format!(
            "ShellExecuteW failed with status code {}",
            result.0 as isize
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parses_tags_and_compares_versions() {
        let v2_1_0 = SemVer::parse("v2.1.0").unwrap();
        let v2_1_0_plain = SemVer::parse("2.1.0").unwrap();
        let v2_1_1 = SemVer::parse("v2.1.1").unwrap();
        let v2_2_0 = SemVer::parse("V2.2.0").unwrap();
        let v3_0_0 = SemVer::parse("v3.0.0+build.123").unwrap();
        let v2_2_0_rc1 = SemVer::parse("v2.2.0-rc.1").unwrap();
        let v2_2_0_rc2 = SemVer::parse("v2.2.0-rc.2").unwrap();

        assert_eq!(v2_1_0, v2_1_0_plain);
        assert!(v2_1_1 > v2_1_0);
        assert!(v2_2_0 > v2_1_1);
        assert!(v3_0_0 > v2_2_0);
        assert!(v2_2_0 > v2_2_0_rc2);
        assert!(v2_2_0_rc2 > v2_2_0_rc1);
        assert!(v2_2_0_rc1 > v2_1_1);

        assert!(SemVer::parse("").is_none());
        assert!(SemVer::parse("v2.1").is_none());
        assert!(SemVer::parse("v2.1.0.1").is_none());
        assert!(SemVer::parse("v2.1.0-").is_none());
        assert!(SemVer::parse("v2.1.0-rc..1").is_none());
        assert!(SemVer::parse("v2.1.0-01").is_none());
        assert!(SemVer::parse("v2.1.0-rc.1\nhttps://evil").is_none());
        assert!(SemVer::parse("latest").is_none());
        // Build metadata must be well-formed too.
        assert!(SemVer::parse("v2.1.0+bu ild").is_none());
        assert!(SemVer::parse("v2.1.0+").is_none());
        assert!(SemVer::parse("v2.1.0+build/../evil").is_none());
    }

    #[test]
    fn release_evaluation_detects_newer_versions_and_ignores_older_or_drafts() {
        let newer_json = r#"{
            "tag_name": "v2.2.0",
            "html_url": "https://github.com/jn-s3s/netspeed-widget/releases/tag/v2.2.0",
            "draft": false,
            "prerelease": false
        }"#;
        assert_eq!(
            evaluate_release_json("2.1.0", newer_json).unwrap(),
            UpdateCheck::Available(UpdateInfo {
                version: "2.2.0".to_string(),
                url: "https://github.com/jn-s3s/netspeed-widget/releases/tag/v2.2.0".to_string(),
                asset: None,
            })
        );
        assert_eq!(
            evaluate_release_json("2.2.0", newer_json).unwrap(),
            UpdateCheck::UpToDate
        );
        assert_eq!(
            evaluate_release_json("2.3.0", newer_json).unwrap(),
            UpdateCheck::UpToDate
        );

        let draft_json = r#"{
            "tag_name": "v9.0.0",
            "html_url": "https://github.com/jn-s3s/netspeed-widget/releases/tag/v9.0.0",
            "draft": true,
            "prerelease": false
        }"#;
        assert_eq!(
            evaluate_release_json("2.1.0", draft_json).unwrap(),
            UpdateCheck::UpToDate
        );

        let prerelease_json = r#"{
            "tag_name": "v9.0.0-rc.1",
            "html_url": "https://github.com/jn-s3s/netspeed-widget/releases/tag/v9.0.0-rc.1",
            "draft": false,
            "prerelease": true
        }"#;
        assert_eq!(
            evaluate_release_json("2.1.0", prerelease_json).unwrap(),
            UpdateCheck::UpToDate
        );

        let unflagged_prerelease_json = r#"{
            "tag_name": "v9.0.0-rc.1",
            "html_url": "https://github.com/jn-s3s/netspeed-widget/releases/tag/v9.0.0-rc.1",
            "draft": false,
            "prerelease": false
        }"#;
        assert_eq!(
            evaluate_release_json("2.1.0", unflagged_prerelease_json).unwrap(),
            UpdateCheck::UpToDate
        );
    }

    #[test]
    fn untrusted_release_urls_fall_back_to_repository_releases_page() {
        let untrusted_json = r#"{
            "tag_name": "v2.2.0",
            "html_url": "https://example.com/malicious",
            "draft": false,
            "prerelease": false
        }"#;
        assert_eq!(
            evaluate_release_json("2.1.0", untrusted_json).unwrap(),
            UpdateCheck::Available(UpdateInfo {
                version: "2.2.0".to_string(),
                url: RELEASES_PAGE_URL.to_string(),
                asset: None,
            })
        );
        assert_eq!(
            sanitize_release_url("file:///C:/Windows/System32/calc.exe"),
            RELEASES_PAGE_URL
        );
        assert_eq!(
            sanitize_release_url(
                "https://github.com/jn-s3s/netspeed-widget/releases/tag/v2.1.0\nhttps://evil"
            ),
            RELEASES_PAGE_URL
        );
        assert_eq!(
            sanitize_release_url(
                "https://github.com/jn-s3s/netspeed-widget/releases/../../../evil/repo"
            ),
            RELEASES_PAGE_URL
        );
        assert_eq!(
            sanitize_release_url("https://github.com/jn-s3s/netspeed-widget/releases-evil"),
            RELEASES_PAGE_URL
        );
        assert_eq!(
            sanitize_release_url(
                "https://github.com/jn-s3s/netspeed-widget/releases/download/v2.2.0/payload.exe"
            ),
            RELEASES_PAGE_URL
        );
        assert_eq!(sanitize_release_url(RELEASES_PAGE_URL), RELEASES_PAGE_URL);
    }

    fn asset(name: &str, url: &str) -> GithubAsset {
        asset_with_digest(name, url, None)
    }

    fn asset_with_digest(name: &str, url: &str, digest: Option<&str>) -> GithubAsset {
        GithubAsset {
            name: name.to_string(),
            browser_download_url: url.to_string(),
            digest: digest.map(str::to_string),
        }
    }

    #[test]
    fn sha256_hex_parsing_and_verification_accept_only_real_digests() {
        let payload = b"netspeed update payload";
        let digest = ring::digest::digest(&ring::digest::SHA256, payload);
        let hex: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            parse_sha256_hex(&hex),
            Some(digest.as_ref().try_into().unwrap())
        );
        assert!(verify_sha256(payload, &hex).is_ok());
        assert!(verify_sha256(b"other", &hex).is_err());
        assert!(verify_sha256(payload, "not-hex").is_err());
        assert!(verify_sha256(payload, &hex[..63]).is_err());
        // Hex parsing accepts either case; the API digest is normalized to
        // lowercase by the caller.
        let upper = hex.to_uppercase();
        assert_eq!(
            parse_sha256_hex(&upper),
            Some(digest.as_ref().try_into().unwrap())
        );
    }

    #[test]
    fn download_hosts_allow_github_and_its_cdn_only() {
        assert!(is_allowed_download_host(
            "https://github.com/jn-s3s/netspeed-widget/releases/download/v2.3.0/x.exe"
        ));
        assert!(is_allowed_download_host(
            "https://objects.githubusercontent.com/github-production-release-asset/x.exe"
        ));
        assert!(is_allowed_download_host(
            "https://release-assets.githubusercontent.com/x.exe"
        ));
        assert!(is_allowed_download_host("https://github.com:443/x"));
        assert!(is_allowed_download_host("https://user@github.com/x"));
        assert!(!is_allowed_download_host("http://github.com/x"));
        assert!(!is_allowed_download_host("https://evil.example.com/x"));
        assert!(!is_allowed_download_host(
            "https://github.com.evil.example.com/x"
        ));
        assert!(!is_allowed_download_host("https://githubusercontent.com/x"));
        assert!(!is_allowed_download_host("file:///C:/x.exe"));
    }

    #[test]
    fn assets_are_matched_by_architecture_and_sanitized() {
        // Names as published by the release workflow: NetSpeedWidget-<tag>-windows-<arch>.exe
        let x64 = "NetSpeedWidget-v2.3.0-windows-x64.exe";
        let arm64 = "NetSpeedWidget-v2.3.0-windows-arm64.exe";
        let assets = vec![
            asset(
                x64,
                "https://github.com/jn-s3s/netspeed-widget/releases/download/v2.3.0/NetSpeedWidget-v2.3.0-windows-x64.exe",
            ),
            asset(
                arm64,
                "https://github.com/jn-s3s/netspeed-widget/releases/download/v2.3.0/NetSpeedWidget-v2.3.0-windows-arm64.exe",
            ),
            asset(
                "NetSpeedWidget-v2.3.0-windows-x64.zip",
                "https://github.com/jn-s3s/netspeed-widget/releases/download/v2.3.0/NetSpeedWidget-v2.3.0-windows-x64.zip",
            ),
        ];
        let picked = select_asset(&assets, "v2.3.0", "arm64").unwrap();
        assert_eq!(picked.name, arm64);
        assert!(picked
            .url
            .ends_with("/v2.3.0/NetSpeedWidget-v2.3.0-windows-arm64.exe"));
        assert_eq!(picked.sha256, None);
        assert!(select_asset(&assets, "v2.3.0", "riscv").is_none());

        // A published digest is carried through, normalized to lowercase hex.
        let with_digest = vec![asset_with_digest(
            x64,
            "https://github.com/jn-s3s/netspeed-widget/releases/download/v2.3.0/NetSpeedWidget-v2.3.0-windows-x64.exe",
            Some("SHA256:ABCDabcd0123456789abcdef0123456789abcdef0123456789abcdef01234567"),
        )];
        let picked = select_asset(&with_digest, "v2.3.0", "x64").unwrap();
        assert_eq!(
            picked.sha256.as_deref(),
            Some("abcdabcd0123456789abcdef0123456789abcdef0123456789abcdef01234567")
        );
        // A malformed digest is dropped, and the download path refuses assets
        // without a usable checksum.
        let bad_digest = vec![asset_with_digest(
            x64,
            "https://github.com/jn-s3s/netspeed-widget/releases/download/v2.3.0/NetSpeedWidget-v2.3.0-windows-x64.exe",
            Some("sha256:xyz"),
        )];
        assert_eq!(
            select_asset(&bad_digest, "v2.3.0", "x64").unwrap().sha256,
            None
        );
        // The wrong tag or an unversioned name never matches.
        assert!(select_asset(&assets, "v2.4.0", "x64").is_none());
        let unversioned = vec![asset(
            "netspeed-widget-windows-x64.exe",
            "https://github.com/jn-s3s/netspeed-widget/releases/download/v2.3.0/netspeed-widget-windows-x64.exe",
        )];
        assert!(select_asset(&unversioned, "v2.3.0", "x64").is_none());

        // A malicious or mismatched URL never survives sanitization.
        let evil = vec![asset(x64, "https://evil.example.com/payload.exe")];
        assert!(select_asset(&evil, "v2.3.0", "x64").is_none());
        assert!(sanitize_download_url(
            "https://github.com/jn-s3s/netspeed-widget/releases/download/v2.3.0/../evil.exe",
            x64
        )
        .is_none());
        assert!(sanitize_download_url(
            "https://github.com/jn-s3s/netspeed-widget/releases/download/v2.3.0/other.exe",
            x64
        )
        .is_none());
        assert!(sanitize_download_url("http://github.com/x/y/z.exe", "z.exe").is_none());
        assert_eq!(
            sanitize_download_url(
                "https://github.com/jn-s3s/netspeed-widget/releases/download/v2.3.0/NetSpeedWidget-v2.3.0-windows-x64.exe",
                x64
            )
            .unwrap(),
            "https://github.com/jn-s3s/netspeed-widget/releases/download/v2.3.0/NetSpeedWidget-v2.3.0-windows-x64.exe"
        );
    }

    #[test]
    fn release_json_with_assets_selects_the_matching_executable() {
        let json = r#"{
            "tag_name": "v2.3.0",
            "html_url": "https://github.com/jn-s3s/netspeed-widget/releases/tag/v2.3.0",
            "draft": false,
            "prerelease": false,
            "assets": [
                {"name": "NetSpeedWidget-v2.3.0-windows-x64.exe", "browser_download_url": "https://github.com/jn-s3s/netspeed-widget/releases/download/v2.3.0/NetSpeedWidget-v2.3.0-windows-x64.exe", "digest": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"},
                {"name": "NetSpeedWidget-v2.3.0-windows-arm64.exe", "browser_download_url": "https://github.com/jn-s3s/netspeed-widget/releases/download/v2.3.0/NetSpeedWidget-v2.3.0-windows-arm64.exe", "digest": "sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210"}
            ]
        }"#;
        let arch = native_asset_arch();
        match evaluate_release_json("2.2.1", json).unwrap() {
            UpdateCheck::Available(info) => {
                let asset = info.asset.expect("an asset for this arch");
                assert_eq!(asset.name, asset_name_for("v2.3.0", arch));
                let expected = if arch == "arm64" {
                    "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210"
                } else {
                    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                };
                assert_eq!(asset.sha256.as_deref(), Some(expected));
            }
            UpdateCheck::UpToDate => panic!("v2.3.0 must be an update over 2.2.1"),
        }
    }

    /// A minimal buffer that passes the `MZ` + `PE\0\0` check, with `tag` appended.
    fn fake_pe(tag: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0u8; 0x80];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3C..0x40].copy_from_slice(&0x40_u32.to_le_bytes());
        bytes[0x40..0x44].copy_from_slice(b"PE\0\0");
        bytes[0x44..0x44 + tag.len()].copy_from_slice(tag);
        bytes
    }

    #[test]
    fn pe_check_accepts_mz_pe_and_refuses_truncated_or_foreign_payloads() {
        assert!(looks_like_pe(&fake_pe(b"payload")));
        // MZ alone, or a file truncated before the PE signature, is not enough.
        assert!(!looks_like_pe(b"MZ"));
        assert!(!looks_like_pe(&fake_pe(b"x")[..0x40]));
        assert!(!looks_like_pe(b"not an exe"));
        // MZ header but no PE signature at e_lfanew.
        let mut no_pe = fake_pe(b"x");
        no_pe[0x40..0x44].copy_from_slice(b"XX\0\0");
        assert!(!looks_like_pe(&no_pe));
        // e_lfanew pointing out of bounds.
        let mut bad_offset = fake_pe(b"x");
        bad_offset[0x3C..0x40].copy_from_slice(&0xFFFF_u32.to_le_bytes());
        assert!(!looks_like_pe(&bad_offset));
    }

    #[test]
    fn stage_and_swap_replaces_the_exe_and_refuses_non_pe_payloads() {
        let directory =
            std::env::temp_dir().join(format!("netspeed-update-{}", std::process::id()));
        fs_create_dir_all(&directory);
        let exe = directory.join("netspeed-widget.exe");
        let old = fake_pe(b"old");
        std::fs::write(&exe, &old).unwrap();

        // Not a PE file: refused, original untouched.
        assert!(stage_and_swap(&exe, b"not an exe").is_err());
        assert!(stage_and_swap(&exe, b"MZ-but-no-pe-signature-at-all").is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), old);

        let new_payload = fake_pe(b"new-payload");
        stage_and_swap(&exe, &new_payload).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), new_payload);
        assert_eq!(std::fs::read(exe.with_extension("old")).unwrap(), old);
        assert!(!exe.with_extension("new").exists());
        // The swap marker spans only the renames.
        assert!(!exe.with_extension("swap").exists());

        // A second swap replaces the backup.
        let newer = fake_pe(b"newer");
        stage_and_swap(&exe, &newer).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), newer);
        assert_eq!(
            std::fs::read(exe.with_extension("old")).unwrap(),
            new_payload
        );

        std::fs::remove_file(&exe).unwrap();
        std::fs::remove_file(exe.with_extension("old")).unwrap();
        std::fs::remove_dir(&directory).unwrap();
    }

    #[test]
    fn startup_cleanup_recovers_an_interrupted_swap_and_removes_leftovers() {
        let directory =
            std::env::temp_dir().join(format!("netspeed-cleanup-{}", std::process::id()));
        fs_create_dir_all(&directory);
        let exe = directory.join("netspeed-widget.exe");

        // Crash between the two renames: marker + backup, but no executable.
        let old = fake_pe(b"old");
        std::fs::write(exe.with_extension("old"), &old).unwrap();
        std::fs::write(exe.with_extension("swap"), b"swap").unwrap();
        cleanup_after_update_at(&exe);
        assert_eq!(std::fs::read(&exe).unwrap(), old);
        assert!(!exe.with_extension("swap").exists());
        assert!(!exe.with_extension("old").exists());

        // A leftover staged payload from a failed swap is deleted.
        let current = fake_pe(b"current");
        std::fs::write(&exe, &current).unwrap();
        std::fs::write(exe.with_extension("new"), fake_pe(b"staged")).unwrap();
        cleanup_after_update_at(&exe);
        assert_eq!(std::fs::read(&exe).unwrap(), current);
        assert!(!exe.with_extension("new").exists());

        // A backup is removed once the current executable is running.
        std::fs::write(exe.with_extension("old"), &old).unwrap();
        cleanup_after_update_at(&exe);
        assert!(!exe.with_extension("old").exists());
        assert_eq!(std::fs::read(&exe).unwrap(), current);

        std::fs::remove_file(&exe).unwrap();
        std::fs::remove_dir(&directory).unwrap();
    }

    fn fs_create_dir_all(path: &Path) {
        std::fs::create_dir_all(path).unwrap();
    }
}
