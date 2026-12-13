/**
 * WebGPU Hamming matcher shared by the tracking worker (single-worker mode)
 * and the detection worker (two-worker mode).
 *
 * One workgroup per query descriptor: pass 1 finds the best train descriptor,
 * pass 2 the best one outside the best descriptor's marker-space neighborhood
 * (the scale-aware ratio test), then thread 0 applies max-distance and ratio
 * checks. Reads back only [accepted, train, distance] per query; RANSAC and
 * everything else stay in wasm.
 *
 * The caller supplies a {@link GpuFrameSource}: the wasm Engine in the
 * tracking worker, or the stateless Detector in the detection worker.
 */
import { MATCH_WGSL } from "./matcher.wgsl.js";
/** Cap on cached per-marker GPU buffers (44 KB each at 512 px); the least
 * recently used marker is evicted first. */
const MARKER_GPU_LIMIT = 64;
const BIND_CACHE_LIMIT = 256;
export class GpuMatcher {
    constructor(device, pipeline) {
        this.markerGpu = new Map();
        this.bindGroupCache = new Map();
        this.generation = 0;
        this.frame = {
            qbuf: null,
            outbuf: null,
            stage: null,
            params: null,
            capacityQ: 0,
            capacityOut: 0,
            capacityU: 0,
        };
        this.device = device;
        this.pipeline = pipeline;
    }
    /**
     * Create a matcher, or null when WebGPU is unavailable / the shader fails.
     * `onLost` fires on device loss after the matcher has released its buffers.
     */
    static async create(onLost) {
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
            const matcher = new GpuMatcher(device, pipeline);
            device.lost.then((lost) => {
                matcher.destroy();
                onLost?.(`WebGPU device lost: ${lost.message}`);
            });
            return matcher;
        }
        catch {
            return null;
        }
    }
    /** Release all GPU resources (after a failure the device may be unusable). */
    destroy() {
        this.generation++;
        this.bindGroupCache.clear();
        this.markerGpu.forEach((m) => {
            m.desc.destroy();
            m.pos.destroy();
        });
        this.markerGpu.clear();
        this.frame.qbuf?.destroy();
        this.frame.outbuf?.destroy();
        this.frame.stage?.destroy();
        this.frame.params?.destroy();
        this.frame = {
            qbuf: null,
            outbuf: null,
            stage: null,
            params: null,
            capacityQ: 0,
            capacityOut: 0,
            capacityU: 0,
        };
    }
    /** Run the matcher for every pending attempt; returns match records
     * `[marker, query, train, distance]` for the wasm end call. */
    async match(source) {
        const { device, pipeline, frame } = this;
        const attempts = source.pendingAttempts();
        if (!attempts.length)
            return new Uint32Array(0);
        const qData = source.pendingDescriptors();
        const Q = qData.length / 8;
        if (!Q)
            return new Uint32Array(0);
        const [maxDist, ratio, secondPx] = source.detectorParams();
        const A = attempts.length;
        // Per-attempt output slice, 256-byte aligned (buffer binding offsets).
        const stride = Math.ceil((Q * 12) / 256) * 256;
        const outSize = A * stride;
        if (frame.capacityQ < Q) {
            frame.qbuf?.destroy();
            frame.qbuf = device.createBuffer({
                size: Q * 32,
                usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
            });
            frame.capacityQ = Q;
            this.invalidateBindCache();
        }
        if (frame.capacityOut < outSize) {
            frame.outbuf?.destroy();
            frame.stage?.destroy();
            frame.outbuf = device.createBuffer({
                size: outSize,
                usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_SRC,
            });
            frame.stage = device.createBuffer({
                size: outSize,
                usage: GPUBufferUsage.MAP_READ | GPUBufferUsage.COPY_DST,
            });
            frame.capacityOut = outSize;
            this.invalidateBindCache();
        }
        if (frame.capacityU < A * 256) {
            frame.params?.destroy();
            frame.params = device.createBuffer({
                size: A * 256,
                usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
            });
            frame.capacityU = A * 256;
            this.invalidateBindCache();
        }
        device.queue.writeBuffer(frame.qbuf, 0, qData.buffer, qData.byteOffset, qData.byteLength);
        const enc = device.createCommandEncoder();
        const encoded = [];
        let slot = 0;
        for (let a = 0; a < A; a++) {
            const mi = attempts[a];
            const mb = this.markerBuffers(source, mi);
            if (!mb.count)
                continue;
            const uniform = new ArrayBuffer(16);
            const dv = new DataView(uniform);
            dv.setUint32(0, mb.count, true);
            dv.setUint32(4, maxDist, true);
            dv.setFloat32(8, ratio, true);
            dv.setFloat32(12, secondPx * secondPx, true);
            device.queue.writeBuffer(frame.params, slot * 256, uniform);
            // stride is part of the key: Q can shrink without recreating buffers.
            const bindKey = `${mi}:${slot}:${stride}:${this.generation}`;
            let bind = this.bindGroupCache.get(bindKey);
            if (bind) {
                this.bindGroupCache.delete(bindKey); // refresh LRU order
                this.bindGroupCache.set(bindKey, bind);
            }
            else {
                bind = device.createBindGroup({
                    layout: pipeline.getBindGroupLayout(0),
                    entries: [
                        { binding: 0, resource: { buffer: frame.qbuf } },
                        { binding: 1, resource: { buffer: mb.desc } },
                        { binding: 2, resource: { buffer: mb.pos } },
                        {
                            binding: 3,
                            resource: { buffer: frame.outbuf, offset: slot * stride, size: Q * 12 },
                        },
                        { binding: 4, resource: { buffer: frame.params, offset: slot * 256, size: 16 } },
                    ],
                });
                this.bindGroupCache.set(bindKey, bind);
                while (this.bindGroupCache.size > BIND_CACHE_LIMIT) {
                    const oldest = this.bindGroupCache.keys().next().value;
                    this.bindGroupCache.delete(oldest);
                }
            }
            const pass = enc.beginComputePass();
            pass.setPipeline(pipeline);
            pass.setBindGroup(0, bind);
            pass.dispatchWorkgroups(Q);
            pass.end();
            enc.copyBufferToBuffer(frame.outbuf, slot * stride, frame.stage, slot * stride, Q * 12);
            encoded.push(mi);
            slot++;
        }
        if (!encoded.length)
            return new Uint32Array(0);
        // One submit, one readback: per-attempt round trips would dominate.
        device.queue.submit([enc.finish()]);
        await frame.stage.mapAsync(GPUMapMode.READ, 0, outSize);
        const all = new Uint32Array(frame.stage.getMappedRange(0, outSize).slice(0));
        frame.stage.unmap();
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
    invalidateBindCache() {
        this.generation++;
        this.bindGroupCache.clear();
    }
    markerBuffers(source, mi) {
        const cached = this.markerGpu.get(mi);
        if (cached) {
            // Refresh LRU order.
            this.markerGpu.delete(mi);
            this.markerGpu.set(mi, cached);
            return cached;
        }
        const { device } = this;
        const descData = source.markerDescriptors(mi);
        const posData = source.markerPositions(mi);
        const count = descData.length / 8;
        const desc = device.createBuffer({
            size: Math.max(descData.byteLength, 4),
            usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
        });
        if (descData.byteLength) {
            device.queue.writeBuffer(desc, 0, descData.buffer, descData.byteOffset, descData.byteLength);
        }
        const pos = device.createBuffer({
            size: Math.max(posData.byteLength, 4),
            usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
        });
        if (posData.byteLength) {
            device.queue.writeBuffer(pos, 0, posData.buffer, posData.byteOffset, posData.byteLength);
        }
        const entry = { desc, pos, count };
        this.markerGpu.set(mi, entry);
        while (this.markerGpu.size > MARKER_GPU_LIMIT) {
            const oldest = this.markerGpu.keys().next().value;
            const evicted = this.markerGpu.get(oldest);
            evicted.desc.destroy();
            evicted.pos.destroy();
            this.markerGpu.delete(oldest);
            this.invalidateBindCache(); // cached groups may reference the evicted buffers
        }
        return entry;
    }
}
