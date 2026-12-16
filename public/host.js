(() => {
  'use strict';

  const $ = (id) => document.getElementById(id);
  const qrImg = $('qrImg');
  const joinUrlBox = $('joinUrlBox');
  const ipSelect = $('ipSelect');
  const bridgeStatus = $('bridgeStatus');
  const playerCount = $('playerCount');
  const slotsGrid = $('slotsGrid');

  let meta = null;
  let players = [];

  function setQR(url) {
    joinUrlBox.textContent = url;
    qrImg.src = `/api/qr.svg?url=${encodeURIComponent(url)}&t=${Date.now()}`;
  }

  function renderMeta() {
    if (!meta) return;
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
      bridgeStatus.textContent = `PICO PARK Connected (${meta.tecoNative.discoveredHost || 'local'} • ${meta.tecoNative.readyCount} pad active)`;
    } else if (meta.virtualBridgeConnected) {
      bridgeStatus.className = 'bridge-status ok';
      bridgeStatus.textContent = 'PC Virtual Gamepad Bridge: Connected';
    } else {
      bridgeStatus.className = 'bridge-status';
      bridgeStatus.textContent = `Native TecoGamePad Ready (UDP ${meta.tecoNative?.udpHostPort || 61515} / TCP ${meta.tecoNative?.tcpHostPort || 61516}) — Open PICO PARK to connect!`;
    }
  }

  function renderSlots() {
    playerCount.textContent = `${players.length} / ${meta?.maxPlayers || 8}`;
    const bySlot = new Map(players.map((p) => [p.slot, p]));
    slotsGrid.innerHTML = '';

    for (let s = 1; s <= 8; s++) {
      const p = bySlot.get(s);
      const el = document.createElement('div');
      if (!p) {
        el.className = 'slot-item empty';
        el.textContent = `P${s} — Empty`;
        slotsGrid.appendChild(el);
        continue;
      }

      el.className = 'slot-item';
      const st = p.state || {};
      const keys = [
        ['▲', st.up], ['▼', st.down], ['◀', st.left], ['▶', st.right],
        ['A', st.a], ['B', st.b], ['START', st.start],
      ];
      const picoTag = p.picoConnected ? 'Connected' : 'Searching PICO PARK...';
      el.innerHTML = `
        <div class="slot-top">
          <span>P${p.slot} • ${picoTag}</span>
          <span class="slot-src">${p.deviceLabel || 'Web'} • ${(p.inputSource || 'touch').toUpperCase()}</span>
        </div>
        <div class="keys-row">
          ${keys.map(([l, on]) => `<span class="k ${on ? 'on' : ''}">${l}</span>`).join('')}
        </div>
      `;
      slotsGrid.appendChild(el);
    }
  }

  ipSelect.addEventListener('change', () => setQR(ipSelect.value));

  function connect() {
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const ws = new WebSocket(`${proto}//${window.location.host}/ws?role=host`);
    ws.addEventListener('message', (ev) => {
      let msg;
      try { msg = JSON.parse(ev.data); } catch { return; }
      if (msg.type === 'init') {
        meta = msg.meta;
        players = msg.players || [];
        renderMeta();
        renderSlots();
      } else if (msg.type === 'meta') {
        meta = msg.meta;
        renderMeta();
      } else if (msg.type === 'players') {
        players = msg.players || [];
        renderSlots();
      } else if (msg.type === 'input') {
        const p = players.find((x) => x.slot === msg.slot);
        if (p) {
          p.state = msg.state;
          p.inputSource = msg.src || p.inputSource;
          renderSlots();
        }
      }
    });
    ws.addEventListener('close', () => setTimeout(connect, 1500));
  }

  connect();
})();
