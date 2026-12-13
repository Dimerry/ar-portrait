//! Detection robustness sweep: small targets and poor lighting.
//!
//! Run in two worktrees (baseline vs optimized) and compare the tables:
//!   cargo run --release --example bench_robustness
//!
//! Each cell is 40 deterministic trials. The target is a 320px textured
//! marker rendered at 80..320 screen px on a 640x480 frame, under normal,
//! dim, and dim+noisy lighting. Reports detection rate, inliers and corner
//! reprojection error against the ground-truth homography.

use nalgebra::Matrix3;
use tracear_core::detector::{detect_marker, DetectorConfig};
use tracear_core::homography::{dlt, project};
use tracear_core::image::{warp_onto_aa, GrayImage};
use tracear_core::marker::{compile_marker, CompileConfig};
use tracear_core::rng::XorShift64;
use tracear_core::synthetic;

const MARKER: usize = 320;
const FW: f64 = 640.0;
const FH: f64 = 480.0;
const TRIALS: usize = 200;

fn target_quad(scale_px: f64, rng: &mut XorShift64) -> Matrix3<f64> {
    let src = [(0.0, 0.0), (MARKER as f64, 0.0), (MARKER as f64, MARKER as f64), (0.0, MARKER as f64)];
    let scale = scale_px / MARKER as f64;
    let rot = (rng.next_f64() - 0.5) * 0.5; // +-14 deg
    let keystone = (rng.next_f64() - 0.5) * 0.18;
    let cx = 180.0 + rng.next_f64() * 280.0;
    let cy = 130.0 + rng.next_f64() * 220.0;
    let (sr, cr) = rot.sin_cos();
    let quad: Vec<(f64, f64)> = src
        .iter()
        .map(|&(mx, my)| {
            let x = (mx - MARKER as f64 / 2.0) * scale;
            let y = (my - MARKER as f64 / 2.0) * scale;
            let (rx, ry) = (cr * x - sr * y, sr * x + cr * y);
            let k = 1.0 + keystone * ry / (scale_px / 2.0).max(1.0);
            (cx + rx * k, cy + ry)
        })
        .collect();
    dlt(&src, &quad).expect("target homography")
}

fn corner_error(est: &Matrix3<f64>, gt: &Matrix3<f64>) -> f64 {
    let corners = [
        (0.0, 0.0),
        (MARKER as f64, 0.0),
        (MARKER as f64, MARKER as f64),
        (0.0, MARKER as f64),
    ];
    corners
        .iter()
        .map(|&(x, y)| {
            let a = project(est, x, y);
            let b = project(gt, x, y);
            ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
        })
        .sum::<f64>()
        / 4.0
}

fn render(marker: &GrayImage, bg: &GrayImage, h_gt: &Matrix3<f64>, seed: u64, noise: f64, alpha: f64, beta: f64) -> GrayImage {
    let mut frame = warp_onto_aa(marker, &h_gt.try_inverse().unwrap(), bg);
    if alpha != 1.0 || beta != 0.0 {
        synthetic::brightness_contrast(&mut frame, alpha, beta);
    }
    if noise > 0.0 {
        synthetic::add_gaussian_noise(&mut frame, noise, seed);
    }
    frame
}

fn main() {
    let marker_img = synthetic::textured_image(MARKER, MARKER, 7);
    let marker = compile_marker(&marker_img, &CompileConfig::default());
    let bg = synthetic::textured_image(FW as usize, FH as usize, 99);
    let cfg = DetectorConfig::default();

    let conditions = [
        ("normal", 2.0, 1.0, 0.0),
        ("dim", 4.0, 0.55, -30.0),
        ("dim+noisy", 8.0, 0.50, -40.0),
    ];

    println!("target_px condition   found/{TRIALS}  med_inliers  mean_corner_err  max_corner_err");
    for &size in &[80.0, 100.0, 120.0, 140.0, 160.0, 240.0] {
        for &(name, noise, alpha, beta) in &conditions {
            let mut rng = XorShift64::new((size as u64) * 131 + (noise as u64) * 17 + 11);
            let mut found = 0usize;
            let mut inliers: Vec<usize> = Vec::new();
            let mut errs: Vec<f64> = Vec::new();
            for trial in 0..TRIALS {
                let h_gt = target_quad(size, &mut rng);
                let frame = render(
                    &marker_img,
                    &bg,
                    &h_gt,
                    10_000 + trial as u64,
                    noise,
                    alpha,
                    beta,
                );
                if let Some(det) = detect_marker(&marker, &frame, &cfg) {
                    // Reject physically implausible fits the same way the
                    // pipeline would (quad_sane is already checked inside).
                    found += 1;
                    inliers.push(det.inliers);
                    errs.push(corner_error(&det.homography, &h_gt));
                }
            }
            inliers.sort_unstable();
            errs.sort_by(f64::total_cmp);
            let med_inliers = if inliers.is_empty() { 0 } else { inliers[inliers.len() / 2] };
            let mean_err = if errs.is_empty() { 0.0 } else { errs.iter().sum::<f64>() / errs.len() as f64 };
            let max_err = errs.last().copied().unwrap_or(0.0);
            println!(
                "{size:>9.0} {name:<10} {found:>3}/{TRIALS}      {med_inliers:>4}       {mean_err:>8.3}         {max_err:>8.3}"
            );
        }
    }
}
