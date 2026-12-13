/**
 * Detection worker for the two-worker mode.
 *
 * Owns marker descriptors only. The tracking worker sends the newest camera
 * frame plus the marker indices its scheduler picked; this worker runs
 * feature extraction + matching + RANSAC and returns raw detections. It never
 * tracks, filters, or arbitrates duplicates.
 */
import init, { Detector } from "./wasm/tracear_wasm.js";
const post = (msg, transfer = []) => self.postMessage(msg, transfer);
let detector = null;
let ready = false;
let busy = false;
let pending = null;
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
            records = detector.detect_yplane(y, layout[0].stride, rect.width, rect.height, msg.outWidth, msg.outHeight, msg.attempts);
        }
        else if (msg.buf) {
            records = detector.detect_rgba_scaled(new Uint8Array(msg.buf), msg.width ?? 0, msg.height ?? 0, msg.outWidth, msg.outHeight, msg.attempts);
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
            ready = true;
            post({ type: "ready" });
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
