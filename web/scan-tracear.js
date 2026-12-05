/* 网页版扫描：TraceAR 图像跟踪 + 单应矩阵直接贴视频。
 *
 * 不再用 three.js 相机投影，避免“相机 cover 裁切”和“3D 投影”两套坐标
 * 对不上：TraceAR 的 update 事件直接给 marker px -> 处理帧 px 的 homography，
 * 把它和视频显示用的 cover 变换合成后写成 CSS matrix3d，视频四角就严格
 * 落在实体照片四角上。摄像头本身铺满取景框（实景背景）。
 */
(function () {
  'use strict';

  var state = null;
  var scanMuted = true;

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

  // H: marker px -> process frame px（row-major 3x3）；再合成“process -> 屏幕 cover”。
  function applyOverlayQuad(e) {
    if (!state || !state.ov || !e || !e.homography) return;
    var H = e.homography;
    var pw = e.processWidth || 0, ph = e.processHeight || 0;
    var box = state.container;
    var bw = box.clientWidth || window.innerWidth;
    var bh = box.clientHeight || window.innerHeight;
    if (!(pw > 0) || !(ph > 0) || !(bw > 0) || !(bh > 0)) return;

    var s = Math.max(bw / pw, bh / ph);
    var dx = (bw - pw * s) / 2;
    var dy = (bh - ph * s) / 2;

    var h00 = H[0], h01 = H[1], h02 = H[2];
    var h10 = H[3], h11 = H[4], h12 = H[5];
    var h20 = H[6], h21 = H[7], h22 = H[8];

    // T(cover) * H
    var a00 = s * h00 + dx * h20, a01 = s * h01 + dx * h21, a02 = s * h02 + dx * h22;
    var a10 = s * h10 + dy * h20, a11 = s * h11 + dy * h21, a12 = s * h12 + dy * h22;

    var ov = state.ov;
    ov.style.width = Math.max(1, e.markerWidth || 1) + 'px';
    ov.style.height = Math.max(1, e.markerHeight || 1) + 'px';
    ov.style.transform = 'matrix3d(' +
      [a00, a10, 0, h20].join(',') + ',' +
      [a01, a11, 0, h21].join(',') + ',' +
      '0,0,1,0,' +
      [a02, a12, 0, h22].join(',') + ')';
    ov.style.display = 'block';
  }

  function stop() {
    var s = state;
    state = null;
    if (!s) return;
    try { if (s.ov) { s.ov.pause(); s.ov.removeAttribute('src'); s.ov.load(); s.ov.remove(); } } catch (e) {}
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
      camera: camera, container: container, raw: raw, compiled: [],
      tracker: null, ov: null, active: -1, locked: false, disposed: false
    };
    state = s;
    setErr(''); setBuffer('');
    var info = document.querySelector('.scan-ai-info');
    if (info) info.textContent = 'TraceAR 图像跟踪';
    setStatus('加载 TraceAR…'); setArStatus('');

    (async function () {
      var mods = await Promise.all([
        import('/next/tracear/index.js'),
        import('/next/tracear/compiler.js'),
      ]);
      var sdk = mods[0], compiler = mods[1];
      var compiled = [];
      for (var i = 0; i < raw.length; i++) {
        if (state !== s) return;
        var t = raw[i];
        setStatus('编译目标图 ' + (i + 1) + ' / ' + raw.length + '…');
        try {
          var res = await fetch(t.imageUrl + (t.imageUrl.indexOf('?') >= 0 ? '&' : '?') + 'w=1024', { credentials: 'same-origin' });
          if (!res.ok) continue;
          var c = await compiler.compileImage(await res.blob(), 512);
          if (c && c.data && c.data.length) {
            compiled.push({ target: t, data: c.data, aspect: c.width / Math.max(1, c.height) });
          }
        } catch (e) { console.warn('tracear target compile failed', t.id, e); }
      }
      if (state !== s) return;
      if (!compiled.length) throw new Error('没有可用的目标图');
      s.compiled = compiled;

      setStatus('启动摄像头…');
      var tracker = await sdk.Tracear.create({
        container: container,
        targets: compiled.map(function (c) { return c.data; }),
        targetWidthsMeters: compiled.map(function () { return 1; }),
        maxTracked: 1,
        lostAfterMisses: 12,
        videoConstraints: {
          facingMode: { ideal: 'environment' },
          width: { ideal: 1280 },
          height: { ideal: 720 }
        }
      });
      if (state !== s) { tracker.dispose(); return; }
      s.tracker = tracker;

      var ov = document.createElement('video');
      ov.loop = true;
      ov.muted = scanMuted;
      ov.playsInline = true;
      ov.setAttribute('playsinline', '');
      ov.preload = 'auto';
      ov.style.cssText = 'position:absolute;left:0;top:0;display:none;transform-origin:0 0;' +
        'object-fit:cover;pointer-events:none;z-index:2;background:#000';
      container.appendChild(ov);
      s.ov = ov;

      tracker.on('targetFound', function (e) {
        if (state !== s) return;
        var c = compiled[e.index];
        if (!c) return;
        s.active = e.index; s.locked = true;
        setStatus(c.target.title || '已识别');
        setArStatus('TraceAR · 已锁定');
        setErr('');
        if (ov.dataset.targetId !== c.target.id) {
          ov.dataset.targetId = c.target.id;
          ov.src = c.target.videoUrl;
          ov.muted = scanMuted;
          var p = ov.play();
          if (p && p.catch) p.catch(function () { ov.muted = true; ov.play().catch(function () {}); });
        } else {
          ov.play().catch(function () {});
        }
        // 第一帧可能还没 update，先把尺寸设成目标标记尺寸。
        ov.style.width = c.data ? '512px' : ov.style.width;
      });
      tracker.on('targetLost', function (e) {
        if (state !== s) return;
        if (s.active !== e.index) return;
        s.active = -1; s.locked = false;
        try { ov.pause(); } catch (err) {}
        ov.style.display = 'none';
        setStatus('将画面对准作品…');
        setArStatus('TraceAR · 目标丢失');
      });
      tracker.on('update', function (e) {
        if (state !== s) return;
        if (s.active < 0 || e.index !== s.active) return;
        applyOverlayQuad(e);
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
      window.addEventListener('resize', layoutCamera);
      compiled.forEach(function (c) { c.data = null; });
      setStatus('将画面对准作品…');
      setArStatus('TraceAR · 搜索中');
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
    if (state && state.ov) {
      state.ov.muted = scanMuted;
      if (scanMuted) state.ov.setAttribute('muted', '');
      else state.ov.removeAttribute('muted');
      if (!scanMuted) { try { state.ov.play(); } catch (e) {} }
    }
  };

  window.ARScanStop = stop;
  window.ARScanLocked = function () { return !!(state && state.locked); };
  window.ARScanHasTargets = function () { return !!(state && state.compiled && state.compiled.length); };
  window.__ARScanDebug = function () {
    if (!state || !state.tracker) return null;
    var v = state.tracker.video;
    var stream = v && v.srcObject;
    var t = stream && stream.getVideoTracks ? stream.getVideoTracks()[0] : null;
    return { locked: state.locked, active: state.active,
      video: [v && v.videoWidth, v && v.videoHeight],
      settings: t && t.getSettings ? t.getSettings() : null, label: t ? t.label : '',
      overlay: state.ov ? state.ov.style.transform : null };
  };

  window.addEventListener('pointerdown', function () {
    if (state && state.ov) state.ov.play().catch(function () {});
  }, { passive: true });
})();
