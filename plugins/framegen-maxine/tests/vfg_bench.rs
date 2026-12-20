//! Hardware benchmark: needs the Maxine SDK with the VFG feature and an
//! RTX 40/50 GPU. Run with
//!   SHADOWCAST_VFX_SDK=<folder with NVVideoEffects.dll> \
//!   cargo test -p shadowcast-framegen-maxine --release -- --ignored --nocapture
#![cfg(target_os = "windows")]

use std::path::PathBuf;
use std::time::Instant;

use shadowcast_framegen_maxine::{create, MaxineSettings, Mode};

const SQUARE: u32 = 80;

/// Textured background with a bright square whose left edge is at `x`.
fn frame(w: u32, h: u32, x: u32) -> Vec<u8> {
    let mut f = Vec::with_capacity((w * h * 4) as usize);
    let y0 = h / 2 - SQUARE / 2;
    for y in 0..h {
        for col in 0..w {
            let inside = col >= x && col < x + SQUARE && y >= y0 && y < y0 + SQUARE;
            if inside {
                f.extend_from_slice(&[255, 255, 255, 255]);
            } else {
                // Low-contrast checker + gradient so optical flow has features.
                let v = 40 + ((col / 16 + y / 16) % 2) as u8 * 30 + (y * 60 / h) as u8;
                f.extend_from_slice(&[v, v / 2, 90, 255]);
            }
        }
    }
    f
}

/// Horizontal centroid of near-white pixels.
fn square_centre(f: &[u8], w: u32) -> f64 {
    let (mut sum, mut n) = (0f64, 0f64);
    for (i, px) in f.as_chunks::<4>().0.iter().enumerate() {
        if px[0] > 200 && px[1] > 200 && px[2] > 200 {
            sum += (i as u32 % w) as f64;
            n += 1.0;
        }
    }
    if n == 0.0 {
        f64::NAN
    } else {
        sum / n
    }
}

#[test]
#[ignore]
fn bench_vfg() {
    let sdk = std::env::var_os("SHADOWCAST_VFX_SDK").map(PathBuf::from);
    for (mode, mode_name) in [
        (Mode::Low, "low"),
        (Mode::Medium, "medium"),
        (Mode::High, "high"),
    ] {
        let settings = MaxineSettings {
            sdk_dir: sdk.clone(),
            model_dir: None,
            mode,
        };
        let mut vfg = create(&settings).expect("load Maxine SDK");
        for (w, h) in [(1920u32, 1080u32), (2560, 1440), (3840, 2160)] {
            let t = Instant::now();
            vfg.configure(w, h, 2).expect("configure");
            let load_s = t.elapsed().as_secs_f64();

            let (x0, x1) = (w / 2 - 200, w / 2 - 160);
            let a = frame(w, h, x0);
            let b = frame(w, h, x1);
            let mut out = vec![vec![0u8; (w * h * 4) as usize]];

            // Warm-up (also checks correctness on a fresh pair).
            vfg.interpolate(&a, &b, &mut out).expect("interpolate");
            let mid = square_centre(&out[0], w);
            let expected = (x0 + x1) as f64 / 2.0 + SQUARE as f64 / 2.0;

            // Steady state alternates the pair, as live video would (prev is
            // always the last call's next, exercising the GPU-side reuse).
            let iters = 30;
            let t = Instant::now();
            for i in 0..iters {
                let (p, n) = if i % 2 == 0 { (&b, &a) } else { (&a, &b) };
                vfg.interpolate(p, n, &mut out).expect("interpolate");
            }
            let ms = t.elapsed().as_secs_f64() * 1000.0 / iters as f64;
            println!(
                "{mode_name:>6} {w}x{h}: {ms:6.2} ms/frame incl. upload+download \
                 (load {load_s:.1}s) | square centre {mid:.1}, expected {expected:.1}"
            );
        }
    }
}
