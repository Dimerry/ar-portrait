//! ROI digital-zoom mapping: a cropped/upscaled frame must produce the same
//! full-frame homography and tracking state as the full frame.

use nalgebra::Matrix3;
use tracear_core::homography::project;
use tracear_core::image::{warp_onto_aa, warp_perspective, GrayImage};
use tracear_core::marker::{compile_marker, CompileConfig};
use tracear_core::pipeline::{MarkerStatus, Pipeline};
use tracear_core::roi::Roi;
use tracear_core::synthetic;

fn render(marker: &GrayImage, bg: &GrayImage, h: &Matrix3<f64>, seed: u64) -> GrayImage {
    let mut f = warp_onto_aa(marker, &h.try_inverse().unwrap(), bg);
    synthetic::add_gaussian_noise(&mut f, 2.0, seed);
    f
}

fn roi_view(full: &GrayImage, roi: Roi, out_w: usize, out_h: usize) -> GrayImage {
    let (rx, ry, rw, rh) = roi.pixel_rect(full.w, full.h);
    let sx = rw / out_w as f64;
    let sy = rh / out_h as f64;
    let to_full = Matrix3::new(sx, 0.0, rx, 0.0, sy, ry, 0.0, 0.0, 1.0);
    warp_perspective(full, &to_full, out_w, out_h, 0)
}

fn corners(h: &Matrix3<f64>) -> [(f64, f64); 4] {
    [(0.0, 0.0), (320.0, 0.0), (320.0, 320.0), (0.0, 320.0)]
        .map(|(x, y)| project(h, x, y))
}

#[test]
fn roi_returns_full_frame_homography() {
    let marker_img = synthetic::textured_image(320, 320, 7);
    let bg = synthetic::textured_image(640, 480, 42);
    let h_gt = synthetic::trajectory_homography(320.0, 320.0, 640.0, 480.0, 0.4);
    let frame = render(&marker_img, &bg, &h_gt, 1);
    let roi = Roi { x: 0.2, y: 0.2, width: 0.6, height: 0.6 };
    let view = roi_view(&frame, roi, 640, 480);

    let mut full_pipe = Pipeline::new();
    full_pipe.add_marker(compile_marker(&marker_img, &CompileConfig::default()));
    let mut roi_pipe = Pipeline::new();
    roi_pipe.add_marker(compile_marker(&marker_img, &CompileConfig::default()));

    let full = &full_pipe.process(&frame, 0.0)[0];
    let cropped = &roi_pipe.process_roi(&view, 0.0, 640, 480, Some(roi))[0];
    assert_eq!(full.status, MarkerStatus::Detected);
    assert_eq!(cropped.status, MarkerStatus::Detected);

    let a = corners(full.homography.as_ref().unwrap());
    let b = corners(cropped.homography.as_ref().unwrap());
    let err = (0..4)
        .map(|i| ((a[i].0 - b[i].0).powi(2) + (a[i].1 - b[i].1).powi(2)).sqrt())
        .sum::<f64>()
        / 4.0;
    assert!(err < 3.0, "ROI homography corner error = {err:.3} px");
}

#[test]
fn roi_tracks_with_full_frame_state() {
    let marker_img = synthetic::textured_image(320, 320, 7);
    let bg = synthetic::textured_image(640, 480, 42);
    let h_gt = synthetic::trajectory_homography(320.0, 320.0, 640.0, 480.0, 0.4);
    let roi = Roi { x: 0.2, y: 0.2, width: 0.6, height: 0.6 };

    let mut full_pipe = Pipeline::new();
    full_pipe.add_marker(compile_marker(&marker_img, &CompileConfig::default()));
    let mut roi_pipe = Pipeline::new();
    roi_pipe.add_marker(compile_marker(&marker_img, &CompileConfig::default()));

    for f in 0..8u64 {
        let frame = render(&marker_img, &bg, &h_gt, 100 + f);
        let view = roi_view(&frame, roi, 640, 480);
        let t = f as f64 * 33.0;
        let full = &full_pipe.process(&frame, t)[0];
        let cropped = &roi_pipe.process_roi(&view, t, 640, 480, Some(roi))[0];
        assert_eq!(full.status, cropped.status, "frame {f}");
        if f > 0 {
            assert_eq!(cropped.status, MarkerStatus::Tracked, "frame {f}");
            let a = corners(full.homography.as_ref().unwrap());
            let b = corners(cropped.homography.as_ref().unwrap());
            let err = (0..4)
                .map(|i| ((a[i].0 - b[i].0).powi(2) + (a[i].1 - b[i].1).powi(2)).sqrt())
                .sum::<f64>()
                / 4.0;
            assert!(err < 0.5, "frame {f}: ROI tracking corner error = {err:.3} px");
        }
    }
}
