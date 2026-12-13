//! Session: the full runtime — detect/track pipeline + focal estimation +
//! pose estimation + SE(3) filtering, per marker. This is what the WASM
//! Engine wraps and what native benches drive.

use crate::filter::{FilteredPose, PoseFilter, PoseFilterConfig};
use crate::image::GrayImage;
use crate::marker::CompiledMarker;
use crate::pipeline::{DetectionRecord, MatchRecord, Pipeline, PipelineResult};
use crate::roi::Roi;
use crate::pose::{
    estimate_pose, marker_from_object, FocalEstimator, Intrinsics, Pose, DEFAULT_FOCAL_RATIO,
};

pub struct SessionConfig {
    pub default_focal_ratio: f64,
    pub filter: PoseFilterConfig,
    /// Consecutive not-found frames before the pose filter state resets.
    pub reset_after_misses: u32,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            default_focal_ratio: DEFAULT_FOCAL_RATIO,
            filter: PoseFilterConfig::default(),
            reset_after_misses: 10,
        }
    }
}

struct MarkerPoseState {
    phys_width: f64,
    last_pose: Option<Pose>,
    filter: PoseFilter,
    misses: u32,
}

pub struct SessionResult {
    pub tracking: PipelineResult,
    /// Filtered pose (with velocities) when the target was found and pose
    /// estimation succeeded.
    pub pose: Option<FilteredPose>,
    /// This frame's un-filtered pose measurement: zero-lag but noisy. The
    /// renderer blends toward it with speed, since motion masks noise while
    /// filter lag would show as swimming.
    pub raw: Option<Pose>,
}

pub struct Session {
    pub pipeline: Pipeline,
    pub config: SessionConfig,
    focal: FocalEstimator,
    states: Vec<MarkerPoseState>,
    /// Capture timestamp and frame size of the pending half-frame
    /// (begin/end split).
    pending_t: f64,
    pending_w: usize,
    pending_h: usize,
}

impl Session {
    pub fn new(config: SessionConfig) -> Self {
        let focal = FocalEstimator::new(config.default_focal_ratio);
        Self {
            pipeline: Pipeline::new(),
            focal,
            states: Vec::new(),
            config,
            pending_t: 0.0,
            pending_w: 0,
            pending_h: 0,
        }
    }

    pub fn add_marker(&mut self, marker: CompiledMarker, phys_width: f64) -> usize {
        let idx = self.pipeline.add_marker(marker);
        self.states.push(MarkerPoseState {
            phys_width: if phys_width > 0.0 { phys_width } else { 1.0 },
            last_pose: None,
            filter: PoseFilter::new(self.config.filter),
            misses: 0,
        });
        idx
    }

    pub fn marker(&self, index: usize) -> Option<&CompiledMarker> {
        self.pipeline.marker(index)
    }

    pub fn marker_count(&self) -> usize {
        self.pipeline.marker_count()
    }

    /// Current focal estimate as f / long side of the frame.
    pub fn focal_ratio(&self) -> f64 {
        self.focal.estimate()
    }

    /// Whether the focal estimate is externally locked. A lock survives
    /// [`reset`](Self::reset) and is only released by
    /// [`clear_focal_ratio`](Self::clear_focal_ratio).
    pub fn is_focal_locked(&self) -> bool {
        self.focal.is_locked()
    }

    /// Freezes the focal estimate at `ratio` (hardware focal × current zoom).
    /// Non-finite or non-positive values clear the lock and resume
    /// self-calibration. Observations are ignored while locked.
    pub fn set_focal_ratio(&mut self, ratio: f64) {
        if ratio.is_finite() && ratio > 0.0 {
            self.focal.lock(ratio);
        } else {
            self.focal.unlock();
        }
    }

    /// Resumes focal self-calibration from the existing samples.
    pub fn clear_focal_ratio(&mut self) {
        self.focal.unlock();
    }

    pub fn reset(&mut self) {
        self.pipeline.reset();
        for s in self.states.iter_mut() {
            s.last_pose = None;
            s.filter.reset();
            s.misses = 0;
        }
    }

    pub fn process(&mut self, frame: &GrayImage, t_ms: f64) -> Vec<SessionResult> {
        self.process_roi(frame, t_ms, frame.w, frame.h, None)
    }

    /// One frame with optional ROI digital zoom. `frame` is the cropped
    /// processed image; `full_w`/`full_h` are the full process-frame size;
    /// `roi` is normalized to that full frame. Pose/focal use full-frame
    /// homographies, so overlays are unaffected by the zoom.
    pub fn process_roi(
        &mut self,
        frame: &GrayImage,
        t_ms: f64,
        full_w: usize,
        full_h: usize,
        roi: Option<Roi>,
    ) -> Vec<SessionResult> {
        self.pending_t = t_ms;
        self.pending_w = full_w;
        self.pending_h = full_h;
        let results = self.pipeline.process_roi(frame, t_ms, full_w, full_h, roi);
        self.finish_results(results)
    }

    /// Tracking-only frame for the two-worker architecture. Does not extract
    /// frame features; [`pipeline.last_detect_indices`](Pipeline) lists the
    /// markers an external detector worker should attempt. Detections come
    /// back through [`apply_detections`](Self::apply_detections) and become
    /// visible on the next tracking frame.
    pub fn process_tracking(&mut self, frame: &GrayImage, t_ms: f64) -> Vec<SessionResult> {
        self.process_tracking_roi(frame, t_ms, frame.w, frame.h, None)
    }

    pub fn process_tracking_roi(
        &mut self,
        frame: &GrayImage,
        t_ms: f64,
        full_w: usize,
        full_h: usize,
        roi: Option<Roi>,
    ) -> Vec<SessionResult> {
        self.pending_t = t_ms;
        self.pending_w = full_w;
        self.pending_h = full_h;
        let results = self.pipeline.process_tracking_roi(frame, t_ms, full_w, full_h, roi);
        self.finish_results(results)
    }

    /// Apply detections computed by an external detector worker. `t_ms` is
    /// the capture timestamp of the frame the detector saw. Pose/filtering
    /// are intentionally not run here: the next tracking frame computes them
    /// at the current time, avoiding out-of-order filter timestamps.
    pub fn apply_detections(&mut self, t_ms: f64, records: &[DetectionRecord]) {
        for index in self.pipeline.apply_detections(t_ms, records) {
            if let Some(state) = self.states.get_mut(index as usize) {
                state.misses = 0;
            }
        }
    }

    /// Phase A of a frame; see [`process_end`](Self::process_end).
    pub fn process_begin(&mut self, frame: &GrayImage, t_ms: f64) {
        self.process_begin_roi(frame, t_ms, frame.w, frame.h, None);
    }

    pub fn process_begin_roi(
        &mut self,
        frame: &GrayImage,
        t_ms: f64,
        full_w: usize,
        full_h: usize,
        roi: Option<Roi>,
    ) {
        self.pending_t = t_ms;
        self.pending_w = full_w;
        self.pending_h = full_h;
        self.pipeline.process_begin_roi(frame, t_ms, full_w, full_h, roi);
    }

    /// Phase B with in-engine matching (CPU fallback).
    pub fn process_end_cpu(&mut self) -> Vec<SessionResult> {
        let results = self.pipeline.process_end_cpu();
        self.finish_results(results)
    }

    /// Phase B with externally computed candidate matches.
    pub fn process_end(&mut self, records: &[MatchRecord]) -> Vec<SessionResult> {
        let results = self.pipeline.process_end(records);
        self.finish_results(results)
    }

    fn finish_results(&mut self, results: Vec<PipelineResult>) -> Vec<SessionResult> {
        let t_ms = self.pending_t;
        let (fw, fh) = (self.pending_w, self.pending_h);
        let k = Intrinsics::from_focal_ratio(self.focal.estimate(), fw as f64, fh as f64);
        let mut out = Vec::with_capacity(results.len());
        for (i, r) in results.into_iter().enumerate() {
            let state = &mut self.states[i];
            let mut pose_out = None;
            let mut raw_out = None;
            match (&r.homography, r.status) {
                (Some(h), _) => {
                    state.misses = 0;
                    let marker = self.pipeline.marker(i).unwrap();
                    let (mw, mh) = (marker.width as f64, marker.height as f64);
                    // Every found frame feeds focal self-calibration (the
                    // median absorbs detection-frame noise; converging fast
                    // matters, since a wrong focal makes off-plane content
                    // swim as the viewpoint translates).
                    let h_obj = h * marker_from_object(mw, mh, state.phys_width);
                    self.focal.observe(&h_obj, fw as f64, fh as f64);
                    if let Some(p) =
                        estimate_pose(h, mw, mh, state.phys_width, &k, state.last_pose.as_ref())
                    {
                        state.last_pose = Some(p);
                        raw_out = Some(p);
                        pose_out = Some(state.filter.update(t_ms, &p));
                    }
                }
                (None, _) => {
                    state.misses += 1;
                    if state.misses >= self.config.reset_after_misses {
                        state.last_pose = None;
                        state.filter.reset();
                    }
                }
            }
            out.push(SessionResult { tracking: r, pose: pose_out, raw: raw_out });
        }
        out
    }

    /// Stateless one-shot detection (detectImage API): raw pose, no filter.
    pub fn detect_only(&self, frame: &GrayImage) -> Vec<SessionResult> {
        self.detect_only_roi(frame, frame.w, frame.h, None)
    }

    pub fn detect_only_roi(
        &self,
        frame: &GrayImage,
        full_w: usize,
        full_h: usize,
        roi: Option<Roi>,
    ) -> Vec<SessionResult> {
        let results = self.pipeline.detect_only_roi(frame, full_w, full_h, roi);
        let k = Intrinsics::from_focal_ratio(self.focal.estimate(), full_w as f64, full_h as f64);
        results
            .into_iter()
            .enumerate()
            .map(|(i, r)| {
                let raw = r.homography.as_ref().and_then(|h| {
                    let marker = self.pipeline.marker(i)?;
                    estimate_pose(
                        h,
                        marker.width as f64,
                        marker.height as f64,
                        self.states[i].phys_width,
                        &k,
                        None,
                    )
                });
                let pose = raw.map(|p| FilteredPose {
                    rotation: p.rotation,
                    translation: p.translation,
                    velocity: nalgebra::Vector3::zeros(),
                    angular_velocity: nalgebra::Vector3::zeros(),
                    pos_lag_s: 0.0,
                    rot_lag_s: 0.0,
                });
                SessionResult { tracking: r, pose, raw }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::warp_onto_aa;
    use crate::marker::{compile_marker, CompileConfig};
    use crate::pose::{object_point, project_point};
    use crate::synthetic;

    #[test]
    fn static_scene_produces_stable_filtered_pose() {
        let marker_img = synthetic::textured_image(320, 320, 7);
        let mut session = Session::new(SessionConfig::default());
        session.add_marker(compile_marker(&marker_img, &CompileConfig::default()), 1.0);
        let h_gt = synthetic::trajectory_homography(320.0, 320.0, 640.0, 480.0, 0.4);
        let bg = synthetic::textured_image(640, 480, 42);

        let corners_obj: Vec<_> = [(0.0, 0.0), (320.0, 0.0), (320.0, 320.0), (0.0, 320.0)]
            .iter()
            .map(|&(x, y)| object_point(x, y, 320.0, 320.0, 1.0))
            .collect();
        let mut projected: Vec<[(f64, f64); 4]> = Vec::new();
        for f in 0..40u64 {
            let mut frame = warp_onto_aa(&marker_img, &h_gt.try_inverse().unwrap(), &bg);
            synthetic::add_gaussian_noise(&mut frame, 2.0, 1000 + f);
            let res = &session.process(&frame, f as f64 * 33.0)[0];
            // Skip the first frames: focal self-calibration settles there.
            if f >= 10 {
                let pose = res.pose.as_ref().expect("pose should be available");
                let k = Intrinsics::from_focal_ratio(session.focal_ratio(), 640.0, 480.0);
                let p = crate::pose::Pose { rotation: pose.rotation, translation: pose.translation };
                let mut c = [(0.0, 0.0); 4];
                for (j, obj) in corners_obj.iter().enumerate() {
                    c[j] = project_point(&p, &k, obj).expect("in front of camera");
                }
                projected.push(c);
            }
        }
        // Filtered reprojected-corner jitter (M3 target < 0.15 px).
        let n = projected.len() as f64;
        let mut jitter = 0.0;
        for c in 0..4 {
            let mx = projected.iter().map(|f| f[c].0).sum::<f64>() / n;
            let my = projected.iter().map(|f| f[c].1).sum::<f64>() / n;
            let var = projected.iter().map(|f| (f[c].0 - mx).powi(2) + (f[c].1 - my).powi(2)).sum::<f64>() / n;
            jitter += var.sqrt();
        }
        jitter /= 4.0;
        assert!(jitter < 0.15, "filtered reprojected jitter = {jitter:.4} px");
    }

    #[test]
    fn pose_is_geometrically_plausible() {
        let marker_img = synthetic::textured_image(320, 320, 7);
        let mut session = Session::new(SessionConfig::default());
        session.add_marker(compile_marker(&marker_img, &CompileConfig::default()), 1.0);
        let h_gt = synthetic::trajectory_homography(320.0, 320.0, 640.0, 480.0, 0.4);
        let bg = synthetic::textured_image(640, 480, 21);
        let mut frame = warp_onto_aa(&marker_img, &h_gt.try_inverse().unwrap(), &bg);
        synthetic::add_gaussian_noise(&mut frame, 2.0, 5);
        let res = &session.process(&frame, 0.0)[0];
        let pose = res.pose.as_ref().expect("pose");
        // In front of the camera at a plausible planar-target distance
        // (marker width 1 unit, ~0.5 screen coverage -> a few units away).
        assert!(pose.translation.z > 0.5 && pose.translation.z < 10.0, "z = {}", pose.translation.z);
        // Reprojection of the marker center must land near the H-projected center.
        let k = Intrinsics::from_focal_ratio(session.focal_ratio(), 640.0, 480.0);
        let p = crate::pose::Pose { rotation: pose.rotation, translation: pose.translation };
        let center = project_point(&p, &k, &nalgebra::Vector3::zeros()).unwrap();
        let hc = crate::homography::project(&h_gt, 160.0, 160.0);
        let err = ((center.0 - hc.0).powi(2) + (center.1 - hc.1).powi(2)).sqrt();
        assert!(err < 3.0, "center reprojection error = {err:.2} px");
    }

    #[test]
    fn split_process_matches_monolithic() {
        let marker_img = synthetic::textured_image(320, 320, 7);
        let mut mono = Session::new(SessionConfig::default());
        mono.add_marker(compile_marker(&marker_img, &CompileConfig::default()), 1.0);
        let mut split = Session::new(SessionConfig::default());
        split.add_marker(compile_marker(&marker_img, &CompileConfig::default()), 1.0);
        let h_gt = synthetic::trajectory_homography(320.0, 320.0, 640.0, 480.0, 0.4);
        let bg = synthetic::textured_image(640, 480, 42);

        for f in 0..12u64 {
            let mut frame = warp_onto_aa(&marker_img, &h_gt.try_inverse().unwrap(), &bg);
            synthetic::add_gaussian_noise(&mut frame, 2.0, 1000 + f);
            let t = f as f64 * 33.0;
            let a = mono.process(&frame, t);
            split.process_begin(&frame, t);
            let b = split.process_end_cpu();
            assert_eq!(a.len(), b.len());
            for (x, y) in a.iter().zip(b.iter()) {
                assert_eq!(x.tracking.status, y.tracking.status, "frame {f}");
                assert_eq!(x.tracking.n_good, y.tracking.n_good, "frame {f}");
                match (&x.tracking.homography, &y.tracking.homography) {
                    (Some(ha), Some(hb)) => assert!((ha - hb).norm() < 1e-9, "frame {f}"),
                    (None, None) => {}
                    _ => panic!("frame {f}: homography presence differs"),
                }
                match (&x.pose, &y.pose) {
                    (Some(pa), Some(pb)) => {
                        assert!((pa.translation - pb.translation).norm() < 1e-9, "frame {f}")
                    }
                    (None, None) => {}
                    _ => panic!("frame {f}: pose presence differs"),
                }
            }
        }
    }

    #[test]
    fn split_end_with_cpu_matches_equals_cpu_path() {
        use crate::matcher::match_descriptors;

        let marker_img = synthetic::textured_image(320, 320, 7);
        let mut cpu = Session::new(SessionConfig::default());
        cpu.add_marker(compile_marker(&marker_img, &CompileConfig::default()), 1.0);
        let mut ext = Session::new(SessionConfig::default());
        ext.add_marker(compile_marker(&marker_img, &CompileConfig::default()), 1.0);
        let h_gt = synthetic::trajectory_homography(320.0, 320.0, 640.0, 480.0, 0.4);
        let bg = synthetic::textured_image(640, 480, 42);
        let mut frame = warp_onto_aa(&marker_img, &h_gt.try_inverse().unwrap(), &bg);
        synthetic::add_gaussian_noise(&mut frame, 2.0, 7);

        let a = cpu.process(&frame, 0.0);
        ext.process_begin(&frame, 0.0);
        let cfg = &ext.pipeline.detector_config;
        let (max_dist, ratio, second_px) = (cfg.match_max_dist, cfg.match_ratio, cfg.second_dist_px);
        let feats = ext.pipeline.pending_features().expect("pending features");
        let mut records = Vec::new();
        for &i in ext.pipeline.pending_attempts() {
            let m = ext.pipeline.marker(i).unwrap();
            for mt in match_descriptors(
                &feats.descriptors,
                &m.descriptors,
                &m.positions,
                max_dist,
                ratio,
                second_px,
            ) {
                records.push(MatchRecord {
                    marker: i as u32,
                    query: mt.query,
                    train: mt.train,
                    distance: mt.distance,
                });
            }
        }
        let b = ext.process_end(&records);
        assert_eq!(a.len(), b.len());
        assert_eq!(a[0].tracking.status, b[0].tracking.status);
        assert_eq!(a[0].tracking.n_good, b[0].tracking.n_good);
    }

    #[test]
    fn out_of_range_match_records_are_ignored() {
        let marker_img = synthetic::textured_image(320, 320, 7);
        let mut session = Session::new(SessionConfig::default());
        session.add_marker(compile_marker(&marker_img, &CompileConfig::default()), 1.0);
        let h_gt = synthetic::trajectory_homography(320.0, 320.0, 640.0, 480.0, 0.4);
        let bg = synthetic::textured_image(640, 480, 42);
        let mut frame = warp_onto_aa(&marker_img, &h_gt.try_inverse().unwrap(), &bg);
        synthetic::add_gaussian_noise(&mut frame, 2.0, 3);

        session.process_begin(&frame, 0.0);
        let records = [
            MatchRecord { marker: 99, query: 0, train: 0, distance: 1 }, // no such marker
            MatchRecord { marker: 0, query: 100_000, train: 0, distance: 1 }, // no such query
            MatchRecord { marker: 0, query: 0, train: 100_000, distance: 1 }, // no such train
        ];
        let res = session.process_end(&records); // must not panic
        assert_eq!(res.len(), 1);
    }

    #[test]
    fn focal_lock_survives_reset_and_is_explicitly_released() {
        let mut session = Session::new(SessionConfig::default());
        assert!(!session.is_focal_locked());

        session.set_focal_ratio(0.9);
        assert!(session.is_focal_locked());
        assert_eq!(session.focal_ratio(), 0.9);

        session.reset();
        assert!(session.is_focal_locked(), "reset must not change the caller's zoom lock");
        assert_eq!(session.focal_ratio(), 0.9);

        // Non-finite / non-positive input clears the lock (the documented
        // contract of the wasm and JNI wrappers); the last locked value keeps
        // being served until recalibration replaces it.
        session.set_focal_ratio(f64::NAN);
        assert!(!session.is_focal_locked());
        assert_eq!(session.focal_ratio(), 0.9);

        session.set_focal_ratio(0.8);
        assert!(session.is_focal_locked());
        session.set_focal_ratio(0.0);
        assert!(!session.is_focal_locked());
        assert_eq!(session.focal_ratio(), 0.8);
    }
}
