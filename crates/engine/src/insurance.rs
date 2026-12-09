//! insurance — тихий stick-&-OneDrive-канал подстраховки.
//!
//! Push требует открытую сетевую дверь;some hosts never give one. This module
//! is the last-resort channel: every node keeps a fresh *kit* (its exe, its
//! config, plus `install.vbs` / `autorun.inf` when those sit next to the
//! exe) mirrored into two places a user touches anyway:
//!
//! - the OneDrive folder (from `%OneDrive%` / `%OneDriveCommercial%`,
//!   falling back to `%USERPROFILE%\OneDrive`) — a `hostsvc\` subfolder there;
//! - any removable stick that *already looks like ours* (carries
//!   `install.vbs` or `hostsvc.exe`) — kit files go to the stick root.
//!
//! Files are copied only when the size differs, so a steady state costs two
//! directory listings per minute and nothing else. A stranger's stick is
//! never claimed silently. On non-Windows the stick half is a no-op
//! (`removable_sticks()` is empty); the OneDrive half still works.

use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

/// Seconds between sweeps. Cheap by design: a couple of stat/copy calls.
const POLL_SECS: u64 = 60;

/// Start the insurance thread. Runs its first sweep immediately.
pub fn run(exe: PathBuf, config: PathBuf) {
    thread::Builder::new()
        .name("hostsvc-insurance".into())
        .spawn(move || loop {
            sweep(&exe, &config);
            thread::sleep(Duration::from_secs(POLL_SECS));
        })
        .ok();
}

// ---- internals ----------------------------------------------------------

/// One sweep: refresh the OneDrive copy and every stick that is already ours.
fn sweep(exe: &Path, config: &Path) {
    let kit = kit_files(exe, config);
    if let Some(root) = onedrive_root().filter(|p| p.is_dir()) {
        mirror_kit(&kit, &root.join("hostsvc"));
    }
    for stick in removable_sticks() {
        if looks_like_our_stick(&stick) {
            mirror_kit(&kit, &stick);
        }
    }
}

/// The files of the kit: our exe and config, plus the USB helper pair
/// (`install.vbs`, `autorun.inf`) when those sit next to the exe.
fn kit_files(exe: &Path, config: &Path) -> Vec<PathBuf> {
    let mut files = vec![exe.to_path_buf(), config.to_path_buf()];
    if let Some(dir) = exe.parent() {
        for name in ["install.vbs", "autorun.inf"] {
            let p = dir.join(name);
            if p.is_file() {
                files.push(p);
            }
        }
    }
    files
}

/// Where the user's OneDrive lives. Honours both documented env vars and the
/// common default location; `None` when the folder simply does not exist.
fn onedrive_root() -> Option<PathBuf> {
    for var in ["OneDrive", "OneDriveCommercial"] {
        if let Some(v) = std::env::var(var).ok() {
            let root = PathBuf::from(v);
            if root.is_dir() {
                return Some(root);
            }
        }
    }
    std::env::var("USERPROFILE").ok().map(|p| PathBuf::from(p).join("OneDrive"))
}

/// Copy kit files into `dest`, overwriting only when the size differs.
/// Best-effort: a locked file (e.g. the stick's own running exe) simply
/// waits for the next sweep.
fn mirror_kit(files: &[PathBuf], dest: &Path) {
    if fs::create_dir_all(dest).is_err() {
        return;
    }
    for f in files {
        let Some(name) = f.file_name() else { continue };
        let Ok(src) = fs::metadata(f) else { continue };
        let target = dest.join(name);
        if fs::metadata(&target).map(|m| m.len() == src.len()).unwrap_or(false) {
            continue; // already up to date
        }
        if fs::copy(f, &target).is_ok() {
            eprintln!("[hostsvc] insurance: mirrored {} -> {}", f.display(), target.display());
        }
    }
}

/// A stick only gets refreshed when it already looks like ours — otherwise
/// a stranger's USB is never claimed silently.
fn looks_like_our_stick(stick: &Path) -> bool {
    stick.join("install.vbs").is_file() || stick.join("hostsvc.exe").is_file()
}

/// Removable drives. Windows: every drive reporting DRIVE_REMOVABLE via
/// `GetDriveTypeW`. Everywhere else: none — the OneDrive half still works.
#[cfg(windows)]
fn removable_sticks() -> Vec<PathBuf> {
    #[link(name = "shell32")]
    extern "system" {
        fn GetDriveTypeW(lpRootPathName: *const u16) -> u32;
    }
    const DRIVE_REMOVABLE: u32 = 2;
    let mut out = Vec::new();
    for letter in b'A'..=b'Z' {
        let root = format!("{}:\\", letter as char);
        let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
        if unsafe { GetDriveTypeW(wide.as_ptr()) } == DRIVE_REMOVABLE {
            out.push(PathBuf::from(root));
        }
    }
    out
}

#[cfg(not(windows))]
fn removable_sticks() -> Vec<PathBuf> {
    Vec::new()
}
