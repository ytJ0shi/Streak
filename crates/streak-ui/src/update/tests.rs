//! Runs the real plugin against a local server. The endpoint override lives only in this test module.
//! `testdata/update/` is signed for version 9.9.9 with a throwaway key whose private half was discarded.

use super::{MAX_NOTES, find, info};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use tauri::test::{MockRuntime, mock_builder, mock_context, noop_assets};
use tauri_plugin_updater::Error;

const PAYLOAD: &[u8] = include_bytes!("../../testdata/update/payload.bin");
const SIG: &str = include_str!("../../testdata/update/payload.bin.sig");
const PUBKEY: &str = include_str!("../../testdata/update/test.pub");

/// Serves `latest.json` announcing `version`, and `file` as the download.
fn serve(version: &str, signature: &str, file: Vec<u8>) -> String {
    serve_notes(version, signature, file, None)
}

fn serve_notes(version: &str, signature: &str, file: Vec<u8>, notes: Option<&str>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let manifest = serde_json::json!({
        "version": version,
        "notes": notes,
        "platforms": { "windows-x86_64": { "signature": signature.trim(), "url": format!("{base}/setup.exe") } }
    })
    .to_string()
    .into_bytes();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let mut r = BufReader::new(s.try_clone().unwrap());
            let (mut request, mut line) = (String::new(), String::new());
            let _ = r.read_line(&mut request);
            while r.read_line(&mut line).is_ok_and(|n| n > 2) {
                line.clear();
            }
            let body = if request.contains("/setup.exe") {
                &file
            } else {
                &manifest
            };
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(body);
        }
    });
    format!("{base}/latest.json")
}

/// Check and download exactly as the app does; `Ok` holds the verified bytes.
fn fetch(endpoint: String, pubkey: &str) -> tauri_plugin_updater::Result<Option<Vec<u8>>> {
    let app = app(endpoint, pubkey);
    tauri::async_runtime::block_on(async {
        match find(app.handle()).await? {
            Some(u) => u.download(|_, _| {}, || {}).await.map(Some),
            None => Ok(None),
        }
    })
}

fn app(endpoint: String, pubkey: &str) -> tauri::App<MockRuntime> {
    let mut context = mock_context(noop_assets());
    context.config_mut().plugins.0.insert(
        "updater".into(),
        serde_json::json!({
            "pubkey": pubkey.trim(),
            "endpoints": [endpoint],
            "requireSignedVersion": true,
            "dangerousInsecureTransportProtocol": true
        }),
    );
    mock_builder()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .build(context)
        .unwrap()
}

/// The notes the UI gets for a manifest with these.
fn notes_shown(notes: Option<&str>) -> Option<String> {
    let endpoint = serve_notes("9.9.9", SIG, PAYLOAD.to_vec(), notes);
    let app = app(endpoint, PUBKEY);
    let update = tauri::async_runtime::block_on(find(app.handle()));
    info(&update.unwrap().unwrap()).notes
}

#[test]
fn passes_the_release_notes_through() {
    let notes = "## 9.9.9\n\n- **Speed**: 0.25× to 4×";
    assert_eq!(notes_shown(Some(notes)).as_deref(), Some(notes));
}

#[test]
fn has_no_notes_when_the_manifest_has_none() {
    assert_eq!(notes_shown(None), None);
    assert_eq!(notes_shown(Some("  \n")), None);
}

#[test]
fn caps_oversized_notes_at_a_character_boundary() {
    // Two bytes each, shifted by one so the cap falls inside a character.
    let notes = format!("a{}", "×".repeat(MAX_NOTES));
    let shown = notes_shown(Some(&notes)).unwrap();
    assert_eq!(shown.len(), MAX_NOTES - 1);
    assert!(notes.starts_with(&shown));
}

#[test]
fn accepts_a_correctly_signed_update() {
    let got = fetch(serve("9.9.9", SIG, PAYLOAD.to_vec()), PUBKEY).unwrap();
    assert_eq!(got.as_deref(), Some(PAYLOAD));
}

#[test]
fn rejects_a_tampered_file() {
    let mut file = PAYLOAD.to_vec();
    file[0] ^= 1;
    let got = fetch(serve("9.9.9", SIG, file), PUBKEY);
    assert!(matches!(got, Err(Error::Minisign(_))), "{got:?}");
}

#[test]
fn rejects_an_old_signature_announced_as_a_newer_version() {
    let got = fetch(serve("10.0.0", SIG, PAYLOAD.to_vec()), PUBKEY);
    assert!(
        matches!(got, Err(Error::SignedVersionMismatch { .. })),
        "{got:?}"
    );
}

#[test]
fn rejects_a_signature_from_another_key() {
    let endpoint = serve("9.9.9", SIG, PAYLOAD.to_vec());
    let got = fetch(endpoint, &real_config("pubkey"));
    assert!(matches!(got, Err(Error::Minisign(_))), "{got:?}");
}

fn real_config(key: &str) -> String {
    let conf: serde_json::Value =
        serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
    conf["plugins"]["updater"][key].as_str().unwrap().to_owned()
}

/// Release workflow: the built `latest.json` and installer must be accepted by the key in
/// tauri.conf.json. `STREAK_RELEASE_DIR` holds both files.
#[test]
#[ignore = "needs a signed release build"]
fn release_artifacts_verify() {
    let dir = std::path::PathBuf::from(std::env::var_os("STREAK_RELEASE_DIR").unwrap());
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("latest.json")).unwrap()).unwrap();
    let version = manifest["version"].as_str().unwrap();
    let platform = &manifest["platforms"]["windows-x86_64"];
    let name = platform["url"]
        .as_str()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap();
    let file = std::fs::read(dir.join(name)).unwrap();
    let signature = platform["signature"].as_str().unwrap();
    let got = fetch(
        serve(version, signature, file.clone()),
        &real_config("pubkey"),
    )
    .unwrap();
    assert_eq!(got, Some(file));
}
