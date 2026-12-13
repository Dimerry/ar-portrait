//! Duplicate-target arbitration: two library entries matching the same
//! physical picture must produce one reported target, not two overlays.

use nalgebra::Matrix3;
use tracear_core::homography::dlt;
use tracear_core::image::{warp_onto_aa, GrayImage};
use tracear_core::marker::{compile_marker, CompileConfig};
use tracear_core::pipeline::{MarkerStatus, Pipeline};
use tracear_core::synthetic;

fn scene_with(img: &GrayImage) -> GrayImage {
    let quad = [(180.0, 90.0), (470.0, 110.0), (450.0, 380.0), (160.0, 350.0)];
    let src = [(0.0, 0.0), (320.0, 0.0), (320.0, 320.0), (0.0, 320.0)];
    let h: Matrix3<f64> = dlt(&src, &quad).unwrap();
    let bg = synthetic::textured_image(640, 480, 42);
    let mut f = warp_onto_aa(img, &h.try_inverse().unwrap(), &bg);
    synthetic::add_gaussian_noise(&mut f, 2.0, 5);
    f
}

fn scene_with_two(a: &GrayImage, b: &GrayImage) -> GrayImage {
    let src = [(0.0, 0.0), (320.0, 0.0), (320.0, 320.0), (0.0, 320.0)];
    let quad_a = [(60.0, 100.0), (300.0, 110.0), (290.0, 340.0), (50.0, 330.0)];
    let quad_b = [(340.0, 100.0), (580.0, 110.0), (570.0, 340.0), (330.0, 330.0)];
    let h_a: Matrix3<f64> = dlt(&src, &quad_a).unwrap();
    let h_b: Matrix3<f64> = dlt(&src, &quad_b).unwrap();
    let bg = synthetic::textured_image(640, 480, 42);
    let f = warp_onto_aa(a, &h_a.try_inverse().unwrap(), &bg);
    let mut f = warp_onto_aa(b, &h_b.try_inverse().unwrap(), &f);
    synthetic::add_gaussian_noise(&mut f, 2.0, 5);
    f
}

#[test]
fn identical_library_entries_report_one_target() {
    let img = synthetic::textured_image(320, 320, 7);
    let mut pipeline = Pipeline::new();
    for _ in 0..2 {
        pipeline.add_marker(compile_marker(&img, &CompileConfig::default()));
    }
    let scene = scene_with(&img);
    let mut t = 0.0;
    let mut winner = None;
    for frame in 0..5u64 {
        let results = pipeline.process(&scene, t);
        t += 33.0;
        let found: Vec<usize> = results
            .iter()
            .enumerate()
            .filter(|(_, r)| r.status != MarkerStatus::NotFound)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(found.len(), 1, "frame {frame}: expected one target, got {found:?}");
        if let Some(w) = winner {
            assert_eq!(found[0], w, "frame {frame}: arbitration flickered");
        } else {
            winner = Some(found[0]);
        }
    }
}

#[test]
fn side_by_side_targets_are_both_reported() {
    let a = synthetic::textured_image(320, 320, 7);
    let b = synthetic::textured_image(320, 320, 8);
    let mut pipeline = Pipeline::new();
    pipeline.add_marker(compile_marker(&a, &CompileConfig::default()));
    pipeline.add_marker(compile_marker(&b, &CompileConfig::default()));
    let scene = scene_with_two(&a, &b);
    let mut t = 0.0;
    for frame in 0..5u64 {
        let results = pipeline.process(&scene, t);
        t += 33.0;
        let found = results
            .iter()
            .filter(|r| r.status != MarkerStatus::NotFound)
            .count();
        assert_eq!(found, 2, "frame {frame}: distinct targets must not be suppressed");
    }
}
