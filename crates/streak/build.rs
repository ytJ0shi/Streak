//! Copies the FFmpeg runtime DLLs next to the built exe so it runs without PATH changes.
use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let bin = manifest.join("../../third_party/ffmpeg-n8.1-latest-win64-lgpl-shared-8.1/bin");
    println!("cargo:rerun-if-changed={}", bin.display());
    println!("cargo:rerun-if-changed=build.rs");
    // OUT_DIR = target/<profile>/build/streak-<hash>/out -> target/<profile>
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let Some(profile_dir) = out.ancestors().nth(3) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&bin) else {
        println!("cargo:warning=FFmpeg bin dir not found: {}", bin.display());
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("dll")) {
            let dest = profile_dir.join(p.file_name().unwrap());
            if let Err(err) = std::fs::copy(&p, &dest) {
                println!("cargo:warning=copy {} failed: {err}", p.display());
            }
        }
    }
}
