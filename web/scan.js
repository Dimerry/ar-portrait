/* 网页版扫描跟踪：OpenCV.js ORB + RANSAC 单应，把关联视频贴到实体照片上。
 *
 * 稳定策略与 Android 端（core/FeatureMatcher + QuadSmoother）对齐：
 *   1. 识别：ORB 多尺度模板 + RANSAC 单应，锁定目标优先、其余按预算轮转（MRU）；
 *   2. 跟踪：LK 光流 + 单应，内点迟滞；每 12 帧用锁定目标的 ORB 复核一次，
 *      位姿差小则慢拉、差大才采用（pull / adopt），不再整块替换；
 *   3. 校验：每帧/隔帧做模板 NCC 打分，连续低分主动重播种；
 *   4. 显示：QuadSmoother 自适应低通（速度/质量/透视自适应）+ 单角离群钳制 +
 *      换源交接 + 输出死区，丢帧先保持 260ms 再解锁；
 *   5. 目标加载：MRU 优先、按预算扫描、目标图/模板懒加载（逐个排队准备）。
 */
(function () {
  'use strict';

  var cvModule = null;
  var cvLoading = null;
  var state = null;
  var scanMuted = true;

  // ---- 跟踪参数（与 Android TrackParams 对齐，单位说明见 QuadSmoother） ----
  var FRAME_INTERVAL_LOCKED = 40;   // 锁定后 ~25fps
  var FRAME_INTERVAL_SCAN = 90;     // 未锁定 ~11fps
  var REANCHOR_EVERY = 12;          // 每 12 个跟踪帧做一次 ORB 复核
  var HOLD_MS = 260;                // 丢帧后保持框的时间
  var VIDEO_HOLD_MS = 120;          // 保持期内先冻结视频画面，超过 HOLD_MS 再整体隐藏
  var ENTER_INLIERS = 12;           // 首次锁定所需内点
  var KEEP_INLIERS = 8;             // 已锁定时复核所需内点（迟滞）
  var FLOW_INLIERS = 8;             // 光流单应最少内点
  var VERIFY_PULL_PX = 2;           // 复核差超过它开始慢拉（640 参考系）
  var VERIFY_ADOPT_PX = 16;         // 差超过它直接采用（640 参考系，对应 960 的 24px）
  var VERIFY_PULL_GAIN = 0.35;
  var NCC_ENTER = 0.40;             // 识别帧模板相关门槛
  var NCC_SMALL = 0.55;             // 小目标（<25% 画面宽）更严
  var NCC_VERIFY = 0.35;            // 锁定复核门槛
  var NCC_RESEED = 0.58;            // 连续低于它主动重播种
  var NCC_RESEED_FRAMES = 3;
  var SCAN_BUDGET = 4;              // 未锁定时每帧比几个目标
  var SCAN_BUDGET_SEARCH = 6;       // 找了 400ms 还没命中
  var SEARCH_AFTER_MS = 400;
  var TARGET_LIMIT = 50; // 与 /api/v1/scan/targets 的 LIMIT 50 对齐
  var PREPARE_THROTTLE = 30;        // 目标准备之间的间隔（ms）
  var PREPARE_THROTTLE_LOCKED = 120;
  var SIZES = [960, 640, 420, 280];
  var MRU_KEY = 'ar_scan_recent_v1';
  var MRU_MAX = 8;

  function byId(id) { return document.getElementById(id); }
  function setStatus(text) {
    var el = byId('scan-ar-status');
    if (el) el.textContent = text || '';
  }
  function setGeneralStatus(text) {
    var el = byId('scan-status');
    if (el) el.textContent = text || '';
  }
  function setBuffer(text) {
    var el = byId('scan-buffer');
    if (el) el.textContent = text || '';
  }
  function updateBuffer() {
    if (!state || !state.videoEl) return;
    var v = state.videoEl;
    if (v.error) { setBuffer('视频加载失败'); return; }
    if (v.readyState >= 3 && !v.paused) { setBuffer(''); return; }
    if (!isFinite(v.duration) || v.duration <= 0 || !v.buffered.length) {
      setBuffer(v.readyState < 1 ? '视频下载中…' : '视频缓存中…');
      return;
    }
    var end = v.buffered.end(v.buffered.length - 1);
    var pct = Math.max(0, Math.min(100, Math.round(end / v.duration * 100)));
    setBuffer('视频缓存 ' + pct + '% · ' + end.toFixed(1) + '/' + v.duration.toFixed(1) + 's');
  }
  function loadScript(src) {
    return new Promise(function (resolve, reject) {
      var s = document.createElement('script');
      s.src = src;
      s.async = true;
      s.onload = function () { resolve(); };
      s.onerror = function () { reject(new Error('资源加载失败：' + src)); };
      document.head.appendChild(s);
    });
  }
  function ensureCv() {
    if (cvModule) return Promise.resolve(cvModule);
    if (cvLoading) return cvLoading;
    cvLoading = (async function () {
      setStatus('加载识别引擎…');
      if (!window.cv) await loadScript('/next/opencv.js');
      var cv = window.cv;
      if (cv && typeof cv.then === 'function') cv = await cv;
      if (!cv || !cv.Mat || !cv.ORB) throw new Error('OpenCV.js 初始化失败');
      cvModule = cv;
      return cv;
    })();
    cvLoading.catch(function () { cvLoading = null; });
    return cvLoading;
  }

  // ======================= 小工具 =======================

  function clamp(v, lo, hi) {
    return v < lo ? lo : (v > hi ? hi : v);
  }
  function dist2(ax, ay, bx, by) {
    var dx = ax - bx, dy = ay - by;
    return Math.sqrt(dx * dx + dy * dy);
  }
  function quadArea(q) {
    return Math.abs(
      (q[0] * q[3] - q[2] * q[1]) +
      (q[2] * q[5] - q[4] * q[3]) +
      (q[4] * q[7] - q[6] * q[5]) +
      (q[6] * q[1] - q[0] * q[7])
    ) / 2;
  }
  function quadWidth(q) {
    return (dist2(q[0], q[1], q[2], q[3]) + dist2(q[6], q[7], q[4], q[5])) * 0.5;
  }
  function apparentWidth(q, frameW) {
    return quadWidth(q) / Math.max(1, frameW);
  }
  function maxCornerDelta(a, b) {
    var d = 0;
    for (var i = 0; i < 4; i++) {
      d = Math.max(d, dist2(a[i * 2], a[i * 2 + 1], b[i * 2], b[i * 2 + 1]));
    }
    return d;
  }
  function pullQuad(dst, src, gain) {
    for (var i = 0; i < 8; i++) dst[i] += (src[i] - dst[i]) * gain;
  }
  function insideFrame(q, w, h, margin) {
    for (var i = 0; i < 4; i++) {
      var x = q[i * 2], y = q[i * 2 + 1];
      if (!isFinite(x) || !isFinite(y) ||
          x < margin || y < margin || x > w - margin || y > h - margin) return false;
    }
    return true;
  }
  function median4(v) {
    var a = v[0], b = v[1], c = v[2], d = v[3];
    var lo1 = Math.min(a, b), hi1 = Math.max(a, b);
    var lo2 = Math.min(c, d), hi2 = Math.max(c, d);
    var mid1 = Math.max(lo1, lo2), mid2 = Math.min(hi1, hi2);
    return (mid1 + mid2) * 0.5;
  }
  /** 透视强度：两组对边长度比偏离 1 的程度（0 = 正对，越大越斜） */
  function perspOf(q) {
    if (!q || q.length < 8) return 0;
    var top = dist2(q[0], q[1], q[2], q[3]);
    var bot = dist2(q[4], q[5], q[6], q[7]);
    var left = dist2(q[6], q[7], q[0], q[1]);
    var right = dist2(q[4], q[5], q[2], q[3]);
    var c = 0;
    if (top > 1 && bot > 1) c = Math.max(c, Math.max(top, bot) / Math.min(top, bot));
    if (left > 1 && right > 1) c = Math.max(c, Math.max(left, right) / Math.min(left, right));
    if (c <= 1) return 0;
    return Math.min(1.6, c - 1);
  }

  // ======================= QuadSmoother（移植自 Android core/QuadSmoother） =======================
  //
  // 关键点：
  //  - 位置/尺度常量按「目标宽度」归一化。Android 的 10px/3px/0.4px 是在
  //    1080p 取景框、目标约 500px 宽下调的，web 的 CSS px 不能直接照抄；
  //  - 速度用四角位移的带符号均值估计，静止时噪声互相抵消，不会把截止频率顶高；
  //  - 换源（光流↔ORB）只走一小步，避免两路估计交替放大；
  //  - 死区在输出端，内部滤波始终跟随，慢速移动不会「冻住再追」。
  function QuadSmoother() {
    this.px = [0, 0, 0, 0, 0, 0, 0, 0];
    this.out = [0, 0, 0, 0, 0, 0, 0, 0];
    this.outValid = false;
    this.inited = false;
    this.lastMs = 0;
    this.lastKind = 0;        // 0 无 / 1 跟踪帧 / 2 ORB 帧
    this.outlierStreak = 0;
    this.smoothSpeed = 0;
    this.velX = 0;
    this.velY = 0;
  }
  QuadSmoother.prototype.reset = function () {
    this.outValid = false;
    this.inited = false;
    this.lastMs = 0;
    this.lastKind = 0;
    this.outlierStreak = 0;
    this.smoothSpeed = 0;
    this.velX = 0;
    this.velY = 0;
    for (var i = 0; i < 8; i++) { this.px[i] = 0; this.out[i] = 0; }
  };
  QuadSmoother.prototype.isInited = function () { return this.inited; };
  QuadSmoother.prototype.peek = function () { return this.outValid ? this.out : this.px; };
  QuadSmoother.prototype._emit = function (unit) {
    if (!(unit > 0)) unit = 1;
    if (!this.inited) return this.px;
    if (!this.outValid) {
      for (var j = 0; j < 8; j++) this.out[j] = this.px[j];
      this.outValid = true;
      return this.out;
    }
    var dead = Math.max(0.15, 0.4 * unit);
    var d = 0;
    for (var i = 0; i < 8; i++) {
      var a = Math.abs(this.px[i] - this.out[i]);
      if (a > d) d = a;
    }
    if (d >= dead) {
      for (var k = 0; k < 8; k++) this.out[k] = this.px[k];
    }
    return this.out;
  };
  QuadSmoother.prototype.follow = function (quad, quality, nowMs, unit) {
    if (!(unit > 0)) unit = 1;
    if (!quad || quad.length < 8) return this._emit(unit);
    if (!this.inited) {
      for (var c0 = 0; c0 < 8; c0++) this.px[c0] = quad[c0];
      this.inited = true;
      this.lastMs = nowMs;
      this.lastKind = 1;
      return this._emit(unit);
    }
    var dt = (nowMs - this.lastMs) / 1000;
    if (!(dt > 0) || dt > 0.2) dt = 1 / 30;

    var ddx = [0, 0, 0, 0], ddy = [0, 0, 0, 0], mag = [0, 0, 0, 0];
    for (var i = 0; i < 4; i++) {
      ddx[i] = quad[i * 2] - this.px[i * 2];
      ddy[i] = quad[i * 2 + 1] - this.px[i * 2 + 1];
      mag[i] = Math.sqrt(ddx[i] * ddx[i] + ddy[i] * ddy[i]);
    }
    var med = median4(mag);
    var cap = Math.max(3 * unit, 1.9 * med);
    for (var j = 0; j < 4; j++) {
      if (mag[j] > cap) {
        var k = cap / mag[j];
        ddx[j] *= k;
        ddy[j] *= k;
      }
    }

    // 速度 = 四角位移的带符号均值（旋转/缩放/单角毛刺均值≈0，平移时同向）
    var dTau = 1 / (2 * Math.PI * 2.5);
    var dAlpha = dt / (dt + dTau);
    var instVX = (ddx[0] + ddx[1] + ddx[2] + ddx[3]) * 0.25 / dt;
    var instVY = (ddy[0] + ddy[1] + ddy[2] + ddy[3]) * 0.25 / dt;
    this.velX += (instVX - this.velX) * dAlpha;
    this.velY += (instVY - this.velY) * dAlpha;
    this.smoothSpeed = Math.sqrt(this.velX * this.velX + this.velY * this.velY);

    if (!(quality >= 0)) quality = 1;
    var q = quality < 0.25 ? 0.25 : (quality > 1 ? 1 : quality);
    var beta = 0.055 / Math.max(0.2, unit);
    var cutoff = (0.9 + beta * this.smoothSpeed) * (0.4 + 0.6 * q);
    cutoff /= (1 + 2.2 * perspOf(quad));
    var tau = 1 / (2 * Math.PI * cutoff);
    var alpha = dt / (dt + tau);
    if (this.lastKind === 2 && alpha > 0.6) alpha = 0.6;
    if (alpha > 1) alpha = 1;
    for (var m = 0; m < 8; m++) this.px[m] += (m % 2 === 0 ? ddx[m >> 1] : ddy[m >> 1]) * alpha;
    this.lastMs = nowMs;
    this.lastKind = 1;
    return this._emit(unit);
  };
  QuadSmoother.prototype.update = function (quad, weight, nowMs, unit) {
    if (!(unit > 0)) unit = 1;
    if (!quad || quad.length < 8) return this._emit(unit);
    if (!(weight >= 0)) weight = 1;
    var w = weight < 0.05 ? 0.05 : (weight > 1 ? 1 : weight);
    if (!this.inited) {
      for (var c0 = 0; c0 < 8; c0++) this.px[c0] = quad[c0];
      this.inited = true;
      this.lastMs = nowMs;
      this.lastKind = 2;
      return this._emit(unit);
    }

    // ---- 大幅缩放/中心突变的离群保护：连续 3 帧才认 ----
    var areaCur = quadArea(this.px);
    var areaNew = quadArea(quad);
    var areaBad = areaCur > 1 &&
      (areaNew / areaCur > 1.7 || areaNew / areaCur < 0.58);
    var cxNew = (quad[0] + quad[2] + quad[4] + quad[6]) * 0.25;
    var cyNew = (quad[1] + quad[3] + quad[5] + quad[7]) * 0.25;
    var cxCur = (this.px[0] + this.px[2] + this.px[4] + this.px[6]) * 0.25;
    var cyCur = (this.px[1] + this.px[3] + this.px[5] + this.px[7]) * 0.25;
    var shift = dist2(cxNew, cyNew, cxCur, cyCur) / Math.max(1, Math.sqrt(areaCur));
    if (areaBad || shift > 0.28) {
      this.outlierStreak++;
      if (this.outlierStreak < 3) return this._emit(unit);
      for (var r = 0; r < 8; r++) this.px[r] = quad[r];
      this.outlierStreak = 0;
      this.lastMs = nowMs;
      this.lastKind = 2;
      return this._emit(unit);
    }
    this.outlierStreak = 0;

    // ---- 光流帧 → ORB 帧：只走一小步，避免整块瞬移 ----
    if (this.lastKind === 1) {
      this.lastKind = 2;
      var hop = 0.35 + this.smoothSpeed / (Math.max(0.2, unit) * 1000);
      if (hop > 0.75) hop = 0.75;
      for (var h = 0; h < 8; h++) this.px[h] += (quad[h] - this.px[h]) * hop;
      this.lastMs = nowMs;
      return this._emit(unit);
    }

    var dt = (nowMs - this.lastMs) / 1000;
    if (!(dt > 0) || dt > 0.2) dt = 1 / 30;
    var radius = 0;
    for (var p = 0; p < 8; p++) {
      var d = Math.abs(quad[p] - this.px[p]);
      if (d > radius) radius = d;
    }
    var gate = 10 * unit + 1.5 * this.smoothSpeed * dt;
    if (radius > gate) w *= 0.25;
    var k0 = 0.22 * (0.5 + 0.5 * w) / (1 + 0.8 * perspOf(quad));
    for (var n = 0; n < 8; n++) this.px[n] += (quad[n] - this.px[n]) * k0;
    this.lastMs = nowMs;
    this.lastKind = 2;
    return this._emit(unit);
  };

  // ======================= 目标生命周期 =======================

  function loadRecent() {
    try {
      var raw = window.localStorage.getItem(MRU_KEY);
      var arr = raw ? JSON.parse(raw) : [];
      if (!Array.isArray(arr)) return [];
      var out = [];
      for (var i = 0; i < arr.length && out.length < MRU_MAX; i++) {
        if (typeof arr[i] === 'string' && arr[i] && out.indexOf(arr[i]) < 0) out.push(arr[i]);
      }
      return out;
    } catch (e) {
      return [];
    }
  }
  function saveRecent() {
    if (!state) return;
    try { window.localStorage.setItem(MRU_KEY, JSON.stringify(state.recent || [])); } catch (e) {}
  }
  function touchRecent(id) {
    if (!state || !id) return;
    var r = state.recent;
    var idx = r.indexOf(id);
    if (idx === 0) return;
    if (idx > 0) r.splice(idx, 1);
    r.unshift(id);
    if (r.length > MRU_MAX) r.length = MRU_MAX;
    saveRecent();
  }

  function freeScale(sc) {
    if (!sc) return;
    try { if (sc.kp) sc.kp.delete(); } catch (e) {}
    try { if (sc.des) sc.des.delete(); } catch (e) {}
  }
  function freeTarget(t) {
    if (!t) return;
    t.dead = true;
    try { if (t.tpl) t.tpl.delete(); } catch (e) {}
    t.tpl = null;
    (t.scales || []).forEach(freeScale);
    t.scales = [];
  }
  function stop() {
    if (state) {
      state.running = false;
      if (state.raf) cancelAnimationFrame(state.raf);
      if (state.container) state.container.innerHTML = '';
      if (state.videoEl) {
        try { state.videoEl.pause(); state.videoEl.removeAttribute('src'); state.videoEl.load(); } catch (e) {}
      }
      clearFlow();
      (state.targets || []).forEach(freeTarget);
      try { if (state.orb) state.orb.delete(); } catch (e) {}
      try { if (state.bf) state.bf.delete(); } catch (e) {}
    }
    state = null;
    setStatus('');
    setBuffer('');
  }

  // ======================= 画布 / 坐标 =======================

  function matPoints(kp, indices) {
    var n = indices.length;
    var arr = new Float32Array(n * 2);
    for (var i = 0; i < n; i++) {
      var p = kp.get(indices[i]).pt;
      arr[i * 2] = p.x;
      arr[i * 2 + 1] = p.y;
    }
    return cvModule.matFromArray(n, 1, cvModule.CV_32FC2, Array.from(arr));
  }
  function imageToCanvas(img, maxSide) {
    var w = img.naturalWidth || img.width;
    var h = img.naturalHeight || img.height;
    var scale = Math.min(1, maxSide / Math.max(w, h));
    var c = document.createElement('canvas');
    c.width = Math.max(1, Math.round(w * scale));
    c.height = Math.max(1, Math.round(h * scale));
    c.getContext('2d', { willReadFrequently: true }).drawImage(img, 0, 0, c.width, c.height);
    return c;
  }
  function videoToCanvas(video, maxSide) {
    var w = video.videoWidth || 640;
    var h = video.videoHeight || 480;
    var scale = Math.min(1, maxSide / Math.max(w, h));
    var c = state.procCanvas || (state.procCanvas = document.createElement('canvas'));
    c.width = Math.max(1, Math.round(w * scale));
    c.height = Math.max(1, Math.round(h * scale));
    c.getContext('2d', { willReadFrequently: true }).drawImage(video, 0, 0, c.width, c.height);
    return c;
  }
  function homographyToMatrix(h) {
    return 'matrix3d(' + [
      h[0], h[3], 0, h[6],
      h[1], h[4], 0, h[7],
      0, 0, 1, 0,
      h[2], h[5], 0, h[8]
    ].join(',') + ')';
  }
  function screenQuad(quad, camera, procW, procH) {
    var vr = camera.getBoundingClientRect();
    var vw = camera.videoWidth || procW;
    var vh = camera.videoHeight || procH;
    var scale = Math.max(vr.width / vw, vr.height / vh);
    var ox = vr.left + (vr.width - vw * scale) / 2;
    var oy = vr.top + (vr.height - vh * scale) / 2;
    var out = [];
    for (var i = 0; i < 4; i++) {
      out.push(ox + quad[i * 2] / procW * vw * scale);
      out.push(oy + quad[i * 2 + 1] / procH * vh * scale);
    }
    return out;
  }
  /** 平滑器的长度单位：目标在屏幕上的宽度 / 500（Android 标定时的目标宽度） */
  function smootherUnit(screen) {
    return clamp(quadWidth(screen) / 500, 0.3, 1.6);
  }

  // ======================= 循环 / 叠加层 =======================

  function startLoop() {
    if (!state || state.running) return;
    state.running = true;
    state.last = 0;
    state.miss = 0;
    state.smooth = null;
    state.frameNo = 0;
    state.lastGoodTs = 0;
    state.lowScore = 0;
    state.scanScale = 0;
    state.libCursor = 0;
    state.scanStartTs = 0;
    state.lastHitTs = 0;
    state.smoother.reset();
    state.raf = requestAnimationFrame(tick);
  }

  function ensureOverlay(target) {
    if (!state.overlay) {
      var v = document.createElement('video');
      v.muted = state.muted;
      v.loop = true;
      v.autoplay = true;
      v.playsInline = true;
      v.setAttribute('playsinline', '');
      if (state.muted) v.setAttribute('muted', '');
      v.preload = 'auto';
      v.className = 'scan-ar-media';
      v.style.position = 'absolute';
      v.style.left = '0';
      v.style.top = '0';
      v.style.transformOrigin = '0 0';
      v.style.opacity = '0';
      v.style.pointerEvents = 'none';
      v.style.objectFit = 'fill';
      v.style.filter = 'brightness(' + (state.lightGain == null ? 1 : state.lightGain).toFixed(3) + ')';
      v.setAttribute('webkit-playsinline', '');
      var tryPlay = function () {
        if (!state || !state.videoEl) return;
        state.videoEl.play().catch(function () {});
      };
      // load() 会中断紧跟着的 play()；等数据真正可播后再拉起。
      v.addEventListener('loadeddata', function () { tryPlay(); updateBuffer(); });
      v.addEventListener('canplay', function () { tryPlay(); updateBuffer(); });
      v.addEventListener('progress', updateBuffer);
      v.addEventListener('loadedmetadata', updateBuffer);
      v.addEventListener('waiting', updateBuffer);
      v.addEventListener('stalled', updateBuffer);
      v.addEventListener('playing', function () { setBuffer(''); });
      v.addEventListener('error', function () {
        setStatus('关联视频加载失败');
        setBuffer('视频加载失败');
      });
      state.container.appendChild(v);
      state.overlay = v;
      state.videoEl = v;
    }
    if (state.overlayId !== target.id) {
      state.overlayId = target.id;
      state.videoEl.src = target.videoUrl;
      state.videoEl.load();
      state.videoEl.muted = state.muted;
      if (state.muted) state.videoEl.setAttribute('muted', '');
      else state.videoEl.removeAttribute('muted');
      state.videoEl.play().catch(function () {});
      setBuffer('视频下载中…');
      updateBuffer();
      state.baseW = 320;
      state.baseH = Math.round(320 * target.th / target.tw);
      state.smooth = null;
    }
  }

  function hideOverlay() {
    if (!state) return;
    if (state.overlay) {
      state.overlay.classList.remove('on');
      state.overlay.style.opacity = '0';
    }
    if (state.videoEl) {
      try { state.videoEl.pause(); } catch (e) {}
      try { state.videoEl.currentTime = 0; } catch (e) {}
    }
    // 保留 overlayId：再次锁定同一目标时不必重新 load()，直接 play()
  }
  function pauseVideo() {
    if (state && state.videoEl && !state.videoEl.paused) {
      try { state.videoEl.pause(); } catch (e) {}
    }
  }
  function playVideo() {
    if (state && state.videoEl && state.videoEl.paused) {
      state.videoEl.play().catch(function () {});
    }
  }

  function clearFlow() {
    if (state && state.flow) {
      [state.flow.targetPts, state.flow.framePts, state.flow.gray].forEach(function (m) {
        try { if (m) m.delete(); } catch (e) {}
      });
      state.flow = null;
    }
  }

  function setFlow(cv, best, gray) {
    if (!state) return;
    clearFlow();
    if (!best.targetPts || best.targetPts.length < 16 || !best.scale) return;
    var n = best.targetPts.length / 2;
    state.flow = {
      targetPts: cv.matFromArray(n, 1, cv.CV_32FC2, best.targetPts),
      framePts: cv.matFromArray(n, 1, cv.CV_32FC2, best.framePts),
      gray: gray.clone(),
      target: best.target,
      scale: best.scale,
      scaleIndex: best.scaleIndex
    };
  }

  function trackFlow(cv, gray, procW, procH) {
    if (!state || !state.flow) return null;
    var f = state.flow;
    if (!f.target || f.target !== state.target || f.target.dead) { clearFlow(); return null; }
    var nextPts = new cv.Mat();
    var status = new cv.Mat();
    var err = new cv.Mat();
    try {
      cv.calcOpticalFlowPyrLK(
        f.gray, gray, f.framePts, nextPts, status, err,
        new cv.Size(21, 21), 3, new cv.TermCriteria(3, 20, 0.03)
      );
      var n = f.framePts.rows;
      var tArr = [], fArr = [];
      for (var i = 0; i < n; i++) {
        if (!status.data[i]) continue;
        var x = nextPts.data32F[i * 2], y = nextPts.data32F[i * 2 + 1];
        if (x < 0 || y < 0 || x > procW || y > procH) continue;
        tArr.push(f.targetPts.data32F[i * 2], f.targetPts.data32F[i * 2 + 1]);
        fArr.push(x, y);
      }
      var m = tArr.length / 2;
      if (m < FLOW_INLIERS) { clearFlow(); return null; }
      var src = cv.matFromArray(m, 1, cv.CV_32FC2, tArr);
      var dst = cv.matFromArray(m, 1, cv.CV_32FC2, fArr);
      var mask = new cv.Mat();
      var homo = cv.findHomography(src, dst, cv.RANSAC, 3.0, mask);
      var inliers = 0;
      if (homo && !homo.empty() && mask && mask.rows) {
        for (var j = 0; j < mask.rows; j++) if (mask.data[j]) inliers++;
      }
      var out = null;
      if (homo && !homo.empty() && inliers >= FLOW_INLIERS) {
        var sc = f.scale;
        var corners = cv.matFromArray(4, 1, cv.CV_32FC2,
          [0, 0, sc.tw, 0, sc.tw, sc.th, 0, sc.th]);
        var dstCorners = new cv.Mat();
        cv.perspectiveTransform(corners, dstCorners, homo);
        var quad = Array.from(dstCorners.data32F);
        if (validQuad(quad, procW, procH)) {
          // 只保留内点，避免漂移点把单应拉歪。
          var keepT = [], keepF = [];
          for (var k = 0; k < mask.rows; k++) {
            if (!mask.data[k]) continue;
            keepT.push(tArr[k * 2], tArr[k * 2 + 1]);
            keepF.push(fArr[k * 2], fArr[k * 2 + 1]);
          }
          var kn = keepT.length / 2;
          if (kn >= FLOW_INLIERS) {
            f.targetPts.delete(); f.framePts.delete();
            f.targetPts = cv.matFromArray(kn, 1, cv.CV_32FC2, keepT);
            f.framePts = cv.matFromArray(kn, 1, cv.CV_32FC2, keepF);
            f.gray.delete(); f.gray = gray.clone();
            out = {
              target: f.target, inliers: inliers, quad: quad,
              procW: procW, procH: procH,
              scaleIndex: f.scaleIndex, scale: sc,
              targetPts: keepT, framePts: keepF, fromFlow: true
            };
          }
        }
        corners.delete(); dstCorners.delete();
      }
      src.delete(); dst.delete(); mask.delete();
      if (homo) homo.delete();
      if (out) return out;
    } catch (e) {
      // fall through to ORB
    } finally {
      nextPts.delete(); status.delete(); err.delete();
    }
    clearFlow();
    return null;
  }

  function validQuad(quad, procW, procH) {
    var minX = procW * -0.18, maxX = procW * 1.18;
    var minY = procH * -0.18, maxY = procH * 1.18;
    for (var i = 0; i < 4; i++) {
      var x = quad[i * 2], y = quad[i * 2 + 1];
      if (!isFinite(x) || !isFinite(y) || x < minX || x > maxX || y < minY || y > maxY) return false;
    }
    var area = quadArea(quad);
    if (area < procW * procH * 0.008 || area > procW * procH * 0.72) return false;
    function d(i, j) {
      return dist2(quad[i * 2], quad[i * 2 + 1], quad[j * 2], quad[j * 2 + 1]);
    }
    var top = d(0, 1), right = d(1, 2), bottom = d(2, 3), left = d(3, 0);
    if (top < 8 || right < 8 || bottom < 8 || left < 8) return false;
    if (Math.max(top, bottom) / Math.min(top, bottom) > 2.6) return false;
    if (Math.max(left, right) / Math.min(left, right) > 2.6) return false;
    var bw = Math.max(quad[0], quad[2], quad[4], quad[6]) - Math.min(quad[0], quad[2], quad[4], quad[6]);
    var bh = Math.max(quad[1], quad[3], quad[5], quad[7]) - Math.min(quad[1], quad[3], quad[5], quad[7]);
    if (bw < procW * 0.06 || bh < procH * 0.06) return false;
    var ar = bw / bh;
    if (ar < 0.25 || ar > 4.0) return false;
    return true;
  }

  // ======================= 模板 NCC 校验 =======================

  /** 把画面按 quad 反投影到模板尺度，与目标缩略图做 TM_CCOEFF_NORMED；失败返回 -1 */
  function templateScore(cv, gray, t, quad, procW, procH) {
    if (!t || !t.tpl || !t.tplW || !t.tplH || !gray || gray.empty()) return -1;
    var src = null, dst = null, h = null, back = null, res = null;
    try {
      src = cv.matFromArray(4, 1, cv.CV_32FC2,
        [0, 0, t.tplW, 0, t.tplW, t.tplH, 0, t.tplH]);
      dst = cv.matFromArray(4, 1, cv.CV_32FC2, quad);
      h = cv.getPerspectiveTransform(dst, src);      // frame -> template
      if (!h || h.empty()) return -1;
      back = new cv.Mat();
      cv.warpPerspective(gray, back, h, new cv.Size(t.tplW, t.tplH));
      res = new cv.Mat();
      cv.matchTemplate(back, t.tpl, res, cv.TM_CCOEFF_NORMED);
      if (!res || !res.rows || !res.cols) return -1;
      var score = res.data32F[0];
      if (!isFinite(score)) return -1;
      return Math.max(-1, Math.min(1, score));
    } catch (e) {
      return -1;
    } finally {
      if (src) src.delete();
      if (dst) dst.delete();
      if (h) h.delete();
      if (back) back.delete();
      if (res) res.delete();
    }
  }

  // ======================= ORB 匹配 =======================

  /**
   * @param isVerify 锁定后的复核：内点门槛更低、NCC 门槛也更低（迟滞）
   */
  function matchTarget(cv, gray, target, sc, scaleIndex, frameKp, frameDes,
                       procW, procH, minInliers, isVerify) {
    if (!state || !state.bf || !sc || !sc.des || sc.des.empty()) return null;
    // 空白/极低纹理帧可能一个特征都没有；空描述子直接进 knnMatch 会让 wasm 崩掉
    if (!frameKp || !frameDes || frameDes.empty() || frameKp.size() < 8) return null;
    var matches = new cv.DMatchVectorVector();
    try {
      state.bf.knnMatch(sc.des, frameDes, matches, 2);
      var qIdx = [], fIdx = [];
      for (var i = 0; i < matches.size(); i++) {
        var pair = matches.get(i);
        if (pair.size() < 2) continue;
        var m = pair.get(0), n = pair.get(1);
        if (m.distance < 0.75 * n.distance) {
          qIdx.push(m.queryIdx);
          fIdx.push(m.trainIdx);
        }
      }
      if (qIdx.length < 8) return null;

      var src = null, dst = null, mask = null, homo = null, corners = null, dstCorners = null;
      try {
        src = matPoints(sc.kp, qIdx);
        dst = matPoints(frameKp, fIdx);
        mask = new cv.Mat();
        homo = cv.findHomography(src, dst, cv.RANSAC, 5.0, mask);
        var inliers = 0;
        if (homo && !homo.empty() && mask && mask.rows) {
          for (var j = 0; j < mask.rows; j++) if (mask.data[j]) inliers++;
        }
        if (!homo || homo.empty() || inliers < minInliers) return null;

        corners = cv.matFromArray(4, 1, cv.CV_32FC2,
          [0, 0, sc.tw, 0, sc.tw, sc.th, 0, sc.th]);
        dstCorners = new cv.Mat();
        cv.perspectiveTransform(corners, dstCorners, homo);
        var quad = Array.from(dstCorners.data32F);
        if (!validQuad(quad, procW, procH)) return null;

        // 模板校验：目标完整在画面内才硬拒，出框时只记录分数（和 Android 一致）
        var ncc = templateScore(cv, gray, target, quad, procW, procH);
        var req = isVerify ? NCC_VERIFY
          : (apparentWidth(quad, procW) < 0.25 ? NCC_SMALL : NCC_ENTER);
        if (ncc >= 0 && ncc < req && insideFrame(quad, procW, procH, 2)) return null;

        var tp = [], fp = [];
        for (var jj = 0; jj < mask.rows; jj++) {
          if (!mask.data[jj]) continue;
          var a = sc.kp.get(qIdx[jj]).pt;
          var b = frameKp.get(fIdx[jj]).pt;
          tp.push(a.x, a.y);
          fp.push(b.x, b.y);
        }
        return {
          target: target, inliers: inliers, quad: quad, procW: procW, procH: procH,
          scaleIndex: scaleIndex, scale: sc, targetPts: tp, framePts: fp, ncc: ncc
        };
      } finally {
        if (src) src.delete();
        if (dst) dst.delete();
        if (mask) mask.delete();
        if (homo) homo.delete();
        if (corners) corners.delete();
        if (dstCorners) dstCorners.delete();
      }
    } catch (e) {
      return null;
    } finally {
      matches.delete();
    }
  }

  /** 锁定目标：只试当前尺度和下一个尺度（和 Android 的 2 个名额一致） */
  function matchLocked(cv, gray, frameKp, frameDes, procW, procH) {
    var t = state.target;
    if (!t || !t.scales.length) return null;
    var first = (state.trackScale || 0) % t.scales.length;
    var order = [first];
    if (t.scales.length > 1) order.push((first + 1) % t.scales.length);
    var best = null;
    for (var i = 0; i < order.length; i++) {
      var si = order[i];
      var sc = t.scales[si];
      if (!sc) continue;
      var c = matchTarget(cv, gray, t, sc, si, frameKp, frameDes, procW, procH,
        KEEP_INLIERS, true);
      if (c && (!best || c.inliers > best.inliers)) best = c;
    }
    return best;
  }

  /** 未锁定：MRU 优先 + 库轮转，每帧只看预算内的目标，永远给库留一个名额 */
  function pickScanBatch(now) {
    var ready = [];
    for (var i = 0; i < state.targets.length; i++) {
      var t = state.targets[i];
      if (t.prep === 'ready' && t.scales.length) ready.push(t);
    }
    if (!ready.length) return ready;
    var ref = state.lastHitTs || state.scanStartTs || now;
    var budget = (now - ref >= SEARCH_AFTER_MS) ? SCAN_BUDGET_SEARCH : SCAN_BUDGET;
    var picked = [], used = {};
    var maxMru = Math.max(0, budget - 1);
    for (var r = 0; r < state.recent.length && picked.length < maxMru; r++) {
      var id = state.recent[r];
      for (var k = 0; k < ready.length; k++) {
        if (ready[k].id === id && !used[id]) {
          picked.push(ready[k]);
          used[id] = true;
          break;
        }
      }
    }
    // 给整库轮转永远留一个名额：MRU 占满时第 4 个也要从非 MRU 里取
    var rest = [];
    for (var j = 0; j < ready.length; j++) {
      if (!used[ready[j].id] && state.recent.indexOf(ready[j].id) < 0) rest.push(ready[j]);
    }
    if (!rest.length) {
      for (var j2 = 0; j2 < ready.length; j2++) {
        if (!used[ready[j2].id]) rest.push(ready[j2]);
      }
    }
    if (rest.length) {
      var n = Math.min(rest.length, budget - picked.length);
      var off = state.libCursor % rest.length;
      for (var q = 0; q < n; q++) picked.push(rest[(off + q) % rest.length]);
      state.libCursor = (off + n) % Math.max(1, rest.length);
    }
    return picked;
  }

  function scanTargets(cv, gray, frameKp, frameDes, procW, procH, now) {
    var batch = pickScanBatch(now);
    var best = null;
    for (var i = 0; i < batch.length; i++) {
      var t = batch[i];
      if (!t.scales.length) continue;
      var si = (state.scanScale + i) % t.scales.length;
      var c = matchTarget(cv, gray, t, t.scales[si], si, frameKp, frameDes,
        procW, procH, ENTER_INLIERS, false);
      if (c && (!best || c.inliers > best.inliers)) best = c;
    }
    state.scanScale = (state.scanScale + 1) % 4;
    return best;
  }

  // ======================= 光照 / 纸张吸附 =======================

  function ambientLuma(gray) {
    // 取 25 分位而不是均值：目标照片本身通常很亮，均值会把暗环境误判为亮。
    var data = gray.data;
    if (!data || !data.length) return 128;
    var hist = new Uint32Array(256);
    var step = Math.max(1, Math.floor(data.length / 5000));
    var n = 0;
    for (var i = 0; i < data.length; i += step) {
      hist[data[i]]++;
      n++;
    }
    var target = Math.max(1, Math.floor(n * 0.25));
    var acc = 0;
    for (var b = 0; b < 256; b++) {
      acc += hist[b];
      if (acc >= target) return b;
    }
    return 128;
  }
  function applyLight(gray) {
    if (!state) return;
    var luma = ambientLuma(gray);
    // 减光强度调整为原来的 1/3：gain = 1 - (1 - original)/3。
    var raw = Math.min(1, 0.30 + Math.pow(luma / 255, 0.8) * 0.70);
    var target = 1 - (1 - raw) / 3;
    if (state.lightGain == null) state.lightGain = target;
    else state.lightGain += (target - state.lightGain) * 0.06;
    var now = performance.now();
    if (state.videoEl && now - (state.lastLight || 0) > 250) {
      state.videoEl.style.filter = 'brightness(' + state.lightGain.toFixed(3) + ')';
      state.lastLight = now;
    }
  }

  function polyArea(q) {
    var a = 0;
    for (var i = 0; i < 4; i++) {
      var j = (i + 1) % 4;
      a += q[i * 2] * q[j * 2 + 1] - q[j * 2] * q[i * 2 + 1];
    }
    return Math.abs(a) / 2;
  }
  function detectPaper(cv, gray, procW, procH) {
    var edges = new cv.Mat();
    var contours = new cv.MatVector();
    var hier = new cv.Mat();
    var best = null;
    try {
      cv.Canny(gray, edges, 55, 160);
      cv.findContours(edges, contours, hier, cv.RETR_EXTERNAL, cv.CHAIN_APPROX_SIMPLE);
      var minArea = procW * procH * 0.05;
      for (var i = 0; i < contours.size(); i++) {
        var cnt = contours.get(i);
        var area = cv.contourArea(cnt);
        if (area >= minArea) {
          var peri = cv.arcLength(cnt, true);
          var approx = new cv.Mat();
          cv.approxPolyDP(cnt, approx, 0.02 * peri, true);
          if (approx.rows === 4 && cv.isContourConvex(approx)) {
            var pts = Array.from(approx.data32F);
            var pa = polyArea(pts);
            if (pa < procW * procH * 0.65 && (!best || pa > best.area)) best = { pts: pts, area: pa };
          }
          approx.delete();
        }
        cnt.delete();
      }
    } catch (e) {
    } finally {
      edges.delete(); contours.delete(); hier.delete();
    }
    return best;
  }

  /**
   * 只在首次锁定/丢失重捕时用一次：把 ORB 四角轻推到纸张轮廓。
   * 每 5 帧硬吸一次会在「照片边缘/纸张边缘」之间来回跳，是周期抖动的来源。
   */
  function snapAcquire(cv, gray, screen, camera, procW, procH) {
    var paper = detectPaper(cv, gray, procW, procH);
    if (!paper) return screen;
    var paperScreen = screenQuad(paper.pts, camera, procW, procH);
    var sa = polyArea(screen), pa = polyArea(paperScreen);
    if (sa < 1 || pa < sa * 0.80 || pa > sa * 1.18) return screen;
    var maxDist = Math.max(window.innerWidth, window.innerHeight) * 0.08;
    var used = [false, false, false, false];
    var out = [];
    for (var i = 0; i < 4; i++) {
      var bestJ = -1, bestD = 1e9;
      for (var j = 0; j < 4; j++) {
        if (used[j]) continue;
        var d = dist2(screen[i * 2], screen[i * 2 + 1],
          paperScreen[j * 2], paperScreen[j * 2 + 1]);
        if (d < bestD) { bestD = d; bestJ = j; }
      }
      if (bestJ < 0 || bestD > maxDist) return screen;
      used[bestJ] = true;
      out.push(paperScreen[bestJ * 2], paperScreen[bestJ * 2 + 1]);
    }
    return out;
  }

  // ======================= 目标准备（懒加载队列） =======================

  function loadImage(url) {
    return new Promise(function (resolve, reject) {
      var img = new Image();
      var timer = 0;
      var done = function (err) {
        if (timer) { clearTimeout(timer); timer = 0; }
        if (err) reject(err);
        else resolve(img);
      };
      img.crossOrigin = 'anonymous';
      img.decoding = 'async';
      img.onload = function () { done(null); };
      img.onerror = function () { done(new Error('目标图加载失败')); };
      // 单张图挂住时不要把整条准备队列拖死
      timer = setTimeout(function () { done(new Error('目标图加载超时')); }, 15000);
      img.src = url;
    });
  }
  function buildGray(cv, img, maxSide) {
    var c = imageToCanvas(img, maxSide);
    var rgba = cv.imread(c);
    var gray = new cv.Mat();
    cv.cvtColor(rgba, gray, cv.COLOR_RGBA2GRAY);
    rgba.delete();
    return gray;
  }
  function buildScale(cv, img, size, orb) {
    var w = img.naturalWidth || img.width;
    var h = img.naturalHeight || img.height;
    var ratio = Math.min(1, size / Math.max(w, h));
    var cw = Math.max(1, Math.round(w * ratio));
    var ch = Math.max(1, Math.round(h * ratio));
    var c = document.createElement('canvas');
    c.width = cw;
    c.height = ch;
    c.getContext('2d', { willReadFrequently: true }).drawImage(img, 0, 0, cw, ch);
    var rgba = cv.imread(c);
    var gray = new cv.Mat();
    cv.cvtColor(rgba, gray, cv.COLOR_RGBA2GRAY);
    var kp = new cv.KeyPointVector();
    var des = new cv.Mat();
    var mask = new cv.Mat();
    try {
      orb.detectAndCompute(gray, mask, kp, des);
    } catch (e) {
      kp.delete();
      des.delete();
      throw e;
    } finally {
      mask.delete(); rgba.delete(); gray.delete();
    }
    if (kp.size() < 20 || des.rows < 20) {
      kp.delete(); des.delete();
      return null;
    }
    return { tw: cw, th: ch, kp: kp, des: des };
  }

  function sleep0() {
    return new Promise(function (resolve) { setTimeout(resolve, 0); });
  }

  async function prepareTarget(cv, t) {
    if (!t || t.dead || !state || !state.orb) return false;
    t.prep = 'loading';
    var img;
    try {
      img = await loadImage(t.imageUrl);
    } catch (e) {
      t.prep = 'failed';
      return false;
    }
    var alive = function () {
      return !!state && !t.dead && state.targets.indexOf(t) >= 0;
    };
    if (!alive()) return false;

    var w = img.naturalWidth || img.width;
    var h = img.naturalHeight || img.height;
    var ratio = Math.min(1, 960 / Math.max(w, h));
    t.tw = Math.max(1, Math.round(w * ratio));
    t.th = Math.max(1, Math.round(h * ratio));

    // 模板缩略图（NCC 用）；失败不致命，只是跳过模板校验
    try {
      var tpl = buildGray(cv, img, 240);
      if (!alive()) { tpl.delete(); return false; }
      t.tpl = tpl;
      t.tplW = tpl.cols;
      t.tplH = tpl.rows;
    } catch (e) {
      t.tpl = null;
      t.tplW = 0;
      t.tplH = 0;
    }

    var orb = state.orb;
    var scales = [];
    for (var i = 0; i < SIZES.length; i++) {
      if (!alive()) {
        scales.forEach(freeScale);
        if (t.tpl) { t.tpl.delete(); t.tpl = null; }
        return false;
      }
      var sc = null;
      try {
        sc = buildScale(cv, img, SIZES[i], orb);
      } catch (e) {
        sc = null;
      }
      if (sc) {
        var dup = false;
        for (var d = 0; d < scales.length; d++) {
          if (scales[d].tw === sc.tw && scales[d].th === sc.th) { dup = true; break; }
        }
        if (dup) freeScale(sc);
        else scales.push(sc);
      }
      // 让出主线程：一次 prepare 拆成几个小段，避免 4 次 ORB 连成 100ms 的长任务
      await sleep0();
      if (!alive()) {
        scales.forEach(freeScale);
        if (t.tpl) { t.tpl.delete(); t.tpl = null; }
        return false;
      }
    }
    if (!scales.length) {
      t.prep = 'failed';
      return false;
    }
    t.scales = scales;
    t.prep = 'ready';
    return true;
  }

  function sortPrepQueue(s) {
    var rank = {};
    for (var i = 0; i < s.recent.length; i++) rank[s.recent[i]] = i;
    s.prepQueue.sort(function (a, b) {
      var ra = rank[a], rb = rank[b];
      if (ra === undefined) ra = 100;
      if (rb === undefined) rb = 100;
      return ra - rb;
    });
  }

  function schedulePrep() {
    if (typeof window.requestIdleCallback === 'function') {
      window.requestIdleCallback(function () { pumpPrep(); }, { timeout: 250 });
    } else {
      setTimeout(pumpPrep, PREPARE_THROTTLE);
    }
  }

  function pumpPrep() {
    var s = state;
    if (!s || s.prepping || !cvModule) return;
    var cv = cvModule;
    sortPrepQueue(s);
    while (s.prepQueue.length) {
      var id = s.prepQueue.shift();
      var t = null;
      for (var i = 0; i < s.targets.length; i++) {
        if (s.targets[i].id === id) { t = s.targets[i]; break; }
      }
      if (!t || t.prep !== 'idle') continue;
      s.prepping = true;
      prepareTarget(cv, t).then(function (ok) {
        s.prepping = false;
        delete s.pending[id];
        if (!state || state !== s) return;
        if (ok) {
          if (!s.locked) setStatus('寻找作品…');
          if (!s.running) startLoop();
        }
        if (s.locked) setTimeout(pumpPrep, PREPARE_THROTTLE_LOCKED);
        else schedulePrep();
      }).catch(function () {
        s.prepping = false;
        delete s.pending[id];
        if (t) t.prep = 'failed';
        if (!state || state !== s) return;
        setTimeout(pumpPrep, 200);
      });
      return;
    }
    if (!s.locked && !s.prepping &&
        !s.targets.some(function (t) { return t.prep === 'ready'; })) {
      setStatus('素材加载失败');
    }
  }

  function capTargets(s) {
    while (s.targets.length > TARGET_LIMIT) {
      var idx = -1;
      for (var i = s.targets.length - 1; i >= 0; i--) {
        var t = s.targets[i];
        if (t === s.target || s.recent.indexOf(t.id) >= 0) continue;
        idx = i;
        break;
      }
      if (idx < 0) break;
      var dead = s.targets.splice(idx, 1)[0];
      delete s.pending[dead.id];
      s.prepQueue = s.prepQueue.filter(function (x) { return x !== dead.id; });
      freeTarget(dead);
    }
  }

  // ======================= 叠加 / 解锁 =======================

  function applyOverlay(cv, quad, target) {
    if (!state || !state.overlay || !target) return false;
    var rect = cv.matFromArray(4, 1, cv.CV_32FC2,
      [0, 0, state.baseW, 0, state.baseW, state.baseH, 0, state.baseH]);
    var rectDst = cv.matFromArray(4, 1, cv.CV_32FC2, quad);
    var cssH = null;
    try {
      cssH = cv.getPerspectiveTransform(rect, rectDst);
      if (!cssH || cssH.empty()) return false;
      state.overlay.style.width = state.baseW + 'px';
      state.overlay.style.height = state.baseH + 'px';
      state.overlay.style.transform = homographyToMatrix(cssH.data64F);
      state.overlay.style.opacity = '1';
      state.overlay.classList.add('on');
      return true;
    } catch (e) {
      return false;
    } finally {
      rect.delete();
      rectDst.delete();
      if (cssH) cssH.delete();
    }
  }

  function unlock(now) {
    if (!state) return;
    state.locked = false;
    state.target = null;
    state.smooth = null;
    clearFlow();
    state.smoother.reset();
    state.miss = 0;
    state.lowScore = 0;
    state.lastGoodTs = 0;
    state.lastHitTs = 0;
    state.scanStartTs = now;
    state.scanScale = 0;
    state.libCursor = 0;
    hideOverlay();
    setStatus('寻找作品…');
    setGeneralStatus('寻找作品…');
  }

  // ======================= 主循环 =======================

  function tick(ts) {
    if (!state || !state.running) return;
    state.raf = requestAnimationFrame(tick);
    var now = (typeof ts === 'number' && ts > 0) ? ts : performance.now();
    if (now - state.last < (state.locked ? FRAME_INTERVAL_LOCKED : FRAME_INTERVAL_SCAN)) return;
    state.last = now;
    if (!state.camera || state.camera.readyState < 2) return;
    var cv = cvModule;
    if (!cv || !state.targets.length) return;
    var anyReady = false;
    for (var ri = 0; ri < state.targets.length; ri++) {
      if (state.targets[ri].prep === 'ready') { anyReady = true; break; }
    }
    if (!anyReady) return;
    if (!state.scanStartTs) state.scanStartTs = now;

    var proc = videoToCanvas(state.camera, 640);
    var procW = proc.width, procH = proc.height;
    var rgba = cv.imread(proc);
    var gray = new cv.Mat();
    cv.cvtColor(rgba, gray, cv.COLOR_RGBA2GRAY);
    applyLight(gray);

    var frameKp = null, frameDes = null;
    var best = null, flowBest = null, orbBest = null;
    var lockedNow = false;

    try {
      var reanchor = state.locked && state.flow &&
        ((state.frameNo || 0) % REANCHOR_EVERY === 0);

      if (state.locked && state.flow) {
        flowBest = trackFlow(cv, gray, procW, procH);
      }

      var needOrb = !state.locked || !state.flow || reanchor || !flowBest;
      if (needOrb) {
        frameKp = new cv.KeyPointVector();
        frameDes = new cv.Mat();
        var frameMask = new cv.Mat();
        state.orb.detectAndCompute(gray, frameMask, frameKp, frameDes);
        frameMask.delete();

        if (frameDes.empty() || frameKp.size() < 8) {
          // 画面全黑/全白/纯色：没有特征可匹配，直接进入保持逻辑
          orbBest = null;
        } else if (state.locked && state.target) {
          orbBest = matchLocked(cv, gray, frameKp, frameDes, procW, procH);
        } else {
          orbBest = scanTargets(cv, gray, frameKp, frameDes, procW, procH, now);
        }
      }

      if (state.locked && state.target) {
        if (flowBest && orbBest && flowBest.target === orbBest.target) {
          // ---- 复核：差小慢拉，差大才采用；不再整块替换 ----
          var d = maxCornerDelta(flowBest.quad, orbBest.quad);
          var k = procW / 640;
          var pullPx = VERIFY_PULL_PX * k;
          var adoptPx = VERIFY_ADOPT_PX * k;
          if (d > adoptPx) {
            best = orbBest;
            setFlow(cv, orbBest, gray);
            state.trackScale = orbBest.scaleIndex || 0;
          } else if (d > pullPx) {
            best = flowBest;
            pullQuad(best.quad, orbBest.quad, VERIFY_PULL_GAIN);
          } else {
            best = flowBest;
          }
          state.lowScore = 0;
        } else if (flowBest) {
          best = flowBest;
        } else if (orbBest) {
          best = orbBest;
          setFlow(cv, orbBest, gray);
          state.trackScale = orbBest.scaleIndex || 0;
          state.lowScore = 0;
        }
      } else {
        best = orbBest;
      }

      if (best) {
        // 光流帧补一次模板打分；ORB 帧在 matchTarget 里已经打过
        if (best.fromFlow && (best.ncc == null || best.ncc < 0)) {
          best.ncc = templateScore(cv, gray, best.target, best.quad, procW, procH);
        }
        // 目标部分出框时 warped 模板会带黑边、分数天然偏低，不参与低分重播种
        if (best.fromFlow && best.ncc >= 0 &&
            insideFrame(best.quad, procW, procH, 2)) {
          if (best.ncc < NCC_RESEED) {
            state.lowScore = (state.lowScore || 0) + 1;
            if (state.lowScore >= NCC_RESEED_FRAMES) {
              // 连续低分：丢掉光流点，下一帧强制 ORB 重定位
              state.lowScore = 0;
              clearFlow();
            }
          } else {
            state.lowScore = 0;
          }
        } else if (!best.fromFlow) {
          state.lowScore = 0;
        }

        var wasLocked = state.locked;
        state.locked = true;
        if (state.target !== best.target) {
          state.target = best.target;
          state.trackScale = best.scaleIndex || 0;
          state.smooth = null;
          state.lowScore = 0;
          state.smoother.reset();
          touchRecent(best.target.id);
          ensureOverlay(best.target);
        }

        var screen = screenQuad(best.quad, state.camera, best.procW, best.procH);
        if (!wasLocked) {
          screen = snapAcquire(cv, gray, screen, state.camera, procW, procH);
        }
        var unit = smootherUnit(screen);
        var sm;
        if (best.fromFlow) {
          var quality = clamp(best.inliers / 40, 0.25, 1);
          sm = state.smoother.follow(screen, quality, now, unit);
        } else {
          var weight = clamp(best.inliers / 50, 0.5, 1);
          sm = state.smoother.update(screen, weight, now, unit);
        }
        state.smooth = Array.prototype.slice.call(sm);
        state.lastGoodTs = now;
        state.miss = 0;
        state.frameNo = (state.frameNo || 0) + 1;
        state.lastHitTs = now;

        lockedNow = applyOverlay(cv, state.smooth, best.target);
        if (lockedNow) {
          setStatus('已锁定 · ' + best.target.title);
          setGeneralStatus('已找到候选，正在跟踪…');
          playVideo();
        }
      }

      if (!lockedNow) {
        if (state.locked) {
          // 丢帧保持：先冻视频、留框；超过 HOLD_MS 才真正解锁
          if (state.smoother.isInited() && state.lastGoodTs &&
              now - state.lastGoodTs < HOLD_MS) {
            if (now - state.lastGoodTs >= VIDEO_HOLD_MS) pauseVideo();
          } else {
            unlock(now);
          }
        } else {
          state.miss++;
        }
      }
    } finally {
      if (frameKp) frameKp.delete();
      if (frameDes) frameDes.delete();
      gray.delete();
      rgba.delete();
    }
  }

  // ======================= 对外入口 =======================

  window.ARScanAddTargets = function (camera, container, targetsJson) {
    var raw;
    try { raw = JSON.parse(targetsJson || '[]'); } catch (e) { return; }
    raw = (raw || []).filter(function (x) { return x && x.id && x.imageUrl && x.videoUrl; });
    if (!camera || !container || !raw.length) return;
    if (state && (state.camera !== camera || state.container !== container)) stop();
    if (!state) {
      state = {
        camera: camera, container: container, targets: [], pending: {},
        prepQueue: [], prepping: false,
        running: false, locked: false, miss: 0, last: 0, muted: scanMuted,
        target: null, raf: 0,
        scanScale: 0, trackScale: 0, libCursor: 0,
        scanStartTs: 0, lastHitTs: 0, lastGoodTs: 0, lowScore: 0, frameNo: 0,
        lightGain: 1, lastLight: 0, flow: null,
        smooth: null, overlay: null, videoEl: null, overlayId: null,
        procCanvas: null, baseW: 320, baseH: 320,
        orb: null, bf: null, recent: loadRecent(),
        smoother: new QuadSmoother()
      };
    }
    var s = state;
    if (!s.locked) setStatus('加载候选素材…');
    ensureCv().then(function (cv) {
      if (state !== s) return;
      if (!s.orb) s.orb = new cv.ORB(1400);
      if (!s.bf) s.bf = new cv.BFMatcher(cv.NORM_HAMMING, false);
      // MRU 优先入队：最近认过的目标即便排在 20 名以后也要加载
      var order = [], seen = {};
      for (var ri = 0; ri < s.recent.length; ri++) {
        for (var rj = 0; rj < raw.length; rj++) {
          if (raw[rj].id === s.recent[ri] && !seen[raw[rj].id]) {
            seen[raw[rj].id] = true;
            order.push(raw[rj]);
            break;
          }
        }
      }
      for (var rk = 0; rk < raw.length; rk++) {
        if (!seen[raw[rk].id]) { seen[raw[rk].id] = true; order.push(raw[rk]); }
      }
      order.slice(0, TARGET_LIMIT).forEach(function (x) {
        if (s.targets.some(function (t) { return t.id === x.id; }) || s.pending[x.id]) return;
        s.pending[x.id] = true;
        s.targets.push({
          id: x.id, title: x.title || '未命名',
          imageUrl: x.imageUrl, videoUrl: x.videoUrl,
          tw: 0, th: 0, scales: [], tpl: null, tplW: 0, tplH: 0,
          prep: 'idle', dead: false
        });
        s.prepQueue.push(x.id);
      });
      capTargets(s);
      sortPrepQueue(s);
      pumpPrep();
      if (!s.targets.length) setStatus('没有可用的视频目标');
    }).catch(function (e) {
      if (state === s) setStatus('跟踪不可用：' + (e && e.message ? e.message : e));
    });
  };

  window.ARScanSetTorch = function (camera, on) {
    try {
      var stream = camera && camera.srcObject;
      if (!stream) return false;
      var tracks = stream.getVideoTracks ? stream.getVideoTracks() : stream.getTracks();
      if (!tracks || !tracks.length) return false;
      var track = tracks[0];
      var caps = track.getCapabilities ? track.getCapabilities() : null;
      if (!caps || caps.torch !== true) {
        setStatus('当前设备不支持闪光灯');
        return false;
      }
      var p = track.applyConstraints({ advanced: [{ torch: !!on }] });
      if (p && p.catch) {
        p.catch(function () {
          try { track.applyConstraints({ advanced: [{ torch: !!on }] }); } catch (e) {}
          setStatus('闪光灯切换失败');
        });
      }
      return true;
    } catch (e) {
      setStatus('闪光灯切换失败');
      return false;
    }
  };
  window.ARScanSetMuted = function (muted) {
    scanMuted = !!muted;
    if (state) state.muted = scanMuted;
    if (state && state.videoEl) {
      state.videoEl.muted = scanMuted;
      if (scanMuted) state.videoEl.setAttribute('muted', '');
      else state.videoEl.removeAttribute('muted');
      if (!scanMuted) { try { state.videoEl.play(); } catch (e) {} }
    }
  };
  // 移动浏览器可能把稍后的 play() 当成非用户手势；用户第一次触摸画面时补一次。
  window.addEventListener('pointerdown', function () {
    if (state && state.videoEl) state.videoEl.play().catch(function () {});
  }, { passive: true });

  window.ARScanStop = stop;
  window.ARScanLocked = function () { return !!(state && state.locked); };
  window.ARScanHasTargets = function () {
    return !!(state && ((state.targets && state.targets.length) ||
      (state.pending && Object.keys(state.pending).length)));
  };
})();
