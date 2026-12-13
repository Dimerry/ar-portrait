//! Region-of-interest digital zoom.
//!
//! The tracker/detector always works on a processed image. With ROI enabled,
//! that image is a crop of the full process frame, scaled up to the process
//! size. `FrameTransform` converts homographies between the two coordinate
//! systems; the pipeline keeps all state and results in full-frame pixels so
//! pose, focal estimation and renderer overlays are unaffected by the zoom.

use nalgebra::Matrix3;

/// Normalized ROI in full-process-frame coordinates (0..1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Roi {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Roi {
    /// Validate and clamp to the frame. Returns None for non-finite or
    /// degenerate rectangles (tiny ROIs cannot contain a target).
    pub fn sanitize(x: f64, y: f64, width: f64, height: f64) -> Option<Self> {
        if !(x.is_finite() && y.is_finite() && width.is_finite() && height.is_finite()) {
            return None;
        }
        if width <= 0.0 || height <= 0.0 {
            return None;
        }
        let x = x.clamp(0.0, 1.0);
        let y = y.clamp(0.0, 1.0);
        let width = width.clamp(0.0, 1.0 - x);
        let height = height.clamp(0.0, 1.0 - y);
        if width < 0.02 || height < 0.02 {
            return None;
        }
        Some(Self { x, y, width, height })
    }

    /// ROI in full-frame pixels: (x, y, width, height).
    pub fn pixel_rect(&self, full_w: usize, full_h: usize) -> (f64, f64, f64, f64) {
        let fw = full_w as f64;
        let fh = full_h as f64;
        let x = self.x * fw;
        let y = self.y * fh;
        let w = (self.width * fw).min(fw - x).max(1.0);
        let h = (self.height * fh).min(fh - y).max(1.0);
        (x, y, w, h)
    }
}

/// Full-frame px <-> processed px transform.
#[derive(Clone, Copy, Debug)]
pub struct FrameTransform {
    pub to_processed: Matrix3<f64>,
    pub to_full: Matrix3<f64>,
    /// Mean linear scale (processed px per full-frame px), for thresholds
    /// expressed in full-frame pixels.
    pub scale: f64,
}

impl Default for FrameTransform {
    fn default() -> Self {
        Self::identity()
    }
}

impl FrameTransform {
    pub fn identity() -> Self {
        Self {
            to_processed: Matrix3::identity(),
            to_full: Matrix3::identity(),
            scale: 1.0,
        }
    }

    pub fn from_roi(
        full_w: usize,
        full_h: usize,
        roi: Option<Roi>,
        out_w: usize,
        out_h: usize,
    ) -> Self {
        let Some(roi) = roi else {
            return Self::identity();
        };
        if full_w == 0 || full_h == 0 || out_w == 0 || out_h == 0 {
            return Self::identity();
        }
        let (rx, ry, rw, rh) = roi.pixel_rect(full_w, full_h);
        if rw < 2.0 || rh < 2.0 {
            return Self::identity();
        }
        let sx = out_w as f64 / rw;
        let sy = out_h as f64 / rh;
        if !(sx.is_finite() && sy.is_finite() && sx > 0.0 && sy > 0.0) {
            return Self::identity();
        }
        Self {
            to_processed: Matrix3::new(sx, 0.0, -sx * rx, 0.0, sy, -sy * ry, 0.0, 0.0, 1.0),
            to_full: Matrix3::new(1.0 / sx, 0.0, rx, 0.0, 1.0 / sy, ry, 0.0, 0.0, 1.0),
            scale: (sx + sy) * 0.5,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roi_round_trip() {
        let t = FrameTransform::from_roi(
            640,
            480,
            Some(Roi { x: 0.25, y: 0.25, width: 0.5, height: 0.5 }),
            640,
            480,
        );
        let p = t.to_processed * nalgebra::Vector3::new(320.0, 240.0, 1.0);
        assert!((p.x / p.z - 320.0).abs() < 1e-9);
        assert!((p.y / p.z - 240.0).abs() < 1e-9);
        let q = t.to_full * nalgebra::Vector3::new(320.0, 240.0, 1.0);
        assert!((q.x / q.z - 320.0).abs() < 1e-9);
        assert!((q.y / q.z - 240.0).abs() < 1e-9);
    }

    #[test]
    fn invalid_roi_falls_back_to_identity() {
        let t = FrameTransform::from_roi(640, 480, None, 640, 480);
        assert!((t.to_processed - Matrix3::identity()).norm() < 1e-12);
        assert!((t.to_full - Matrix3::identity()).norm() < 1e-12);
        assert_eq!(t.scale, 1.0);
    }
}
