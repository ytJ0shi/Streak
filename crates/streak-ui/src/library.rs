//! Clip library: directory scan, probe cache, thumbnails, favorites, folders, delete, live watching.

use crate::media;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, UNIX_EPOCH};
use streak_core::cleanup;
use streak_core::config::Config;
use tauri::{AppHandle, Emitter, Manager, State};

#[derive(Serialize, Deserialize, Clone, Default)]
struct Cached {
    mtime_ms: u64,
    size: u64,
    duration_s: f64,
    width: u32,
    height: u32,
    fps: f64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct Sidecar {
    pub(crate) game: Option<String>,
    pub(crate) markers: Vec<RawMarker>,
}

#[derive(Deserialize)]
pub(crate) struct RawMarker {
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) count: Option<u32>,
    #[serde(default)]
    pub(crate) t: f64,
    #[serde(default)]
    pub(crate) weapon: Option<String>,
}

#[derive(Serialize)]
pub struct MarkerOut {
    kind: String,
    count: u32,
    t: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    weapon: Option<String>,
}

impl From<RawMarker> for MarkerOut {
    fn from(m: RawMarker) -> Self {
        Self {
            kind: m.kind,
            count: m.count.unwrap_or(1),
            t: m.t,
            weapon: m.weapon,
        }
    }
}

#[derive(Serialize)]
pub struct ClipInfo {
    name: String,
    path: String,
    size: u64,
    mtime_ms: u64,
    game: String,
    auto: bool,
    duration_s: f64,
    width: u32,
    height: u32,
    fps: f64,
    markers: Vec<MarkerOut>,
    favorite: bool,
}

#[derive(Serialize)]
pub struct StorageUsage {
    used_bytes: u64,
    free_bytes: u64,
    clip_count: usize,
    cleanup_enabled: bool,
    cleanup_max_gb: u32,
}

/// Library state: serialises index writes, limits thumbnail jobs to 2, owns the dir watcher.
#[derive(Default)]
pub struct Library {
    index_lock: Mutex<()>,
    thumb_slots: Mutex<usize>,
    thumb_cv: Condvar,
    watcher: Mutex<Option<(PathBuf, notify::RecommendedWatcher)>>,
}

const MAX_THUMB_JOBS: usize = 2;

pub(crate) fn clips_dir() -> Result<PathBuf, String> {
    let cfg = Config::load_or_create_at(&crate::config_path()?).map_err(|e| format!("{e:#}"))?;
    Ok(cfg.resolved_clips_dir())
}

fn meta_dir(dir: &Path) -> PathBuf {
    dir.join(".streak")
}

/// Accepts only plain `Streak_*.mp4` file names (no separators).
pub(crate) fn valid_name(name: &str) -> Result<(), String> {
    let ok = Path::new(name).file_name().is_some_and(|f| f == name)
        && name.starts_with("Streak_")
        && name.ends_with(".mp4")
        && !name
            .chars()
            .any(|c| c.is_control() || "\"<>:|?*/\\".contains(c));
    if ok {
        Ok(())
    } else {
        Err(format!("invalid clip name: {name}"))
    }
}

pub(crate) fn mtime_ms(m: &std::fs::Metadata) -> u64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64)
}

/// `Streak_<tag>_<YYYY-MM-DD_HH-MM-SS>[_auto].mp4` -> (tag, auto).
pub(crate) fn parse_name(name: &str) -> (String, bool) {
    let stem = name.strip_suffix(".mp4").unwrap_or(name);
    let stem = stem.strip_prefix("Streak_").unwrap_or(stem);
    let (stem, auto) = match stem.strip_suffix("_auto") {
        Some(s) => (s, true),
        None => (stem, false),
    };
    let tag = if stem.len() > 20 && stem.is_char_boundary(stem.len() - 20) {
        &stem[..stem.len() - 20]
    } else {
        stem
    };
    (tag.replace('_', " "), auto)
}

/// The `<clip>.json` next to a clip; empty if missing or damaged.
pub(crate) fn sidecar(clip: &Path) -> Sidecar {
    std::fs::read_to_string(clip.with_extension("json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub(crate) fn sidecar_markers(clip: &Path) -> Vec<crate::editor::EditorMarker> {
    sidecar(clip)
        .markers
        .into_iter()
        .map(|m| crate::editor::EditorMarker {
            kind: m.kind,
            t: m.t,
        })
        .collect()
}

fn load_index(dir: &Path) -> HashMap<String, Cached> {
    std::fs::read_to_string(meta_dir(dir).join("index.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_index(dir: &Path, idx: &HashMap<String, Cached>) {
    let md = meta_dir(dir);
    if std::fs::create_dir_all(&md).is_ok()
        && let Ok(s) = serde_json::to_string(idx)
    {
        let _ = std::fs::write(md.join("index.json"), s);
    }
}

fn scan(dir: &Path, lib: &Library) -> Vec<ClipInfo> {
    let _g = lib.index_lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut idx = load_index(dir);
    let favs = cleanup::load_favorites(dir);
    let mut seen = HashMap::new();
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if valid_name(&name).is_err() {
            continue;
        }
        let Ok(md) = e.metadata() else { continue };
        let (mt, size) = (mtime_ms(&md), md.len());
        let path = e.path();
        let c = match idx.get(&name) {
            Some(c) if c.mtime_ms == mt && c.size == size => c.clone(),
            _ => match media::probe(&path) {
                Ok(p) => Cached {
                    mtime_ms: mt,
                    size,
                    duration_s: p.duration_s,
                    width: p.width,
                    height: p.height,
                    fps: p.fps,
                },
                Err(_) => continue, // still being written or unreadable
            },
        };
        seen.insert(name.clone(), c.clone());
        let side: Sidecar = std::fs::read_to_string(path.with_extension("json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let (tag, auto) = parse_name(&name);
        out.push(ClipInfo {
            favorite: favs.contains(&name),
            game: side.game.filter(|g| !g.is_empty()).unwrap_or(tag),
            auto,
            duration_s: c.duration_s,
            width: c.width,
            height: c.height,
            fps: c.fps,
            markers: side.markers.into_iter().map(MarkerOut::from).collect(),
            path: path.to_string_lossy().into_owned(),
            name,
            size,
            mtime_ms: mt,
        });
    }
    if seen.len() != idx.len()
        || seen.iter().any(|(k, v)| {
            idx.get(k)
                .is_none_or(|o| o.mtime_ms != v.mtime_ms || o.size != v.size)
        })
    {
        idx = seen;
        save_index(dir, &idx);
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.mtime_ms));
    out
}

/// A virtual folder: clip files never move; one clip may be listed in several folders.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Folder {
    name: String,
    clips: Vec<String>,
}

const MAX_FOLDER_NAME: usize = 40;

/// A missing file is an empty list; an unreadable or corrupt one is an error, so it is never overwritten.
fn load_folders(dir: &Path) -> Result<Vec<Folder>, String> {
    let s = match std::fs::read_to_string(meta_dir(dir).join("folders.json")) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read folders.json: {e}")),
    };
    serde_json::from_str(&s).map_err(|e| format!("folders.json is damaged: {e}"))
}

/// Atomic: temp file in the same directory, then rename over the old one.
fn save_folders(dir: &Path, folders: &[Folder]) -> Result<(), String> {
    let md = meta_dir(dir);
    let tmp = md.join("folders.json.tmp");
    let s = serde_json::to_string_pretty(folders).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&md)
        .and_then(|()| {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(s.as_bytes())?;
            f.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, md.join("folders.json")))
        .map_err(|e| format!("cannot write folders.json: {e}"))
}

fn edit_folders(
    dir: &Path,
    edit: impl FnOnce(&mut Vec<Folder>) -> Result<(), String>,
) -> Result<Vec<Folder>, String> {
    let mut folders = load_folders(dir)?;
    let before = folders.clone();
    edit(&mut folders)?;
    if folders != before {
        save_folders(dir, &folders)?;
    }
    Ok(folders)
}

/// Trimmed name, if it is valid and not used by a folder other than `skip`.
fn folder_name(folders: &[Folder], name: &str, skip: Option<usize>) -> Result<String, String> {
    let name = name.trim();
    let len = name.chars().count();
    if len == 0 || len > MAX_FOLDER_NAME || name.chars().any(char::is_control) {
        return Err(format!(
            "folder names need 1 to {MAX_FOLDER_NAME} characters"
        ));
    }
    let lower = name.to_lowercase();
    if folders
        .iter()
        .enumerate()
        .any(|(i, f)| Some(i) != skip && f.name.to_lowercase() == lower)
    {
        return Err(format!("a folder named \"{name}\" already exists"));
    }
    Ok(name.to_string())
}

fn folder_index(folders: &[Folder], name: &str) -> Result<usize, String> {
    folders
        .iter()
        .position(|f| f.name == name)
        .ok_or_else(|| format!("folder not found: {name}"))
}

fn create_folder_in(dir: &Path, name: &str) -> Result<Vec<Folder>, String> {
    edit_folders(dir, |folders| {
        let name = folder_name(folders, name, None)?;
        folders.push(Folder {
            name,
            clips: Vec::new(),
        });
        Ok(())
    })
}

fn rename_folder_in(dir: &Path, name: &str, new_name: &str) -> Result<Vec<Folder>, String> {
    edit_folders(dir, |folders| {
        let i = folder_index(folders, name)?;
        folders[i].name = folder_name(folders, new_name, Some(i))?;
        Ok(())
    })
}

fn delete_folder_in(dir: &Path, name: &str) -> Result<Vec<Folder>, String> {
    edit_folders(dir, |folders| {
        folders.retain(|f| f.name != name);
        Ok(())
    })
}

fn set_in_folder_in(
    dir: &Path,
    folder: &str,
    names: &[String],
    add: bool,
) -> Result<Vec<Folder>, String> {
    names.iter().try_for_each(|n| valid_name(n))?;
    edit_folders(dir, |folders| {
        let i = folder_index(folders, folder)?;
        let clips = &mut folders[i].clips;
        if add {
            for n in names {
                if !clips.contains(n) {
                    clips.push(n.clone());
                }
            }
        } else {
            clips.retain(|c| !names.contains(c));
        }
        Ok(())
    })
}

fn remove_from_folders(dir: &Path, name: &str) -> Result<(), String> {
    edit_folders(dir, |folders| {
        for f in folders {
            f.clips.retain(|c| c != name);
        }
        Ok(())
    })
    .map(|_| ())
}

/// Runs a folder operation on the clips dir under the index lock.
fn with_folders(
    lib: &Library,
    op: impl FnOnce(&Path) -> Result<Vec<Folder>, String>,
) -> Result<Vec<Folder>, String> {
    let dir = clips_dir()?;
    let _g = lib.index_lock.lock().unwrap_or_else(|e| e.into_inner());
    op(&dir)
}

// `async` keeps these off the main thread: a running scan can hold the lock for a while.
#[tauri::command]
pub async fn list_folders(lib: State<'_, Library>) -> Result<Vec<Folder>, String> {
    with_folders(&lib, load_folders)
}

#[tauri::command]
pub async fn create_folder(lib: State<'_, Library>, name: String) -> Result<Vec<Folder>, String> {
    with_folders(&lib, |d| create_folder_in(d, &name))
}

#[tauri::command]
pub async fn rename_folder(
    lib: State<'_, Library>,
    name: String,
    new_name: String,
) -> Result<Vec<Folder>, String> {
    with_folders(&lib, |d| rename_folder_in(d, &name, &new_name))
}

#[tauri::command]
pub async fn delete_folder(lib: State<'_, Library>, name: String) -> Result<Vec<Folder>, String> {
    with_folders(&lib, |d| delete_folder_in(d, &name))
}

#[tauri::command]
pub async fn set_in_folder(
    lib: State<'_, Library>,
    folder: String,
    names: Vec<String>,
    add: bool,
) -> Result<Vec<Folder>, String> {
    with_folders(&lib, |d| set_in_folder_in(d, &folder, &names, add))
}

/// Starts (or retargets) the watcher and the asset-protocol scope for `dir`.
fn ensure_watch(app: &AppHandle, lib: &Library, dir: &Path) {
    use notify::{RecursiveMode, Watcher};
    let _ = std::fs::create_dir_all(dir);
    let _ = app.asset_protocol_scope().allow_directory(dir, true);
    let mut w = lib.watcher.lock().unwrap_or_else(|e| e.into_inner());
    if w.as_ref().is_some_and(|(p, _)| p == dir) {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let root = dir.to_path_buf();
    let watcher = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
        if let Ok(ev) = ev
            && ev.paths.iter().any(|p| {
                p.parent() == Some(root.as_path())
                    && p.extension().is_some_and(|x| x == "mp4" || x == "json")
            })
        {
            let _ = tx.send(());
        }
    });
    let Ok(mut watcher) = watcher else { return };
    if watcher.watch(dir, RecursiveMode::NonRecursive).is_err() {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        // Debounce bursts; ends when the watcher (sender) is dropped.
        while rx.recv().is_ok() {
            std::thread::sleep(Duration::from_millis(400));
            while rx.try_recv().is_ok() {}
            let _ = app.emit("clips-changed", ());
        }
    });
    *w = Some((dir.to_path_buf(), watcher));
}

#[tauri::command]
pub async fn list_clips(app: AppHandle, lib: State<'_, Library>) -> Result<Vec<ClipInfo>, String> {
    let dir = clips_dir()?;
    ensure_watch(&app, &lib, &dir);
    let app2 = app.clone();
    tauri::async_runtime::spawn_blocking(move || scan(&dir, &app2.state::<Library>()))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn thumbnail(app: AppHandle, name: String) -> Result<String, String> {
    valid_name(&name)?;
    let dir = clips_dir()?;
    let out = meta_dir(&dir).join("thumbs").join(format!("{name}.jpg"));
    if out.exists() {
        return Ok(out.to_string_lossy().into_owned());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let lib = app.state::<Library>();
        {
            let mut n = lib.thumb_slots.lock().unwrap_or_else(|e| e.into_inner());
            while *n >= MAX_THUMB_JOBS {
                n = lib.thumb_cv.wait(n).unwrap_or_else(|e| e.into_inner());
            }
            *n += 1;
        }
        let clip = dir.join(&name);
        let at = std::fs::read_to_string(clip.with_extension("json"))
            .ok()
            .and_then(|s| serde_json::from_str::<Sidecar>(&s).ok())
            .and_then(|s| s.markers.first().map(|m| (m.t - 0.5).max(0.0)))
            .unwrap_or(1.0);
        let r = media::thumbnail(&clip, at, &out)
            .or_else(|_| media::thumbnail(&clip, 0.0, &out))
            .map(|()| out.to_string_lossy().into_owned())
            .map_err(|e| format!("{e:#}"));
        *lib.thumb_slots.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        lib.thumb_cv.notify_one();
        r
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn set_favorite(lib: State<'_, Library>, name: String, favorite: bool) -> Result<(), String> {
    valid_name(&name)?;
    let dir = clips_dir()?;
    let _g = lib.index_lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut favs: Vec<String> = cleanup::load_favorites(&dir).into_iter().collect();
    favs.retain(|f| f != &name);
    if favorite {
        favs.push(name);
    }
    favs.sort();
    let md = meta_dir(&dir);
    std::fs::create_dir_all(&md).map_err(|e| e.to_string())?;
    let s = serde_json::to_string_pretty(&favs).map_err(|e| e.to_string())?;
    std::fs::write(md.join("favorites.json"), s).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn delete_clip(app: AppHandle, name: String) -> Result<(), String> {
    valid_name(&name)?;
    let dir = clips_dir()?;
    tauri::async_runtime::spawn_blocking(move || {
        let clip = dir.join(&name);
        cleanup::recycle(&clip).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(clip.with_extension("json"));
        let _ = std::fs::remove_file(meta_dir(&dir).join("thumbs").join(format!("{name}.jpg")));
        let _ = std::fs::remove_dir_all(crate::editor::cache_dir(&dir, &name));
        let lib = app.state::<Library>();
        let _g = lib.index_lock.lock().unwrap_or_else(|e| e.into_inner());
        let favs: Vec<String> = cleanup::load_favorites(&dir)
            .into_iter()
            .filter(|f| f != &name)
            .collect();
        if let Ok(s) = serde_json::to_string_pretty(&favs) {
            let _ = std::fs::write(meta_dir(&dir).join("favorites.json"), s);
        }
        if let Err(e) = remove_from_folders(&dir, &name) {
            tracing::warn!("{name} not removed from folders: {e}");
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn reveal_clip(name: String) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    valid_name(&name)?;
    let p = clips_dir()?.join(&name);
    Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", p.display()))
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn open_clips_folder() -> Result<(), String> {
    let d = clips_dir()?;
    let _ = std::fs::create_dir_all(&d);
    Command::new("explorer.exe")
        .arg(d)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn storage_usage() -> Result<StorageUsage, String> {
    let cfg = Config::load_or_create_at(&crate::config_path()?).map_err(|e| format!("{e:#}"))?;
    let dir = cfg.resolved_clips_dir();
    tauri::async_runtime::spawn_blocking(move || {
        let (mut used, mut count) = (0u64, 0usize);
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if valid_name(&n).is_ok() {
                    used += e.metadata().map_or(0, |m| m.len());
                    count += 1;
                }
            }
        }
        StorageUsage {
            used_bytes: used,
            free_bytes: crate::sys::free_space(&dir),
            clip_count: count,
            cleanup_enabled: cfg.storage.cleanup_enabled,
            cleanup_max_gb: cfg.storage.cleanup_max_gb,
        }
    })
    .await
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "Streak_CS2_2026-01-01_10-00-00.mp4";
    const B: &str = "Streak_CS2_2026-01-01_11-00-00.mp4";

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(tag: &str) -> Self {
            let d = std::env::temp_dir().join(format!("streak-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Self(d)
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn names(folders: &[Folder]) -> Vec<&str> {
        folders.iter().map(|f| f.name.as_str()).collect()
    }

    #[test]
    fn folders_create_rename_delete() {
        let t = Tmp::new("folders-crud");
        let d = &t.0;
        assert!(load_folders(d).unwrap().is_empty());
        create_folder_in(d, "  Best  ").unwrap();
        create_folder_in(d, "Funny").unwrap();
        for bad in ["", "   ", "a\tb", &"x".repeat(41), "best", "FUNNY"] {
            assert!(create_folder_in(d, bad).is_err(), "{bad:?}");
        }
        assert!(rename_folder_in(d, "Funny", "BEST").is_err());
        assert!(rename_folder_in(d, "Nope", "New").is_err());
        rename_folder_in(d, "Best", "best").unwrap();
        create_folder_in(d, &"x".repeat(40)).unwrap();
        let left = delete_folder_in(d, "Funny").unwrap();
        assert_eq!(names(&left), ["best", "x".repeat(40).as_str()]);
        assert_eq!(load_folders(d).unwrap(), left);
        assert!(!meta_dir(d).join("folders.json.tmp").exists());
    }

    #[test]
    fn folders_membership() {
        let t = Tmp::new("folders-members");
        let d = &t.0;
        create_folder_in(d, "one").unwrap();
        create_folder_in(d, "two").unwrap();
        let both = [A.to_string(), B.to_string()];
        set_in_folder_in(d, "one", &both, true).unwrap();
        let f = set_in_folder_in(d, "one", &both, true).unwrap();
        assert_eq!(f[0].clips, both);
        let f = set_in_folder_in(d, "two", &both[..1], true).unwrap();
        assert_eq!(f[1].clips, [A]);
        set_in_folder_in(d, "one", &both[1..], false).unwrap();
        let f = set_in_folder_in(d, "one", &both[1..], false).unwrap();
        assert_eq!(f[0].clips, [A]);
        assert!(set_in_folder_in(d, "one", &["../x.mp4".into()], true).is_err());
        assert!(set_in_folder_in(d, "nope", &both, true).is_err());
        remove_from_folders(d, A).unwrap();
        assert!(load_folders(d).unwrap().iter().all(|f| f.clips.is_empty()));
    }

    #[test]
    fn corrupt_folders_file_is_left_alone() {
        let t = Tmp::new("folders-corrupt");
        let d = &t.0;
        std::fs::create_dir_all(meta_dir(d)).unwrap();
        let p = meta_dir(d).join("folders.json");
        std::fs::write(&p, "[{\"name\":").unwrap();
        assert!(load_folders(d).is_err());
        assert!(create_folder_in(d, "new").is_err());
        assert!(rename_folder_in(d, "a", "b").is_err());
        assert!(delete_folder_in(d, "a").is_err());
        assert!(set_in_folder_in(d, "a", &[A.into()], true).is_err());
        assert!(remove_from_folders(d, A).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "[{\"name\":");
    }

    #[test]
    fn sidecar_weapon_is_optional() {
        let side: Sidecar = serde_json::from_str(
            r#"{"markers":[{"kind":"kill","t":1.0,"weapon":"ak47"},{"kind":"kill","t":2.0}]}"#,
        )
        .unwrap();
        let out: Vec<MarkerOut> = side.markers.into_iter().map(MarkerOut::from).collect();
        assert_eq!(out[0].weapon.as_deref(), Some("ak47"));
        assert_eq!(out[1].weapon, None);
        let json = serde_json::to_string(&out[1]).unwrap();
        assert!(!json.contains("weapon"), "{json}");
    }
}
