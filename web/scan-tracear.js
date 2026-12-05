/* 网页版扫描：TraceAR 图像跟踪 + three.js 透视视频。
 *
 * 与旧的本地 ORB 版 scan.js 保持同一组 window.ARScan* 入口，Leptos 的
 * ScanOverlay 不需要知道底层引擎。目标图在浏览器内编译成 .tracear，
 * 不改变服务端目标库格式；摄像头由 TraceAR 自己管理。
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
  function stopStream(video) {
    try {
      var s = video && video.srcObject;
      if (s && s.getTracks) s.getTracks().forEach(function (t) { try { t.stop(); } catch (e) {} });
      if (video) video.srcObject = null;
    } catch (e) {}
  }
  function waitEvent(el, name) {
    return new Promise(function (resolve) {
      if (!el) return resolve();
      var done = false;
      function fin() { if (done) return; done = true; el.removeEventListener(name, fin); resolve(); }
      el.addEventListener(name, fin);
      setTimeout(fin, 2500);
    });
  }

  function updateMediaOrientation() {
    if (!state || !state.media || !state.container) return;
    var box = state.container;
    var bw = box.clientWidth || window.innerWidth;
    var bh = box.clientHeight || window.innerHeight;
    var m = state.media;
    // 摄像头原始方向就是对的；不再旋转。铺满交给底层背景视频，
    // 前台相机按 contain 显示真实比例。
    m.style.width = bw + 'px';
    m.style.height = bh + 'px';
    m.style.transform = 'translate(-50%, -50%)';
    m.dataset.rotated = '0';
  }

  function layout() {
    if (!state || !state.tracker || !state.tracker.video) return;
    var v = state.tracker.video;
    var box = state.media || state.container;
    var bw = box.clientWidth || window.innerWidth;
    var bh = box.clientHeight || window.innerHeight;
    var vw = v.videoWidth || 0, vh = v.videoHeight || 0;
    if (!vw || !vh) return;
    // 前台相机保持原始比例：contain，不裁切、不放大。
    var sc = Math.min(bw / vw, bh / vh);
    var w = Math.max(2, Math.round(vw * sc));
    var h = Math.max(2, Math.round(vh * sc));
    var left = Math.round((bw - w) / 2);
    var top = Math.round((bh - h) / 2);
    Object.assign(v.style, {
      left: left + 'px', top: top + 'px', width: w + 'px', height: h + 'px',
      objectFit: 'fill', background: '#000'
    });
    if (state.renderer) {
      var c = state.renderer.domElement;
      Object.assign(c.style, { left: left + 'px', top: top + 'px', width: w + 'px', height: h + 'px' });
      state.renderer.setSize(w, h, false);
    }
    // 背景视频负责填满环境；前景/画布只负责准确比例。
    if (state.bg) {
      Object.assign(state.bg.style, { left: '0px', top: '0px', width: '100%', height: '100%' });
    }
  }

  function startLoop() {
    if (!state || state.raf) return;
    var tick = function () {
      if (!state) return;
      state.raf = requestAnimationFrame(tick);
      var now = performance.now();
      if (state.t3) state.t3.update(now);
      if (state.renderer && state.scene && state.t3) {
        state.renderer.render(state.scene, state.t3.camera);
      }
    };
    state.raf = requestAnimationFrame(tick);
  }

  function stop() {
    var s = state;
    state = null;
    if (!s) return;
    try { cancelAnimationFrame(s.raf); } catch (e) {}
    try { if (s.bg) { s.bg.pause(); s.bg.srcObject = null; s.bg.remove(); } } catch (e) {}
    try { if (s.video) { s.video.pause(); s.video.removeAttribute('src'); s.video.load(); s.video.remove(); } } catch (e) {}
    try { if (s.texture) s.texture.dispose(); } catch (e) {}
    try { if (s.renderer) { s.renderer.dispose(); s.renderer.domElement.remove(); } } catch (e) {}
    try { if (s.tracker) s.tracker.dispose(); } catch (e) {}
    try { if (s.camera) s.camera.style.display = ''; } catch (e) {}
    try { if (s.container) s.container.replaceChildren(); } catch (e) {}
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
    // ScanOverlay 先开了一份摄像头；TraceAR 要自己接管，先停掉旧流，避免双占有。
    stopStream(camera);
    if (camera) camera.style.display = 'none';
    var s = {
      camera: camera, container: container, raw: raw, compiled: [],
      tracker: null, media: null, renderer: null, scene: null, t3: null,
      video: null, bg: null, videoCanvas: null, videoCtx: null, texture: null, material: null, anchors: [],
      active: -1, locked: false, raf: 0, disposed: false
    };
    state = s;
    setErr('');
    setBuffer('');
    var info = document.querySelector('.scan-ai-info');
    if (info) info.textContent = 'TraceAR 图像跟踪';
    setStatus('加载 TraceAR…');
    setArStatus('');

    (async function () {
      var mods = await Promise.all([
        import('/next/tracear/index.js'),
        import('/next/tracear/compiler.js'),
        import('three'),
        import('/next/tracear/three.js'),
      ]);
      var sdk = mods[0], compiler = mods[1], THREE = mods[2], adapter = mods[3];
      var compiled = [];
      for (var i = 0; i < raw.length; i++) {
        if (state !== s) return;
        var t = raw[i];
        setStatus('编译目标图 ' + (i + 1) + ' / ' + raw.length + '…');
        try {
          var res = await fetch(t.imageUrl + (t.imageUrl.indexOf('?') >= 0 ? '&' : '?') + 'w=1024', { credentials: 'same-origin' });
          if (!res.ok) continue;
          var blob = await res.blob();
          var c = await compiler.compileImage(blob, 512);
          if (c && c.data && c.data.length) {
            compiled.push({
              target: t, data: c.data,
              aspect: c.width / Math.max(1, c.height)
            });
          }
        } catch (e) {
          console.warn('tracear target compile failed', t.id, e);
        }
      }
      if (state !== s) return;
      if (!compiled.length) throw new Error('没有可用的目标图');

      s.compiled = compiled;
      setStatus('启动摄像头…');
      var media = document.createElement('div');
      media.style.cssText = 'position:absolute;left:50%;top:50%;transform-origin:50% 50%;overflow:hidden;background:#000';
      container.appendChild(media);
      s.media = media;
      updateMediaOrientation();
      var tracker = await sdk.Tracear.create({
        container: media,
        targets: compiled.map(function (c) { return c.data; }),
        targetWidthsMeters: compiled.map(function () { return 1; }),
        maxTracked: 1,
        lostAfterMisses: 12,
        videoConstraints: {
          facingMode: { ideal: 'environment' },
          // 手机竖屏取景：明确要 9:16，否则部分 Android Chrome 会给
          // 1280x720 的横屏流，再用 cover 铺满竖屏就会放大 3 倍多。
          width: { ideal: 720 },
          height: { ideal: 1280 },
          aspectRatio: { ideal: 9 / 16 }
        }
      });
      if (state !== s) { tracker.dispose(); return; }
      s.tracker = tracker;

      // 覆盖视频：一个元素，切目标时换 src；Three 纹理共用。
      var ov = document.createElement('video');
      ov.loop = true;
      ov.playsInline = true;
      ov.setAttribute('playsinline', '');
      ov.preload = 'auto';
      ov.style.cssText = 'position:absolute;width:2px;height:2px;left:-20px;top:-20px;opacity:0.01;pointer-events:none';
      media.appendChild(ov);
      s.video = ov;
      s.texture = new THREE.VideoTexture(ov);
      s.texture.colorSpace = THREE.SRGBColorSpace;
      s.material = new THREE.MeshBasicMaterial({ map: s.texture, transparent: true, toneMapped: false });

      var scene = new THREE.Scene();
      var t3 = new adapter.TracearThree(tracker);
      s.scene = scene;
      s.t3 = t3;
      compiled.forEach(function (c, idx) {
        var anchor = t3.anchor(idx);
        var mesh = new THREE.Mesh(new THREE.PlaneGeometry(1, 1 / Math.max(0.01, c.aspect)), s.material);
        anchor.add(mesh);
        scene.add(anchor);
        s.anchors[idx] = anchor;
      });

      tracker.on('targetFound', function (e) {
        if (state !== s) return;
        var c = compiled[e.index];
        if (!c) return;
        s.active = e.index;
        s.locked = true;
        setStatus(c.target.title || '已识别');
        setArStatus('TraceAR · 已锁定');
        setErr('');
        if (!ov.src || ov.dataset.targetId !== c.target.id) {
          ov.dataset.targetId = c.target.id;
          ov.src = c.target.videoUrl;
          ov.muted = scanMuted;
          var apply = function () {
            applyCrop(c.aspect);
          };
          ov.addEventListener('loadedmetadata', apply, { once: true });
          applyCrop(c.aspect);
          var p = ov.play();
          if (p && p.catch) p.catch(function () {
            ov.muted = true;
            ov.play().catch(function () {});
          });
        } else {
          ov.play().catch(function () {});
        }
      });
      tracker.on('targetLost', function (e) {
        if (state !== s) return;
        if (s.active !== e.index) return;
        s.active = -1;
        s.locked = false;
        try { ov.pause(); } catch (err) {}
        setStatus('将画面对准作品…');
        setArStatus('TraceAR · 目标丢失');
      });
      tracker.on('error', function (e) {
        if (state !== s) return;
        setErr('TraceAR：' + (e && e.message ? e.message : e));
      });

      s.anchors.forEach(function (a) { if (a) a.visible = false; });
      await tracker.start();
      if (state !== s) return;

      // 底层环境视频：用同一路相机的 cover 画面填满黑边，稍微压暗/模糊，
      // 不参与 AR 投影；AR 只使用上面的 contain 前景。
      try {
        var bg = document.createElement('video');
        bg.muted = true;
        bg.playsInline = true;
        bg.setAttribute('playsinline', '');
        bg.autoplay = true;
        bg.srcObject = tracker.video.srcObject;
        bg.style.cssText = 'position:absolute;left:0;top:0;width:100%;height:100%;object-fit:cover;' +
          'filter:blur(14px) brightness(.55);transform:scale(1.08);pointer-events:none;z-index:0';
        media.insertBefore(bg, media.firstChild);
        s.bg = bg;
        bg.play().catch(function () {});
      } catch (e) {}

      var renderer = new THREE.WebGLRenderer({ alpha: true, antialias: true });
      renderer.setPixelRatio(Math.min(2, window.devicePixelRatio || 1));
      renderer.domElement.style.position = 'absolute';
      renderer.domElement.style.pointerEvents = 'none';
      media.appendChild(renderer.domElement);
      s.renderer = renderer;

      // 目标数据已传入 worker，释放主线程的副本。
      compiled.forEach(function (c) { c.data = null; });
      layout();
      tracker.video.addEventListener('loadedmetadata', layout);
      tracker.video.addEventListener('resize', layout);
      window.addEventListener('resize', function () { updateMediaOrientation(); layout(); });
      window.addEventListener('orientationchange', function () { setTimeout(function () { updateMediaOrientation(); layout(); }, 250); });
      startLoop();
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
      if (!caps || caps.torch !== true) {
        setArStatus('当前设备不支持闪光灯');
        return false;
      }
      var p = track.applyConstraints({ advanced: [{ torch: !!on }] });
      if (p && p.catch) p.catch(function () { setArStatus('闪光灯切换失败'); });
      return true;
    } catch (e) {
      setArStatus('闪光灯切换失败');
      return false;
    }
  };

  window.ARScanSetMuted = function (muted) {
    scanMuted = !!muted;
    if (state && state.video) {
      state.video.muted = scanMuted;
      if (scanMuted) state.video.setAttribute('muted', '');
      else state.video.removeAttribute('muted');
      if (!scanMuted) { try { state.video.play(); } catch (e) {} }
    }
  };

  window.ARScanStop = stop;
  window.ARScanLocked = function () { return !!(state && state.locked); };
  window.__ARScanDebug = function () {
    if (!state || !state.tracker) return null;
    var m = state.tracker.poseAt(0, performance.now());
    var v = state.tracker.video;
    var stream = v && v.srcObject;
    var track = stream && stream.getVideoTracks ? stream.getVideoTracks()[0] : null;
    var settings = track && track.getSettings ? track.getSettings() : null;
    var label = track ? track.label : '';
    return { locked: state.locked, active: state.active, pose: m ? Array.from(m) : null,
      video: [v && v.videoWidth, v && v.videoHeight], settings: settings, label: label,
      intrinsics: state.tracker.intrinsics ? state.tracker.intrinsics() : null,
      canvas: state.renderer ? [state.renderer.domElement.width, state.renderer.domElement.height] : null };
  };
  window.ARScanHasTargets = function () { return !!(state && state.compiled && state.compiled.length); };

  window.addEventListener('pointerdown', function () {
    if (state && state.video) state.video.play().catch(function () {});
  }, { passive: true });
})();
