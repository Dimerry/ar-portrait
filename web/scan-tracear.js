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
    if (bh > bw) {
      // 手机竖屏：摄像头原始帧是横的，整层旋转 -90°，让背景、AR 平面和取景一致。
      m.style.width = bh + 'px';
      m.style.height = bw + 'px';
      m.style.transform = 'translate(-50%, -50%) rotate(-90deg)';
      m.dataset.rotated = '1';
    } else {
      m.style.width = bw + 'px';
      m.style.height = bh + 'px';
      m.style.transform = 'translate(-50%, -50%)';
      m.dataset.rotated = '0';
    }
  }

  function layout() {
    if (!state || !state.tracker || !state.tracker.video) return;
    var v = state.tracker.video;
    var box = state.media || state.container;
    var bw = box.clientWidth || window.innerWidth;
    var bh = box.clientHeight || window.innerHeight;
    // 摄像头铺满取景框（cover）；多出来的画面由投影矩阵按同一个 cover 变换裁掉，
    // 这样 AR 叠加和背景是同一个取景范围，不会只剩中间一条视频、周围全黑。
    Object.assign(v.style, {
      left: '0px', top: '0px', width: '100%', height: '100%',
      objectFit: 'cover', background: '#000'
    });
    if (state.renderer) {
      var c = state.renderer.domElement;
      Object.assign(c.style, { left: '0px', top: '0px', width: '100%', height: '100%' });
      state.renderer.setSize(bw, bh, false);
    }
    applyCoverProjection();
  }

  function applyCoverProjection() {
    if (!state || !state.tracker || !state.t3) return;
    var intr = state.tracker.intrinsics && state.tracker.intrinsics();
    if (!intr || !(intr.width > 0) || !(intr.height > 0)) return;
    var box = state.media || state.container;
    var bw = box.clientWidth || window.innerWidth;
    var bh = box.clientHeight || window.innerHeight;
    if (bw <= 0 || bh <= 0) return;
    var scale = Math.max(bw / intr.width, bh / intr.height);
    var dw = intr.width * scale;
    var dh = intr.height * scale;
    var dx = (bw - dw) / 2;
    var dy = (bh - dh) / 2;
    var near = 0.01, far = 100;
    var p = state.t3.camera.projectionMatrix.elements;
    p.fill(0);
    p[0] = 2 * intr.fx * scale / bw;
    p[5] = 2 * intr.fy * scale / bh;
    p[8] = 2 * dx / bw + 2 * intr.cx * scale / bw - 1;
    p[9] = 1 - 2 * dy / bh - 2 * intr.cy * scale / bh;
    p[10] = -(far + near) / (far - near);
    p[11] = -1;
    p[14] = -2 * far * near / (far - near);
    state.t3.camera.projectionMatrixInverse.copy(state.t3.camera.projectionMatrix).invert();
  }

  function applyCrop(markerAspect) {
    if (!state || !state.texture || !state.video) return;
    var v = state.video;
    var va = (v.videoWidth || 0) / Math.max(1, v.videoHeight || 1);
    var t = state.texture;
    t.wrapS = t.wrapT = 1001; // THREE.ClampToEdgeWrapping
    t.repeat.set(1, 1);
    t.offset.set(0, 0);
    if (va > 0 && markerAspect > 0) {
      if (va > markerAspect) {
        var rx = markerAspect / va;
        t.repeat.x = rx;
        t.offset.x = (1 - rx) / 2;
      } else if (va < markerAspect) {
        var ry = va / markerAspect;
        t.repeat.y = ry;
        t.offset.y = (1 - ry) / 2;
      }
    }
    t.needsUpdate = true;
  }

  function startLoop() {
    if (!state || state.raf) return;
    var tick = function () {
      if (!state) return;
      state.raf = requestAnimationFrame(tick);
      var now = performance.now();
      if (state.t3) {
        state.t3.update(now);
        applyCoverProjection();
      }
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
      video: null, videoCanvas: null, videoCtx: null, texture: null, material: null, anchors: [],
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
