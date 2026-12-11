/// <reference lib="webworker" />
/**
 * Detection worker: owns the WASM engine so the main thread never blocks on
 * CV work. Frames arrive as transferred RGBA buffers; results go back as a
 * transferred Float64Array (RESULT_STRIDE values per marker, see wasm crate).
 */
import init, { Engine } from "./wasm/tracear_wasm.js";
import { MATCH_WGSL } from "./matcher.wgsl.js";
const post = (msg, transfer = []) => self.postMessage(msg, transfer);
// ---------------------------------------------------------------------------
// WebGPU Hamming matcher.
//
// One workgroup per query descriptor: pass 1 finds the best train descriptor,
// pass 2 the best one outside the best descriptor's marker-space neighborhood
// (the scale-aware ratio test), then thread 0 applies max-distance and ratio
// checks. Reads back only [accepted, train, distance] per query; RANSAC and
// everything else stay in wasm.
// ---------------------------------------------------------------------------
const invalidFocalRatio = () => post({
    type: "error",
    code: "INVALID_FOCAL_RATIO",
    message: "tracear: focal ratio must be a finite number > 0 (or null to resume self-calibration)",
});
let engine = null;
// onmessage is async; a control message can arrive while init() is pending.
// Keep only the latest request — it reflects the caller's final intent.
let pendingFocal = null;
let canvas = null;
let ctx = null;
// WebGL readback state: texImage2D(bitmap) + readPixels into ONE reused
// buffer. getImageData allocates ~1 MB of garbage per frame (tens of MB/s at
// camera rate), which degrades Safari over long runs; this path is
// steady-state zero-allocation. (readPixels from an FBO-attached texture
// returns rows in uploaded, i.e. top-down, order — verified.)
let gl;
let glTex = null;
let glBuf = null;
let glW = 0;
let glH = 0;
let gpu;
const markerGpu = new Map();
// Bind groups are reusable across frames while the underlying buffers and
// their offsets stay the same; any buffer recreation or eviction bumps the
// generation and drops the cache.
let gpuGeneration = 0;
const bindGroupCache = new Map();
const BIND_CACHE_LIMIT = 256;
function invalidateBindCache() {
    gpuGeneration++;
    bindGroupCache.clear();
}
let frameGpu = { qbuf: null, outbuf: null, stage: null, params: null, capacityQ: 0, capacityOut: 0, capacityU: 0 };
async function initGpu() {
    if (!navigator.gpu)
        return null;
    try {
        const adapter = await navigator.gpu.requestAdapter();
        if (!adapter)
            return null;
        const device = await adapter.requestDevice();
        const module = device.createShaderModule({ code: MATCH_WGSL });
        // A validation error would otherwise turn every dispatch into a silent
        // no-op (no matches, no detection) instead of falling back to wasm.
        const info = await module.getCompilationInfo();
        const err = info.messages.find((m) => m.type === "error");
        if (err)
            throw new Error(`WGSL compile error (line ${err.lineNum}): ${err.message}`);
        const pipeline = device.createComputePipeline({
            layout: "auto",
            compute: { module, entryPoint: "main" },
        });
        device.lost.then((info) => {
            gpu = null;
            destroyGpuBuffers();
            post({ type: "gpuFallback", message: `WebGPU device lost: ${info.message}` });
        });
        return { device, pipeline };
    }
    catch {
        return null;
    }
}
/** Cap on cached per-marker GPU buffers (44 KB each at 512 px); the least
 * recently used marker is evicted first. */
const MARKER_GPU_LIMIT = 64;
function markerBuffers(matcher, mi) {
    const cached = markerGpu.get(mi);
    if (cached) {
        // Refresh LRU order.
        markerGpu.delete(mi);
        markerGpu.set(mi, cached);
        return cached;
    }
    const { device } = matcher;
    const descData = engine.marker_descriptors(mi);
    const posData = engine.marker_positions(mi);
    const count = descData.length / 8;
    const desc = device.createBuffer({
        size: Math.max(descData.byteLength, 4),
        usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
    });
    if (descData.byteLength)
        device.queue.writeBuffer(desc, 0, descData.buffer, descData.byteOffset, descData.byteLength);
    const pos = device.createBuffer({
        size: Math.max(posData.byteLength, 4),
        usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
    });
    if (posData.byteLength)
        device.queue.writeBuffer(pos, 0, posData.buffer, posData.byteOffset, posData.byteLength);
    const entry = { desc, pos, count };
    markerGpu.set(mi, entry);
    while (markerGpu.size > MARKER_GPU_LIMIT) {
        const oldest = markerGpu.keys().next().value;
        const evicted = markerGpu.get(oldest);
        evicted.desc.destroy();
        evicted.pos.destroy();
        markerGpu.delete(oldest);
        invalidateBindCache(); // cached groups may reference the evicted buffers
    }
    return entry;
}
/** Release all GPU resources (after a failure the device may be unusable). */
function destroyGpuBuffers() {
    invalidateBindCache();
    markerGpu.forEach((m) => {
        m.desc.destroy();
        m.pos.destroy();
    });
    markerGpu.clear();
    frameGpu.qbuf?.destroy();
    frameGpu.outbuf?.destroy();
    frameGpu.stage?.destroy();
    frameGpu.params?.destroy();
    frameGpu = { qbuf: null, outbuf: null, stage: null, params: null, capacityQ: 0, capacityOut: 0, capacityU: 0 };
}
/** Run the GPU matcher for every pending attempt; returns match records. */
async function matchOnGpu(matcher) {
    const { device, pipeline } = matcher;
    const attempts = engine.pending_attempts();
    if (!attempts.length)
        return new Uint32Array(0);
    const qData = engine.pending_descriptors();
    const Q = qData.length / 8;
    if (!Q)
        return new Uint32Array(0);
    const [maxDist, ratio, secondPx] = engine.detector_params();
    const A = attempts.length;
    // Per-attempt output slice, 256-byte aligned (buffer binding offsets).
    const stride = Math.ceil((Q * 12) / 256) * 256;
    const outSize = A * stride;
    if (frameGpu.capacityQ < Q) {
        frameGpu.qbuf?.destroy();
        frameGpu.qbuf = device.createBuffer({
            size: Q * 32,
            usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
        });
        frameGpu.capacityQ = Q;
        invalidateBindCache();
    }
    if (frameGpu.capacityOut < outSize) {
        frameGpu.outbuf?.destroy();
        frameGpu.stage?.destroy();
        frameGpu.outbuf = device.createBuffer({
            size: outSize,
            usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_SRC,
        });
        frameGpu.stage = device.createBuffer({
            size: outSize,
            usage: GPUBufferUsage.MAP_READ | GPUBufferUsage.COPY_DST,
        });
        frameGpu.capacityOut = outSize;
        invalidateBindCache();
    }
    if (frameGpu.capacityU < A * 256) {
        frameGpu.params?.destroy();
        frameGpu.params = device.createBuffer({
            size: A * 256,
            usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
        });
        frameGpu.capacityU = A * 256;
        invalidateBindCache();
    }
    device.queue.writeBuffer(frameGpu.qbuf, 0, qData.buffer, qData.byteOffset, qData.byteLength);
    const enc = device.createCommandEncoder();
    const encoded = [];
    let slot = 0;
    for (let a = 0; a < A; a++) {
        const mi = attempts[a];
        const mb = markerBuffers(matcher, mi);
        if (!mb.count)
            continue;
        const uniform = new ArrayBuffer(16);
        const dv = new DataView(uniform);
        dv.setUint32(0, mb.count, true);
        dv.setUint32(4, maxDist, true);
        dv.setFloat32(8, ratio, true);
        dv.setFloat32(12, secondPx * secondPx, true);
        device.queue.writeBuffer(frameGpu.params, slot * 256, uniform);
        // stride is part of the key: Q can shrink without recreating buffers.
        const bindKey = `${mi}:${slot}:${stride}:${gpuGeneration}`;
        let bind = bindGroupCache.get(bindKey);
        if (bind) {
            bindGroupCache.delete(bindKey); // refresh LRU order
            bindGroupCache.set(bindKey, bind);
        }
        else {
            bind = device.createBindGroup({
                layout: pipeline.getBindGroupLayout(0),
                entries: [
                    { binding: 0, resource: { buffer: frameGpu.qbuf } },
                    { binding: 1, resource: { buffer: mb.desc } },
                    { binding: 2, resource: { buffer: mb.pos } },
                    {
                        binding: 3,
                        resource: { buffer: frameGpu.outbuf, offset: slot * stride, size: Q * 12 },
                    },
                    { binding: 4, resource: { buffer: frameGpu.params, offset: slot * 256, size: 16 } },
                ],
            });
            bindGroupCache.set(bindKey, bind);
            while (bindGroupCache.size > BIND_CACHE_LIMIT) {
                const oldest = bindGroupCache.keys().next().value;
                bindGroupCache.delete(oldest);
            }
        }
        const pass = enc.beginComputePass();
        pass.setPipeline(pipeline);
        pass.setBindGroup(0, bind);
        pass.dispatchWorkgroups(Q);
        pass.end();
        enc.copyBufferToBuffer(frameGpu.outbuf, slot * stride, frameGpu.stage, slot * stride, Q * 12);
        encoded.push(mi);
        slot++;
    }
    if (!encoded.length)
        return new Uint32Array(0);
    // One submit, one readback: per-attempt round trips would dominate.
    device.queue.submit([enc.finish()]);
    await frameGpu.stage.mapAsync(GPUMapMode.READ, 0, outSize);
    const all = new Uint32Array(frameGpu.stage.getMappedRange(0, outSize).slice(0));
    frameGpu.stage.unmap();
    const records = [];
    for (let a = 0; a < encoded.length; a++) {
        const base = (a * stride) / 4;
        for (let qi = 0; qi < Q; qi++) {
            if (all[base + qi * 3] === 1) {
                records.push(encoded[a], qi, all[base + qi * 3 + 1], all[base + qi * 3 + 2]);
            }
        }
    }
    return new Uint32Array(records);
}
function rgbaFromBitmapGL(bitmap, w, h) {
    if (gl === undefined) {
        try {
            gl = new OffscreenCanvas(1, 1).getContext("webgl", {
                antialias: false,
                depth: false,
                stencil: false,
            });
            if (gl) {
                glTex = gl.createTexture();
                gl.bindFramebuffer(gl.FRAMEBUFFER, gl.createFramebuffer());
                gl.bindTexture(gl.TEXTURE_2D, glTex);
                gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
                gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
            }
        }
        catch {
            gl = null;
        }
    }
    if (!gl || !glTex)
        return null;
    try {
        gl.bindTexture(gl.TEXTURE_2D, glTex);
        gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, bitmap);
        gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, glTex, 0);
        if (gl.checkFramebufferStatus(gl.FRAMEBUFFER) !== gl.FRAMEBUFFER_COMPLETE) {
            gl = null;
            return null;
        }
        if (!glBuf || glW !== w || glH !== h) {
            glBuf = new Uint8Array(w * h * 4);
            glW = w;
            glH = h;
        }
        gl.readPixels(0, 0, w, h, gl.RGBA, gl.UNSIGNED_BYTE, glBuf);
        bitmap.close();
        return glBuf;
    }
    catch {
        gl = null; // fall back to the 2D path (bitmap still open)
        return null;
    }
}
/** Finish the pending half-frame: GPU matching when available, wasm CPU
 * matching as the fallback (the frame is still pending, so nothing is lost). */
async function finishFrame() {
    const matcher = gpu;
    if (matcher) {
        try {
            const records = await matchOnGpu(matcher);
            return engine.process_end(records);
        }
        catch (e) {
            gpu = null;
            destroyGpuBuffers();
            post({ type: "gpuFallback", message: e instanceof Error ? e.message : String(e) });
        }
    }
    return engine.process_end_cpu();
}
function rgbaFromBitmap(bitmap, w, h) {
    const viaGl = rgbaFromBitmapGL(bitmap, w, h);
    if (viaGl)
        return viaGl;
    if (!canvas || canvas.width !== w || canvas.height !== h) {
        canvas = new OffscreenCanvas(w, h);
        ctx = canvas.getContext("2d", { willReadFrequently: true });
    }
    if (!ctx)
        throw new Error("tracear worker: no 2d context");
    ctx.drawImage(bitmap, 0, 0, w, h);
    bitmap.close();
    return new Uint8Array(ctx.getImageData(0, 0, w, h).data.buffer);
}
self.onmessage = async (ev) => {
    const msg = ev.data;
    try {
        if (msg.type === "init") {
            await init();
            engine = new Engine();
            if (msg.maxTracked && msg.maxTracked > 0) {
                engine.set_max_tracked(msg.maxTracked);
            }
            if (msg.maxDetectPerFrame !== undefined) {
                engine.set_max_detect_per_frame(msg.maxDetectPerFrame);
            }
            if (msg.priorityAttempts !== undefined) {
                engine.set_priority_attempts(msg.priorityAttempts);
            }
            if (msg.focalRatio !== undefined) {
                if (Number.isFinite(msg.focalRatio) && msg.focalRatio > 0) {
                    engine.set_focal_ratio(msg.focalRatio);
                }
                else {
                    invalidFocalRatio();
                }
            }
            if (pendingFocal) {
                engine.set_focal_ratio(pendingFocal.ratio ?? 0);
                post({
                    type: "focalRatio",
                    ratio: pendingFocal.ratio,
                    locked: pendingFocal.ratio !== null,
                    requestId: pendingFocal.requestId,
                });
                pendingFocal = null;
            }
            if (msg.preferGpu !== false) {
                gpu = await initGpu();
            }
            const markerSizes = [];
            // A target file may hold one marker or a multi-marker pack; widths are
            // consumed in expanded-marker order across all targets.
            let widthCursor = 0;
            for (let i = 0; i < msg.markers.length; i++) {
                const widths = new Float64Array(msg.widths.slice(widthCursor).map((w) => w ?? 1.0));
                const indices = engine.add_markers(new Uint8Array(msg.markers[i]), widths);
                widthCursor += indices.length;
                for (const idx of indices) {
                    const size = engine.marker_size(idx);
                    markerSizes.push([size[0], size[1]]);
                }
            }
            post({ type: "ready", markerSizes, gpu: gpu !== null && gpu !== undefined });
        }
        else if (msg.type === "setFocalRatio") {
            if (!engine) {
                pendingFocal = msg;
                return;
            }
            if (msg.ratio !== null && (!Number.isFinite(msg.ratio) || msg.ratio <= 0)) {
                invalidFocalRatio();
                return;
            }
            engine.set_focal_ratio(msg.ratio ?? 0);
            post({
                type: "focalRatio",
                ratio: msg.ratio,
                locked: msg.ratio !== null,
                requestId: msg.requestId,
            });
        }
        else if (msg.type === "frame") {
            if (!engine) {
                msg.videoFrame?.close();
                return;
            }
            const t0 = performance.now();
            let data;
            if (msg.videoFrame) {
                const frame = msg.videoFrame;
                const fmt = frame.format ?? "";
                const rect = frame.visibleRect ?? { x: 0, y: 0, width: frame.codedWidth, height: frame.codedHeight };
                // Camera VideoFrames can arrive in SENSOR orientation (landscape)
                // with rotation metadata the <video> element applies but copyTo does
                // not — feeding that here would squash the image and kill detection.
                // Any aspect mismatch with the target: use the bitmap path instead,
                // which draws the video element (rotation applied).
                const aspectOk = rect.width > 0 &&
                    rect.height > 0 &&
                    Math.abs(rect.width / rect.height - msg.width / msg.height) / (msg.width / msg.height) < 0.01;
                if (!(fmt.startsWith("I420") || fmt === "NV12") || !aspectOk) {
                    frame.close();
                    post({ type: "fallback" });
                    return;
                }
                const size = frame.allocationSize({ rect });
                const buf = new Uint8Array(size);
                const layout = await frame.copyTo(buf, { rect });
                frame.close();
                const y = buf.subarray(layout[0].offset);
                if (gpu) {
                    engine.process_begin_yplane(y, layout[0].stride, rect.width, rect.height, msg.width, msg.height, msg.timestamp);
                    data = await finishFrame();
                }
                else {
                    data = engine.process_yplane(y, layout[0].stride, rect.width, rect.height, msg.width, msg.height, msg.timestamp);
                }
            }
            else {
                const px = msg.bitmap ? rgbaFromBitmap(msg.bitmap, msg.width, msg.height) : new Uint8Array(msg.buf);
                // Live frames run the stateful detect<->track pipeline; one-shot
                // requests (detectImage) must not disturb tracking state.
                if (msg.requestId !== undefined) {
                    data = engine.detect_rgba(px, msg.width, msg.height);
                }
                else if (gpu) {
                    engine.process_begin_rgba(px, msg.width, msg.height, msg.timestamp);
                    data = await finishFrame();
                }
                else {
                    data = engine.process_rgba(px, msg.width, msg.height, msg.timestamp);
                }
            }
            const ms = performance.now() - t0;
            post({
                type: "result",
                data,
                ms,
                timestamp: msg.timestamp,
                width: msg.width,
                height: msg.height,
                requestId: msg.requestId,
            }, [data.buffer]);
        }
    }
    catch (e) {
        const frameMsg = msg;
        if (frameMsg.videoFrame) {
            // copyTo/allocationSize not usable here — degrade to the bitmap path.
            try {
                frameMsg.videoFrame.close();
            }
            catch {
                /* already closed */
            }
            post({ type: "fallback" });
        }
        else {
            post({
                type: "error",
                message: e instanceof Error ? e.message : String(e),
                ...(msg.type === "init" ? { code: "WORKER_INIT_FAILED" } : {}),
            });
        }
    }
};
