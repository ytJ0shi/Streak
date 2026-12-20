use super::*;

/// Parse a binary PPM (P6) fixture into BGRA.
fn load(ppm: &[u8]) -> (Vec<u8>, u32, u32) {
    let mut pos = 0;
    let mut tok = || {
        while ppm[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let st = pos;
        while !ppm[pos].is_ascii_whitespace() {
            pos += 1;
        }
        std::str::from_utf8(&ppm[st..pos]).unwrap().to_string()
    };
    assert_eq!(tok(), "P6");
    let (w, h): (u32, u32) = (tok().parse().unwrap(), tok().parse().unwrap());
    assert_eq!(tok(), "255");
    let data = &ppm[pos + 1..];
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for p in data.as_chunks::<3>().0.iter() {
        out.extend_from_slice(&[p[2], p[1], p[0], 255]);
    }
    (out, w, h)
}

fn read(ppm: &[u8]) -> Option<u32> {
    let (b, w, h) = load(ppm);
    read_elim_counter(&b, w, h, w * 4)
}

macro_rules! fx {
    ($n:literal) => {
        include_bytes!(concat!("../../tests/fixtures/", $n, ".ppm"))
    };
}

#[test]
fn reads_counter_6_and_7() {
    assert_eq!(read(fx!("elim6_a")), Some(6));
    assert_eq!(read(fx!("elim6_b")), Some(6));
    assert_eq!(read(fx!("elim7")), Some(7));
}

#[test]
fn reads_two_digit_numbers() {
    assert_eq!(read(fx!("players13")), Some(13));
    assert_eq!(read(fx!("players12")), Some(12));
}

#[test]
fn none_on_non_hud_content() {
    assert_eq!(read(fx!("none_dark")), None);
    assert_eq!(read(fx!("none_black")), None);
    assert_eq!(read(fx!("none_scene")), None);
    assert_eq!(read(fx!("none_icon")), None);
}

#[test]
fn reads_scaled_crop_and_honours_stride() {
    let (b, w, h) = load(fx!("elim7"));
    // 2x nearest-neighbour upscale (a 4K frame), with padded rows.
    let (w2, h2, stride) = (w * 2, h * 2, w * 2 * 4 + 16);
    let mut big = vec![0u8; (stride * h2) as usize];
    for y in 0..h2 {
        for x in 0..w2 {
            let s = ((y / 2) * w + x / 2) as usize * 4;
            let d = (y * stride + x * 4) as usize;
            big[d..d + 4].copy_from_slice(&b[s..s + 4]);
        }
    }
    assert_eq!(read_elim_counter(&big, w2, h2, stride), Some(7));
}

#[test]
fn rejects_garbage_input() {
    assert_eq!(read_elim_counter(&[], 0, 0, 0), None);
    assert_eq!(read_elim_counter(&[255; 64], 76, 26, 304), None);
    assert_eq!(
        read_elim_counter(&vec![255u8; 76 * 26 * 4], 76, 26, 304),
        None
    );
}

#[test]
fn layout_anchors_top_right_and_scales() {
    let l = HudLayout::new(1920, 1080, 1.0).roi;
    assert_eq!(
        l,
        Roi {
            x: 1510,
            y: 38,
            w: 76,
            h: 26
        }
    );
    let l2 = HudLayout::new(3840, 2160, 1.0).roi;
    assert_eq!(
        l2,
        Roi {
            x: 3840 - 668 - 152,
            y: 76,
            w: 152,
            h: 52
        }
    );
    let l3 = HudLayout::new(1920, 1080, 1.5).roi;
    assert_eq!(l3.h, 39);
    assert!(l3.x + l3.w <= 1920 && l3.y + l3.h <= 1080);
}

fn feed(c: &mut ElimCounter, s: &[Option<u32>]) -> Vec<Option<u32>> {
    s.iter().map(|&v| c.on_sample(v)).collect()
}

#[test]
fn counter_reports_kill_after_two_consecutive_reads() {
    let mut c = ElimCounter::new();
    let r = feed(&mut c, &[Some(0), Some(0), Some(1), None, Some(1), Some(1)]);
    assert_eq!(r, vec![None, None, None, None, Some(1), None]);
}

#[test]
fn counter_ignores_single_glitch_and_none() {
    let mut c = ElimCounter::new();
    let r = feed(&mut c, &[Some(6), Some(6), Some(8), Some(6), None, Some(6)]);
    assert!(r.iter().all(Option::is_none));
    assert_eq!(c.baseline(), Some(6));
}

#[test]
fn counter_multi_kill_and_reset() {
    let mut c = ElimCounter::new();
    assert_eq!(
        feed(&mut c, &[Some(2), Some(2), Some(4), Some(4)])[3],
        Some(2)
    );
    // decrease = new match: relearn, no report
    let r = feed(&mut c, &[Some(0), Some(0), Some(0), Some(1), Some(1)]);
    assert_eq!(r, vec![None, None, None, None, Some(1)]);
    // absurd jump resets instead of reporting
    let r = feed(&mut c, &[Some(40), Some(40), Some(40)]);
    assert!(r.iter().all(Option::is_none));
    assert_eq!(c.baseline(), Some(40));
    c.reset();
    assert_eq!(c.baseline(), None);
}
