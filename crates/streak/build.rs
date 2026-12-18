//! Copies the FFmpeg runtime DLLs and ffmpeg.exe (export child process) next to the built exe so it runs without PATH changes.
use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let bin = manifest.join("../../third_party/ffmpeg-n8.1-latest-win64-lgpl-shared-8.1/bin");
    println!("cargo:rerun-if-changed={}", bin.display());
    println!("cargo:rerun-if-changed=build.rs");
    render_tray_icons(&manifest);
    embed_app_icon(&manifest);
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
        let is_dll = p.extension().is_some_and(|x| x.eq_ignore_ascii_case("dll"));
        let is_ffmpeg = p
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("ffmpeg.exe"));
        if is_dll || is_ffmpeg {
            let dest = profile_dir.join(p.file_name().unwrap());
            if let Err(err) = std::fs::copy(&p, &dest) {
                println!("cargo:warning=copy {} failed: {err}", p.display());
            }
        }
    }
}

/// Rasterizes the tray SVGs to 32x32 straight-alpha RGBA blobs in OUT_DIR (`tray_<name>.rgba`).
fn render_tray_icons(manifest: &std::path::Path) {
    let dir = manifest.join("../../design/ui-kit");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    for name in ["idle", "buffering", "saving"] {
        let src = dir.join(format!("streak-tray-{name}.svg"));
        println!("cargo:rerun-if-changed={}", src.display());
        let svg = std::fs::read_to_string(&src)
            .unwrap_or_else(|e| panic!("reading {}: {e}", src.display()))
            .replace("currentColor", "#ffffff");
        let tree = resvg::usvg::Tree::from_str(
            &svg,
            &resvg::usvg::Options::default(),
            &resvg::usvg::Resolvers::default(),
        )
        .unwrap_or_else(|e| panic!("parsing {}: {e}", src.display()));
        let mut pm = resvg::tiny_skia::Pixmap::new(32, 32).unwrap();
        let s = 32.0 / tree.size().width();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::from_scale(s, s),
            &mut pm.as_mut(),
        );
        let mut data = pm.data().to_vec();
        for px in data.as_chunks_mut::<4>().0 {
            let a = u32::from(px[3]);
            if a > 0 && a < 255 {
                for c in &mut px[..3] {
                    *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        std::fs::write(out.join(format!("tray_{name}.rgba")), data).unwrap();
    }
}

/// Rasterizes `streak-app-{16,32,256}.svg` into a multi-size `streak.ico` (DIB entries) and embeds it
/// as the exe icon via `winresource` (needs rc.exe from the Windows SDK; skipped with a warning otherwise).
fn embed_app_icon(manifest: &std::path::Path) {
    let dir = manifest.join("../../design/ui-kit");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let sizes = [16u32, 32, 256];
    let mut images: Vec<Vec<u8>> = Vec::new();
    for sz in sizes {
        let src = dir.join(format!("streak-app-{sz}.svg"));
        println!("cargo:rerun-if-changed={}", src.display());
        let svg = std::fs::read_to_string(&src)
            .unwrap_or_else(|e| panic!("reading {}: {e}", src.display()));
        let tree = resvg::usvg::Tree::from_str(
            &svg,
            &resvg::usvg::Options::default(),
            &resvg::usvg::Resolvers::default(),
        )
        .unwrap_or_else(|e| panic!("parsing {}: {e}", src.display()));
        let mut pm = resvg::tiny_skia::Pixmap::new(sz, sz).unwrap();
        let s = sz as f32 / tree.size().width();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::from_scale(s, s),
            &mut pm.as_mut(),
        );
        // BITMAPINFOHEADER + bottom-up premultiplied->straight BGRA + 1-bpp AND mask (all zero).
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&(sz as i32).to_le_bytes());
        dib.extend_from_slice(&(sz as i32 * 2).to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&32u16.to_le_bytes());
        dib.extend_from_slice(&[0u8; 24]);
        for y in (0..sz).rev() {
            for x in 0..sz {
                let i = ((y * sz + x) * 4) as usize;
                let px = &pm.data()[i..i + 4];
                let a = u32::from(px[3]);
                let un = |c: u8| {
                    if a == 0 || a == 255 {
                        c
                    } else {
                        ((u32::from(c) * 255 + a / 2) / a).min(255) as u8
                    }
                };
                dib.extend_from_slice(&[un(px[2]), un(px[1]), un(px[0]), px[3]]);
            }
        }
        dib.extend(std::iter::repeat_n(
            0u8,
            (sz.div_ceil(32) * 4 * sz) as usize,
        ));
        images.push(dib);
    }
    let mut ico = Vec::new();
    ico.extend_from_slice(&[0, 0, 1, 0]);
    ico.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len() as u32;
    for (sz, img) in sizes.iter().zip(&images) {
        let b = if *sz >= 256 { 0 } else { *sz as u8 };
        ico.extend_from_slice(&[b, b, 0, 0, 1, 0, 32, 0]);
        ico.extend_from_slice(&(img.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for img in &images {
        ico.extend_from_slice(img);
    }
    let path = out.join("streak.ico");
    std::fs::write(&path, ico).unwrap();
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon(path.to_str().unwrap());
        res.set("ProductName", "Streak");
        res.set("FileDescription", "Streak game clipper");
        if let Err(e) = res.compile() {
            println!("cargo:warning=could not embed the app icon: {e}");
        }
    }
}
