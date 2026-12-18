//! update.rs — the GitHub self-update channel.
//!
//! Every `check_secs` the daemon asks GitHub for the newest release of
//! `[update] repo`. If its tag is newer than the version baked into the
//! running exe (`CARGO_PKG_VERSION`), the platform asset is downloaded next
//! to the exe as `hostsvc.exe.pending`, checked (size cap + magic bytes) and
//! swapped in with the same two-step `MoveFileExW` dance the stick channel
//! uses (rename live exe -> `.old`, move pending -> exe). The daemon then
//! exits; the Startup VBS watchdog restarts the new image within seconds.
//!
//! Failures are best-effort: an unreachable API or a missing asset only logs
//! one `[update]` line — the stick and email channels keep working regardless.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use wire::UpdateConfig;

/// Never trust a release asset blindly: cap the download.
const MAX_ASSET_BYTES: u64 = 64 * 1024 * 1024;

/// Delay before the very first check — a freshly started node shouldn't hit
/// the GitHub API in the same second as every other child of the avalanche.
const FIRST_CHECK_DELAY_SECS: u64 = 60;

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
}

#[cfg(windows)]
const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;

/// What one [`Updater::tick`] decided.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing to do (disabled, not due yet, or release not newer).
    Idle,
    /// The check or download failed — logged, retried next cycle.
    Failed,
    /// A newer exe is installed; the daemon should exit so the watchdog
    /// restarts the new image.
    Swapped,
}

/// Stateful checker: remembers when it last looked at GitHub.
pub struct Updater {
    cfg: UpdateConfig,
    exe: PathBuf,
    last_check: Instant,
    agent: ureq::Agent,
    /// Failures are logged once per distinct message, not every cycle.
    last_error: String,
}

impl Updater {
    pub fn new(cfg: UpdateConfig, exe: PathBuf) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(30))
            .build();
        // Schedule the first check FIRST_CHECK_DELAY_SECS from now by
        // back-dating the clock. Computed before `cfg` is moved into `Self`.
        let first_delay = cfg.check_secs.saturating_sub(FIRST_CHECK_DELAY_SECS);
        Self {
            cfg,
            exe,
            last_check: Instant::now()
                .checked_sub(Duration::from_secs(first_delay))
                .unwrap_or_else(Instant::now),
            agent,
            last_error: String::new(),
        }
    }

    /// Call once per state cycle. Cheap when not due (one clock read).
    pub fn tick(&mut self) -> Outcome {
        if !self.cfg.enabled {
            return Outcome::Idle;
        }
        if self.last_check.elapsed().as_secs() < self.cfg.check_secs {
            return Outcome::Idle;
        }
        self.last_check = Instant::now();
        match self.check_and_swap() {
            Ok(swapped) => {
                if swapped {
                    Outcome::Swapped
                } else {
                    Outcome::Idle
                }
            }
            Err(e) => {
                if e != self.last_error {
                    self.last_error = e.clone();
                    eprintln!("[hostsvc] update: {e}");
                }
                Outcome::Failed
            }
        }
    }

    /// One full check: GitHub API -> compare tag -> download -> swap.
    /// Returns `Ok(true)` when the new exe is in place and we should exit.
    fn check_and_swap(&self) -> Result<bool, String> {
        let api = format!(
            "https://api.github.com/repos/{}/releases/latest",
            self.cfg.repo
        );
        let resp = self
            .agent
            .get(&api)
            .call()
            .map_err(|e| format!("GitHub API unreachable: {e}"))?;
        let json: serde_json::Value = resp
            .into_json()
            .map_err(|e| format!("GitHub API returned garbage: {e}"))?;

        let tag = json
            .get("tag_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if tag.is_empty() {
            return Err("latest release has no tag_name".into());
        }
        if !tag_is_newer(&tag) {
            return Ok(false);
        }

        let asset = asset_name();
        let url = json
            .get("assets")
            .and_then(|a| a.as_array())
            .and_then(|list| {
                list.iter().find_map(|a| {
                    (a.get("name").and_then(|v| v.as_str()) == Some(asset))
                        .then(|| a.get("browser_download_url").and_then(|v| v.as_str()))
                        .flatten()
                })
            })
            .ok_or_else(|| format!("release {tag} has no {asset} asset"))?
            .to_string();

        eprintln!("[hostsvc] update: {tag} > v{} — downloading {asset}", current_version());
        let resp = self
            .agent
            .get(&url)
            .call()
            .map_err(|e| format!("asset download failed: {e}"))?;
        let mut bytes = Vec::new();
        resp.into_reader()
            .take(MAX_ASSET_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("asset read failed: {e}"))?;
        if bytes.is_empty() {
            return Err(format!("asset {asset} is empty"));
        }
        if bytes.len() as u64 > MAX_ASSET_BYTES {
            return Err(format!("asset {asset} exceeds {} MiB cap", MAX_ASSET_BYTES / 1048576));
        }
        if !looks_like_exe(&bytes) {
            return Err(format!("asset {asset} failed the magic-bytes check"));
        }

        let pending = self.exe.with_extension("exe.pending");
        fs::write(&pending, &bytes)
            .map_err(|e| format!("writing {}: {e}", pending.display()))?;
        match swap_into_place(&self.exe, &pending) {
            Ok(()) => {
                // Leave the new tag next to the exe: `update.vbs` (the
                // one-click channel) reads this marker to compare versions,
                // so a background update and a manual click agree.
                write_version_marker(&self.exe, &tag);
                eprintln!("[hostsvc] update: {} installed, exiting for watchdog restart", tag);
                Ok(true)
            }
            Err(e) => {
                let _ = fs::remove_file(&pending);
                Err(format!("swap failed: {e}"))
            }
        }
    }
}

/// The version compiled into *this* exe.
fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Best-effort `installed.tag` marker next to the exe (never fails the
/// update): external tools like `update.vbs` compare release tags against
/// it, so background and manual updates never disagree about the current
/// version.
fn write_version_marker(exe: &Path, tag: &str) {
    if let Some(dir) = exe.parent() {
        let _ = fs::write(dir.join("installed.tag"), tag.trim());
    }
}

/// Is a release tag (`v1.2.3`, `1.2.3`, or anything else) newer than the
/// running exe's version? Numeric triples compare component-wise; anything
/// unparseable falls back to "differs from ours = newer" so an exotic tag
/// still triggers an update instead of being silently skipped.
fn tag_is_newer(tag: &str) -> bool {
    let cur = parse_version(current_version());
    match parse_version(tag.trim().trim_start_matches('v')) {
        Some(new) => match cur {
            Some(cur) => new > cur,
            // Our own version is unparseable (can't happen with a semver
            // package version): conservatively treat any release as newer.
            None => true,
        },
        None => tag.trim().trim_start_matches('v') != current_version(),
    }
}

/// `major.minor.patch` -> tuple; trailing components default to 0.
fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let mut parts = s.split('.');
    let major = parts.next()?.trim().parse().ok()?;
    let minor = parts.next().and_then(|p| p.trim().parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|p| p.trim().parse().ok()).unwrap_or(0);
    Some((major, minor, patch))
}

/// The release asset this platform downloads (names match the CI release job).
fn asset_name() -> &'static str {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "hostsvc-x86_64-pc-windows-msvc.exe"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "hostsvc-x86_64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "hostsvc-aarch64-apple-darwin"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "hostsvc-x86_64-apple-darwin"
    }
    #[cfg(not(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
    )))]
    {
        "hostsvc-unknown"
    }
}

/// Magic-bytes sanity check: MZ (PE), ELF, or the Mach-O fat/bin magics.
fn looks_like_exe(bytes: &[u8]) -> bool {
    bytes.starts_with(b"MZ")
        || bytes.starts_with(b"\x7fELF")
        || bytes.starts_with(&0xcffaedfeu32.to_le_bytes()) // Mach-O 64-bit
        || bytes.starts_with(&0xfeedfacfu32.to_le_bytes()) // Mach-O fat (LE)
        || bytes.starts_with(&0xfeedacefu32.to_le_bytes()) // Mach-O 32-bit (LE)
}

/// Two-step replacement (same as the stick channel): renaming the live exe
/// to `.old` is allowed while it runs (the loader's handle follows the file),
/// then the pending copy moves into place. On failure the `.old` is moved
/// back so a half-swap never leaves the node without an exe.
#[cfg(windows)]
fn swap_into_place(exe: &Path, pending: &Path) -> Result<(), String> {
    let old = exe.with_extension("exe.old");
    let _ = fs::remove_file(&old); // previous swap leftovers
    move_file_w(exe, &old)?;
    if let Err(e) = move_file_w(pending, exe) {
        // Roll back: restore the old image.
        let _ = move_file_w(&old, exe);
        return Err(e);
    }
    let _ = fs::remove_file(&old);
    Ok(())
}

#[cfg(not(windows))]
fn swap_into_place(exe: &Path, pending: &Path) -> Result<(), String> {
    let old = exe.with_extension("exe.old");
    let _ = fs::remove_file(&old);
    fs::rename(exe, &old).map_err(|e| format!("exe -> .old: {e}"))?;
    fs::rename(pending, exe).map_err(|e| {
        let _ = fs::rename(&old, exe); // roll back
        format!("pending -> exe: {e}")
    })?;
    let _ = fs::remove_file(&old);
    Ok(())
}

#[cfg(windows)]
fn move_file_w(from: &Path, to: &Path) -> Result<(), String> {
    let f: Vec<u16> = from
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let t: Vec<u16> = to
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let ok = unsafe { MoveFileExW(f.as_ptr(), t.as_ptr(), MOVEFILE_REPLACE_EXISTING) };
    if ok != 0 {
        Ok(())
    } else {
        Err(format!(
            "MoveFileExW {} -> {} failed (os error {})",
            from.display(),
            to.display(),
            std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare_componentwise() {
        assert!(parse_version("1.2.3") == Some((1, 2, 3)));
        assert!(parse_version("2") == Some((2, 0, 0)));
        assert!(parse_version("1.10.0") > parse_version("1.9.9"));
        assert!(parse_version("0.2.0") > parse_version("0.1.0"));
        assert!(parse_version("1.2") == Some((1, 2, 0)));
    }

    #[test]
    fn tag_newer_logic() {
        // Depends on the compiled-in version; pin it for the test run.
        let cur = current_version();
        let (maj, min, pat) = parse_version(cur).unwrap_or((0, 0, 0));
        let newer = format!("v{}.{}.{}", maj + 1, min, pat);
        let older = format!("v{}.{}.{}", maj.saturating_sub(1), min, pat);
        assert!(tag_is_newer(&newer), "{newer} should be newer than {cur}");
        assert!(!tag_is_newer(&older), "{older} should not be newer");
        assert!(!tag_is_newer(cur), "same version is not newer");
        // Exotic tag: differs => update (conservative).
        assert!(tag_is_newer("nightly-42"));
    }

    #[test]
    fn magic_bytes() {
        assert!(looks_like_exe(b"MZ\x90\x00"));
        assert!(looks_like_exe(b"\x7fELF\x02"));
        assert!(looks_like_exe(&0xcffaedfeu32.to_le_bytes()));
        assert!(!looks_like_exe(b"#!/bin/sh"));
        assert!(!looks_like_exe(b""));
    }

    #[test]
    fn version_marker_written_next_to_exe() {
        let dir = std::env::temp_dir().join("hostsvc-update-marker-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("hostsvc.exe");
        write_version_marker(&exe, "  v9.9.9 ");
        let marker = fs::read_to_string(dir.join("installed.tag")).unwrap();
        assert_eq!(marker, "v9.9.9");
        let _ = fs::remove_dir_all(&dir);
    }
}