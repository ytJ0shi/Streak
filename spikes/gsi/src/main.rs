//! Spike C: CS2 GSI listener coexisting with other GSI consumers.
mod events;

use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const CFG_NAME: &str = "gamestate_integration_streak.cfg";
const DEFAULT_PORT: u16 = 38475;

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

fn find_cfg_dir() -> Result<PathBuf, String> {
    let root = steam_root();
    let vdf = fs::read_to_string(root.join("steamapps/libraryfolders.vdf"))
        .map_err(|e| format!("libraryfolders.vdf: {e}"))?;
    let q = quoted(&vdf);
    let mut libs: Vec<PathBuf> = q
        .windows(2)
        .filter(|w| w[0] == "path")
        .map(|w| PathBuf::from(&w[1]))
        .collect();
    libs.insert(0, root);
    for lib in libs {
        let manifest = lib.join("steamapps/appmanifest_730.acf");
        let Ok(m) = fs::read_to_string(&manifest) else {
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
    Err("CS2 (app 730) not found".into())
}

struct CfgInfo {
    name: String,
    uri: String,
    token: String,
}

fn existing_cfgs(dir: &Path) -> Vec<CfgInfo> {
    let mut v = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else { return v };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !(name.starts_with("gamestate_integration_") && name.ends_with(".cfg")) {
            continue;
        }
        let text = fs::read_to_string(e.path()).unwrap_or_default();
        let q = quoted(&text);
        let get = |k: &str| {
            q.windows(2)
                .find(|w| w[0].eq_ignore_ascii_case(k))
                .map(|w| w[1].clone())
                .unwrap_or_default()
        };
        v.push(CfgInfo {
            name,
            uri: get("uri"),
            token: get("token"),
        });
    }
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

fn port_of(uri: &str) -> Option<u16> {
    let rest = uri.split("://").nth(1)?.split('/').next()?;
    rest.rsplit(':').next()?.parse().ok()
}

fn gen_token() -> String {
    // Not security-critical: just distinguishes our payloads from others' on localhost.
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let a = n
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let b = (n ^ (std::process::id() as u128) << 32).wrapping_mul(0x9E3779B97F4A7C15);
    format!("{:016x}{:016x}", a as u64, b as u64)
}

fn pick_port(existing: &[CfgInfo], want: Option<u16>) -> u16 {
    let used: Vec<u16> = existing.iter().filter_map(|c| port_of(&c.uri)).collect();
    let mut p = want.unwrap_or(DEFAULT_PORT);
    loop {
        if !used.contains(&p) && std::net::TcpListener::bind(("127.0.0.1", p)).is_ok() {
            return p;
        }
        p += 1;
    }
}

fn arg_val(args: &[String], key: &str) -> Option<String> {
    args.iter()
        .position(|a| a == key)
        .and_then(|i| args.get(i + 1).cloned())
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("");
    match cmd {
        "discover" => {
            let dir = find_cfg_dir()?;
            println!("cfg dir: {}", dir.display());
            for c in existing_cfgs(&dir) {
                println!("  {}  uri={}  token={}", c.name, c.uri, c.token);
            }
        }
        "install" => {
            let dir = find_cfg_dir()?;
            let ex = existing_cfgs(&dir);
            let port = pick_port(&ex, arg_val(&args, "--port").and_then(|p| p.parse().ok()));
            let token = gen_token();
            let cfg = format!(
                "\"Streak Game State Integration\"\n{{\n\t\"uri\"\t\"http://127.0.0.1:{port}\"\n\t\"timeout\"\t\"5.0\"\n\t\"buffer\"\t\"0.0\"\n\t\"throttle\"\t\"0.0\"\n\t\"heartbeat\"\t\"10.0\"\n\t\"auth\"\n\t{{\n\t\t\"token\"\t\"{token}\"\n\t}}\n\t\"data\"\n\t{{\n\t\t\"provider\"\t\"1\"\n\t\t\"map\"\t\"1\"\n\t\t\"round\"\t\"1\"\n\t\t\"player_id\"\t\"1\"\n\t\t\"player_state\"\t\"1\"\n\t\t\"player_match_stats\"\t\"1\"\n\t}}\n}}\n"
            );
            let path = dir.join(CFG_NAME);
            fs::write(&path, cfg).map_err(|e| e.to_string())?;
            println!(
                "wrote {} (port {port}). Restart CS2 to load it.",
                path.display()
            );
        }
        "uninstall" => {
            let path = find_cfg_dir()?.join(CFG_NAME);
            match fs::remove_file(&path) {
                Ok(()) => println!("removed {}", path.display()),
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
        "listen" => listen(&args)?,
        _ => println!(
            "usage: spike-gsi <discover|install [--port N]|uninstall|listen [--port N --token T]>"
        ),
    }
    Ok(())
}

fn listen(args: &[String]) -> Result<(), String> {
    // Defaults come from our installed cfg.
    let ours = find_cfg_dir()
        .ok()
        .and_then(|d| existing_cfgs(&d).into_iter().find(|c| c.name == CFG_NAME));
    let port = arg_val(args, "--port")
        .and_then(|p| p.parse().ok())
        .or(ours.as_ref().and_then(|c| port_of(&c.uri)))
        .unwrap_or(DEFAULT_PORT);
    let token = arg_val(args, "--token")
        .or(ours.map(|c| c.token))
        .ok_or("no token: run install or pass --token")?;
    fs::create_dir_all("spikes/gsi/out").map_err(|e| e.to_string())?;
    let mut log: File = OpenOptions::new()
        .create(true)
        .append(true)
        .open("spikes/gsi/out/payloads.jsonl")
        .map_err(|e| e.to_string())?;
    let server = tiny_http::Server::http(("127.0.0.1", port)).map_err(|e| e.to_string())?;
    println!("listening on 127.0.0.1:{port}, logging to spikes/gsi/out/payloads.jsonl");
    let t0 = Instant::now();
    let mut tracker = events::Tracker::default();
    for mut req in server.incoming_requests() {
        let mut body = String::new();
        let _ = req.as_reader().read_to_string(&mut body);
        let mono_us = t0.elapsed().as_micros() as u64; // Instant is QPC-backed on Windows
        let _ = req.respond(tiny_http::Response::empty(200)); // respond immediately
        let Ok(p) = serde_json::from_str::<Value>(&body) else {
            continue;
        };
        if p.pointer("/auth/token").and_then(Value::as_str) != Some(token.as_str()) {
            continue;
        }
        let unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let _ = writeln!(
            log,
            "{}",
            json!({"mono_us": mono_us, "unix_ms": unix_ms, "payload": p})
        );
        for ev in tracker.feed(&p) {
            println!("[{:>10.3}s] {:?}", mono_us as f64 / 1e6, ev);
            let _ = writeln!(
                log,
                "{}",
                json!({"mono_us": mono_us, "unix_ms": unix_ms, "event": format!("{ev:?}")})
            );
        }
        let _ = log.flush();
    }
    Ok(())
}
