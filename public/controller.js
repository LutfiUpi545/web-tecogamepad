(() => {
  'use strict';

  // Aggressive offline cache registration
  if ('serviceWorker' in navigator) {
    navigator.serviceWorker.register('./sw.js').catch(() => {});
  }

  // Persistent client identity (localStorage + cookie)
  const CLIENT_ID_KEY = 'tecogamepad_web_cid';
  let clientId = '';
  try {
    clientId = localStorage.getItem(CLIENT_ID_KEY) || '';
    if (!clientId) {
      clientId = 'tgp-' + Math.random().toString(36).slice(2, 10);
      localStorage.setItem(CLIENT_ID_KEY, clientId);
    }
    document.cookie = `tgp_cid=${encodeURIComponent(clientId)}; max-age=31536000; path=/; SameSite=Lax`;
  } catch {
    clientId = 'tgp-' + Math.random().toString(36).slice(2, 10);
  }

  const padRoot = document.getElementById('padRoot');
  const dpadGrid = document.getElementById('dpadGrid');
  const abGroup = document.getElementById('abGroup');
  const connStatusEl = document.getElementById('connStatus');

  const els = {
    up: document.getElementById('dirUp'),
    down: document.getElementById('dirDown'),
    left: document.getElementById('dirLeft'),
    right: document.getElementById('dirRight'),
    b: document.getElementById('btnB'),
    a: document.getElementById('btnA'),
    start: document.getElementById('btnStart'),
  };

  const empty = () => ({
    up: false,
    down: false,
    left: false,
    right: false,
    a: false,
    b: false,
    start: false,
  });

  const layers = {
    touch: empty(),
    kb: empty(),
    gamepad: empty(),
    webhid: empty(),
  };

  let lastSentKey = '';
  let lastSource = 'touch';
  let assignedSlot = null;
  let ws = null;
  let reconnectTimer = null;

  function mergedState() {
    const out = empty();
    for (const k of Object.keys(out)) {
      out[k] = Boolean(layers.touch[k] || layers.kb[k] || layers.gamepad[k] || layers.webhid[k]);
    }
    return out;
  }

  function renderAndSend(src) {
    if (src) lastSource = src;
    const s = mergedState();

    for (const k of Object.keys(els)) {
      els[k].classList.toggle('pressed', s[k]);
    }

    const key = `${+s.up}${+s.down}${+s.left}${+s.right}${+s.a}${+s.b}${+s.start}`;
    if (key === lastSentKey) return;
    lastSentKey = key;

    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: 'input', src: lastSource, s }));
    }
  }

  // Silently keep mobile screen awake & lock native Fullscreen Landscape on phones
  const isMobileDevice =
    /Android|iPhone|iPad|iPod|Mobile/i.test(navigator.userAgent || '') ||
    (window.matchMedia && window.matchMedia('(pointer: coarse)').matches);

  let wakeLock = null;
  async function keepAwake() {
    if (wakeLock || !('wakeLock' in navigator)) return;
    try {
      wakeLock = await navigator.wakeLock.request('screen');
      wakeLock.addEventListener('release', () => { wakeLock = null; });
    } catch {}
  }

  function ensureMobileLandscapeFullscreen() {
    if (!isMobileDevice) return;
    const docEl = document.documentElement;
    const isFs = Boolean(document.fullscreenElement || document.webkitFullscreenElement);

    const lockLandscape = () => {
      if (screen.orientation && typeof screen.orientation.lock === 'function') {
        screen.orientation.lock('landscape').catch(() => {});
      }
    };

    if (!isFs) {
      const req = docEl.requestFullscreen
        ? docEl.requestFullscreen({ navigationUI: 'hide' })
        : docEl.webkitRequestFullscreen
          ? docEl.webkitRequestFullscreen()
          : null;
      if (req && typeof req.then === 'function') {
        req.then(lockLandscape).catch(lockLandscape);
      } else {
        lockLandscape();
      }
    } else {
      lockLandscape();
    }
  }

  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible') keepAwake();
  });

  // Try locking landscape immediately when launched as installed PWA
  if (isMobileDevice && screen.orientation && typeof screen.orientation.lock === 'function') {
    screen.orientation.lock('landscape').catch(() => {});
  }

  function buzz(ms = 8) {
    if (navigator.vibrate) {
      try { navigator.vibrate(ms); } catch {}
    }
  }

  // ==================== 1. FORGIVING MUSCLE-MEMORY TOUCH ROUTER ====================
  // Tracks every active finger independently by pointerId with wide invisible margins
  // around D-Pad, B/A, and START so blind taps while looking at the laptop auto-correct!
  const pointers = new Map(); // pointerId -> { zone: 'dpad'|'ab'|'start', keys: Set<string> }

  function inExpandedRect(x, y, rect, padX, padY) {
    return (
      x >= rect.left - padX &&
      x <= rect.right + padX &&
      y >= rect.top - padY &&
      y <= rect.bottom + padY
    );
  }

  function resolveDpadKeys(x, y) {
    // 1. If finger is directly inside one of the 4 visual squares, emit that pure cardinal direction cleanly
    for (const dir of ['up', 'down', 'left', 'right']) {
      const dr = els[dir].getBoundingClientRect();
      if (x >= dr.left && x <= dr.right && y >= dr.top && y <= dr.bottom) {
        return [dir];
      }
    }

    // 2. Outside the visual squares (forgiving muscle-memory margin), snap cleanly by angle
    const r = dpadGrid.getBoundingClientRect();
    const cx = r.left + r.width / 2;
    const cy = r.top + r.height / 2;
    const dx = x - cx;
    const dy = y - cy;
    const dist = Math.hypot(dx, dy);

    const dead = r.width * 0.14;
    if (dist < dead) return [];

    // Wide +/-41 deg cardinal cones so blind left/right presses never trigger accidental diagonals
    const deg = (Math.atan2(dy, dx) * 180) / Math.PI;
    const out = [];
    if (deg >= -49 && deg <= 49) out.push('right');
    if (deg >= 131 || deg <= -131) out.push('left');
    if (deg >= 41 && deg <= 139) out.push('down');
    if (deg <= -41 && deg >= -139) out.push('up');
    return out;
  }

  function resolveAbKeys(x, y) {
    const rB = els.b.getBoundingClientRect();
    const rA = els.a.getBoundingClientRect();
    const midX = (rB.right + rA.left) / 2;
    // Split cleanly at exact midpoint between B and A; even off-edge taps snap cleanly!
    return [x < midX ? 'b' : 'a'];
  }

  function classifyStartZone(x, y) {
    const rStart = els.start.getBoundingClientRect();
    const rDpad = dpadGrid.getBoundingClientRect();
    const rAb = abGroup.getBoundingClientRect();

    // Generous forgiving margin around START, while guaranteeing no overlap with D-Pad or B/A
    const padX = Math.max(24, rStart.width * 0.22);
    const padY = Math.max(20, rStart.height * 0.45);
    if (inExpandedRect(x, y, rStart, padX, padY)) {
      return 'start';
    }

    // Generous forgiving margins around D-Pad (extends all the way to outer screen edge)
    const dpadPadX = Math.max(48, rDpad.width * 0.35);
    const dpadPadY = Math.max(48, rDpad.height * 0.35);
    const abPadX = Math.max(48, rAb.width * 0.35);
    const abPadY = Math.max(48, rAb.height * 0.35);

    const nearDpad = inExpandedRect(x, y, rDpad, dpadPadX, dpadPadY);
    const nearAb = inExpandedRect(x, y, rAb, abPadX, abPadY);

    if (nearDpad && !nearAb) return 'dpad';
    if (nearAb && !nearDpad) return 'ab';

    // Fallback when tapping anywhere in the generous outer whitespace: snap to whichever cluster is closer
    const dpadDist = Math.hypot(x - (rDpad.left + rDpad.width / 2), y - (rDpad.top + rDpad.height / 2));
    const abDist = Math.hypot(x - (rAb.left + rAb.width / 2), y - (rAb.top + rAb.height / 2));
    const startDist = Math.hypot(x - (rStart.left + rStart.width / 2), y - (rStart.top + rStart.height / 2));

    if (startDist < dpadDist * 0.65 && startDist < abDist * 0.65) return 'start';
    return dpadDist <= abDist ? 'dpad' : 'ab';
  }

  function recomputeTouchLayer() {
    const next = empty();
    for (const p of pointers.values()) {
      for (const k of p.keys) next[k] = true;
    }
    layers.touch = next;
    renderAndSend('touch');
  }

  function updatePointer(pointerId, x, y, isDown) {
    let entry = pointers.get(pointerId);
    if (!entry) {
      if (!isDown) return;
      const zone = classifyStartZone(x, y);
      entry = { zone, keys: [] };
      pointers.set(pointerId, entry);
      buzz(zone === 'dpad' ? 7 : 11);
    }

    if (entry.zone === 'dpad') {
      entry.keys = resolveDpadKeys(x, y);
    } else if (entry.zone === 'ab') {
      entry.keys = resolveAbKeys(x, y);
    } else if (entry.zone === 'start') {
      entry.keys = ['start'];
    }
    recomputeTouchLayer();
  }

  padRoot.addEventListener('pointerdown', (e) => {
    e.preventDefault();
    keepAwake();
    ensureMobileLandscapeFullscreen();
    try { padRoot.setPointerCapture(e.pointerId); } catch {}
    updatePointer(e.pointerId, e.clientX, e.clientY, true);
  });

  padRoot.addEventListener('pointermove', (e) => {
    if (!pointers.has(e.pointerId)) return;
    e.preventDefault();
    updatePointer(e.pointerId, e.clientX, e.clientY, false);
  });

  const releasePointer = (e) => {
    if (pointers.delete(e.pointerId)) {
      recomputeTouchLayer();
    }
  };
  padRoot.addEventListener('pointerup', releasePointer);
  padRoot.addEventListener('pointercancel', releasePointer);

  const resetPointersOnLayoutShift = () => {
    if (pointers.size > 0) {
      pointers.clear();
      recomputeTouchLayer();
    }
  };
  window.addEventListener('orientationchange', resetPointersOnLayoutShift);
  document.addEventListener('fullscreenchange', resetPointersOnLayoutShift);

  // iOS Safari ignores viewport user-scalable=no and CSS touch-action:none during 2-finger pinch-zoom
  // and rapid double-tap zoom; blocking gesture* and touch* defaults keeps full multi-touch pointer input intact.
  const isIOS = /iPad|iPhone|iPod/i.test(navigator.userAgent || '')
    || (navigator.platform === 'MacIntel' && navigator.maxTouchPoints > 1);
  let lastTouchEndAt = 0;

  const preventZoom = (e) => {
    e.preventDefault();
  };
  document.addEventListener('gesturestart', preventZoom, { passive: false });
  document.addEventListener('gesturechange', preventZoom, { passive: false });
  document.addEventListener('gestureend', preventZoom, { passive: false });
  document.addEventListener('touchstart', (e) => {
    if (isIOS || e.touches.length > 1) e.preventDefault();
  }, { passive: false });
  document.addEventListener('touchmove', preventZoom, { passive: false });
  document.addEventListener('touchend', (e) => {
    const now = Date.now();
    if (isIOS || now - lastTouchEndAt < 350) e.preventDefault();
    lastTouchEndAt = now;
  }, { passive: false });
  document.addEventListener('dblclick', preventZoom, { passive: false });
  document.addEventListener('contextmenu', preventZoom);

  // ==================== 2. AUTOMATIC KEYBOARD INPUT ====================
  const KEY_MAP = {
    ArrowUp: 'up',
    KeyW: 'up',
    ArrowDown: 'down',
    KeyS: 'down',
    ArrowLeft: 'left',
    KeyA: 'left',
    ArrowRight: 'right',
    KeyD: 'right',
    Space: 'a',
    KeyZ: 'a',
    KeyK: 'a',
    KeyX: 'b',
    KeyJ: 'b',
    ShiftLeft: 'b',
    ShiftRight: 'b',
    Backspace: 'b',
    Enter: 'start',
    Escape: 'start',
  };

  const heldKeys = new Set();

  function recomputeKeyboard() {
    const next = empty();
    for (const code of heldKeys) {
      const action = KEY_MAP[code];
      if (action) next[action] = true;
    }
    layers.kb = next;
    renderAndSend('keyboard');
  }

  window.addEventListener('keydown', (e) => {
    if (!KEY_MAP[e.code]) return;
    e.preventDefault();
    if (!heldKeys.has(e.code)) {
      heldKeys.add(e.code);
      recomputeKeyboard();
    }
  });

  window.addEventListener('keyup', (e) => {
    if (heldKeys.delete(e.code)) {
      recomputeKeyboard();
    }
  });

  window.addEventListener('blur', () => {
    if (heldKeys.size > 0) {
      heldKeys.clear();
      recomputeKeyboard();
    }
    if (pointers.size > 0) {
      pointers.clear();
      recomputeTouchLayer();
    }
  });

  // ==================== 3. AUTOMATIC HID / GAMEPAD INPUT ====================
  let gamepadWasActive = false;

  function pollGamepads() {
    const pads = navigator.getGamepads ? navigator.getGamepads() : [];
    const next = empty();
    let hasConnectedPad = false;
    const dead = 0.25;

    for (const pad of pads) {
      if (!pad || !pad.connected) continue;
      hasConnectedPad = true;
      const b = (i) => Boolean(pad.buttons[i]?.pressed);
      const ax = pad.axes[0] || 0;
      const ay = pad.axes[1] || 0;

      if (b(12) || ay < -dead) next.up = true;
      if (b(13) || ay > dead) next.down = true;
      if (b(14) || ax < -dead) next.left = true;
      if (b(15) || ax > dead) next.right = true;
      if (b(0)) next.a = true;
      if (b(1) || b(2)) next.b = true;
      if (b(9) || b(8)) next.start = true;
    }

    if (hasConnectedPad || gamepadWasActive) {
      const changed = Object.keys(next).some((k) => layers.gamepad[k] !== next[k]);
      gamepadWasActive = hasConnectedPad;
      if (changed) {
        layers.gamepad = next;
        renderAndSend('gamepad');
      }
    }

    requestAnimationFrame(pollGamepads);
  }
  requestAnimationFrame(pollGamepads);

  if ('hid' in navigator) {
    const attachHidDevice = async (dev) => {
      try {
        if (!dev.opened) await dev.open();
        dev.addEventListener('inputreport', (ev) => {
          const bytes = new Uint8Array(ev.data.buffer);
          if (bytes.length < 6) return;
          const next = empty();
          next.left = bytes[0] < 64;
          next.right = bytes[0] > 192;
          next.up = bytes[1] < 64;
          next.down = bytes[1] > 192;
          next.a = (bytes[5] & 0x21) !== 0;
          next.b = (bytes[5] & 0x42) !== 0;
          next.start = bytes.length > 6 ? (bytes[6] & 0x20) !== 0 : false;
          if (Object.keys(next).some((k) => layers.webhid[k] !== next[k])) {
            layers.webhid = next;
            renderAndSend('hid');
          }
        });
      } catch {}
    };
    navigator.hid.getDevices().then((list) => list.forEach(attachHidDevice)).catch(() => {});
    navigator.hid.addEventListener('connect', (e) => attachHidDevice(e.device));
  }

  // ==================== 4. AUTO-CONNECT TO PC HOST BRIDGE ====================
  function detectDevice() {
    const ua = navigator.userAgent || '';
    if (/iPhone/i.test(ua)) return 'iPhone';
    if (/iPad/i.test(ua)) return 'iPad';
    if (/Android/i.test(ua)) return 'Android';
    if (/Mac/i.test(ua)) return 'Mac';
    if (/Windows/i.test(ua)) return 'Windows';
    if (/Linux/i.test(ua)) return 'Linux';
    return 'Web';
  }

  let wasKicked = false;

  function connect() {
    if (reconnectTimer) {
      clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }
    wasKicked = false;

    const params = new URLSearchParams(window.location.search);
    const customWs = params.get('ws');
    const isStaticPages = window.location.hostname.endsWith('.github.io') && !customWs;
    if (isStaticPages) {
      connStatusEl.textContent = 'Connected';
      return;
    }

    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const url = customWs || `${proto}//${window.location.host}/ws?role=player`;
    connStatusEl.textContent = 'Connecting...';

    try {
      ws = new WebSocket(url);
    } catch {
      reconnectTimer = setTimeout(connect, 1500);
      return;
    }

    ws.addEventListener('open', () => {
      ws.send(JSON.stringify({
        type: 'hello',
        clientId,
        preferredSlot: assignedSlot,
        inputSource: lastSource,
        deviceLabel: detectDevice(),
      }));
    });

    ws.addEventListener('message', (ev) => {
      let msg;
      try { msg = JSON.parse(ev.data); } catch { return; }
      if (msg.type === 'assigned') {
        assignedSlot = msg.slot;
        connStatusEl.textContent = msg.picoConnected ? 'Connected' : 'Connecting...';
      } else if (msg.type === 'pico_status') {
        connStatusEl.textContent = msg.connected ? 'Connected' : 'Connecting...';
      } else if (msg.type === 'full') {
        connStatusEl.textContent = 'Full';
      } else if (msg.type === 'kicked') {
        wasKicked = true;
        assignedSlot = null;
        connStatusEl.textContent = 'Disconnected';
      }
    });

    ws.addEventListener('close', () => {
      if (wasKicked) {
        connStatusEl.textContent = 'Disconnected';
        return;
      }
      connStatusEl.textContent = 'Connecting...';
      reconnectTimer = setTimeout(connect, 1200);
    });
  }

  padRoot.addEventListener('pointerdown', () => {
    if (wasKicked) connect();
  }, { capture: true });

  connect();
})();
