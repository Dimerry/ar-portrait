//! The detect <-> track state machine — the runtime entry point.
//!
//! Per marker: while lost, run detection; once acquired, run the cheap
//! sub-pixel tracker every frame and fall back to detection (same frame) the
//! moment track quality collapses.
//!
//! With many markers, detection cost is kept flat by a per-frame budget:
//! frame features are extracted once and shared (see `FrameFeatures`), and at
//! most `DetectSchedule::max_per_frame` lost markers attempt detection per
//! frame. Recently-lost markers get priority every frame (fast re-acquire of
//! the target the user is actually pointing at); long-lost markers take
//! round-robin turns, so a 10-target session costs the same per frame as a
//! 2-target one — only time-to-first-acquire of an idle target grows.

use crate::detector::{
    detect_marker_from_candidates, detect_marker_in, extract_frame_features, DetectorConfig,
    FrameFeatures,
};
use crate::homography::quad_sane;
use crate::image::GrayImage;
use crate::marker::CompiledMarker;
use crate::matcher::Match;
use crate::roi::{FrameTransform, Roi};
use crate::tracker::{track_frame, TrackMode, TrackState, TrackerConfig};
use nalgebra::Matrix3;

/// One externally computed candidate match, tagged with its marker.
#[derive(Clone, Copy, Debug)]
pub struct MatchRecord {
    pub marker: u32,
    pub query: u32,
    pub train: u32,
    pub distance: u32,
}

/// One detection returned by an external detector (the second worker in the
/// split tracking/detection architecture). Raw: no duplicate suppression and
/// no scheduling — the tracking engine applies it to its own state.
#[derive(Clone, Copy, Debug)]
pub struct DetectionRecord {
    pub marker: u32,
    pub homography: Matrix3<f64>,
    pub inliers: u32,
    pub matches: u32,
}

/// State kept between the two halves of a frame so matching can happen
/// outside the engine (e.g. on the GPU) without re-extracting features.
struct PendingFrame {
    t: f64,
    feats: FrameFeatures,
    attempts: Vec<usize>,
    /// Tracking results from phase A (pass 1), merged with detections in B.
    tracked_out: Vec<Option<PipelineResult>>,
    /// Number of visible tracked targets after duplicate planning.
    tracked_count: usize,
    /// Full frame -> processed (ROI-cropped) frame mapping.
    transform: FrameTransform,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MarkerStatus {
    NotFound,
    /// Acquired by full detection this frame.
    Detected,
    /// Followed by the sub-pixel tracker this frame.
    Tracked,
}

#[derive(Clone)]
pub struct PipelineResult {
    pub status: MarkerStatus,
    pub homography: Option<Matrix3<f64>>,
    /// Detection: RANSAC inliers. Tracking: surviving patches.
    pub n_good: usize,
    /// Detection: total matches. Tracking: attempted patches.
    pub n_total: usize,
    /// 0..1 confidence.
    pub quality: f32,
}

/// Per-frame detection budget for multi-marker sessions.
pub struct DetectSchedule {
    /// Max full detection attempts per frame across all lost markers.
    pub max_per_frame: usize,
    /// A marker lost fewer than this many frames ago keeps priority: it is
    /// attempted every frame (within budget) instead of waiting its turn.
    pub priority_frames: u32,
    /// While at least one marker is being tracked, cold (long-lost) markers
    /// are only scanned every N-th frame. Tracked frames are ~3 ms and scan
    /// frames ~25 ms; interleaving them at a short interval makes the
    /// measurement cadence visibly uneven during camera motion, so back off
    /// hard — a re-appearing target is covered by the priority window, and a
    /// *new* target being discovered a fraction of a second later is
    /// imperceptible next to trembling content. While NOTHING is tracked
    /// (the acquire phase) every frame scans.
    pub cold_scan_interval: u64,
    /// Maximum number of simultaneously tracked markers; 0 = unlimited.
    /// With `1` the engine behaves like an exclusive single-target session
    /// (MindAR's maxTrack:1): once a target is acquired, no other detection
    /// runs at all until it is lost — the cheapest and steadiest mode, and
    /// the right one for "one photo plays at a time" products.
    pub max_tracked: usize,
    /// Max recently-lost (priority) detection attempts per frame. Priority
    /// targets rotate round-robin within this cap, independent of
    /// `max_per_frame`, so a burst of losses cannot turn every frame into a
    /// full-budget detection spike. 0 disables priority retries.
    /// [Photon patch: added for fair priority scheduling.]
    pub priority_attempts: usize,
}

impl Default for DetectSchedule {
    fn default() -> Self {
        Self {
            max_per_frame: 2,
            priority_frames: 30,
            cold_scan_interval: 10,
            max_tracked: 0,
            priority_attempts: 2,
        }
    }
}

/// Picks the markers to attempt full detection on this frame.
///
/// Recently lost markers (`lost_age <= priority_frames`) rotate from
/// `priority_cursor` with at most `priority_attempts` attempts, so every
/// recent target gets a turn instead of the lowest index always winning the
/// budget. The remaining budget continues the cold round-robin from
/// `detect_cursor`.
///
/// `present[i]` marks markers that already have a result this frame.
/// Returns `(attempts, next_priority_cursor, next_detect_cursor)`.
///
/// [Photon patch: extracted from `Pipeline::process` so the scheduling policy
/// is unit-testable without images or JNI.]
fn select_attempts(
    present: &[bool],
    lost_age: &[u32],
    schedule: &DetectSchedule,
    budget: usize,
    priority_cursor: usize,
    detect_cursor: usize,
    cold_scan: bool,
) -> (Vec<usize>, usize, usize) {
    let n = present.len().min(lost_age.len());
    let mut attempts = Vec::new();
    let mut budget = budget;

    // Priority targets: rotate so a large recently-lost set is served fairly.
    let mut tried = 0usize;
    let mut priority_span = 0usize;
    for k in 0..n {
        if budget == 0 || tried >= schedule.priority_attempts {
            break;
        }
        let i = (priority_cursor + k) % n;
        if !present[i] && lost_age[i] <= schedule.priority_frames {
            attempts.push(i);
            budget -= 1;
            tried += 1;
            priority_span = k + 1;
        }
    }
    let next_priority = if n == 0 {
        0
    } else {
        (priority_cursor + priority_span) % n
    };

    // Cold targets: unchanged upstream round-robin over the remaining budget.
    let mut next_detect = detect_cursor;
    if n > 0 && cold_scan {
        let mut advanced = 0usize;
        for k in 0..n {
            if budget == 0 {
                break;
            }
            let i = (detect_cursor + k) % n;
            if !present[i] && lost_age[i] > schedule.priority_frames {
                attempts.push(i);
                budget -= 1;
                advanced = k + 1;
            }
        }
        next_detect = (detect_cursor + advanced) % n;
    }

    (attempts, next_priority, next_detect)
}

/// Sentinel for "never found / long lost" — always outside the priority window.
const LOST_AGE_COLD: u32 = u32::MAX;

/// Cross-target duplicate suppression.
///
/// Two markers that are both visible in (nearly) the same image region are
/// almost certainly the same physical picture matched twice (for example two
/// similar photos in the library). Only the best one is reported; the others
/// keep their tracker state but are hidden, so they can take over immediately
/// when the winner is lost.
pub struct DuplicateConfig {
    pub enabled: bool,
    /// Intersection / smaller quad area above which two targets are duplicates.
    pub min_overlap: f32,
    /// Allowed scale ratio (sqrt of area ratio) between duplicates. A small
    /// marker nested inside a much larger one is a different target.
    pub min_scale: f32,
    pub max_scale: f32,
    /// Score bonus for the target that was visible last frame (hysteresis):
    /// a challenger must be better by this much to take over.
    pub hysteresis: f32,
}

impl Default for DuplicateConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            min_overlap: 0.5,
            min_scale: 0.5,
            max_scale: 2.0,
            hysteresis: 0.15,
        }
    }
}

type Point = [f32; 2];

/// Projects a marker's [0,w]x[0,h] rectangle through its homography.
fn project_quad(h: &Matrix3<f64>, w: f32, hgt: f32) -> Option<[Point; 4]> {
    let corners = [[0.0, 0.0], [w, 0.0], [w, hgt], [0.0, hgt]];
    let mut quad = [[0.0f32; 2]; 4];
    for (i, c) in corners.iter().enumerate() {
        let v = h * nalgebra::Vector3::new(c[0] as f64, c[1] as f64, 1.0);
        if !v.z.is_finite() || v.z.abs() < 1e-6 {
            return None;
        }
        let x = (v.x / v.z) as f32;
        let y = (v.y / v.z) as f32;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        quad[i] = [x, y];
    }
    Some(quad)
}

fn signed_area(poly: &[Point]) -> f32 {
    let mut a = 0.0f32;
    for i in 0..poly.len() {
        let j = (i + 1) % poly.len();
        a += poly[i][0] * poly[j][1] - poly[j][0] * poly[i][1];
    }
    a * 0.5
}

fn cross(a: Point, b: Point, p: Point) -> f32 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

fn segment_line_intersection(s: Point, p: Point, a: Point, b: Point) -> Option<Point> {
    let r = [p[0] - s[0], p[1] - s[1]];
    let d = [b[0] - a[0], b[1] - a[1]];
    let denom = r[0] * d[1] - r[1] * d[0];
    if denom.abs() < 1e-9 {
        return None;
    }
    let q = [a[0] - s[0], a[1] - s[1]];
    let t = (q[0] * d[1] - q[1] * d[0]) / denom;
    Some([s[0] + t * r[0], s[1] + t * r[1]])
}

/// Sutherland–Hodgman clip of `subject` by the convex polygon `clip`.
fn clip_convex(subject: &[Point], clip: &[Point]) -> Vec<Point> {
    let mut clip: Vec<Point> = clip.to_vec();
    if signed_area(&clip) < 0.0 {
        clip.reverse();
    }
    let mut output = subject.to_vec();
    for i in 0..clip.len() {
        if output.is_empty() {
            break;
        }
        let a = clip[i];
        let b = clip[(i + 1) % clip.len()];
        let input = output;
        output = Vec::with_capacity(input.len() + 2);
        let mut s = *input.last().unwrap();
        let mut s_in = cross(a, b, s) >= 0.0;
        for &p in &input {
            let p_in = cross(a, b, p) >= 0.0;
            if p_in {
                if !s_in {
                    if let Some(x) = segment_line_intersection(s, p, a, b) {
                        output.push(x);
                    }
                }
                output.push(p);
            } else if s_in {
                if let Some(x) = segment_line_intersection(s, p, a, b) {
                    output.push(x);
                }
            }
            s = p;
            s_in = p_in;
        }
    }
    output
}

fn quad_overlap(a: &[Point; 4], b: &[Point; 4]) -> f32 {
    signed_area(&clip_convex(a, b)).abs()
}

fn not_found() -> PipelineResult {
    PipelineResult {
        status: MarkerStatus::NotFound,
        homography: None,
        n_good: 0,
        n_total: 0,
        quality: 0.0,
    }
}

/// What duplicate arbitration decided this frame. Computed without mutating
/// state so the same policy can also be used to count visible targets before
/// the detection budget is spent.
struct SuppressionPlan {
    keep: Vec<bool>,
    owner: Vec<Option<usize>>,
}

/// Hides all but the best of a set of overlapping results.
///
/// `owner[i]` is a sticky lock: while that target is still present, `i` stays
/// hidden even if a noisy frame projects its quad somewhere else. This is what
/// keeps a duplicate from flashing for one frame (the client then holds the
/// video for its own timeout, which turns one bad frame into a visible flash).
fn plan_suppression(
    results: &[PipelineResult],
    markers: &[CompiledMarker],
    was_visible: &[bool],
    owner: &[Option<usize>],
    cfg: &DuplicateConfig,
) -> SuppressionPlan {
    let n = results.len().min(markers.len()).min(was_visible.len());
    let present: Vec<bool> = results[..n]
        .iter()
        .map(|r| r.status != MarkerStatus::NotFound)
        .collect();
    if !cfg.enabled {
        return SuppressionPlan {
            keep: present,
            owner: vec![None; n],
        };
    }

    let mut entries: Vec<(usize, f32, [Point; 4], f32)> = Vec::new();
    for i in 0..n {
        if !present[i] {
            continue;
        }
        let Some(h) = &results[i].homography else { continue };
        let Some(quad) = project_quad(h, markers[i].width as f32, markers[i].height as f32)
        else {
            continue;
        };
        let area = signed_area(&quad).abs();
        if area <= 1.0 {
            continue;
        }
        let bonus = if was_visible[i] { cfg.hysteresis } else { 0.0 };
        entries.push((i, results[i].quality + bonus, quad, area));
    }
    // Best score first; ties go to the lower marker index for determinism.
    entries.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.cmp(&b.0))
    });

    let mut kept: Vec<(usize, [Point; 4], f32)> = Vec::new();
    let mut keep = vec![false; n];
    let mut nms_owner: Vec<Option<usize>> = vec![None; n];
    for (i, _, quad, area) in entries {
        let mut duplicate_of = None;
        for &(k, kept_quad, kept_area) in &kept {
            let smaller = area.min(kept_area);
            if smaller <= 0.0 {
                continue;
            }
            let scale = (area / kept_area).sqrt();
            if scale < cfg.min_scale || scale > cfg.max_scale {
                continue;
            }
            if quad_overlap(&quad, &kept_quad) / smaller >= cfg.min_overlap {
                duplicate_of = Some(k);
                break;
            }
        }
        match duplicate_of {
            Some(k) => nms_owner[i] = Some(k),
            None => {
                kept.push((i, quad, area));
                keep[i] = true;
            }
        }
    }

    // Apply the sticky lock after the geometric pass. A locked marker follows
    // its owner chain; it is released only when the chain reaches an absent
    // target (so the survivor can take over the moment the winner is lost).
    let mut new_owner = vec![None; n];
    for i in 0..n {
        if !present[i] {
            continue;
        }
        if let Some(mut o) = owner[i] {
            let mut hops = 0;
            loop {
                if o >= n || !present[o] {
                    o = usize::MAX;
                    break;
                }
                match owner.get(o).and_then(|x| *x) {
                    Some(oo) if oo != o && hops < n => {
                        o = oo;
                        hops += 1;
                    }
                    _ => break,
                }
            }
            if o != usize::MAX && o != i {
                keep[i] = false;
                new_owner[i] = Some(o);
                continue;
            }
        }
        new_owner[i] = if keep[i] { None } else { nms_owner[i] };
    }

    SuppressionPlan { keep, owner: new_owner }
}

fn apply_suppression(
    results: &mut [PipelineResult],
    plan: &SuppressionPlan,
    was_visible: &mut [bool],
    owner: &mut [Option<usize>],
) {
    let n = plan.keep.len().min(results.len());
    for i in 0..n {
        if results[i].status != MarkerStatus::NotFound && !plan.keep[i] {
            results[i] = not_found();
        }
        was_visible[i] = plan.keep[i];
        owner[i] = plan.owner[i];
    }
}

/// Stateless convenience used by tests: one frame, no prior lock.
fn suppress_duplicates(
    results: &mut [PipelineResult],
    markers: &[CompiledMarker],
    was_visible: &mut [bool],
    cfg: &DuplicateConfig,
) {
    let owner = vec![None; results.len()];
    let plan = plan_suppression(results, markers, was_visible, &owner, cfg);
    let mut owner = owner;
    apply_suppression(results, &plan, was_visible, &mut owner);
}


#[derive(Default)]
pub struct Pipeline {
    pub detector_config: DetectorConfig,
    pub tracker_config: TrackerConfig,
    pub schedule: DetectSchedule,
    pub duplicate: DuplicateConfig,
    markers: Vec<CompiledMarker>,
    states: Vec<Option<TrackState>>,
    /// Frames since this marker was last tracked/detected (LOST_AGE_COLD = never).
    lost_age: Vec<u32>,
    /// Marker was reported last frame (duplicate-suppression hysteresis).
    was_visible: Vec<bool>,
    /// Sticky duplicate lock: this marker stays hidden behind its owner while
    /// the owner is present.
    duplicate_owner: Vec<Option<usize>>,
    /// Round-robin cursor over long-lost markers.
    detect_cursor: usize,
    /// Round-robin cursor over recently lost (priority) markers.
    /// [Photon patch: fair priority scheduling.]
    priority_cursor: usize,
    /// Frames processed so far (drives the cold-scan cadence).
    frame_index: u64,
    /// Diagnostic: marker indices that attempted full detection last frame.
    pub last_detect_indices: Vec<usize>,
    /// Frame split across `process_begin` / `process_end` (external matching).
    pending: Option<PendingFrame>,
    /// Stateless detection split across `detect_begin` / `detect_end`
    /// (external matching in the detection worker).
    detect_pending: Option<DetectPending>,
}

/// Half of a stateless detection frame: features plus the requested markers.
struct DetectPending {
    feats: FrameFeatures,
    attempts: Vec<usize>,
}

impl Pipeline {
    pub fn new() -> Self {
        Self {
            detector_config: DetectorConfig::default(),
            tracker_config: TrackerConfig::default(),
            schedule: DetectSchedule::default(),
            duplicate: DuplicateConfig::default(),
            markers: Vec::new(),
            states: Vec::new(),
            lost_age: Vec::new(),
            was_visible: Vec::new(),
            duplicate_owner: Vec::new(),
            detect_cursor: 0,
            priority_cursor: 0,
            frame_index: 0,
            last_detect_indices: Vec::new(),
            pending: None,
            detect_pending: None,
        }
    }

    pub fn add_marker(&mut self, marker: CompiledMarker) -> usize {
        self.markers.push(marker);
        self.states.push(None);
        self.lost_age.push(LOST_AGE_COLD);
        self.was_visible.push(false);
        self.duplicate_owner.push(None);
        self.markers.len() - 1
    }

    pub fn marker(&self, index: usize) -> Option<&CompiledMarker> {
        self.markers.get(index)
    }

    pub fn marker_count(&self) -> usize {
        self.markers.len()
    }

    /// Drop all tracking state (markers stay).
    pub fn reset(&mut self) {
        for s in self.states.iter_mut() {
            *s = None;
        }
        for a in self.lost_age.iter_mut() {
            *a = LOST_AGE_COLD;
        }
        for v in self.was_visible.iter_mut() {
            *v = false;
        }
        for o in self.duplicate_owner.iter_mut() {
            *o = None;
        }
        self.detect_cursor = 0;
        self.priority_cursor = 0;
        self.frame_index = 0;
        self.pending = None;
        self.detect_pending = None;
    }

    /// Access to the frame features of the pending half-frame, if any.
    pub fn pending_features(&self) -> Option<&FrameFeatures> {
        self.pending.as_ref().map(|p| &p.feats)
    }

    /// Marker indices that need detection this frame.
    pub fn pending_attempts(&self) -> &[usize] {
        self.pending.as_ref().map(|p| p.attempts.as_slice()).unwrap_or(&[])
    }

    /// Stateless one-shot detection on a still image (detectImage API).
    /// Frame features are extracted once and shared across all markers.
    pub fn detect_only(&self, frame: &GrayImage) -> Vec<PipelineResult> {
        self.detect_only_roi(frame, frame.w, frame.h, None)
    }

    /// One-shot detection with optional ROI; returned homographies are in
    /// full-frame coordinates.
    pub fn detect_only_roi(
        &self,
        frame: &GrayImage,
        full_w: usize,
        full_h: usize,
        roi: Option<Roi>,
    ) -> Vec<PipelineResult> {
        let transform = FrameTransform::from_roi(full_w, full_h, roi, frame.w, frame.h);
        let feats = extract_frame_features(frame, &self.detector_config);
        let mut results: Vec<PipelineResult> = self
            .markers
            .iter()
            .map(|m| match detect_marker_in(m, &feats, &self.detector_config) {
                Some(d) => PipelineResult {
                    status: MarkerStatus::Detected,
                    homography: Some(transform.to_full * d.homography),
                    n_good: d.inliers,
                    n_total: d.matches,
                    quality: (d.inliers as f32 / 40.0).min(1.0),
                },
                None => not_found(),
            })
            .collect();
        // Stateless call: no hysteresis, but the same geometric de-duplication.
        let mut was_visible = vec![false; results.len()];
        suppress_duplicates(
            &mut results,
            &self.markers,
            &mut was_visible,
            &self.duplicate,
        );
        results
    }

    /// Process one camera frame (stateful). `t` is the frame's capture
    /// timestamp in ms (any monotonic clock): frames do not arrive uniformly
    /// (a detection frame takes ~5x a tracking frame), and the tracker's
    /// motion prediction must be scaled by the real time gap.
    pub fn process(&mut self, frame: &GrayImage, t: f64) -> Vec<PipelineResult> {
        self.process_begin(frame, t);
        self.process_end_cpu()
    }

    /// Phase A of a frame: tracking, detection scheduling and one shared
    /// frame-feature extraction. The half-frame is kept for
    /// [`process_end`](Self::process_end) (external matching) or
    /// [`process_end_cpu`](Self::process_end_cpu). Returns the tracking
    /// snapshot (final results come from the end call).
    ///
    /// Begin/end must be paired: calling this again before an end call
    /// discards the previous half-frame (the tracker state is already
    /// advanced, so only the detection half is lost).
    pub fn process_begin(&mut self, frame: &GrayImage, t: f64) -> Vec<PipelineResult> {
        self.process_begin_roi(frame, t, frame.w, frame.h, None)
    }

    /// Phase A with an optional ROI crop/upscale. `frame` is the processed
    /// (cropped) image; `full_w`/`full_h` are the full process-frame
    /// dimensions, and `roi` is normalized to that full frame. Homographies
    /// are stored in full-frame coordinates.
    pub fn process_begin_roi(
        &mut self,
        frame: &GrayImage,
        t: f64,
        full_w: usize,
        full_h: usize,
        roi: Option<Roi>,
    ) -> Vec<PipelineResult> {
        debug_assert!(
            self.pending.is_none(),
            "process_begin called twice without process_end/process_end_cpu"
        );
        let transform = FrameTransform::from_roi(full_w, full_h, roi, frame.w, frame.h);
        let (out, attempts, tracked_count) = self.track_and_schedule(frame, t, &transform);
        let tracked_snapshot: Vec<PipelineResult> = out
            .iter()
            .map(|r| r.clone().unwrap_or_else(not_found))
            .collect();
        self.last_detect_indices = attempts.clone();
        let feats = if attempts.is_empty() {
            FrameFeatures { positions: Vec::new(), descriptors: Vec::new() }
        } else {
            extract_frame_features(frame, &self.detector_config)
        };
        self.pending = Some(PendingFrame {
            t,
            feats,
            attempts,
            tracked_out: out,
            tracked_count,
            transform,
        });
        tracked_snapshot
    }

    /// One frame with ROI digital zoom (single-worker path).
    pub fn process_roi(
        &mut self,
        frame: &GrayImage,
        t: f64,
        full_w: usize,
        full_h: usize,
        roi: Option<Roi>,
    ) -> Vec<PipelineResult> {
        self.process_begin_roi(frame, t, full_w, full_h, roi);
        self.process_end_cpu()
    }

    /// Tracking-only frame for the two-worker architecture: run the stateful
    /// tracker and the detection scheduler, but do **not** extract frame
    /// features. `last_detect_indices` tells the caller which markers a
    /// separate detector worker should attempt. Detection results come back
    /// via [`apply_detections`](Self::apply_detections).
    pub fn process_tracking(&mut self, frame: &GrayImage, t: f64) -> Vec<PipelineResult> {
        self.process_tracking_roi(frame, t, frame.w, frame.h, None)
    }

    pub fn process_tracking_roi(
        &mut self,
        frame: &GrayImage,
        t: f64,
        full_w: usize,
        full_h: usize,
        roi: Option<Roi>,
    ) -> Vec<PipelineResult> {
        self.pending = None;
        let transform = FrameTransform::from_roi(full_w, full_h, roi, frame.w, frame.h);
        let (out, attempts, _tracked_count) = self.track_and_schedule(frame, t, &transform);
        self.last_detect_indices = attempts;
        self.finish_results(out)
    }

    /// Stateless detection of a subset of markers, for an external detector
    /// worker. Extracts frame features once, returns raw detections (no
    /// scheduling and no duplicate suppression; the tracking engine owns
    /// those).
    pub fn detect_frame(&self, frame: &GrayImage, attempts: &[usize]) -> Vec<DetectionRecord> {
        if attempts.is_empty() {
            return Vec::new();
        }
        let feats = extract_frame_features(frame, &self.detector_config);
        let mut out = Vec::with_capacity(attempts.len());
        for &i in attempts {
            let Some(marker) = self.markers.get(i) else { continue };
            if let Some(d) = detect_marker_in(marker, &feats, &self.detector_config) {
                out.push(DetectionRecord {
                    marker: i as u32,
                    homography: d.homography,
                    inliers: d.inliers as u32,
                    matches: d.matches as u32,
                });
            }
        }
        out
    }

    /// Phase A of a stateless detection frame: extract features once and keep
    /// them for an external matcher. Pair with `detect_end` (external matches)
    /// or `detect_end_cpu` (in-engine matching). Mirrors `detect_frame`, but
    /// splits feature extraction from the matching/RANSAC tail.
    pub fn detect_begin(&mut self, frame: &GrayImage, attempts: &[usize]) {
        if attempts.is_empty() {
            self.detect_pending = None;
            return;
        }
        let feats = extract_frame_features(frame, &self.detector_config);
        self.detect_pending = Some(DetectPending { feats, attempts: attempts.to_vec() });
    }

    /// Drop the pending detection half-frame (external matcher failed).
    pub fn detect_cancel(&mut self) {
        self.detect_pending = None;
    }

    /// Frame features of the pending detection half, if any.
    pub fn detect_pending_features(&self) -> Option<&FrameFeatures> {
        self.detect_pending.as_ref().map(|p| &p.feats)
    }

    /// Marker indices requested in the pending detection half.
    pub fn detect_pending_attempts(&self) -> &[usize] {
        self.detect_pending.as_ref().map(|p| p.attempts.as_slice()).unwrap_or(&[])
    }

    /// Phase B with externally computed candidate matches (e.g. GPU).
    /// Records are untrusted: out-of-range indices are ignored.
    pub fn detect_end(&mut self, records: &[MatchRecord]) -> Vec<DetectionRecord> {
        let Some(p) = self.detect_pending.take() else { return Vec::new() };
        let mut per_marker: Vec<Vec<Match>> =
            (0..self.markers.len()).map(|_| Vec::new()).collect();
        let n_queries = p.feats.positions.len();
        for r in records {
            let Some(marker) = self.markers.get(r.marker as usize) else { continue };
            if r.query as usize >= n_queries || r.train as usize >= marker.descriptors.len() {
                continue;
            }
            per_marker[r.marker as usize].push(Match {
                query: r.query,
                train: r.train,
                distance: r.distance,
            });
        }
        let mut out = Vec::new();
        for &i in &p.attempts {
            let Some(marker) = self.markers.get(i) else { continue };
            if let Some(d) = detect_marker_from_candidates(
                marker,
                &p.feats,
                &per_marker[i],
                &self.detector_config,
            ) {
                out.push(DetectionRecord {
                    marker: i as u32,
                    homography: d.homography,
                    inliers: d.inliers as u32,
                    matches: d.matches as u32,
                });
            }
        }
        out
    }

    /// Phase B with in-engine matching (CPU fallback for the split path).
    pub fn detect_end_cpu(&mut self) -> Vec<DetectionRecord> {
        let Some(p) = self.detect_pending.take() else { return Vec::new() };
        let mut out = Vec::new();
        for &i in &p.attempts {
            let Some(marker) = self.markers.get(i) else { continue };
            if let Some(d) = detect_marker_in(marker, &p.feats, &self.detector_config) {
                out.push(DetectionRecord {
                    marker: i as u32,
                    homography: d.homography,
                    inliers: d.inliers as u32,
                    matches: d.matches as u32,
                });
            }
        }
        out
    }

    /// Insert externally computed detections into the tracker state. The
    /// caller owns scheduling and duplicate arbitration; this only accepts
    /// markers that are currently untracked, sane, and within the
    /// `max_tracked` budget. Results are visible on the next tracking frame.
    pub fn apply_detections(&mut self, t: f64, records: &[DetectionRecord]) -> Vec<u32> {
        let n = self.markers.len();
        let max = self.schedule.max_tracked;
        let mut tracked_now = self.states.iter().filter(|s| s.is_some()).count();
        let mut accepted = Vec::new();
        // Prefer stronger detections when the slot budget is tight.
        let mut order: Vec<usize> = (0..records.len()).collect();
        order.sort_by(|&a, &b| {
            records[b]
                .inliers
                .cmp(&records[a].inliers)
                .then(a.cmp(&b))
        });
        for idx in order {
            let r = records[idx];
            let i = r.marker as usize;
            if i >= n || self.states[i].is_some() {
                continue;
            }
            if max > 0 && tracked_now >= max {
                break;
            }
            if (r.inliers as usize) < self.detector_config.min_inliers {
                continue;
            }
            let marker = &self.markers[i];
            if !quad_sane(&r.homography, marker.width as f64, marker.height as f64) {
                continue;
            }
            self.states[i] = Some(TrackState::new(r.homography, t));
            self.lost_age[i] = 0;
            tracked_now += 1;
            accepted.push(i as u32);
        }
        accepted
    }

    /// Shared tracking + detection scheduling pass. Returns the per-marker
    /// tracking results plus the markers selected for a detection attempt.
    fn track_and_schedule(
        &mut self,
        frame: &GrayImage,
        t: f64,
        transform: &FrameTransform,
    ) -> (Vec<Option<PipelineResult>>, Vec<usize>, usize) {
        let n = self.markers.len();
        // The tracker wants a lightly blurred frame plus its half-resolution
        // downsample (coarse stage); build once, shared across markers.
        let blurred = if self.states.iter().any(|s| s.is_some()) {
            let b = frame.box_blur(1);
            let half = b.downsample_half();
            Some((b, half))
        } else {
            None
        };

        // Pass 1: tracking for every marker that has state.
        let mut out: Vec<Option<PipelineResult>> = (0..n).map(|_| None).collect();
        for i in 0..n {
            let tracked = match (&self.states[i], &blurred) {
                (Some(state), Some((bf, half))) => {
                    let dt_prev = state.t_last - state.t_prev;
                    let pred_scale = if dt_prev > 1e-6 { (t - state.t_last) / dt_prev } else { 1.0 };
                    // The tracker runs in processed (ROI) coordinates; state
                    // and results stay in full-frame coordinates.
                    let proc_state = TrackState {
                        h: transform.to_processed * state.h,
                        h_prev: state.h_prev.map(|hp| transform.to_processed * hp),
                        t_last: state.t_last,
                        t_prev: state.t_prev,
                        last_pred_err: state.last_pred_err * transform.scale as f32,
                        frames_tracked: state.frames_tracked,
                    };
                    // Normal pass first; on failure one wide-coarse-search
                    // recovery pass — still ~7x cheaper than full detection.
                    track_frame(&self.markers[i], bf, half, &proc_state, pred_scale, TrackMode::Normal, &self.tracker_config)
                        .or_else(|| {
                            track_frame(
                                &self.markers[i],
                                bf,
                                half,
                                &proc_state,
                                pred_scale,
                                TrackMode::Recovery,
                                &self.tracker_config,
                            )
                        })
                        .map(|tr| {
                            let h_full = transform.to_full * tr.h;
                            (tr, h_full)
                        })
                }
                _ => None,
            };
            if let Some((tr, h_full)) = tracked {
                let state = self.states[i].as_mut().unwrap();
                state.h_prev = Some(state.h);
                state.t_prev = state.t_last;
                state.t_last = t;
                state.h = h_full;
                state.last_pred_err = tr.mean_pred_err / transform.scale as f32;
                state.frames_tracked += 1;
                self.lost_age[i] = 0;
                let survival = tr.survived as f32 / tr.attempted.max(1) as f32;
                out[i] = Some(PipelineResult {
                    status: MarkerStatus::Tracked,
                    homography: Some(h_full),
                    n_good: tr.survived,
                    n_total: tr.attempted,
                    quality: (survival * tr.mean_ncc.max(0.0)).min(1.0),
                });
            } else {
                self.states[i] = None;
                self.lost_age[i] = self.lost_age[i].saturating_add(1);
            }
        }

        // Pass 2: pick which lost markers get a detection attempt this frame.
        // Priority: recently lost targets (same-frame recovery keeps a briefly
        // occluded target from visibly dropping) rotate round-robin so every
        // recent target gets retried, not just the lowest indices; the rest of
        // the budget round-robins over cold ones. While something is tracked,
        // cold scans run only on cadence frames so the worker's per-frame cost
        // stays even; while nothing is tracked, every frame scans (acquire
        // phase). A full tracked-slot set (max_tracked) suppresses detection
        // entirely.
        let tracked_snapshot: Vec<PipelineResult> = out
            .iter()
            .map(|r| r.clone().unwrap_or_else(not_found))
            .collect();
        let tracked_plan = plan_suppression(
            &tracked_snapshot,
            &self.markers,
            &self.was_visible,
            &self.duplicate_owner,
            &self.duplicate,
        );
        let tracked_count = tracked_plan.keep.iter().filter(|&&k| k).count();
        let slots_full = self.schedule.max_tracked > 0 && tracked_count >= self.schedule.max_tracked;
        let interval = self.schedule.cold_scan_interval.max(1);
        let cold_scan = tracked_count == 0 || self.frame_index % interval == 0;
        self.frame_index += 1;
        let budget = if slots_full { 0 } else { self.schedule.max_per_frame };
        let present: Vec<bool> = out.iter().map(|r| r.is_some()).collect();
        let (attempts, next_priority, next_detect) = select_attempts(
            &present,
            &self.lost_age,
            &self.schedule,
            budget,
            self.priority_cursor,
            self.detect_cursor,
            cold_scan,
        );
        self.priority_cursor = next_priority;
        self.detect_cursor = next_detect;
        (out, attempts, tracked_count)
    }

    /// Phase B with in-engine (CPU) matching: the original behavior.
    pub fn process_end_cpu(&mut self) -> Vec<PipelineResult> {
        let Some(p) = self.pending.take() else { return Vec::new() };
        let PendingFrame { t, feats, attempts, tracked_out, tracked_count, transform } = p;
        let mut out = tracked_out;
        let mut tracked_now = tracked_count;
        for &i in &attempts {
            if self.schedule.max_tracked > 0 && tracked_now >= self.schedule.max_tracked {
                break;
            }
            if let Some(d) = detect_marker_in(&self.markers[i], &feats, &self.detector_config) {
                let h = transform.to_full * d.homography;
                self.states[i] = Some(TrackState::new(h, t));
                self.lost_age[i] = 0;
                tracked_now += 1;
                out[i] = Some(PipelineResult {
                    status: MarkerStatus::Detected,
                    homography: Some(h),
                    n_good: d.inliers,
                    n_total: d.matches,
                    quality: (d.inliers as f32 / 40.0).min(1.0),
                });
            }
        }
        self.finish_results(out)
    }

    /// Phase B with externally computed candidate matches (e.g. a GPU
    /// matcher). Records are grouped by marker; the same de-duplication and
    /// RANSAC tail as the CPU path runs here.
    ///
    /// Records are untrusted input: entries with an out-of-range marker,
    /// query or train index are ignored rather than panicking.
    pub fn process_end(&mut self, records: &[MatchRecord]) -> Vec<PipelineResult> {
        let Some(p) = self.pending.take() else { return Vec::new() };
        let PendingFrame { t, feats, attempts, tracked_out, tracked_count, transform } = p;
        let mut per_marker: Vec<Vec<Match>> =
            (0..self.markers.len()).map(|_| Vec::new()).collect();
        let n_queries = feats.positions.len();
        for r in records {
            let Some(marker) = self.markers.get(r.marker as usize) else { continue };
            if r.query as usize >= n_queries || r.train as usize >= marker.descriptors.len() {
                continue;
            }
            per_marker[r.marker as usize].push(Match {
                query: r.query,
                train: r.train,
                distance: r.distance,
            });
        }
        let mut out = tracked_out;
        let mut tracked_now = tracked_count;
        for &i in &attempts {
            if self.schedule.max_tracked > 0 && tracked_now >= self.schedule.max_tracked {
                break;
            }
            if let Some(d) = detect_marker_from_candidates(
                &self.markers[i],
                &feats,
                &per_marker[i],
                &self.detector_config,
            ) {
                let h = transform.to_full * d.homography;
                self.states[i] = Some(TrackState::new(h, t));
                self.lost_age[i] = 0;
                tracked_now += 1;
                out[i] = Some(PipelineResult {
                    status: MarkerStatus::Detected,
                    homography: Some(h),
                    n_good: d.inliers,
                    n_total: d.matches,
                    quality: (d.inliers as f32 / 40.0).min(1.0),
                });
            }
        }
        self.finish_results(out)
    }

    /// Merge detections into the tracking snapshot and arbitrate duplicates.
    fn finish_results(&mut self, out: Vec<Option<PipelineResult>>) -> Vec<PipelineResult> {
        let mut results: Vec<PipelineResult> = out
            .into_iter()
            .map(|r| r.unwrap_or_else(not_found))
            .collect();
        // Cross-target arbitration runs after tracking/detection so duplicate
        // matches of the same physical picture cannot both reach the client.
        let plan = plan_suppression(
            &results,
            &self.markers,
            &self.was_visible,
            &self.duplicate_owner,
            &self.duplicate,
        );
        apply_suppression(
            &mut results,
            &plan,
            &mut self.was_visible,
            &mut self.duplicate_owner,
        );
        results
    }
}

#[cfg(test)]
mod duplicate_tests {
    use super::*;
    use crate::marker::CompiledMarker;

    fn marker(w: u32, h: u32) -> CompiledMarker {
        CompiledMarker {
            width: w,
            height: h,
            positions: Vec::new(),
            descriptors: Vec::new(),
            tracking_levels: Vec::new(),
        }
    }

    fn found(h: Matrix3<f64>, quality: f32) -> PipelineResult {
        PipelineResult {
            status: MarkerStatus::Detected,
            homography: Some(h),
            n_good: 20,
            n_total: 25,
            quality,
        }
    }

    fn shifted(x: f64, y: f64) -> Matrix3<f64> {
        Matrix3::new(1.0, 0.0, x, 0.0, 1.0, y, 0.0, 0.0, 1.0)
    }

    fn square() -> [Point; 4] {
        [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]]
    }

    #[test]
    fn identical_quads_overlap_fully() {
        let q = square();
        assert!((quad_overlap(&q, &q) - 100.0).abs() < 1e-3);
    }

    #[test]
    fn disjoint_quads_do_not_overlap() {
        let a = square();
        let b = [[50.0, 50.0], [60.0, 50.0], [60.0, 60.0], [50.0, 60.0]];
        assert!(quad_overlap(&a, &b).abs() < 1e-3);
    }

    #[test]
    fn overlapping_duplicates_keep_the_best() {
        let markers = [marker(100, 100), marker(100, 100)];
        let mut results = [found(Matrix3::identity(), 0.6), found(shifted(5.0, 0.0), 0.8)];
        let mut visible = [false, false];
        suppress_duplicates(
            &mut results,
            &markers,
            &mut visible,
            &DuplicateConfig::default(),
        );
        assert_eq!(results[0].status, MarkerStatus::NotFound);
        assert_eq!(results[1].status, MarkerStatus::Detected);
        assert_eq!(visible, [false, true]);
    }

    #[test]
    fn hysteresis_keeps_the_incumbent_until_the_challenger_is_clearly_better() {
        let markers = [marker(100, 100), marker(100, 100)];
        let cfg = DuplicateConfig::default();
        let mut visible = [false, false];

        let mut frame = [found(Matrix3::identity(), 0.8), found(shifted(4.0, 0.0), 0.7)];
        suppress_duplicates(&mut frame, &markers, &mut visible, &cfg);
        assert_eq!((frame[0].status, frame[1].status), (MarkerStatus::Detected, MarkerStatus::NotFound));

        // +0.1 is not enough against the 0.15 incumbent bonus.
        let mut frame = [found(Matrix3::identity(), 0.8), found(shifted(4.0, 0.0), 0.9)];
        suppress_duplicates(&mut frame, &markers, &mut visible, &cfg);
        assert_eq!((frame[0].status, frame[1].status), (MarkerStatus::Detected, MarkerStatus::NotFound));

        // +0.2 wins.
        let mut frame = [found(Matrix3::identity(), 0.8), found(shifted(4.0, 0.0), 1.0)];
        suppress_duplicates(&mut frame, &markers, &mut visible, &cfg);
        assert_eq!((frame[0].status, frame[1].status), (MarkerStatus::NotFound, MarkerStatus::Detected));
        assert_eq!(visible, [false, true]);
    }

    #[test]
    fn one_bad_frame_does_not_release_a_locked_duplicate() {
        let markers = [marker(100, 100), marker(100, 100)];
        let cfg = DuplicateConfig::default();
        let mut visible = [false, false];
        let mut owner = [None, None];

        // Frame 1: both overlap; 0 wins and 1 is locked behind it.
        let mut frame = [found(Matrix3::identity(), 0.8), found(shifted(5.0, 0.0), 0.7)];
        let plan = plan_suppression(&frame, &markers, &visible, &owner, &cfg);
        apply_suppression(&mut frame, &plan, &mut visible, &mut owner);
        assert_eq!(owner[1], Some(0));
        assert_eq!(frame[1].status, MarkerStatus::NotFound);

        // Frame 2: 1's quad jumps far away. The geometric pass alone would
        // keep both; the sticky lock must keep 1 hidden.
        let mut frame = [found(Matrix3::identity(), 0.8), found(shifted(500.0, 0.0), 0.7)];
        let plan = plan_suppression(&frame, &markers, &visible, &owner, &cfg);
        apply_suppression(&mut frame, &plan, &mut visible, &mut owner);
        assert_eq!(frame[0].status, MarkerStatus::Detected);
        assert_eq!(frame[1].status, MarkerStatus::NotFound);

        // Frame 3: 0 is gone -> 1 is released and can take over immediately.
        let mut frame = [not_found(), found(Matrix3::identity(), 0.7)];
        let plan = plan_suppression(&frame, &markers, &visible, &owner, &cfg);
        apply_suppression(&mut frame, &plan, &mut visible, &mut owner);
        assert_eq!(frame[1].status, MarkerStatus::Detected);
        assert_eq!(owner[1], None);
    }

    #[test]
    fn side_by_side_targets_are_both_kept() {
        let markers = [marker(100, 100), marker(100, 100)];
        let mut results = [found(Matrix3::identity(), 0.7), found(shifted(200.0, 0.0), 0.7)];
        let mut visible = [false, false];
        suppress_duplicates(
            &mut results,
            &markers,
            &mut visible,
            &DuplicateConfig::default(),
        );
        assert_eq!(results[0].status, MarkerStatus::Detected);
        assert_eq!(results[1].status, MarkerStatus::Detected);
    }

    #[test]
    fn very_different_scale_is_not_a_duplicate() {
        // Same top-left corner, but the second marker projects 4x larger:
        // a small picture embedded in a poster is a different target.
        let markers = [marker(100, 100), marker(400, 400)];
        let mut results = [found(Matrix3::identity(), 0.7), found(Matrix3::identity(), 0.7)];
        let mut visible = [false, false];
        suppress_duplicates(
            &mut results,
            &markers,
            &mut visible,
            &DuplicateConfig::default(),
        );
        assert_eq!(results[0].status, MarkerStatus::Detected);
        assert_eq!(results[1].status, MarkerStatus::Detected);
    }

    #[test]
    fn disabled_suppression_reports_everything() {
        let markers = [marker(100, 100), marker(100, 100)];
        let mut results = [found(Matrix3::identity(), 0.7), found(shifted(2.0, 0.0), 0.7)];
        let mut visible = [false, false];
        let cfg = DuplicateConfig { enabled: false, ..DuplicateConfig::default() };
        suppress_duplicates(&mut results, &markers, &mut visible, &cfg);
        assert_eq!(results[0].status, MarkerStatus::Detected);
        assert_eq!(results[1].status, MarkerStatus::Detected);
    }
}

#[cfg(test)]
mod schedule_tests {
    use super::*;

    fn schedule(priority_attempts: usize) -> DetectSchedule {
        DetectSchedule {
            priority_attempts,
            ..DetectSchedule::default()
        }
    }

    #[test]
    fn priority_targets_rotate_under_tight_budget() {
        let lost = [1u32, 1, 1];
        let present = [false; 3];
        let schedule = schedule(1);
        let mut cursor = 0usize;
        let mut hits = [0usize; 3];
        for _ in 0..3 {
            let (attempts, next, _) =
                select_attempts(&present, &lost, &schedule, 1, cursor, 0, false);
            assert_eq!(attempts.len(), 1);
            hits[attempts[0]] += 1;
            cursor = next;
        }
        assert_eq!(hits, [1, 1, 1], "每个近期丢失目标都应轮到一次");
    }

    #[test]
    fn priority_is_capped_independently_of_budget() {
        let lost = [1u32; 10];
        let present = [false; 10];
        let (attempts, _, _) = select_attempts(&present, &lost, &schedule(2), 8, 0, 0, false);
        assert_eq!(attempts.len(), 2);
    }

    #[test]
    fn priority_runs_before_cold_targets() {
        let lost = [40u32, 2]; // 0 = cold, 1 = recently lost
        let present = [false; 2];
        let (attempts, _, next_detect) =
            select_attempts(&present, &lost, &schedule(1), 2, 0, 0, true);
        assert_eq!(attempts[0], 1, "近期丢失目标优先");
        assert_eq!(attempts[1], 0, "剩余预算仍给冷门目标");
        assert_eq!(next_detect, 1);
    }

    #[test]
    fn cold_round_robin_is_unchanged_without_priority_targets() {
        let lost = [40u32; 3];
        let present = [false; 3];
        let schedule = schedule(2);
        let mut detect = 0usize;
        let mut order = Vec::new();
        for _ in 0..6 {
            let (attempts, _, next) =
                select_attempts(&present, &lost, &schedule, 1, 0, detect, true);
            order.push(attempts[0]);
            detect = next;
        }
        assert_eq!(order, vec![0, 1, 2, 0, 1, 2]);
    }

    #[test]
    fn present_markers_are_never_attempted() {
        let lost = [1u32, 1, 1];
        let present = [false, true, false];
        let (attempts, _, _) = select_attempts(&present, &lost, &schedule(2), 8, 0, 0, false);
        assert!(!attempts.contains(&1));
    }

    #[test]
    fn priority_window_boundary_is_inclusive() {
        let lost = [30u32, 31];
        let present = [false; 2];
        let (attempts, _, _) = select_attempts(&present, &lost, &schedule(1), 1, 0, 0, false);
        assert_eq!(attempts, vec![0]);
    }

    #[test]
    fn zero_priority_cap_disables_priority_retries() {
        let lost = [1u32, 1];
        let present = [false; 2];
        let (attempts, _, _) = select_attempts(&present, &lost, &schedule(0), 4, 0, 0, false);
        assert!(attempts.is_empty());
    }
}
