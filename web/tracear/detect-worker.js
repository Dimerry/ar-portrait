/**
 * Detection worker for the two-worker mode.
 *
 * Owns marker descriptors only. The tracking worker sends the newest camera
 * frame plus the marker indices its scheduler picked; this worker runs
 * feature extraction + matching + RANSAC and returns raw detections. It never
 * tracks, filters, or arbitrates duplicates.
 *
 * Matching runs on WebGPU when available (the same WGSL kernel as the
 * single-worker path); `detect_begin_*` extracts features once, the GPU
 * matcher produces candidate matches, and `detect_end` runs the RANSAC tail
 * in wasm. Any GPU failure falls back to the CPU path for that frame and all
 * following frames.
 */
import init, { Detector } from "./wasm/tracear_wasm.js";
import { GpuMatcher } from "./gpu-matcher.js";
const post = (msg, transfer = []) => self.postMessage(msg, transfer);
let detector = null;
let gpu = null;
let ready = false;
let busy = false;
let pending = null;
/** Adapter from the stateless Detector to the shared GPU matcher. */
const detectorSource = {
    pendingAttempts: () => detector.pending_attempts(),
    pendingDescriptors: () => detector.pending_descriptors(),
    markerDescriptors: (i) => detector.marker_descriptors(i),
    markerPositions: (i) => detector.marker_positions(i),
    detectorParams: () => detector.detector_params(),
};
function closePending(msg) {
    if (!msg)
        return;
    try {
        msg.videoFrame?.close();
    }
    catch {
        /* already closed */
    }
}
/** Drop the GPU matcher after a failure and stay on the wasm path. */
function disableGpu(error) {
    gpu?.destroy();
    gpu = null;
    detector?.detect_cancel();
    post({
        type: "gpuFallback",
        message: error instanceof Error ? error.message : String(error),
    });
}
async function detectY(y, stride, width, height, outWidth, outHeight, attempts) {
    const matcher = gpu;
    if (matcher) {
        try {
            detector.detect_begin_yplane(y, stride, width, height, outWidth, outHeight, attempts);
            const records = await matcher.match(detectorSource);
            return detector.detect_end(records);
        }
        catch (e) {
            disableGpu(e);
        }
    }
    return detector.detect_yplane(y, stride, width, height, outWidth, outHeight, attempts);
}
async function detectRgba(rgba, width, height, outWidth, outHeight, attempts) {
    const matcher = gpu;
    if (matcher) {
        try {
            detector.detect_begin_rgba_scaled(rgba, width, height, outWidth, outHeight, attempts);
            const records = await matcher.match(detectorSource);
            return detector.detect_end(records);
        }
        catch (e) {
            disableGpu(e);
        }
    }
    return detector.detect_rgba_scaled(rgba, width, height, outWidth, outHeight, attempts);
}
async function run(msg) {
    busy = true;
    const t0 = performance.now();
    try {
        if (!detector)
            throw new Error("detector not initialized");
        let records;
        if (msg.videoFrame) {
            const frame = msg.videoFrame;
            const fmt = frame.format ?? "";
            const rect = frame.visibleRect ?? {
                x: 0,
                y: 0,
                width: frame.codedWidth,
                height: frame.codedHeight,
            };
            const aspectOk = rect.width > 0 &&
                rect.height > 0 &&
                Math.abs(rect.width / rect.height - msg.frameWidth / msg.frameHeight) /
                    (msg.frameWidth / msg.frameHeight) <
                    0.01;
            if (!(fmt.startsWith("I420") || fmt === "NV12") || !aspectOk) {
                frame.close();
                throw new Error("detection worker requires an I420/NV12 VideoFrame with matching aspect");
            }
            const size = frame.allocationSize({ rect });
            const buf = new Uint8Array(size);
            const layout = await frame.copyTo(buf, { rect });
            frame.close();
            const y = buf.subarray(layout[0].offset);
            records = await detectY(y, layout[0].stride, rect.width, rect.height, msg.outWidth, msg.outHeight, msg.attempts);
        }
        else if (msg.buf) {
            records = await detectRgba(new Uint8Array(msg.buf), msg.width ?? 0, msg.height ?? 0, msg.outWidth, msg.outHeight, msg.attempts);
        }
        else {
            throw new Error("detection worker got a frame with no pixels");
        }
        post({
            type: "detections",
            requestId: msg.requestId,
            timestamp: msg.timestamp,
            width: msg.outWidth,
            height: msg.outHeight,
            frameWidth: msg.frameWidth,
            frameHeight: msg.frameHeight,
            records,
            ms: performance.now() - t0,
        }, [records.buffer]);
    }
    catch (e) {
        closePending(msg);
        post({
            type: "error",
            message: e instanceof Error ? e.message : String(e),
        });
    }
    finally {
        busy = false;
        if (pending) {
            const next = pending;
            pending = null;
            void run(next);
        }
    }
}
self.onmessage = async (ev) => {
    const msg = ev.data;
    if (msg.type === "init") {
        try {
            await init();
            detector = new Detector();
            for (const marker of msg.markers) {
                detector.add_markers(new Uint8Array(marker));
            }
            if (msg.preferGpu !== false) {
                gpu = await GpuMatcher.create((message) => {
                    if (gpu)
                        gpu = null;
                    post({ type: "gpuFallback", message });
                });
            }
            ready = true;
            post({ type: "ready", gpu: !!gpu });
        }
        catch (e) {
            post({ type: "error", message: e instanceof Error ? e.message : String(e) });
        }
        return;
    }
    if (msg.type === "reset") {
        closePending(pending);
        pending = null;
        return;
    }
    if (!ready || !detector) {
        closePending(msg);
        return;
    }
    // Keep only the newest request; a slow detection must never queue frames.
    if (busy) {
        closePending(pending);
        pending = msg;
        return;
    }
    void run(msg);
};
