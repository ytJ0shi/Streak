//! CS2 discovery and `gamestate_integration_streak.cfg` management. Never touches other cfgs.
use anyhow::{Context, Result, anyhow};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const CFG_NAME: &str = "gamestate_integration_streak.cfg";

/// Extract all double-quoted strings from VDF-ish text.
fn quoted(text: &str) -> Vec<String> {
    text.split('"')
        .skip(1)
        .step_by(2)
        .map(|x| x.replace("\\\\", "\\"))
        .collect()
}

fn steam_root() -> PathBuf {
    std::env::var("STEAM_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(r"C:\Program Files (x86)\Steam"))
}

/// Finds `<CS2>\game\csgo\cfg` via libraryfolders.vdf (app 730).
pub fn find_cfg_dir() -> Result<PathBuf> {
    find_cfg_dir_in(&steam_root())
}

fn find_cfg_dir_in(root: &Path) -> Result<PathBuf> {
    let vdf = fs::read_to_string(root.join("steamapps/libraryfolders.vdf"))
        .context("reading libraryfolders.vdf")?;
    let q = quoted(&vdf);
    let mut libs: Vec<PathBuf> = q
        .windows(2)
        .filter(|w| w[0] == "path")
        .map(|w| PathBuf::from(&w[1]))
        .collect();
    libs.insert(0, root.to_path_buf());
    for lib in libs {
        let Ok(m) = fs::read_to_string(lib.join("steamapps/appmanifest_730.acf")) else {
            continue;
        };
        let q = quoted(&m);
        let dir = q
            .windows(2)
            .find(|w| w[0] == "installdir")
            .map(|w| w[1].clone())
            .unwrap_or_default();
        let cfg = lib.join("steamapps/common").join(dir).join("game/csgo/cfg");
        if cfg.is_dir() {
            return Ok(cfg);
        }
    }
    Err(anyhow!("CS2 (app 730) not found"))
}

fn port_of(uri: &str) -> Option<u16> {
    let rest = uri.split("://").nth(1)?.split('/').next()?;
    rest.rsplit(':').next()?.parse().ok()
}

fn cfg_value(text: &str, key: &str) -> Option<String> {
    let q = quoted(text);
    q.windows(2)
        .find(|w| w[0].eq_ignore_ascii_case(key))
        .map(|w| w[1].clone())
}

/// Random-enough token to tell our payloads from other consumers' on localhost.
pub fn gen_token() -> String {
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let a = n
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let b = (n ^ ((std::process::id() as u128) << 32)).wrapping_mul(0x9E3779B97F4A7C15);
    format!("{:016x}{:016x}", a as u64, b as u64)
}

/// Port to use: `want`, unless another GSI cfg in `cfg_dir` uses it or it can't be bound.
/// Our own cfg's port is always acceptable (the listener may be bound by us).
pub fn pick_port(cfg_dir: &Path, want: u16) -> u16 {
    let mut used = Vec::new();
    if let Ok(rd) = fs::read_dir(cfg_dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name == CFG_NAME
                || !(name.starts_with("gamestate_integration_") && name.ends_with(".cfg"))
            {
                continue;
            }
            let text = fs::read_to_string(e.path()).unwrap_or_default();
            used.extend(cfvalue_port(&text));
        }
    }
    let mut p = want.max(1024);
    loop {
        if !used.contains(&p) && std::net::TcpListener::bind(("127.0.0.1", p)).is_ok() {
            return p;
        }
        p = p.checked_add(1).unwrap_or(1024);
    }
}

fn cfvalue_port(text: &str) -> Option<u16> {
    port_of(&cfg_value(text, "uri")?)
}

fn render(port: u16, token: &str) -> String {
    format!(
        "\"Streak Game State Integration\"\n{{\n\t\"uri\"\t\"http://127.0.0.1:{port}\"\n\t\"timeout\"\t\"5.0\"\n\t\"buffer\"\t\"0.0\"\n\t\"throttle\"\t\"0.0\"\n\t\"heartbeat\"\t\"10.0\"\n\t\"auth\"\n\t{{\n\t\t\"token\"\t\"{token}\"\n\t}}\n\t\"data\"\n\t{{\n\t\t\"provider\"\t\"1\"\n\t\t\"map\"\t\"1\"\n\t\t\"round\"\t\"1\"\n\t\t\"player_id\"\t\"1\"\n\t\t\"player_state\"\t\"1\"\n\t\t\"player_match_stats\"\t\"1\"\n\t}}\n}}\n"
    )
}

/// Our installed cfg as `(port, token)`, if present.
pub fn installed_cfg() -> Option<(u16, String)> {
    let text = fs::read_to_string(find_cfg_dir().ok()?.join(CFG_NAME)).ok()?;
    Some((cfvalue_port(&text)?, cfg_value(&text, "token")?))
}

/// Writes our cfg only if missing or different. Returns `true` if the file was written
/// (CS2 must then be restarted to pick it up).
pub fn install_cfg(port: u16, token: &str) -> Result<bool> {
    install_cfg_in(&find_cfg_dir()?, port, token)
}

fn install_cfg_in(dir: &Path, port: u16, token: &str) -> Result<bool> {
    let path = dir.join(CFG_NAME);
    let want = render(port, token);
    if fs::read_to_string(&path).is_ok_and(|cur| cur == want) {
        return Ok(false);
    }
    fs::write(&path, want).with_context(|| format!("writing {}", path.display()))?;
    Ok(true)
}

/// Removes our cfg; Ok if already absent.
pub fn uninstall_cfg() -> Result<()> {
    let path = find_cfg_dir()?.join(CFG_NAME);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_and_install() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let lib = root.join("lib2");
        fs::create_dir_all(root.join("steamapps")).unwrap();
        let lib_s = lib.to_string_lossy().replace('\\', "\\\\");
        fs::write(
            root.join("steamapps/libraryfolders.vdf"),
            format!("\"libraryfolders\"\n{{\n\"1\"\n{{\n\"path\"\t\"{lib_s}\"\n}}\n}}\n"),
        )
        .unwrap();
        fs::create_dir_all(lib.join("steamapps")).unwrap();
        fs::write(
            lib.join("steamapps/appmanifest_730.acf"),
            "\"AppState\"\n{\n\"installdir\"\t\"Counter-Strike Global Offensive\"\n}\n",
        )
        .unwrap();
        let cfg = lib.join("steamapps/common/Counter-Strike Global Offensive/game/csgo/cfg");
        fs::create_dir_all(&cfg).unwrap();
        assert_eq!(find_cfg_dir_in(root).unwrap(), cfg);

        assert!(install_cfg_in(&cfg, 38475, "tok").unwrap());
        assert!(!install_cfg_in(&cfg, 38475, "tok").unwrap());
        assert!(install_cfg_in(&cfg, 38476, "tok").unwrap());
        let text = fs::read_to_string(cfg.join(CFG_NAME)).unwrap();
        assert_eq!(cfvalue_port(&text), Some(38476));
        assert_eq!(cfg_value(&text, "token").as_deref(), Some("tok"));
    }

    #[test]
    fn pick_port_skips_other_cfgs() {
        let d = tempfile::tempdir().unwrap();
        fs::write(
            d.path().join("gamestate_integration_other.cfg"),
            "\"x\"\n{\n\"uri\" \"http://127.0.0.1:39500\"\n}\n",
        )
        .unwrap();
        assert_eq!(pick_port(d.path(), 39500), 39501);
    }

    #[test]
    fn token_differs_in_format() {
        assert_eq!(gen_token().len(), 32);
    }
}
