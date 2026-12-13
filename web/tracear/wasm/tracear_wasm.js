/* @ts-self-types="./tracear_wasm.d.ts" */

/**
 * Stateless detector used by the second (detection) worker. It owns marker
 * descriptors and the detector config only; no tracking, scheduling,
 * filtering or duplicate suppression.
 */
export class Detector {
    __destroy_into_raw() {
        const ptr = this.__wbg_ptr;
        this.__wbg_ptr = 0;
        DetectorFinalization.unregister(this);
        return ptr;
    }
    free() {
        const ptr = this.__destroy_into_raw();
        wasm.__wbg_detector_free(ptr, 0);
    }
    /**
     * @param {Uint8Array} bytes
     * @returns {number}
     */
    add_marker(bytes) {
        const ptr0 = passArray8ToWasm0(bytes, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.detector_add_marker(this.__wbg_ptr, ptr0, len0);
        if (ret[2]) {
            throw takeFromExternrefTable0(ret[1]);
        }
        return ret[0] >>> 0;
    }
    /**
     * @param {Uint8Array} bytes
     * @returns {Uint32Array}
     */
    add_markers(bytes) {
        const ptr0 = passArray8ToWasm0(bytes, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.detector_add_markers(this.__wbg_ptr, ptr0, len0);
        if (ret[3]) {
            throw takeFromExternrefTable0(ret[2]);
        }
        var v2 = getArrayU32FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 4, 4);
        return v2;
    }
    /**
     * Phase A of a split detection frame: extract features once. Pair with
     * `detect_end` (external/GPU matches) or `detect_end_cpu`.
     * @param {Uint8Array} rgba
     * @param {number} width
     * @param {number} height
     * @param {Uint32Array} attempts
     */
    detect_begin_rgba(rgba, width, height, attempts) {
        const ptr0 = passArray8ToWasm0(rgba, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ptr1 = passArray32ToWasm0(attempts, wasm.__wbindgen_malloc);
        const len1 = WASM_VECTOR_LEN;
        const ret = wasm.detector_detect_begin_rgba(this.__wbg_ptr, ptr0, len0, width, height, ptr1, len1);
        if (ret[1]) {
            throw takeFromExternrefTable0(ret[0]);
        }
    }
    /**
     * @param {Uint8Array} rgba
     * @param {number} width
     * @param {number} height
     * @param {number} out_width
     * @param {number} out_height
     * @param {Uint32Array} attempts
     */
    detect_begin_rgba_scaled(rgba, width, height, out_width, out_height, attempts) {
        const ptr0 = passArray8ToWasm0(rgba, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ptr1 = passArray32ToWasm0(attempts, wasm.__wbindgen_malloc);
        const len1 = WASM_VECTOR_LEN;
        const ret = wasm.detector_detect_begin_rgba_scaled(this.__wbg_ptr, ptr0, len0, width, height, out_width, out_height, ptr1, len1);
        if (ret[1]) {
            throw takeFromExternrefTable0(ret[0]);
        }
    }
    /**
     * @param {Uint8Array} y
     * @param {number} stride
     * @param {number} width
     * @param {number} height
     * @param {number} out_width
     * @param {number} out_height
     * @param {Uint32Array} attempts
     */
    detect_begin_yplane(y, stride, width, height, out_width, out_height, attempts) {
        const ptr0 = passArray8ToWasm0(y, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ptr1 = passArray32ToWasm0(attempts, wasm.__wbindgen_malloc);
        const len1 = WASM_VECTOR_LEN;
        const ret = wasm.detector_detect_begin_yplane(this.__wbg_ptr, ptr0, len0, stride, width, height, out_width, out_height, ptr1, len1);
        if (ret[1]) {
            throw takeFromExternrefTable0(ret[0]);
        }
    }
    /**
     * Drop the pending detection half-frame (external matcher failed).
     */
    detect_cancel() {
        wasm.detector_detect_cancel(this.__wbg_ptr);
    }
    /**
     * Phase B with externally computed matches `[marker, query, train, distance]`.
     * @param {Uint32Array} records
     * @returns {Float64Array}
     */
    detect_end(records) {
        const ptr0 = passArray32ToWasm0(records, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.detector_detect_end(this.__wbg_ptr, ptr0, len0);
        var v2 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v2;
    }
    /**
     * Phase B with in-engine matching (CPU fallback for the split path).
     * @returns {Float64Array}
     */
    detect_end_cpu() {
        const ret = wasm.detector_detect_end_cpu(this.__wbg_ptr);
        var v1 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v1;
    }
    /**
     * Detect the requested marker indices in an RGBA frame.
     * @param {Uint8Array} rgba
     * @param {number} width
     * @param {number} height
     * @param {Uint32Array} attempts
     * @returns {Float64Array}
     */
    detect_rgba(rgba, width, height, attempts) {
        const ptr0 = passArray8ToWasm0(rgba, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ptr1 = passArray32ToWasm0(attempts, wasm.__wbindgen_malloc);
        const len1 = WASM_VECTOR_LEN;
        const ret = wasm.detector_detect_rgba(this.__wbg_ptr, ptr0, len0, width, height, ptr1, len1);
        if (ret[3]) {
            throw takeFromExternrefTable0(ret[2]);
        }
        var v3 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v3;
    }
    /**
     * RGBA variant that area-downscales to the requested output size first
     * (used when the fast VideoFrame path is unavailable).
     * @param {Uint8Array} rgba
     * @param {number} width
     * @param {number} height
     * @param {number} out_width
     * @param {number} out_height
     * @param {Uint32Array} attempts
     * @returns {Float64Array}
     */
    detect_rgba_scaled(rgba, width, height, out_width, out_height, attempts) {
        const ptr0 = passArray8ToWasm0(rgba, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ptr1 = passArray32ToWasm0(attempts, wasm.__wbindgen_malloc);
        const len1 = WASM_VECTOR_LEN;
        const ret = wasm.detector_detect_rgba_scaled(this.__wbg_ptr, ptr0, len0, width, height, out_width, out_height, ptr1, len1);
        if (ret[3]) {
            throw takeFromExternrefTable0(ret[2]);
        }
        var v3 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v3;
    }
    /**
     * Detect the requested marker indices from a VideoFrame Y plane,
     * area-downscaled to `out_width` x `out_height`.
     * @param {Uint8Array} y
     * @param {number} stride
     * @param {number} width
     * @param {number} height
     * @param {number} out_width
     * @param {number} out_height
     * @param {Uint32Array} attempts
     * @returns {Float64Array}
     */
    detect_yplane(y, stride, width, height, out_width, out_height, attempts) {
        const ptr0 = passArray8ToWasm0(y, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ptr1 = passArray32ToWasm0(attempts, wasm.__wbindgen_malloc);
        const len1 = WASM_VECTOR_LEN;
        const ret = wasm.detector_detect_yplane(this.__wbg_ptr, ptr0, len0, stride, width, height, out_width, out_height, ptr1, len1);
        if (ret[3]) {
            throw takeFromExternrefTable0(ret[2]);
        }
        var v3 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v3;
    }
    /**
     * @returns {Float64Array}
     */
    detector_params() {
        const ret = wasm.detector_detector_params(this.__wbg_ptr);
        var v1 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v1;
    }
    /**
     * @returns {number}
     */
    marker_count() {
        const ret = wasm.detector_marker_count(this.__wbg_ptr);
        return ret >>> 0;
    }
    /**
     * @param {number} index
     * @returns {Uint32Array}
     */
    marker_descriptors(index) {
        const ret = wasm.detector_marker_descriptors(this.__wbg_ptr, index);
        var v1 = getArrayU32FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 4, 4);
        return v1;
    }
    /**
     * @param {number} index
     * @returns {Float32Array}
     */
    marker_positions(index) {
        const ret = wasm.detector_marker_positions(this.__wbg_ptr, index);
        var v1 = getArrayF32FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 4, 4);
        return v1;
    }
    constructor() {
        const ret = wasm.detector_new();
        this.__wbg_ptr = ret;
        DetectorFinalization.register(this, this.__wbg_ptr, this);
        return this;
    }
    /**
     * @returns {Uint32Array}
     */
    pending_attempts() {
        const ret = wasm.detector_pending_attempts(this.__wbg_ptr);
        var v1 = getArrayU32FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 4, 4);
        return v1;
    }
    /**
     * Descriptors of the pending detection frame, 8 u32 words each.
     * @returns {Uint32Array}
     */
    pending_descriptors() {
        const ret = wasm.detector_pending_descriptors(this.__wbg_ptr);
        var v1 = getArrayU32FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 4, 4);
        return v1;
    }
    /**
     * @returns {Uint32Array}
     */
    pending_train_counts() {
        const ret = wasm.detector_pending_train_counts(this.__wbg_ptr);
        var v1 = getArrayU32FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 4, 4);
        return v1;
    }
}
if (Symbol.dispose) Detector.prototype[Symbol.dispose] = Detector.prototype.free;

export class Engine {
    __destroy_into_raw() {
        const ptr = this.__wbg_ptr;
        this.__wbg_ptr = 0;
        EngineFinalization.unregister(this);
        return ptr;
    }
    free() {
        const ptr = this.__destroy_into_raw();
        wasm.__wbg_engine_free(ptr, 0);
    }
    /**
     * Add a compiled `.tracear` marker with its physical width (meters, or
     * any unit — poses come out in the same unit; pass 1.0 if unknown).
     * Returns the marker index.
     * @param {Uint8Array} bytes
     * @param {number} physical_width
     * @returns {number}
     */
    add_marker(bytes, physical_width) {
        const ptr0 = passArray8ToWasm0(bytes, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.engine_add_marker(this.__wbg_ptr, ptr0, len0, physical_width);
        if (ret[2]) {
            throw takeFromExternrefTable0(ret[1]);
        }
        return ret[0] >>> 0;
    }
    /**
     * Add every marker contained in a `.tracear` file — a single-marker file
     * or a multi-marker pack. `physical_widths` supplies widths for the
     * contained markers in order; missing entries default to 1.0. Returns
     * the assigned marker indices.
     * @param {Uint8Array} bytes
     * @param {Float64Array} physical_widths
     * @returns {Uint32Array}
     */
    add_markers(bytes, physical_widths) {
        const ptr0 = passArray8ToWasm0(bytes, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ptr1 = passArrayF64ToWasm0(physical_widths, wasm.__wbindgen_malloc);
        const len1 = WASM_VECTOR_LEN;
        const ret = wasm.engine_add_markers(this.__wbg_ptr, ptr0, len0, ptr1, len1);
        if (ret[3]) {
            throw takeFromExternrefTable0(ret[2]);
        }
        var v3 = getArrayU32FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 4, 4);
        return v3;
    }
    /**
     * Apply external detections to the tracking state. Records are 12 f64
     * each ([marker, h00..h22, inliers, matches]) in the detector's pixel
     * space; they are rescaled to `frame_width`/`frame_height` (the tracking
     * process size). `timestamp` is the detector frame's capture time.
     * @param {Float64Array} records
     * @param {number} det_width
     * @param {number} det_height
     * @param {number} frame_width
     * @param {number} frame_height
     * @param {number} timestamp
     */
    apply_detections(records, det_width, det_height, frame_width, frame_height, timestamp) {
        const ptr0 = passArrayF64ToWasm0(records, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.engine_apply_detections(this.__wbg_ptr, ptr0, len0, det_width, det_height, frame_width, frame_height, timestamp);
        if (ret[1]) {
            throw takeFromExternrefTable0(ret[0]);
        }
    }
    clear_roi() {
        wasm.engine_clear_roi(this.__wbg_ptr);
    }
    /**
     * Stateless one-shot detection (detectImage API): raw un-filtered pose,
     * zero velocities. Same result layout.
     * @param {Uint8Array} rgba
     * @param {number} width
     * @param {number} height
     * @returns {Float64Array}
     */
    detect_rgba(rgba, width, height) {
        const ptr0 = passArray8ToWasm0(rgba, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.engine_detect_rgba(this.__wbg_ptr, ptr0, len0, width, height);
        if (ret[3]) {
            throw takeFromExternrefTable0(ret[2]);
        }
        var v2 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v2;
    }
    /**
     * One-shot ROI detection on RGBA (detectImage path).
     * @param {Uint8Array} rgba
     * @param {number} width
     * @param {number} height
     * @param {number} full_width
     * @param {number} full_height
     * @param {number} out_width
     * @param {number} out_height
     * @returns {Float64Array}
     */
    detect_roi_rgba(rgba, width, height, full_width, full_height, out_width, out_height) {
        const ptr0 = passArray8ToWasm0(rgba, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.engine_detect_roi_rgba(this.__wbg_ptr, ptr0, len0, width, height, full_width, full_height, out_width, out_height);
        if (ret[3]) {
            throw takeFromExternrefTable0(ret[2]);
        }
        var v2 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v2;
    }
    /**
     * Matching constants: [max distance, ratio, second-best min distance px].
     * @returns {Float64Array}
     */
    detector_params() {
        const ret = wasm.engine_detector_params(this.__wbg_ptr);
        var v1 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v1;
    }
    /**
     * Current served focal ratio (f / long side), locked or calibrated.
     * @returns {number}
     */
    focal_ratio() {
        const ret = wasm.engine_focal_ratio(this.__wbg_ptr);
        return ret;
    }
    /**
     * Whether the focal ratio is currently locked by the caller.
     * @returns {boolean}
     */
    is_focal_locked() {
        const ret = wasm.engine_is_focal_locked(this.__wbg_ptr);
        return ret !== 0;
    }
    /**
     * Markers the tracking scheduler wants an external detector to attempt
     * on the frame just processed by `process_tracking_*`.
     * @returns {Uint32Array}
     */
    last_detect_indices() {
        const ret = wasm.engine_last_detect_indices(this.__wbg_ptr);
        var v1 = getArrayU32FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 4, 4);
        return v1;
    }
    /**
     * @returns {number}
     */
    marker_count() {
        const ret = wasm.engine_marker_count(this.__wbg_ptr);
        return ret >>> 0;
    }
    /**
     * A marker's descriptors as 8 u32 words each (upload once, keep on GPU).
     * @param {number} index
     * @returns {Uint32Array}
     */
    marker_descriptors(index) {
        const ret = wasm.engine_marker_descriptors(this.__wbg_ptr, index);
        var v1 = getArrayU32FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 4, 4);
        return v1;
    }
    /**
     * A marker's descriptor positions as [x, y] f32 pairs (marker space).
     * @param {number} index
     * @returns {Float32Array}
     */
    marker_positions(index) {
        const ret = wasm.engine_marker_positions(this.__wbg_ptr, index);
        var v1 = getArrayF32FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 4, 4);
        return v1;
    }
    /**
     * Marker native size as [width, height] for overlay drawing.
     * @param {number} index
     * @returns {Uint32Array}
     */
    marker_size(index) {
        const ret = wasm.engine_marker_size(this.__wbg_ptr, index);
        var v1 = getArrayU32FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 4, 4);
        return v1;
    }
    constructor() {
        const ret = wasm.engine_new();
        this.__wbg_ptr = ret;
        EngineFinalization.register(this, this.__wbg_ptr, this);
        return this;
    }
    /**
     * Marker indices that need detection this frame.
     * @returns {Uint32Array}
     */
    pending_attempts() {
        const ret = wasm.engine_pending_attempts(this.__wbg_ptr);
        var v1 = getArrayU32FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 4, 4);
        return v1;
    }
    /**
     * Descriptors of the pending frame, 8 u32 words each (Q × 8).
     * @returns {Uint32Array}
     */
    pending_descriptors() {
        const ret = wasm.engine_pending_descriptors(this.__wbg_ptr);
        var v1 = getArrayU32FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 4, 4);
        return v1;
    }
    /**
     * Trained descriptor count per pending attempt (same order as attempts).
     * @returns {Uint32Array}
     */
    pending_train_counts() {
        const ret = wasm.engine_pending_train_counts(this.__wbg_ptr);
        var v1 = getArrayU32FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 4, 4);
        return v1;
    }
    /**
     * Phase A on an RGBA frame: tracking + detection scheduling + shared
     * feature extraction. Inspect the work with `pending_*` getters, then
     * call `process_end` (external matches) or `process_end_cpu`.
     * @param {Uint8Array} rgba
     * @param {number} width
     * @param {number} height
     * @param {number} timestamp
     */
    process_begin_rgba(rgba, width, height, timestamp) {
        const ptr0 = passArray8ToWasm0(rgba, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.engine_process_begin_rgba(this.__wbg_ptr, ptr0, len0, width, height, timestamp);
        if (ret[1]) {
            throw takeFromExternrefTable0(ret[0]);
        }
    }
    /**
     * Phase A from a VideoFrame Y plane; see [`process_yplane`](Self::process_yplane).
     * @param {Uint8Array} y
     * @param {number} stride
     * @param {number} width
     * @param {number} height
     * @param {number} out_width
     * @param {number} out_height
     * @param {number} timestamp
     */
    process_begin_yplane(y, stride, width, height, out_width, out_height, timestamp) {
        const ptr0 = passArray8ToWasm0(y, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.engine_process_begin_yplane(this.__wbg_ptr, ptr0, len0, stride, width, height, out_width, out_height, timestamp);
        if (ret[1]) {
            throw takeFromExternrefTable0(ret[0]);
        }
    }
    /**
     * Phase B with externally computed matches: flat records
     * `[marker, query, train, distance]` (u32). Returns the same layout as
     * `process_rgba`.
     * @param {Uint32Array} records
     * @returns {Float64Array}
     */
    process_end(records) {
        const ptr0 = passArray32ToWasm0(records, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.engine_process_end(this.__wbg_ptr, ptr0, len0);
        var v2 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v2;
    }
    /**
     * Phase B with in-engine matching (CPU fallback for the split path).
     * @returns {Float64Array}
     */
    process_end_cpu() {
        const ret = wasm.engine_process_end_cpu(this.__wbg_ptr);
        var v1 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v1;
    }
    /**
     * Stateful processing of a live RGBA frame: detect<->track, pose
     * estimation, SE(3) filtering. `timestamp` is the frame's capture time
     * in ms (performance.now() domain). Returns RESULT_STRIDE f64 values
     * per marker (see constant above).
     * @param {Uint8Array} rgba
     * @param {number} width
     * @param {number} height
     * @param {number} timestamp
     * @returns {Float64Array}
     */
    process_rgba(rgba, width, height, timestamp) {
        const ptr0 = passArray8ToWasm0(rgba, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.engine_process_rgba(this.__wbg_ptr, ptr0, len0, width, height, timestamp);
        if (ret[3]) {
            throw takeFromExternrefTable0(ret[2]);
        }
        var v2 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v2;
    }
    /**
     * ROI digital-zoom frame from RGBA (fallback path).
     * @param {Uint8Array} rgba
     * @param {number} width
     * @param {number} height
     * @param {number} full_width
     * @param {number} full_height
     * @param {number} out_width
     * @param {number} out_height
     * @param {number} timestamp
     * @returns {Float64Array}
     */
    process_roi_rgba(rgba, width, height, full_width, full_height, out_width, out_height, timestamp) {
        const ptr0 = passArray8ToWasm0(rgba, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.engine_process_roi_rgba(this.__wbg_ptr, ptr0, len0, width, height, full_width, full_height, out_width, out_height, timestamp);
        if (ret[3]) {
            throw takeFromExternrefTable0(ret[2]);
        }
        var v2 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v2;
    }
    /**
     * ROI digital-zoom frame from a VideoFrame Y plane. `out_width`/`out_height`
     * are the processed ROI size; the full-frame homographies are returned.
     * @param {Uint8Array} y
     * @param {number} stride
     * @param {number} width
     * @param {number} height
     * @param {number} full_width
     * @param {number} full_height
     * @param {number} out_width
     * @param {number} out_height
     * @param {number} timestamp
     * @returns {Float64Array}
     */
    process_roi_yplane(y, stride, width, height, full_width, full_height, out_width, out_height, timestamp) {
        const ptr0 = passArray8ToWasm0(y, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.engine_process_roi_yplane(this.__wbg_ptr, ptr0, len0, stride, width, height, full_width, full_height, out_width, out_height, timestamp);
        if (ret[3]) {
            throw takeFromExternrefTable0(ret[2]);
        }
        var v2 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v2;
    }
    /**
     * Tracking-only frame for the two-worker architecture: no frame-feature
     * extraction and no matching. Query `last_detect_indices` and hand those
     * markers to a detector worker; apply its results with `apply_detections`.
     * @param {Uint8Array} rgba
     * @param {number} width
     * @param {number} height
     * @param {number} timestamp
     * @returns {Float64Array}
     */
    process_tracking_rgba(rgba, width, height, timestamp) {
        const ptr0 = passArray8ToWasm0(rgba, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.engine_process_tracking_rgba(this.__wbg_ptr, ptr0, len0, width, height, timestamp);
        if (ret[3]) {
            throw takeFromExternrefTable0(ret[2]);
        }
        var v2 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v2;
    }
    /**
     * Tracking-only from a VideoFrame Y plane; `out_width`/`out_height` is
     * the tracking process size. See [`process_tracking_rgba`](Self::process_tracking_rgba).
     * @param {Uint8Array} y
     * @param {number} stride
     * @param {number} width
     * @param {number} height
     * @param {number} out_width
     * @param {number} out_height
     * @param {number} timestamp
     * @returns {Float64Array}
     */
    process_tracking_yplane(y, stride, width, height, out_width, out_height, timestamp) {
        const ptr0 = passArray8ToWasm0(y, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.engine_process_tracking_yplane(this.__wbg_ptr, ptr0, len0, stride, width, height, out_width, out_height, timestamp);
        if (ret[3]) {
            throw takeFromExternrefTable0(ret[2]);
        }
        var v2 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v2;
    }
    /**
     * Stateful processing straight from a camera VideoFrame's Y plane
     * (WebCodecs fast path): the luma plane IS the grayscale image. The
     * frame is area-downscaled in here to exactly (out_width, out_height),
     * so the returned homographies live in that pixel space.
     * @param {Uint8Array} y
     * @param {number} stride
     * @param {number} width
     * @param {number} height
     * @param {number} out_width
     * @param {number} out_height
     * @param {number} timestamp
     * @returns {Float64Array}
     */
    process_yplane(y, stride, width, height, out_width, out_height, timestamp) {
        const ptr0 = passArray8ToWasm0(y, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.engine_process_yplane(this.__wbg_ptr, ptr0, len0, stride, width, height, out_width, out_height, timestamp);
        if (ret[3]) {
            throw takeFromExternrefTable0(ret[2]);
        }
        var v2 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v2;
    }
    /**
     * Drop all tracking/filter state (e.g. when the camera stops).
     */
    reset() {
        wasm.engine_reset(this.__wbg_ptr);
    }
    /**
     * Current ROI as [x, y, width, height], or an empty array.
     * @returns {Float64Array}
     */
    roi() {
        const ret = wasm.engine_roi(this.__wbg_ptr);
        var v1 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v1;
    }
    /**
     * Freeze the focal estimate at `ratio` (f / long side), e.g. from the
     * camera's hardware intrinsics and current zoom. Non-finite or
     * non-positive values clear the lock and resume self-calibration.
     * @param {number} ratio
     */
    set_focal_ratio(ratio) {
        wasm.engine_set_focal_ratio(this.__wbg_ptr, ratio);
    }
    /**
     * Max full-detection attempts per frame across all lost markers.
     * 0 disables new detections (tracking still runs).
     * @param {number} n
     */
    set_max_detect_per_frame(n) {
        wasm.engine_set_max_detect_per_frame(this.__wbg_ptr, n);
    }
    /**
     * Cap the number of simultaneously tracked markers (0 = unlimited).
     * With 1 the session is exclusive: once a target is acquired, no other
     * detection runs at all until it is lost — the cheapest and steadiest
     * mode for "one target at a time" experiences.
     * @param {number} n
     */
    set_max_tracked(n) {
        wasm.engine_set_max_tracked(this.__wbg_ptr, n);
    }
    /**
     * Cap on recently-lost markers retried per frame (within the budget).
     * @param {number} n
     */
    set_priority_attempts(n) {
        wasm.engine_set_priority_attempts(this.__wbg_ptr, n);
    }
    /**
     * Enable ROI digital zoom. Coordinates are normalized to the full
     * process frame. Homographies/poses remain in full-frame coordinates.
     * @param {number} x
     * @param {number} y
     * @param {number} width
     * @param {number} height
     */
    set_roi(x, y, width, height) {
        const ret = wasm.engine_set_roi(this.__wbg_ptr, x, y, width, height);
        if (ret[1]) {
            throw takeFromExternrefTable0(ret[0]);
        }
    }
}
if (Symbol.dispose) Engine.prototype[Symbol.dispose] = Engine.prototype.free;

/**
 * Compile an RGBA image into `.tracear` marker bytes.
 * @param {Uint8Array} rgba
 * @param {number} width
 * @param {number} height
 * @returns {Uint8Array}
 */
export function compile_marker_rgba(rgba, width, height) {
    const ptr0 = passArray8ToWasm0(rgba, wasm.__wbindgen_malloc);
    const len0 = WASM_VECTOR_LEN;
    const ret = wasm.compile_marker_rgba(ptr0, len0, width, height);
    if (ret[3]) {
        throw takeFromExternrefTable0(ret[2]);
    }
    var v2 = getArrayU8FromWasm0(ret[0], ret[1]).slice();
    wasm.__wbindgen_free(ret[0], ret[1] * 1, 1);
    return v2;
}
function __wbg_get_imports() {
    const import0 = {
        __proto__: null,
        __wbg___wbindgen_throw_bb96b2010945f0bc: function(arg0, arg1) {
            throw new Error(getStringFromWasm0(arg0, arg1));
        },
        __wbindgen_cast_0000000000000001: function(arg0, arg1) {
            // Cast intrinsic for `Ref(String) -> Externref`.
            const ret = getStringFromWasm0(arg0, arg1);
            return ret;
        },
        __wbindgen_init_externref_table: function() {
            const table = wasm.__wbindgen_externrefs;
            const offset = table.grow(4);
            table.set(0, undefined);
            table.set(offset + 0, undefined);
            table.set(offset + 1, null);
            table.set(offset + 2, true);
            table.set(offset + 3, false);
        },
    };
    return {
        __proto__: null,
        "./tracear_wasm_bg.js": import0,
    };
}

const DetectorFinalization = (typeof FinalizationRegistry === 'undefined')
    ? { register: () => {}, unregister: () => {} }
    : new FinalizationRegistry(ptr => wasm.__wbg_detector_free(ptr, 1));
const EngineFinalization = (typeof FinalizationRegistry === 'undefined')
    ? { register: () => {}, unregister: () => {} }
    : new FinalizationRegistry(ptr => wasm.__wbg_engine_free(ptr, 1));

function getArrayF32FromWasm0(ptr, len) {
    ptr = ptr >>> 0;
    return getFloat32ArrayMemory0().subarray(ptr / 4, ptr / 4 + len);
}

function getArrayF64FromWasm0(ptr, len) {
    ptr = ptr >>> 0;
    return getFloat64ArrayMemory0().subarray(ptr / 8, ptr / 8 + len);
}

function getArrayU32FromWasm0(ptr, len) {
    ptr = ptr >>> 0;
    return getUint32ArrayMemory0().subarray(ptr / 4, ptr / 4 + len);
}

function getArrayU8FromWasm0(ptr, len) {
    ptr = ptr >>> 0;
    return getUint8ArrayMemory0().subarray(ptr / 1, ptr / 1 + len);
}

let cachedFloat32ArrayMemory0 = null;
function getFloat32ArrayMemory0() {
    if (cachedFloat32ArrayMemory0 === null || cachedFloat32ArrayMemory0.byteLength === 0) {
        cachedFloat32ArrayMemory0 = new Float32Array(wasm.memory.buffer);
    }
    return cachedFloat32ArrayMemory0;
}

let cachedFloat64ArrayMemory0 = null;
function getFloat64ArrayMemory0() {
    if (cachedFloat64ArrayMemory0 === null || cachedFloat64ArrayMemory0.byteLength === 0) {
        cachedFloat64ArrayMemory0 = new Float64Array(wasm.memory.buffer);
    }
    return cachedFloat64ArrayMemory0;
}

function getStringFromWasm0(ptr, len) {
    return decodeText(ptr >>> 0, len);
}

let cachedUint32ArrayMemory0 = null;
function getUint32ArrayMemory0() {
    if (cachedUint32ArrayMemory0 === null || cachedUint32ArrayMemory0.byteLength === 0) {
        cachedUint32ArrayMemory0 = new Uint32Array(wasm.memory.buffer);
    }
    return cachedUint32ArrayMemory0;
}

let cachedUint8ArrayMemory0 = null;
function getUint8ArrayMemory0() {
    if (cachedUint8ArrayMemory0 === null || cachedUint8ArrayMemory0.byteLength === 0) {
        cachedUint8ArrayMemory0 = new Uint8Array(wasm.memory.buffer);
    }
    return cachedUint8ArrayMemory0;
}

function passArray32ToWasm0(arg, malloc) {
    const ptr = malloc(arg.length * 4, 4) >>> 0;
    getUint32ArrayMemory0().set(arg, ptr / 4);
    WASM_VECTOR_LEN = arg.length;
    return ptr;
}

function passArray8ToWasm0(arg, malloc) {
    const ptr = malloc(arg.length * 1, 1) >>> 0;
    getUint8ArrayMemory0().set(arg, ptr / 1);
    WASM_VECTOR_LEN = arg.length;
    return ptr;
}

function passArrayF64ToWasm0(arg, malloc) {
    const ptr = malloc(arg.length * 8, 8) >>> 0;
    getFloat64ArrayMemory0().set(arg, ptr / 8);
    WASM_VECTOR_LEN = arg.length;
    return ptr;
}

function takeFromExternrefTable0(idx) {
    const value = wasm.__wbindgen_externrefs.get(idx);
    wasm.__externref_table_dealloc(idx);
    return value;
}

let cachedTextDecoder = new TextDecoder('utf-8', { ignoreBOM: true, fatal: true });
cachedTextDecoder.decode();
const MAX_SAFARI_DECODE_BYTES = 2146435072;
let numBytesDecoded = 0;
function decodeText(ptr, len) {
    numBytesDecoded += len;
    if (numBytesDecoded >= MAX_SAFARI_DECODE_BYTES) {
        cachedTextDecoder = new TextDecoder('utf-8', { ignoreBOM: true, fatal: true });
        cachedTextDecoder.decode();
        numBytesDecoded = len;
    }
    return cachedTextDecoder.decode(getUint8ArrayMemory0().subarray(ptr, ptr + len));
}

let WASM_VECTOR_LEN = 0;

let wasmModule, wasmInstance, wasm;
function __wbg_finalize_init(instance, module) {
    wasmInstance = instance;
    wasm = instance.exports;
    wasmModule = module;
    cachedFloat32ArrayMemory0 = null;
    cachedFloat64ArrayMemory0 = null;
    cachedUint32ArrayMemory0 = null;
    cachedUint8ArrayMemory0 = null;
    wasm.__wbindgen_start();
    return wasm;
}

async function __wbg_load(module, imports) {
    if (typeof Response === 'function' && module instanceof Response) {
        if (!module.ok) {
            throw new Error(`failed to fetch Wasm: ${module.status} ${module.statusText} fetching '${module.url}'`);
        }

        if (typeof WebAssembly.instantiateStreaming === 'function') {
            try {
                return await WebAssembly.instantiateStreaming(module, imports);
            } catch (e) {
                const validResponse = expectedResponseType(module.type);

                if (validResponse && module.headers.get('Content-Type') !== 'application/wasm') {
                    console.warn("`WebAssembly.instantiateStreaming` failed because your server does not serve Wasm with `application/wasm` MIME type. Falling back to `WebAssembly.instantiate` which is slower. Original error:\n", e);

                } else { throw e; }
            }
        }

        const bytes = await module.arrayBuffer();
        return await WebAssembly.instantiate(bytes, imports);
    } else {
        const instance = await WebAssembly.instantiate(module, imports);

        if (instance instanceof WebAssembly.Instance) {
            return { instance, module };
        } else {
            return instance;
        }
    }

    function expectedResponseType(type) {
        switch (type) {
            case 'basic': case 'cors': case 'default': return true;
        }
        return false;
    }
}

function initSync(module) {
    if (wasm !== undefined) return wasm;


    if (module !== undefined) {
        if (Object.getPrototypeOf(module) === Object.prototype) {
            ({module} = module)
        } else {
            console.warn('using deprecated parameters for `initSync()`; pass a single object instead')
        }
    }

    const imports = __wbg_get_imports();
    if (!(module instanceof WebAssembly.Module)) {
        module = new WebAssembly.Module(module);
    }
    const instance = new WebAssembly.Instance(module, imports);
    return __wbg_finalize_init(instance, module);
}

async function __wbg_init(module_or_path) {
    if (wasm !== undefined) return wasm;


    if (module_or_path !== undefined) {
        if (Object.getPrototypeOf(module_or_path) === Object.prototype) {
            ({module_or_path} = module_or_path)
        } else {
            console.warn('using deprecated parameters for the initialization function; pass a single object instead')
        }
    }

    if (module_or_path === undefined) {
        module_or_path = new URL('tracear_wasm_bg.wasm', import.meta.url);
    }
    const imports = __wbg_get_imports();

    if (typeof module_or_path === 'string' || (typeof Request === 'function' && module_or_path instanceof Request) || (typeof URL === 'function' && module_or_path instanceof URL)) {
        module_or_path = fetch(module_or_path);
    }

    const { instance, module } = await __wbg_load(await module_or_path, imports);

    return __wbg_finalize_init(instance, module);
}

export { initSync, __wbg_init as default };
