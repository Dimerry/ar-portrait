/* 网页版扫描：TraceAR 图像跟踪 + 单应矩阵直接贴视频（最多 6 个目标同时播放）。
 *
 * 不再用 3D 相机投影，避免“相机 cover 裁切”和“3D 投影”两套坐标
 * 对不上：TraceAR 的 update 事件直接给 marker px -> 处理帧 px 的 homography，
 * 把它和视频显示用的 cover 变换合成后写成 CSS matrix3d，视频四角就严格
 * 落在实体照片四角上。摄像头本身铺满取景框（实景背景）。
 *
 * 目标 marker 优先使用服务端预编译的 .tracear（markerUrl）；旧服务端无该字段时
 * 回退到浏览器内下载原图并编译。
 */
(function () {
  'use strict';

  var state = null;
  var scanMuted = true;
  // 目标短暂丢失时 overlay 的视觉保留时间。跟踪状态仍由 SDK 的
  // lostAfterMisses 管理（重捕获不受影响），这里只决定最后一帧画面
  // 在屏幕上停留多久，避免目标移出后图像残留感过强。
  var OVERLAY_COAST_MS = 180;

  function byId(id) { return document.getElementById(id); }
  function setStatus(text) {
    var el = byId('scan-status');
    if (el) el.textContent = text || '';
  }
  function setArStatus(text) {
    var el = byId('scan-ar-status');
    if (el) el.textContent = text || '';
  }
  function setBuffer(text) {
    var el = byId('scan-buffer');
    if (el) el.textContent = text || '';
  }
  function setErr(text) {
    var el = byId('scan-err') || document.querySelector('.scan-err');
    if (!el && text) {
      el = document.createElement('div');
      el.id = 'scan-err';
      el.className = 'scan-err';
      var bottom = document.querySelector('.scan-bottom');
      if (bottom) bottom.insertBefore(el, bottom.firstChild);
    }
    if (el) {
      el.textContent = text || '';
      el.style.display = text ? '' : 'none';
    }
  }

  function layoutCamera() {
    if (!state || !state.tracker || !state.tracker.video) return;
    var v = state.tracker.video;
    // 实景背景：铺满整个取景框；AR 视频单独按 homography 贴到照片上。
    Object.assign(v.style, {
      left: '0px', top: '0px', width: '100%', height: '100%',
      objectFit: 'cover', background: '#000'
    });
  }

  function applyH(H, x, y) {
    var w = H[6] * x + H[7] * y + H[8];
    if (!w) return [0, 0];
    return [(H[0] * x + H[1] * y + H[2]) / w, (H[3] * x + H[4] * y + H[5]) / w];
  }

  // 四点 DLT：源矩形 -> 目标四边形。返回 row-major 3x3，失败返回 null。
  function solveHomography(src, dst) {
    var A = [], b = [];
    for (var i = 0; i < 4; i++) {
      var x = src[i * 2], y = src[i * 2 + 1];
      var u = dst[i * 2], v = dst[i * 2 + 1];
      A.push([x, y, 1, 0, 0, 0, -u * x, -u * y]); b.push(u);
      A.push([0, 0, 0, x, y, 1, -v * x, -v * y]); b.push(v);
    }
    for (var col = 0; col < 8; col++) {
      var piv = col;
      for (var r = col + 1; r < 8; r++) if (Math.abs(A[r][col]) > Math.abs(A[piv][col])) piv = r;
      if (Math.abs(A[piv][col]) < 1e-9) return null;
      if (piv !== col) { var tmp = A[piv]; A[piv] = A[col]; A[col] = tmp; var tb = b[piv]; b[piv] = b[col]; b[col] = tb; }
      var d = A[col][col];
      for (var c = col; c < 8; c++) A[col][c] /= d;
      b[col] /= d;
      for (var rr = 0; rr < 8; rr++) {
        if (rr === col) continue;
        var f = A[rr][col];
        if (!f) continue;
        for (var cc = col; cc < 8; cc++) A[rr][cc] -= f * A[col][cc];
        b[rr] -= f * b[col];
      }
    }
    return [b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], 1];
  }

  function isConvex(q) {
    var sign = 0;
    for (var i = 0; i < 4; i++) {
      var ax = q[i * 2], ay = q[i * 2 + 1];
      var bx = q[((i + 1) % 4) * 2], by = q[((i + 1) % 4) * 2 + 1];
      var cx = q[((i + 2) % 4) * 2], cy = q[((i + 2) % 4) * 2 + 1];
      var cr = (bx - ax) * (cy - by) - (by - ay) * (cx - bx);
      if (Math.abs(cr) < 1e-6) continue;
      var sg = cr > 0 ? 1 : -1;
      if (sign && sg !== sign) return false;
      sign = sg;
    }
    return true;
  }

  // 屏幕空间四角平滑：静止时低通，移动时快速跟随；单角离群只允许小步进，
  // 避免透视噪声把某一个角单独甩出去。平滑后再反解 homography 给 CSS。
  function smoothQuad(raw, slot) {
    if (!state || !slot) return raw;
    if (!slot.smooth) {
      slot.smooth = raw.slice();
      return slot.smooth;
    }
    var prev = slot.smooth;
    var diag = Math.hypot(raw[4] - raw[0], raw[5] - raw[1]) || 1;
    var ds = [], med;
    for (var i = 0; i < 4; i++) {
      ds.push(Math.hypot(raw[i * 2] - prev[i * 2], raw[i * 2 + 1] - prev[i * 2 + 1]));
    }
    var sorted = ds.slice().sort(function (a, b) { return a - b; });
    med = (sorted[1] + sorted[2]) / 2;
    var alpha = Math.min(0.92, 0.32 + med / Math.max(8, diag * 0.08) * 0.5);
    var out = [];
    for (var k = 0; k < 4; k++) {
      var dx = raw[k * 2] - prev[k * 2], dy = raw[k * 2 + 1] - prev[k * 2 + 1];
      var a = alpha;
      // 单角跳动：其它角基本没动时，这个角只走一小步。
      if (ds[k] > Math.max(6, med * 2.5)) a = Math.min(a, 0.16);
      var step = Math.hypot(dx, dy);
      var maxStep = diag * 0.18;
      if (step > maxStep) { dx *= maxStep / step; dy *= maxStep / step; }
      out.push(prev[k * 2] + dx * a, prev[k * 2 + 1] + dy * a);
    }
    if (!isConvex(out)) return prev;
    slot.smooth = out;
    return out;
  }

  // H: marker px -> process frame px（row-major 3x3）；再合成“process -> 屏幕 cover”。
  function applyOverlayQuad(e, slot) {
    if (!state || !slot || !slot.ov || !e || !e.homography) return;
    var H = e.homography;
    var pw = e.processWidth || 0, ph = e.processHeight || 0;
    var box = state.container;
    var bw = box.clientWidth || window.innerWidth;
    var bh = box.clientHeight || window.innerHeight;
    if (!(pw > 0) || !(ph > 0) || !(bw > 0) || !(bh > 0)) return;

    var s = Math.max(bw / pw, bh / ph);
    var dx = (bw - pw * s) / 2;
    var dy = (bh - ph * s) / 2;

    var mw = Math.max(1, e.markerWidth || 1), mh = Math.max(1, e.markerHeight || 1);
    var raw = [];
    var corners = [[0, 0], [mw, 0], [mw, mh], [0, mh]];
    for (var i = 0; i < 4; i++) {
      var p = applyH(H, corners[i][0], corners[i][1]);
      raw.push(p[0] * s + dx, p[1] * s + dy);
    }
    var quad = smoothQuad(raw, slot);
    var Hs = solveHomography([0, 0, mw, 0, mw, mh, 0, mh], quad);
    if (!Hs) Hs = H;

    var h00 = Hs[0], h01 = Hs[1], h02 = Hs[2];
    var h10 = Hs[3], h11 = Hs[4], h12 = Hs[5];
    var h20 = Hs[6], h21 = Hs[7], h22 = Hs[8];

    var ov = slot.ov;
    ov.style.width = mw + 'px';
    ov.style.height = mh + 'px';
    ov.style.transform = 'matrix3d(' +
      [h00, h10, 0, h20].join(',') + ',' +
      [h01, h11, 0, h21].join(',') + ',' +
      '0,0,1,0,' +
      [h02, h12, 0, h22].join(',') + ')';
    ov.style.display = 'block';
  }

  function ensureSlot(index) {
    if (!state) return null;
    if (state.slots[index]) return state.slots[index];
    var c = state.compiled[index];
    if (!c) return null;
    var ov = document.createElement('video');
    ov.loop = true;
    ov.muted = scanMuted;
    ov.playsInline = true;
    ov.setAttribute('playsinline', '');
    ov.preload = 'auto';
    ov.style.cssText = 'position:absolute;left:0;top:0;display:none;transform-origin:0 0;' +
      'object-fit:cover;pointer-events:none;z-index:2;background:#000';
    ov.dataset.targetId = c.target.id;
    ov.src = c.target.videoUrl;
    state.container.appendChild(ov);
    var slot = { ov: ov, target: c.target, smooth: null, hideTimer: null, coasted: false };
    state.slots[index] = slot;
    return slot;
  }

  // 目标一段时间没有新位姿后先隐藏画面（并暂停解码），但保留 slot 的
  // found 状态；下一帧 update 会立即恢复播放，不必等 targetLost。
  function armOverlayCoast(slot) {
    if (!slot) return;
    if (slot.hideTimer) clearTimeout(slot.hideTimer);
    slot.hideTimer = setTimeout(function () {
      slot.hideTimer = null;
      if (!slot.found || !slot.ov) return;
      slot.ov.style.display = 'none';
      try { slot.ov.pause(); slot.coasted = true; } catch (e) {}
    }, OVERLAY_COAST_MS);
  }

  // 引擎状态：实际匹配后端（webgpu/wasm）与 worker 布局（single/dual）。
  function engineTag() {
    var t = state && state.tracker;
    if (!t) return '';
    try { return t.backend + '/' + t.workerMode; } catch (e) { return ''; }
  }

  function refreshEngineTag() {
    if (!state) return;
    var tag = engineTag();
    if (tag === state.engineTag) return;
    state.engineTag = tag;
    syncStatus();
  }

  function syncStatus() {
    if (!state) return;
    var n = state.lockedCount;
    var tag = engineTag();
    state.engineTag = tag;
    setArStatus((n > 0 ? 'TraceAR · 已锁定 ' + n + ' 个目标' : 'TraceAR · 搜索中') +
      (tag ? ' · ' + tag : ''));
    if (n === 0) setStatus('将画面对准作品…');
  }

  function stop() {
    var s = state;
    state = null;
    if (!s) return;
    if (s.resizeHandler) window.removeEventListener('resize', s.resizeHandler);
    if (s.slots) {
      Object.keys(s.slots).forEach(function (k) {
        var slot = s.slots[k];
        if (slot && slot.hideTimer) clearTimeout(slot.hideTimer);
        var ov = slot && slot.ov;
        try { if (ov) { ov.pause(); ov.removeAttribute('src'); ov.load(); ov.remove(); } } catch (e) {}
      });
    }
    try { if (s.tracker) s.tracker.dispose(); } catch (e) {}
    setArStatus('');
    setBuffer('');
    setErr('');
  }

  window.ARScanAddTargets = function (camera, container, targetsJson) {
    var raw;
    try { raw = JSON.parse(targetsJson || '[]'); } catch (e) { return; }
    raw = (raw || []).filter(function (x) { return x && x.id && x.imageUrl && x.videoUrl; });
    if (!container || !raw.length) return;
    stop();
    // ScanOverlay 不再预先开摄像头；这个参数只为兼容旧接口。
    if (camera) camera.style.display = 'none';
    var s = {
      container: container, raw: raw, compiled: [],
      tracker: null, slots: null, locked: false, disposed: false, lockedCount: 0, engineTag: ''
    };
    state = s;
    s.slots = {};
    setErr(''); setBuffer('');
    var info = document.querySelector('.scan-ai-info');
    if (info) info.textContent = 'TraceAR 图像跟踪';
    setStatus('加载 TraceAR…'); setArStatus('');

    (async function () {
      var sdk = await import('/next/tracear/index.js');
      var compilerPromise = null;
      function getCompiler() {
        if (!compilerPromise) compilerPromise = import('/next/tracear/compiler.js');
        return compilerPromise;
      }
      var loaded = new Array(raw.length);
      var next = 0;
      var done = 0;
      var total = raw.length;
      var concurrency = Math.min(6, total);

      async function loadOne(t) {
        var data = null;
        var aspect = 1;
        if (t.markerUrl) {
          var mr = await fetch(t.markerUrl, { credentials: 'same-origin' });
          if (mr.ok) {
            data = new Uint8Array(await mr.arrayBuffer());
            // marker header: "TRCR" + ver(u32) + width(u32) + height(u32) + ...
            if (data.length >= 20) {
              var dv = new DataView(data.buffer, data.byteOffset, data.byteLength);
              var mw = dv.getUint32(8, true);
              var mh = dv.getUint32(12, true);
              if (mw > 0 && mh > 0) aspect = mw / mh;
            }
          }
        }
        if (!data) {
          // 兼容旧服务端：无预编译 marker 时回退到浏览器编译。
          var compiler = await getCompiler();
          var res = await fetch(t.imageUrl + (t.imageUrl.indexOf('?') >= 0 ? '&' : '?') + 'w=1024', { credentials: 'same-origin' });
          if (!res.ok) return null;
          var c = await compiler.compileImage(await res.blob(), 512);
          if (c && c.data && c.data.length) { data = c.data; aspect = c.width / Math.max(1, c.height); }
        }
        if (data && data.length) return { target: t, data: data, aspect: aspect };
        return null;
      }

      async function worker() {
        while (next < total) {
          if (state !== s) return;
          var i = next++;
          var t = raw[i];
          setStatus('加载目标 ' + (done + 1) + ' / ' + total + '…');
          try {
            loaded[i] = await loadOne(t);
          } catch (e) {
            console.warn('tracear target load failed', t.id, e);
          }
          done++;
          if (state === s) setStatus('加载目标 ' + done + ' / ' + total + '…');
        }
      }

      await Promise.all(Array.from({ length: concurrency }, function () { return worker(); }));
      if (state !== s) return;
      var compiled = loaded.filter(Boolean);
      if (!compiled.length) throw new Error('没有可用的目标图');
      s.compiled = compiled;

      setStatus('启动摄像头…');
      var tracker = await sdk.Tracear.create({
        container: container,
        targets: compiled.map(function (c) { return c.data; }),
        targetWidthsMeters: compiled.map(function () { return 1; }),
        maxTracked: 6,
        // 双 worker：检测在独立 worker，配合 SDK 默认的 preferGpu=true，
        // 检测侧会使用 WebGPU（无 adapter 时自动回退 wasm）。
        dualWorker: true,
        lostAfterMisses: 12,
        videoConstraints: {
          facingMode: { ideal: 'environment' },
          width: { ideal: 1920 },
          height: { ideal: 1080 },
          focusMode: { ideal: "continuous" },
          exposureMode: { ideal: "continuous" },
          whiteBalanceMode: { ideal: "continuous" }
        }
      });
      if (state !== s) { tracker.dispose(); return; }
      s.tracker = tracker;

      tracker.on('targetFound', function (e) {
        if (state !== s) return;
        var c = compiled[e.index];
        if (!c) return;
        var slot = ensureSlot(e.index);
        if (!slot) return;
        if (!slot.found) {
          slot.found = true;
          s.lockedCount++;
        }
        s.locked = true;
        setErr('');
        setStatus(c.target.title || '已识别');
        syncStatus();
        var ov = slot.ov;
        slot.coasted = false;
        if (ov.paused) {
          var p = ov.play();
          if (p && p.catch) p.catch(function () { ov.muted = true; ov.play().catch(function () {}); });
        }
        armOverlayCoast(slot);
      });
      tracker.on('targetLost', function (e) {
        if (state !== s) return;
        var slot = s.slots[e.index];
        if (!slot) return;
        if (slot.found) {
          slot.found = false;
          s.lockedCount = Math.max(0, s.lockedCount - 1);
        }
        slot.smooth = null;
        if (slot.hideTimer) { clearTimeout(slot.hideTimer); slot.hideTimer = null; }
        slot.coasted = false;
        s.locked = s.lockedCount > 0;
        try { slot.ov.pause(); } catch (err) {}
        slot.ov.style.display = 'none';
        if (s.lockedCount === 0) setStatus('将画面对准作品…');
        syncStatus();
      });
      tracker.on('update', function (e) {
        if (state !== s) return;
        var slot = s.slots[e.index] || ensureSlot(e.index);
        if (!slot || !slot.found) return;
        if (slot.coasted) {
          slot.coasted = false;
          var p = slot.ov.play();
          if (p && p.catch) p.catch(function () {});
        }
        applyOverlayQuad(e, slot);
        armOverlayCoast(slot);
        refreshEngineTag();
      });
      tracker.on('error', function (e) {
        if (state !== s) return;
        setErr('TraceAR：' + (e && e.message ? e.message : e));
      });

      await tracker.start();
      if (state !== s) return;
      layoutCamera();
      tracker.video.addEventListener('loadedmetadata', layoutCamera);
      tracker.video.addEventListener('resize', layoutCamera);
      s.resizeHandler = layoutCamera;
      window.addEventListener('resize', s.resizeHandler);
      compiled.forEach(function (c) { c.data = null; });
      setStatus('将画面对准作品…');
      setArStatus('TraceAR · 搜索中');
      // 检测 worker / GPU 状态是异步就绪的，稍后刷新一次状态行。
      setTimeout(function () { if (state === s) refreshEngineTag(); }, 600);
      setTimeout(function () { if (state === s) refreshEngineTag(); }, 1800);
    })().catch(function (e) {
      if (state === s) {
        console.error('TraceAR scan failed', e);
        setErr('TraceAR 启动失败：' + (e && e.message ? e.message : e));
        setStatus('扫描不可用');
        setArStatus('');
      }
    });
  };

  window.ARScanSetTorch = function (_camera, on) {
    try {
      var s = state;
      var v = s && s.tracker && s.tracker.video;
      var stream = v && v.srcObject;
      if (!stream) return false;
      var tracks = stream.getVideoTracks ? stream.getVideoTracks() : stream.getTracks();
      if (!tracks || !tracks.length) return false;
      var track = tracks[0];
      var caps = track.getCapabilities ? track.getCapabilities() : null;
      if (!caps || caps.torch !== true) { setArStatus('当前设备不支持闪光灯'); return false; }
      var p = track.applyConstraints({ advanced: [{ torch: !!on }] });
      if (p && p.catch) p.catch(function () { setArStatus('闪光灯切换失败'); });
      return true;
    } catch (e) { setArStatus('闪光灯切换失败'); return false; }
  };

  window.ARScanSetMuted = function (muted) {
    scanMuted = !!muted;
    if (state && state.slots) {
      Object.keys(state.slots).forEach(function (k) {
        var ov = state.slots[k] && state.slots[k].ov;
        if (!ov) return;
        ov.muted = scanMuted;
        if (scanMuted) ov.setAttribute('muted', '');
        else ov.removeAttribute('muted');
        if (!scanMuted) { try { ov.play(); } catch (e) {} }
      });
    }
  };

  window.ARScanStop = stop;
  window.ARScanLocked = function () { return !!(state && state.lockedCount > 0); };
  window.ARScanHasTargets = function () { return !!(state && state.compiled && state.compiled.length); };
  window.addEventListener('pointerdown', function () {
    if (!state || !state.slots) return;
    Object.keys(state.slots).forEach(function (k) {
      var ov = state.slots[k] && state.slots[k].ov;
      if (ov && ov.style.display !== 'none') ov.play().catch(function () {});
    });
  }, { passive: true });
})();
