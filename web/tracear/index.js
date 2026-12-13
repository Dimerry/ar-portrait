/**
 * Tracear SDK — public API.
 *
 * M1 state: continuous *detection* (worker + WASM) with homography output.
 * Sub-pixel tracking (M2) and pose/filtering (M3) slot in behind this same
 * API; `poseAt` stays null until M3.
 */
import { Emitter } from "./events.js";
import { mat4FromPose, quatAngle, quatSlerp } from "./math.js";
/** Error from the SDK or its worker, with a stable machine-readable code. */
export class TracearError extends Error {
    constructor(message, code) {
        super(message);
        this.name = "TracearError";
        this.code = code;
    }
}
/** Values per marker in a worker result (mirrors the wasm crate):
 * [status (0/1/2), h00..h22, nGood, nTotal, quality,
 *  poseValid, qx,qy,qz,qw, tx,ty,tz, vx,vy,vz, wx,wy,wz,
 *  posLagS, rotLagS, rqx,rqy,rqz,rqw, rtx,rty,rtz, focalRatio] */
const RESULT_STRIDE = 37;
function validRoi(roi) {
    const vals = [roi.x, roi.y, roi.width, roi.height];
    return (vals.every((v) => Number.isFinite(v)) &&
        roi.x >= 0 &&
        roi.y >= 0 &&
        roi.width > 0 &&
        roi.height > 0 &&
        roi.x + roi.width <= 1.0001 &&
        roi.y + roi.height <= 1.0001);
}
/** Full-frame ROI used to seed follow mode (an identity zoom). */
const FULL_FRAME_ROI = Object.freeze({ x: 0, y: 0, width: 1, height: 1 });
/** Smallest followed ROI, as a fraction of each frame axis (≈25× max zoom). */
const ROI_MIN_SIDE = 0.04;
/** Zoom-out step per lost frame while following (≈5 frames to full frame). */
const ROI_GROW_ON_LOST = 1.35;
const DEFAULT_ROI_PADDING = 0.75;
const ROI_EPS = 1e-3;
/** ROI that encloses a marker's projected quad plus padding, in normalized
 * full-frame coordinates. Returns null when the projection is unusable. */
function roiAroundQuad(h, markerWidth, markerHeight, frameWidth, frameHeight, padding) {
    if (!(frameWidth > 0 && frameHeight > 0 && markerWidth > 0 && markerHeight > 0))
        return null;
    const corners = [
        [0, 0],
        [markerWidth, 0],
        [markerWidth, markerHeight],
        [0, markerHeight],
    ];
    let minX = Infinity;
    let minY = Infinity;
    let maxX = -Infinity;
    let maxY = -Infinity;
    for (const [mx, my] of corners) {
        const w = h[6] * mx + h[7] * my + h[8];
        if (!(Math.abs(w) > 1e-9))
            return null;
        const px = (h[0] * mx + h[1] * my + h[2]) / w;
        const py = (h[3] * mx + h[4] * my + h[5]) / w;
        if (!(Number.isFinite(px) && Number.isFinite(py)))
            return null;
        if (px < minX)
            minX = px;
        if (px > maxX)
            maxX = px;
        if (py < minY)
            minY = py;
        if (py > maxY)
            maxY = py;
    }
    const cx = (minX + maxX) * 0.5 / frameWidth;
    const cy = (minY + maxY) * 0.5 / frameHeight;
    const pad = padding * Math.max(maxX - minX, maxY - minY);
    const width = Math.max(ROI_MIN_SIDE, Math.min(1, (maxX - minX + 2 * pad) / frameWidth));
    const height = Math.max(ROI_MIN_SIDE, Math.min(1, (maxY - minY + 2 * pad) / frameHeight));
    return {
        x: Math.min(1 - width, Math.max(0, cx - width * 0.5)),
        y: Math.min(1 - height, Math.max(0, cy - height * 0.5)),
        width,
        height,
    };
}
/** Scale an ROI about its center (clamped to the frame). */
function growRoi(roi, factor) {
    const cx = roi.x + roi.width * 0.5;
    const cy = roi.y + roi.height * 0.5;
    const width = Math.min(1, roi.width * factor);
    const height = Math.min(1, roi.height * factor);
    return {
        x: Math.min(1 - width, Math.max(0, cx - width * 0.5)),
        y: Math.min(1 - height, Math.max(0, cy - height * 0.5)),
        width,
        height,
    };
}
function roiEqual(a, b) {
    if (a === b)
        return true;
    if (!a || !b)
        return false;
    return (Math.abs(a.x - b.x) < ROI_EPS &&
        Math.abs(a.y - b.y) < ROI_EPS &&
        Math.abs(a.width - b.width) < ROI_EPS &&
        Math.abs(a.height - b.height) < ROI_EPS);
}
export class Tracear {
    constructor(config, worker, markerSizes) {
        this.emitter = new Emitter();
        this.targets = [];
        this.canvas = null;
        this.ctx = null;
        this.stream = null;
        this.running = false;
        this.inflight = false;
        this.frameCb = null;
        this.usesRvfc = false;
        this.processW = 0;
        this.processH = 0;
        this.nextRequestId = 1;
        this.pending = new Map();
        this.lastPoses = [];
        /** Presentation-side rotation state for render smoothing (per target). */
        this.renderQuats = [];
        this.focalRatioValue = 0;
        this.focalLockedValue = false;
        this.gpuBackend = false;
        this.workerModeValue = "single";
        this.roiValue = null;
        this.roiFollowValue = false;
        this.roiPaddingValue = DEFAULT_ROI_PADDING;
        this.roiFollowIndexValue = null;
        this.lastProcessW = 0;
        this.lastProcessH = 0;
        /** Fastest first: WebCodecs VideoFrame (Y plane read in the worker, no
         * canvas at all) -> GPU bitmap -> main-thread canvas readback. Each path
         * permanently falls back on first failure. */
        this.useVideoFramePath = typeof VideoFrame === "function";
        this.useBitmapPath = typeof createImageBitmap === "function" && typeof OffscreenCanvas === "function";
        this.config = { maxProcessSize: 640, lostAfterMisses: 8, ...config };
        this.roiFollowValue = config.roiFollow === true;
        if (config.roiPadding !== undefined &&
            Number.isFinite(config.roiPadding) &&
            config.roiPadding >= 0) {
            this.roiPaddingValue = config.roiPadding;
        }
        this.roiFollowIndexValue =
            config.roiFollowIndex !== undefined && config.roiFollowIndex >= 0
                ? Math.floor(config.roiFollowIndex)
                : null;
        this.roiValue = config.roi ?? (this.roiFollowValue ? { ...FULL_FRAME_ROI } : null);
        if (config.initialFocalRatio !== undefined && Number.isFinite(config.initialFocalRatio) && config.initialFocalRatio > 0) {
            this.focalRatioValue = config.initialFocalRatio;
            this.focalLockedValue = true;
        }
        this.worker = worker;
        this.targets = markerSizes.map(([width, height]) => ({ found: false, misses: 0, width, height }));
        this.lastPoses = markerSizes.map(() => null);
        this.renderQuats = markerSizes.map(() => null);
        this.video = document.createElement("video");
        this.video.playsInline = true;
        this.video.muted = true;
        this.video.autoplay = true;
        this.video.style.display = "block";
        this.video.style.width = "100%";
        this.worker.onmessage = (ev) => {
            if (ev.data.type === "result") {
                const { requestId } = ev.data;
                if (requestId !== undefined) {
                    this.pending.get(requestId)?.(ev.data);
                    this.pending.delete(requestId);
                }
                else {
                    this.onResult(ev.data);
                }
            }
            else if (ev.data.type === "focalRatio") {
                if (ev.data.ratio !== null)
                    this.focalRatioValue = ev.data.ratio;
                this.focalLockedValue = ev.data.locked;
                this.emitter.emit("focalRatioChange", {
                    ratio: this.focalRatio,
                    locked: this.focalLockedValue,
                    source: ev.data.locked ? "lock" : "unlock",
                });
            }
            else if (ev.data.type === "gpuFallback") {
                this.gpuBackend = false;
                this.emitter.emit("gpuFallback", { message: ev.data.message });
            }
            else if (ev.data.type === "backend") {
                this.gpuBackend = ev.data.gpu;
            }
            else if (ev.data.type === "workerMode") {
                this.workerModeValue = ev.data.mode;
            }
            else if (ev.data.type === "detectionProcessed") {
                this.emitter.emit("detectionProcessed", ev.data);
            }
            else if (ev.data.type === "detectionFallback") {
                this.workerModeValue = "single";
                this.emitter.emit("detectionFallback", { message: ev.data.message });
            }
            else if (ev.data.type === "fallback") {
                // The VideoFrame fast path is unusable (format/API) — bitmaps next.
                this.useVideoFramePath = false;
                this.inflight = false;
            }
            else if (ev.data.type === "error") {
                this.inflight = false; // never let a failed frame stall the pump
                this.emitter.emit("error", { message: ev.data.message, code: ev.data.code });
            }
        };
    }
    static async create(config) {
        if (!config.targets.length)
            throw new Error("tracear: at least one target is required");
        if (config.roi && !validRoi(config.roi)) {
            throw new RangeError("tracear: roi must be finite, positive and inside the normalized frame (0..1)");
        }
        const markers = [];
        for (const t of config.targets) {
            if (typeof t === "string") {
                const res = await fetch(t);
                if (!res.ok)
                    throw new Error(`tracear: failed to fetch target ${t} (${res.status})`);
                markers.push(await res.arrayBuffer());
            }
            else if (t instanceof Uint8Array) {
                // Copy: the buffer is transferred to the worker and must not detach caller data.
                markers.push(t.slice().buffer);
            }
            else {
                markers.push(t.slice(0));
            }
        }
        const worker = new Worker(new URL("./worker.js", import.meta.url), { type: "module" });
        const ready = new Promise((resolve, reject) => {
            worker.onmessage = (ev) => {
                if (ev.data.type === "ready")
                    resolve(ev.data);
                else if (ev.data.type === "error") {
                    reject(new TracearError(`tracear: worker init failed: ${ev.data.message}`, ev.data.code));
                }
            };
            worker.onerror = (e) => reject(new Error(`tracear: worker failed to load: ${e.message}`));
        });
        // Widths align with EXPANDED marker order (packs may hold several
        // markers); the worker consumes them as targets expand, padding with 1.0.
        const widths = config.targetWidthsMeters ?? [];
        const initialRoi = config.roi ?? (config.roiFollow ? FULL_FRAME_ROI : undefined);
        worker.postMessage({
            type: "init",
            markers,
            widths,
            maxTracked: config.maxTracked ?? 0,
            preferGpu: config.preferGpu ?? true,
            dualWorker: config.dualWorker ?? false,
            ...(initialRoi ? { roi: initialRoi } : {}),
            ...(config.detectionProcessSize !== undefined
                ? { detectionProcessSize: config.detectionProcessSize }
                : {}),
            ...(config.maxDetectPerFrame !== undefined
                ? { maxDetectPerFrame: config.maxDetectPerFrame }
                : {}),
            ...(config.priorityAttempts !== undefined
                ? { priorityAttempts: config.priorityAttempts }
                : {}),
            ...(config.initialFocalRatio !== undefined ? { focalRatio: config.initialFocalRatio } : {}),
        }, markers);
        const readyMsg = await ready;
        const tracker = new Tracear(config, worker, readyMsg.markerSizes);
        tracker.gpuBackend = readyMsg.gpu;
        return tracker;
    }
    on(event, cb) {
        return this.emitter.on(event, cb);
    }
    async start() {
        if (this.running)
            return;
        this.stream = await navigator.mediaDevices.getUserMedia({
            audio: false,
            video: {
                facingMode: { ideal: "environment" },
                width: { ideal: 1280 },
                height: { ideal: 720 },
                ...this.config.videoConstraints,
            },
        });
        this.video.srcObject = this.stream;
        this.config.container.appendChild(this.video);
        await new Promise((resolve) => {
            if (this.video.readyState >= 2)
                resolve();
            else
                this.video.onloadeddata = () => resolve();
        });
        await this.video.play();
        const vw = this.video.videoWidth;
        const vh = this.video.videoHeight;
        const scale = Math.min(1, this.config.maxProcessSize / Math.max(vw, vh));
        this.processW = Math.max(2, Math.round(vw * scale));
        this.processH = Math.max(2, Math.round(vh * scale));
        this.canvas =
            typeof OffscreenCanvas !== "undefined"
                ? new OffscreenCanvas(this.processW, this.processH)
                : Object.assign(document.createElement("canvas"), { width: this.processW, height: this.processH });
        this.ctx = this.canvas.getContext("2d", { willReadFrequently: true });
        if (!this.ctx)
            throw new Error("tracear: could not create 2d context");
        this.running = true;
        this.inflight = false;
        this.usesRvfc = "requestVideoFrameCallback" in HTMLVideoElement.prototype;
        this.scheduleFrame();
    }
    stop() {
        this.running = false;
        if (this.frameCb !== null) {
            if (this.usesRvfc)
                this.video.cancelVideoFrameCallback(this.frameCb);
            else
                cancelAnimationFrame(this.frameCb);
            this.frameCb = null;
        }
        this.stream?.getTracks().forEach((t) => t.stop());
        this.stream = null;
        this.video.srcObject = null;
    }
    dispose() {
        this.stop();
        this.worker.terminate();
        this.video.remove();
        this.emitter.clear();
    }
    /**
     * Filtered pose extrapolated to a render timestamp (performance.now()
     * domain) — the render-time prediction that cancels filter/pipeline
     * latency. Returns a column-major 4x4 marker-object -> OpenCV-camera
     * matrix, or null while the target is not tracked. `tracear/three`
     * consumes this and handles axis conversion.
     */
    poseAt(index, timestamp) {
        const lp = this.lastPoses[index];
        if (!lp)
            return null;
        const { pose } = lp;
        // Speed-adaptive raw/filtered blend: at rest render the filtered pose
        // (frozen); the moment motion starts (instantaneous speed responds
        // within one frame) shift toward the RAW measurement, which has zero
        // filter lag — motion masks its noise, while filter lag would read as
        // the content swimming behind the target.
        const smoothstep = (x, lo, hi) => {
            const t = Math.min(Math.max((x - lo) / (hi - lo), 0), 1);
            return t * t * (3 - 2 * t);
        };
        // Thresholds sit safely above the at-rest noise floor of the raw-pose
        // speed estimate (~0.05 u/s), so alpha is EXACTLY zero on a still scene.
        const alphaSpeed = Math.max(smoothstep(lp.emaSpeed, 0.1, 0.5), smoothstep(lp.emaAngSpeed, 0.15, 0.8));
        // Error-adaptive catch-up: whenever the rendered (filtered) pose has
        // visibly diverged from the raw measurement — after a fast move, a
        // re-acquire, or the marker itself moving — snap toward raw NOW instead
        // of easing back at the filter's own pace. Position error is measured
        // relative to depth (screen-proportional); both floors sit above the
        // at-rest noise level, so a still scene stays frozen.
        const dp = [
            pose.rawPosition[0] - pose.position[0],
            pose.rawPosition[1] - pose.position[1],
            pose.rawPosition[2] - pose.position[2],
        ];
        const relPosErr = Math.hypot(dp[0], dp[1], dp[2]) / Math.max(Math.abs(pose.position[2]), 0.2);
        const rotErr = quatAngle(pose.quaternion, pose.rawQuaternion);
        const alpha = Math.max(alphaSpeed, smoothstep(relPosErr, 0.004, 0.02));
        // Rotation blends far more conservatively than translation: planar-pose
        // estimation has a rotation ambiguity whose noise makes raw orientation
        // wobble visibly, while a little rotational lag is imperceptible.
        // Its own error term still pulls hard when orientation truly diverged.
        const alphaRot = Math.max(alphaSpeed * 0.5, smoothstep(rotErr, 0.025, 0.09));
        const basePos = [
            pose.position[0] + (pose.rawPosition[0] - pose.position[0]) * alpha,
            pose.position[1] + (pose.rawPosition[1] - pose.position[1]) * alpha,
            pose.position[2] + (pose.rawPosition[2] - pose.position[2]) * alpha,
        ];
        const baseQ = quatSlerp(pose.quaternion, pose.rawQuaternion, alphaRot);
        // Extrapolate TRANSLATION over the pipeline latency only. Filter-lag
        // compensation is deliberately NOT added: at high speed the raw blend
        // already removes the lag, and at low speed the lag distance is tiny
        // while the compensation horizon (~200 ms x a noisy velocity) launched
        // the content off the target and back — the "overshoots then settles"
        // artifact. Rotation is not extrapolated at all (the ambiguity puts
        // fake rad/s into the angular velocity; predicting with it manufactures
        // wobble far worse than the imperceptible lag it would remove).
        const latency = Math.min(Math.max((timestamp - lp.timestamp) / 1000, 0), 0.1);
        // Deadband: velocity estimates are never exactly zero — do not let their
        // noise wiggle a still scene. Clamp: never extrapolate absurdly far.
        const v = pose.velocity.map((x) => (Math.abs(x) < 0.01 ? 0 : x));
        const step = Math.hypot(v[0], v[1], v[2]) * latency;
        const posScale = step > 0.2 ? 0.2 / step : 1;
        const p = [
            basePos[0] + v[0] * latency * posScale,
            basePos[1] + v[1] * latency * posScale,
            basePos[2] + v[2] * latency * posScale,
        ];
        // Render-side rotation glide: measurements arrive at ~25-30 Hz while the
        // display runs faster; without this, orientation visibly steps. Half-way
        // slerp per render frame turns steps into a glide at ~1 frame of lag.
        const prevQ = this.renderQuats[index];
        const q = prevQ ? quatSlerp(prevQ, baseQ, 0.5) : baseQ;
        this.renderQuats[index] = q;
        return mat4FromPose(q, p);
    }
    /** Current focal ratio (f / long side), or null before the first result. */
    get focalRatio() {
        return this.focalRatioValue > 0 ? this.focalRatioValue : null;
    }
    /** Whether the focal ratio is currently locked by the caller. */
    get focalLocked() {
        return this.focalLockedValue;
    }
    /** Matcher backend actually in use: WebGPU when available, else wasm. */
    get backend() {
        return this.gpuBackend ? "webgpu" : "wasm";
    }
    /** Actual worker layout: "dual" once the detection worker is ready,
     * otherwise "single" (including fallback after a detection-worker error). */
    get workerMode() {
        return this.workerModeValue;
    }
    /** Current normalized ROI, or null when digital zoom is off. */
    get roi() {
        return this.roiValue;
    }
    /** True while the ROI is auto-following a tracked target. */
    get roiFollowing() {
        return this.roiFollowValue;
    }
    /** Enable/clear ROI digital zoom at runtime. Coordinates are normalized to
     * the full processed frame. ROI uses the single-worker wasm path. A manual
     * ROI disables `roiFollow`; use `setRoiFollow()` to re-enable it. */
    setRoi(roi) {
        if (roi && !validRoi(roi)) {
            throw new RangeError("tracear: ROI must be finite, positive and inside the normalized frame (0..1)");
        }
        this.roiFollowValue = false;
        this.applyRoi(roi);
    }
    /** Follow a tracked target with the ROI (digital zoom auto-follow). When
     * enabled without a current ROI, the full frame is used as the seed and the
     * ROI tightens onto the target once it is found. While the target is lost
     * the ROI zooms out step by step to re-acquire it. `index` selects the
     * marker to follow (default: the found target with the highest quality). */
    setRoiFollow(follow, index) {
        if (!follow) {
            this.roiFollowValue = false;
            return;
        }
        if (index !== undefined) {
            if (!Number.isFinite(index) || index < 0) {
                throw new RangeError("tracear: roiFollowIndex must be a finite index >= 0");
            }
            this.roiFollowIndexValue = Math.floor(index);
        }
        this.roiFollowValue = true;
        if (!this.roiValue)
            this.applyRoi({ ...FULL_FRAME_ROI });
    }
    /** Disable ROI digital zoom (and follow mode). */
    clearRoi() {
        this.setRoi(null);
    }
    /** Post an ROI change to the worker and mirror it for `roi`. */
    applyRoi(roi) {
        this.roiValue = roi;
        this.worker.postMessage({ type: "setRoi", roi });
    }
    /** Recompute the followed ROI from this frame's found targets. */
    updateFollowRoi(msg, updates) {
        if (!this.roiFollowValue || !(msg.width > 0 && msg.height > 0))
            return;
        let target = null;
        const fixed = this.roiFollowIndexValue;
        if (fixed !== null) {
            target = updates[fixed] ?? null;
        }
        else {
            for (const u of updates) {
                if (u && (!target || u.quality > target.quality))
                    target = u;
            }
        }
        let next;
        if (target) {
            next = roiAroundQuad(target.homography, target.markerWidth, target.markerHeight, msg.width, msg.height, this.roiPaddingValue);
        }
        else {
            // Lost: widen the search window a step at a time instead of freezing
            // the zoom on the last known position.
            next = this.roiValue ? growRoi(this.roiValue, ROI_GROW_ON_LOST) : { ...FULL_FRAME_ROI };
        }
        if (next && !roiEqual(next, this.roiValue))
            this.applyRoi(next);
    }
    /**
     * Freeze the focal estimate at `ratio` (f / long side), e.g. hardware focal
     * × current zoom, or `f_px / max(captureWidth, captureHeight)`. While
     * locked the online self-calibration is ignored, so overlays stop
     * rescaling when the estimate steps. Typical range: 0.4–2.5.
     *
     * The lock persists across `stop()`/`reset()`; call `clearFocalRatio()` to
     * resume self-calibration. Changing it while a pose filter is warm causes
     * a one-time visual jump.
     */
    setFocalRatio(ratio) {
        if (!Number.isFinite(ratio) || ratio <= 0) {
            throw new RangeError("tracear: focal ratio must be a finite number > 0");
        }
        this.worker.postMessage({ type: "setFocalRatio", ratio });
    }
    /** Resume online focal self-calibration from the existing samples. */
    clearFocalRatio() {
        this.worker.postMessage({ type: "setFocalRatio", ratio: null });
    }
    /** Latest camera intrinsics estimate (null before the first result). */
    intrinsics() {
        if (!this.focalRatioValue || !this.lastProcessW)
            return null;
        // focalRatio is defined against the LONG side (orientation-invariant).
        const f = this.focalRatioValue * Math.max(this.lastProcessW, this.lastProcessH);
        return {
            fx: f,
            fy: f,
            cx: this.lastProcessW / 2,
            cy: this.lastProcessH / 2,
            width: this.lastProcessW,
            height: this.lastProcessH,
        };
    }
    /**
     * One-shot detection on a still image (no camera needed) — useful for
     * validating a marker, thumbnails, or automated tests. Returns one entry
     * per configured target, null where the target wasn't found. Does not
     * emit found/lost/update events.
     */
    async detectImage(source) {
        const bmp = await createImageBitmap(source);
        const scale = Math.min(1, this.config.maxProcessSize / Math.max(bmp.width, bmp.height));
        const w = Math.max(2, Math.round(bmp.width * scale));
        const h = Math.max(2, Math.round(bmp.height * scale));
        const canvas = typeof OffscreenCanvas !== "undefined"
            ? new OffscreenCanvas(w, h)
            : Object.assign(document.createElement("canvas"), { width: w, height: h });
        const ctx = canvas.getContext("2d", { willReadFrequently: true });
        if (!ctx)
            throw new Error("tracear: could not create 2d context");
        ctx.drawImage(bmp, 0, 0, w, h);
        bmp.close();
        const img = ctx.getImageData(0, 0, w, h);
        const requestId = this.nextRequestId++;
        const result = await new Promise((resolve) => {
            this.pending.set(requestId, resolve);
            this.worker.postMessage({ type: "frame", buf: img.data.buffer, width: w, height: h, timestamp: performance.now(), requestId }, [img.data.buffer]);
        });
        const out = [];
        for (let i = 0; i < this.targets.length; i++) {
            out.push(this.parseUpdate(result, i));
        }
        return out;
    }
    scheduleFrame() {
        if (!this.running)
            return;
        if (this.usesRvfc) {
            this.frameCb = this.video.requestVideoFrameCallback(() => this.processFrame());
        }
        else {
            this.frameCb = requestAnimationFrame(() => this.processFrame());
        }
    }
    processFrame() {
        if (!this.running)
            return;
        // Drop frames while the worker is busy — never queue.
        if (!this.inflight && this.video.readyState >= 2) {
            const timestamp = performance.now();
            if (this.useVideoFramePath) {
                let frame = null;
                try {
                    frame = new VideoFrame(this.video);
                }
                catch {
                    this.useVideoFramePath = false;
                }
                if (frame) {
                    this.inflight = true;
                    this.worker.postMessage({ type: "frame", videoFrame: frame, width: this.processW, height: this.processH, timestamp }, [frame]);
                }
            }
            else if (this.useBitmapPath) {
                // createImageBitmap(video, {resize}) stays on the GPU and returns in
                // ~1 ms; the expensive pixel readback happens in the worker, so the
                // frame pump is not serialized on the main thread (on phones a main-
                // thread getImageData costs tens of ms and halves the update rate).
                this.inflight = true;
                createImageBitmap(this.video, {
                    resizeWidth: this.processW,
                    resizeHeight: this.processH,
                }).then((bitmap) => {
                    if (!this.running) {
                        bitmap.close();
                        this.inflight = false;
                        return;
                    }
                    this.worker.postMessage({ type: "frame", bitmap, width: this.processW, height: this.processH, timestamp }, [bitmap]);
                }, () => {
                    // resize options or video source unsupported — permanent fallback
                    this.useBitmapPath = false;
                    this.inflight = false;
                });
            }
            else if (this.ctx) {
                this.ctx.drawImage(this.video, 0, 0, this.processW, this.processH);
                const img = this.ctx.getImageData(0, 0, this.processW, this.processH);
                this.inflight = true;
                this.worker.postMessage({ type: "frame", buf: img.data.buffer, width: this.processW, height: this.processH, timestamp }, [img.data.buffer]);
            }
        }
        this.scheduleFrame();
    }
    parseUpdate(msg, index) {
        const d = msg.data;
        const base = index * RESULT_STRIDE;
        const status = d[base];
        if (status === 0)
            return null;
        const state = this.targets[index];
        let pose;
        if (d[base + 13] === 1.0) {
            pose = {
                quaternion: [d[base + 14], d[base + 15], d[base + 16], d[base + 17]],
                position: [d[base + 18], d[base + 19], d[base + 20]],
                velocity: [d[base + 21], d[base + 22], d[base + 23]],
                angularVelocity: [d[base + 24], d[base + 25], d[base + 26]],
                posLagS: d[base + 27],
                rotLagS: d[base + 28],
                rawQuaternion: [d[base + 29], d[base + 30], d[base + 31], d[base + 32]],
                rawPosition: [d[base + 33], d[base + 34], d[base + 35]],
            };
        }
        return {
            index,
            homography: d.slice(base + 1, base + 10),
            markerWidth: state.width,
            markerHeight: state.height,
            tracking: status === 2,
            inliers: d[base + 10],
            matches: d[base + 11],
            quality: d[base + 12],
            pose,
            timestamp: msg.timestamp,
            processWidth: msg.width,
            processHeight: msg.height,
            workerMs: msg.ms,
        };
    }
    onResult(msg) {
        this.inflight = false;
        this.lastProcessW = msg.width;
        this.lastProcessH = msg.height;
        this.emitter.emit("frameProcessed", {
            ms: msg.ms,
            timestamp: msg.timestamp,
            width: msg.width,
            height: msg.height,
        });
        // Slot 36 is served on every frame, including not-found frames. Reading
        // it here (instead of only in the found branch) keeps intrinsics() fresh
        // while the target is lost or being re-acquired.
        if (this.targets.length) {
            const ratio = msg.data[RESULT_STRIDE + 36];
            if (ratio > 0 &&
                !this.focalLockedValue &&
                (this.focalRatioValue === 0 ||
                    Math.abs(ratio - this.focalRatioValue) / this.focalRatioValue > 0.01)) {
                this.focalRatioValue = ratio;
                this.emitter.emit("focalRatioChange", {
                    ratio,
                    locked: false,
                    source: "calibration",
                });
            }
        }
        const updates = [];
        const lostNow = [];
        for (let i = 0; i < this.targets.length; i++) {
            const state = this.targets[i];
            const update = this.parseUpdate(msg, i);
            updates.push(update);
            lostNow.push(false);
            if (update) {
                if (update.pose) {
                    // Instantaneous speed from consecutive RAW poses: responds within
                    // one frame of motion starting — the filtered velocity estimate
                    // lags and would delay the raw/filtered rendering blend.
                    const prev = this.lastPoses[i];
                    let instSpeed = 0;
                    let instAngSpeed = 0;
                    if (prev) {
                        const dt = Math.max((msg.timestamp - prev.timestamp) / 1000, 1e-3);
                        const dp = update.pose.rawPosition.map((v, k) => v - prev.pose.rawPosition[k]);
                        instSpeed = Math.hypot(dp[0], dp[1], dp[2]) / dt;
                        instAngSpeed = quatAngle(update.pose.rawQuaternion, prev.pose.rawQuaternion) / dt;
                    }
                    // EMA: single-frame speed spikes (pose noise at rest crosses any
                    // low threshold) must not flap the raw/filtered blend around.
                    const emaSpeed = prev ? prev.emaSpeed + 0.35 * (instSpeed - prev.emaSpeed) : instSpeed;
                    const emaAngSpeed = prev ? prev.emaAngSpeed + 0.35 * (instAngSpeed - prev.emaAngSpeed) : instAngSpeed;
                    this.lastPoses[i] = { pose: update.pose, timestamp: msg.timestamp, emaSpeed, emaAngSpeed };
                }
                state.misses = 0;
            }
            else if (state.found) {
                state.misses++;
                if (state.misses >= this.config.lostAfterMisses) {
                    state.found = false;
                    state.misses = 0;
                    this.lastPoses[i] = null;
                    this.renderQuats[i] = null;
                    lostNow[i] = true;
                }
            }
        }
        // Apply the followed ROI before emitting so listeners observe a `roi`
        // that matches the frame that produced their update.
        this.updateFollowRoi(msg, updates);
        for (let i = 0; i < this.targets.length; i++) {
            const update = updates[i];
            if (update) {
                if (!this.targets[i].found) {
                    this.targets[i].found = true;
                    this.emitter.emit("targetFound", { index: i });
                }
                this.emitter.emit("update", update);
            }
            else if (lostNow[i]) {
                this.emitter.emit("targetLost", { index: i });
            }
        }
    }
}
