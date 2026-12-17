(() => {
  'use strict';

  const $ = (id) => document.getElementById(id);
  const qrImg = $('qrImg');
  const joinUrlBox = $('joinUrlBox');
  const copyUrlBtn = $('copyUrlBtn');
  const ipSelect = $('ipSelect');
  const bridgeStatus = $('bridgeStatus');
  const playerCount = $('playerCount');
  const slotsGrid = $('slotsGrid');
  const reserveBtns = $('reserveBtns');

  const RESERVE_KEY = 'tecoweb_reserved_slots';
  let meta = null;
  let players = [];
  let hostWs = null;
  let restoredReserve = false;

  function sendHostCmd(obj) {
    if (hostWs && hostWs.readyState === WebSocket.OPEN) {
      hostWs.send(JSON.stringify(obj));
    }
  }

  if (copyUrlBtn) {
    copyUrlBtn.addEventListener('click', async () => {
      const url = joinUrlBox.textContent.trim();
      if (!url || url === 'Loading...') return;
      try {
        await navigator.clipboard.writeText(url);
      } catch {
        const ta = document.createElement('textarea');
        ta.value = url;
        document.body.appendChild(ta);
        ta.select();
        try { document.execCommand('copy'); } catch {}
        ta.remove();
      }
      copyUrlBtn.textContent = 'Copied!';
      copyUrlBtn.classList.add('copied');
      setTimeout(() => {
        copyUrlBtn.textContent = 'Copy';
        copyUrlBtn.classList.remove('copied');
      }, 1400);
    });
  }

  if (reserveBtns) {
    reserveBtns.addEventListener('click', (e) => {
      const btn = e.target.closest('.res-btn');
      if (!btn) return;
      const count = Number(btn.dataset.count);
      if (!Number.isNaN(count)) {
        try { localStorage.setItem(RESERVE_KEY, String(count)); } catch {}
        sendHostCmd({ type: 'reserve', count });
      }
    });
  }

  function renderReserveBar() {
    if (!reserveBtns || !meta) return;
    const cur = Number(meta.reservedSlots || 0);
    reserveBtns.querySelectorAll('.res-btn').forEach((btn) => {
      btn.classList.toggle('active', Number(btn.dataset.count) === cur);
    });
  }

  function setQR(url) {
    joinUrlBox.textContent = url;
    qrImg.src = `/api/qr.svg?url=${encodeURIComponent(url)}&t=${Date.now()}`;
  }

  function renderMeta() {
    if (!meta) return;
    renderReserveBar();
    const prev = ipSelect.value;
    ipSelect.innerHTML = '';
    const urls = (meta.addresses && meta.addresses.length)
      ? meta.addresses.map((a) => ({ label: `${a.name} (${a.address})`, url: `http://${a.address}:${meta.port}/` }))
      : [{ label: 'localhost', url: `http://127.0.0.1:${meta.port}/` }];

    urls.forEach((u) => {
      const opt = document.createElement('option');
      opt.value = u.url;
      opt.textContent = u.label;
      ipSelect.appendChild(opt);
    });

    const selected = urls.some((u) => u.url === prev) ? prev : meta.controllerUrl;
    ipSelect.value = selected;
    setQR(selected);

    if (meta.tecoNative?.readyCount > 0) {
      bridgeStatus.className = 'bridge-status ok';
      bridgeStatus.textContent = `PICO PARK Connected (${meta.tecoNative.discoveredHost || 'local'} • ${meta.tecoNative.readyCount} slot active)`;
    } else if (meta.virtualBridgeConnected) {
      bridgeStatus.className = 'bridge-status ok';
      bridgeStatus.textContent = 'PC Virtual Gamepad Bridge: Connected';
    } else {
      bridgeStatus.className = 'bridge-status';
      bridgeStatus.textContent = `Native TecoGamePad Ready (UDP ${meta.tecoNative?.udpHostPort || 61515} / TCP ${meta.tecoNative?.tcpHostPort || 61516}) — Open PICO PARK to connect!`;
    }
  }

  const KEY_DEFS = [
    ['up', '▲'], ['down', '▼'], ['left', '◀'], ['right', '▶'],
    ['a', 'A'], ['b', 'B'], ['start', 'START'],
  ];

  function updateSlotKeysInPlace(slot, state, src) {
    const card = slotsGrid.querySelector(`.slot-item[data-slot="${slot}"]`);
    if (!card) return;
    const srcEl = card.querySelector('.slot-src');
    if (srcEl && src) {
      const dev = card.dataset.device || 'Web';
      srcEl.textContent = `${dev} • ${String(src).toUpperCase()}`;
    }
    for (const [k] of KEY_DEFS) {
      const badge = card.querySelector(`.k[data-k="${k}"]`);
      if (badge) badge.classList.toggle('on', Boolean(state && state[k]));
    }
  }

  function renderSlots() {
    const maxSlots = meta?.maxPlayers || 8;
    const reserved = Number(meta?.reservedSlots || 0);
    const poolReady = new Set(meta?.poolReadySlots || []);
    playerCount.textContent = `${players.length} / ${maxSlots}`;
    const bySlot = new Map(players.map((p) => [p.slot, p]));
    slotsGrid.innerHTML = '';

    for (let s = 1; s <= maxSlots; s++) {
      const p = bySlot.get(s);
      const el = document.createElement('div');
      if (!p) {
        if (s <= reserved) {
          el.className = 'slot-item reserved';
          const tag = poolReady.has(s) ? 'Holding' : 'Waiting game';
          el.innerHTML = `<strong>P${s} — Laptop</strong><span>Keyboard / USB • ${tag}</span>`;
        } else if (poolReady.has(s)) {
          el.className = 'slot-item placeholder';
          el.innerHTML = `<strong>P${s} — Hold Slot</strong><span>Silent placeholder</span>`;
        } else {
          el.className = 'slot-item empty';
          el.textContent = `P${s} — Empty`;
        }
        slotsGrid.appendChild(el);
        continue;
      }

      el.className = `slot-item${p.muted ? ' muted' : ''}`;
      el.dataset.slot = String(p.slot);
      el.dataset.device = p.deviceLabel || 'Web';

      const st = p.state || {};
      const picoTag = p.muted
        ? 'Muted'
        : p.picoConnected
          ? 'Connected'
          : 'Searching...';

      const top = document.createElement('div');
      top.className = 'slot-top';

      const leftInfo = document.createElement('span');
      leftInfo.className = `slot-badge${p.picoConnected && !p.muted ? ' ok' : ''}`;
      leftInfo.textContent = `P${p.slot} • ${picoTag}`;

      const srcSpan = document.createElement('span');
      srcSpan.className = 'slot-src';
      srcSpan.textContent = `${p.deviceLabel || 'Web'} • ${(p.inputSource || 'touch').toUpperCase()}`;

      top.append(leftInfo, srcSpan);

      const keysRow = document.createElement('div');
      keysRow.className = 'keys-row';
      for (const [k, label] of KEY_DEFS) {
        const badge = document.createElement('span');
        badge.className = `k${st[k] ? ' on' : ''}`;
        badge.dataset.k = k;
        badge.textContent = label;
        keysRow.appendChild(badge);
      }

      const controls = document.createElement('div');
      controls.className = 'slot-controls';

      const sel = document.createElement('select');
      sel.className = 'slot-select';
      sel.title = 'Pindah atau tukar slot pemain (Live Swap)';
      for (let target = 1; target <= maxSlots; target++) {
        const opt = document.createElement('option');
        opt.value = String(target);
        const occ = bySlot.get(target);
        if (target === p.slot) {
          opt.textContent = `Slot P${target}`;
        } else if (occ) {
          opt.textContent = `Swap ↔ P${target}`;
        } else {
          opt.textContent = `Move → P${target}`;
        }
        if (target === p.slot) opt.selected = true;
        sel.appendChild(opt);
      }
      sel.addEventListener('change', () => {
        const target = Number(sel.value);
        if (target && target !== p.slot) {
          sendHostCmd({ type: 'reassign', from: p.slot, to: target });
        }
      });

      const muteBtn = document.createElement('button');
      muteBtn.type = 'button';
      muteBtn.className = `slot-btn${p.muted ? ' active' : ''}`;
      muteBtn.textContent = p.muted ? 'Unmute' : 'Mute';
      muteBtn.title = p.muted ? 'Aktifkan kembali input ke PICO PARK' : 'Pause input HP sementara';
      muteBtn.addEventListener('click', () => {
        sendHostCmd({ type: 'mute', slot: p.slot, muted: !p.muted });
      });

      const kickBtn = document.createElement('button');
      kickBtn.type = 'button';
      kickBtn.className = 'slot-btn danger';
      kickBtn.textContent = 'Kick';
      kickBtn.title = 'Putuskan koneksi HP ini';
      kickBtn.addEventListener('click', () => {
        sendHostCmd({ type: 'kick', slot: p.slot });
      });

      controls.append(sel, muteBtn, kickBtn);
      el.append(top, keysRow, controls);
      slotsGrid.appendChild(el);
    }
  }

  ipSelect.addEventListener('change', () => setQR(ipSelect.value));

  function connect() {
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const ws = new WebSocket(`${proto}//${window.location.host}/ws?role=host`);
    hostWs = ws;
    ws.addEventListener('message', (ev) => {
      let msg;
      try { msg = JSON.parse(ev.data); } catch { return; }
      if (msg.type === 'init') {
        meta = msg.meta;
        players = msg.players || [];
        renderMeta();
        renderSlots();
        if (!restoredReserve) {
          restoredReserve = true;
          try {
            const saved = Number(localStorage.getItem(RESERVE_KEY));
            if (saved > 0 && saved <= 4 && Number(meta?.reservedSlots || 0) === 0) {
              sendHostCmd({ type: 'reserve', count: saved });
            }
          } catch {}
        }
      } else if (msg.type === 'meta') {
        meta = msg.meta;
        renderMeta();
        if (!document.activeElement || document.activeElement.tagName !== 'SELECT') {
          renderSlots();
        }
      } else if (msg.type === 'players') {
        players = msg.players || [];
        renderSlots();
      } else if (msg.type === 'input') {
        const p = players.find((x) => x.slot === msg.slot);
        if (p) {
          p.state = msg.state;
          p.inputSource = msg.src || p.inputSource;
          updateSlotKeysInPlace(msg.slot, msg.state, p.inputSource);
        }
      }
    });
    ws.addEventListener('close', () => {
      if (hostWs === ws) hostWs = null;
      setTimeout(connect, 1500);
    });
  }

  connect();
})();
