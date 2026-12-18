//! Clip-folder cleanup: delete the oldest non-favourite clips until the folder fits a budget.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// How deleted clips are disposed of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteMode {
    /// Move to the Recycle Bin (undoable).
    RecycleBin,
    /// Permanently delete (tests).
    HardDelete,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanupReport {
    pub deleted: usize,
    pub freed_bytes: u64,
    pub failed: usize,
    /// Clips skipped because they are favourites.
    pub favorites_kept: usize,
    /// Total clip bytes before cleanup.
    pub total_before: u64,
    /// Total clip bytes after cleanup.
    pub total_after: u64,
    pub deleted_files: Vec<PathBuf>,
}

/// Reads `<clips dir>\.streak\favorites.json` (JSON array of file names). Missing or
/// unreadable file means no favourites.
pub fn load_favorites(clips_dir: &Path) -> HashSet<String> {
    std::fs::read_to_string(clips_dir.join(".streak").join("favorites.json"))
        .ok()
        .and_then(|s| serde_json_names(&s))
        .unwrap_or_default()
}

/// Minimal parser for a JSON array of strings (avoids a serde_json dependency).
fn serde_json_names(s: &str) -> Option<HashSet<String>> {
    let s = s.trim().strip_prefix('[')?.trim_end().strip_suffix(']')?;
    let mut out = HashSet::new();
    let mut chars = s.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace() || *c == ',') {
            chars.next();
        }
        match chars.next() {
            None => return Some(out),
            Some('"') => {
                let mut name = String::new();
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            'n' => name.push('\n'),
                            't' => name.push('\t'),
                            'r' => name.push('\r'),
                            'u' => {
                                let hex: String = (0..4).filter_map(|_| chars.next()).collect();
                                name.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                            }
                            c => name.push(c),
                        },
                        c => name.push(c),
                    }
                }
                out.insert(name);
            }
            Some(_) => return None,
        }
    }
}

/// Deletes the oldest `Streak_*.mp4` clips (by modified time) outside favourites until the
/// total size is at most `max_bytes`. Dot-folders (`.buffer`, `.streak`) are skipped.
/// `is_favorite` receives the full clip path.
pub fn cleanup_clips(
    dir: &Path,
    max_bytes: u64,
    is_favorite: impl Fn(&Path) -> bool,
    mode: DeleteMode,
) -> CleanupReport {
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    collect(dir, &mut files);
    files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    let mut report = CleanupReport {
        total_before: files.iter().map(|f| f.1).sum(),
        ..Default::default()
    };
    let mut total = report.total_before;
    for (_, size, path) in &files {
        if total <= max_bytes {
            break;
        }
        if is_favorite(path) {
            report.favorites_kept += 1;
            continue;
        }
        match delete(path, mode) {
            Ok(()) => {
                total -= size;
                report.deleted += 1;
                report.freed_bytes += size;
                report.deleted_files.push(path.clone());
                tracing::info!("cleanup: removed {}", path.display());
            }
            Err(e) => {
                report.failed += 1;
                tracing::warn!("cleanup: could not remove {}: {e}", path.display());
            }
        }
    }
    report.total_after = total;
    report
}

/// Cleanup using the favourites file in `dir`.
pub fn cleanup_clips_default(dir: &Path, max_bytes: u64) -> CleanupReport {
    let fav = load_favorites(dir);
    cleanup_clips(
        dir,
        max_bytes,
        |p| {
            p.file_name()
                .is_some_and(|n| fav.contains(n.to_string_lossy().as_ref()))
        },
        DeleteMode::RecycleBin,
    )
}

fn collect(dir: &Path, out: &mut Vec<(SystemTime, u64, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let path = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(md) = e.metadata() else { continue };
        if md.is_dir() {
            if !name.starts_with('.') {
                collect(&path, out);
            }
        } else if md.is_file()
            && name.starts_with("Streak_")
            && name.to_ascii_lowercase().ends_with(".mp4")
        {
            out.push((
                md.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                md.len(),
                path,
            ));
        }
    }
}

fn delete(path: &Path, mode: DeleteMode) -> std::io::Result<()> {
    match mode {
        DeleteMode::HardDelete => std::fs::remove_file(path),
        DeleteMode::RecycleBin => recycle(path),
    }
}

pub fn recycle(path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW,
        SHFileOperationW,
    };
    use windows::core::PCWSTR;
    // pFrom is a double-NUL-terminated list; relative paths are not allowed.
    let abs = std::fs::canonicalize(path)?;
    let s = abs.as_os_str().to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s).to_string();
    let from: Vec<u16> = std::ffi::OsStr::new(&s)
        .encode_wide()
        .chain([0, 0])
        .collect();
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    // SAFETY: `op` and `from` are valid for the duration of the call.
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc != 0 || op.fAnyOperationsAborted.as_bool() {
        return Err(std::io::Error::other(format!(
            "SHFileOperationW failed ({rc:#x})"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Duration;

    fn make(dir: &Path, name: &str, size: usize, age_s: u64) {
        let p = dir.join(name);
        fs::write(&p, vec![0u8; size]).unwrap();
        let t = SystemTime::now() - Duration::from_secs(age_s);
        fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    #[test]
    fn favorites_file_parsing() {
        let d = tempfile::tempdir().unwrap();
        assert!(load_favorites(d.path()).is_empty());
        fs::create_dir(d.path().join(".streak")).unwrap();
        fs::write(
            d.path().join(".streak/favorites.json"),
            r#" [ "Streak_a.mp4", "b\"c.mp4",
 "Streak_\u00e4.mp4" ] "#,
        )
        .unwrap();
        let f = load_favorites(d.path());
        assert_eq!(f.len(), 3);
        assert!(f.contains("b\"c.mp4") && f.contains("Streak_ä.mp4"));
    }

    #[test]
    fn deletes_oldest_non_favorites() {
        let d = tempfile::tempdir().unwrap();
        make(d.path(), "Streak_old.mp4", 100, 400);
        make(d.path(), "Streak_fav.mp4", 100, 300);
        make(d.path(), "Streak_mid.mp4", 100, 200);
        make(d.path(), "Streak_new.mp4", 100, 100);
        make(d.path(), "other.mp4", 1000, 500); // ignored
        let fav = |p: &Path| p.file_name().unwrap() == "Streak_fav.mp4";
        let r = cleanup_clips(d.path(), 250, fav, DeleteMode::HardDelete);
        assert_eq!(r.deleted, 2);
        assert_eq!(r.favorites_kept, 1);
        assert_eq!(r.total_before, 400);
        assert_eq!(r.total_after, 200);
        assert!(d.path().join("Streak_fav.mp4").exists());
        assert!(d.path().join("Streak_new.mp4").exists());
        assert!(!d.path().join("Streak_old.mp4").exists());
        assert!(!d.path().join("Streak_mid.mp4").exists());
        assert!(d.path().join("other.mp4").exists());
    }

    #[test]
    fn nothing_to_do_under_budget_and_favorites_only() {
        let d = tempfile::tempdir().unwrap();
        make(d.path(), "Streak_a.mp4", 100, 10);
        assert_eq!(
            cleanup_clips(d.path(), 100, |_| false, DeleteMode::HardDelete).deleted,
            0
        );
        let r = cleanup_clips(d.path(), 10, |_| true, DeleteMode::HardDelete);
        assert_eq!((r.deleted, r.favorites_kept, r.total_after), (0, 1, 100));
    }

    // Moves a file into the real Recycle Bin (pollutes the user's bin); run with --ignored.
    #[test]
    #[ignore = "moves a file into the real Recycle Bin"]
    fn recycle_bin_moves_file() {
        let d = tempfile::tempdir().unwrap();
        make(d.path(), "Streak_rb.mp4", 10, 10);
        let r = cleanup_clips(d.path(), 0, |_| false, DeleteMode::RecycleBin);
        assert_eq!((r.deleted, r.failed), (1, 0), "{r:?}");
        assert!(!d.path().join("Streak_rb.mp4").exists());
    }
}
