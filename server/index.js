import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import net from 'node:net';
import { fileURLToPath } from 'node:url';
import { MiniWebSocketServer } from './ws-server.js';
import { generateQRSvg } from './qr.js';
import { TecoProtocolManager, TECO_UDP_HOST_PORT, TECO_TCP_HOST_PORT } from './teco-protocol.js';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PUBLIC_DIR = path.join(__dirname, '..', 'public');
const PORT = Number(process.env.PORT || 8765);
const BRIDGE_TCP_PORT = Number(process.env.BRIDGE_PORT || 8766);
const MAX_PLAYERS = 8;

const MIME_TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.ico': 'image/x-icon',
  '.webmanifest': 'application/manifest+json',
};

function getLocalIPv4Addresses() {
  const nets = os.networkInterfaces();
  const addrs = [];
  for (const [name, list] of Object.entries(nets)) {
    for (const info of list || []) {
      if (info.family === 'IPv4' && !info.internal) {
        addrs.push({ name, address: info.address });
      }
    }
  }
  addrs.sort((a, b) => {
    const score = (ip) => (ip.startsWith('192.168.') ? 0 : ip.startsWith('10.') ? 1 : 2);
    return score(a.address) - score(b.address);
  });
  return addrs;
}

const emptyState = () => ({
  up: false,
  down: false,
  left: false,
  right: false,
  a: false,
  b: false,
  start: false,
});

const players = new Map();
const hostClients = new Set();
const bridgeSockets = new Set();

// Native TecoGamePad protocol manager — ENABLED BY DEFAULT!
// Connects directly to PICO PARK's built-in UDP 61515 + TCP 61516 listener (zero drivers needed!)
const tecoManager = new TecoProtocolManager({
  enabled: true,
  targetHost: process.env.PICO_HOST || null,
  udpHostPort: Number(process.env.TECO_UDP_PORT || TECO_UDP_HOST_PORT),
  tcpHostPort: Number(process.env.TECO_TCP_PORT || TECO_TCP_HOST_PORT),
});

tecoManager.on('slotStatus', (st) => {
  const p = players.get(st.slot);
  if (p && p.ws && p.ws.readyState === 1) {
    p.picoConnected = st.connected;
    p.ws.send(JSON.stringify({
      type: 'pico_status',
      connected: st.connected,
      phase: st.phase,
    }));
  }
  broadcastToHosts({ type: 'meta', meta: getServerMeta() });
  broadcastToHosts({ type: 'players', players: serializePlayers() });
});

let activePort = PORT;
let activeBridgePort = BRIDGE_TCP_PORT;

function findFreeSlot(preferredSlot) {
  if (preferredSlot >= 1 && preferredSlot <= MAX_PLAYERS && !players.has(preferredSlot)) {
    return preferredSlot;
  }
  for (let s = 1; s <= MAX_PLAYERS; s++) {
    if (!players.has(s)) return s;
  }
  return null;
}

function serializePlayers() {
  const list = [];
  for (let s = 1; s <= MAX_PLAYERS; s++) {
    const p = players.get(s);
    if (p) {
      const tecoSt = tecoManager.clients.get(s)?.getStatus();
      list.push({
        slot: s,
        id: p.id,
        inputSource: p.inputSource,
        deviceLabel: p.deviceLabel,
        muted: Boolean(p.muted),
        picoConnected: Boolean(tecoSt?.connected),
        picoPhase: tecoSt?.phase || 'OFF',
        state: p.state,
        connectedAt: p.connectedAt,
      });
    }
  }
  return list;
}

function broadcastToHosts(msg) {
  const raw = JSON.stringify(msg);
  for (const h of hostClients) {
    if (h.readyState === 1) h.send(raw);
  }
}

function forwardToVirtualBridge(eventObj) {
  if (bridgeSockets.size === 0) return;
  const line = JSON.stringify(eventObj) + '\n';
  for (const sock of bridgeSockets) {
    if (!sock.destroyed && sock.writable) {
      sock.write(line);
    }
  }
}

function getServerMeta() {
  const ips = getLocalIPv4Addresses();
  const primaryIp = ips[0]?.address || '127.0.0.1';
  const controllerUrl = `http://${primaryIp}:${activePort}/`;
  return {
    port: activePort,
    bridgeTcpPort: activeBridgePort,
    primaryIp,
    addresses: ips,
    controllerUrl,
    hostUrl: `http://127.0.0.1:${activePort}/host`,
    maxPlayers: MAX_PLAYERS,
    virtualBridgeConnected: bridgeSockets.size > 0,
    tecoNative: tecoManager.getStatus(),
  };
}

// Optional TCP server for PC Virtual Gamepad Bridge (ViGEmBus / uinput)
const bridgeTcpServer = net.createServer((socket) => {
  socket.setNoDelay(true);
  bridgeSockets.add(socket);
  broadcastToHosts({ type: 'meta', meta: getServerMeta() });

  for (const [slot, p] of players.entries()) {
    socket.write(JSON.stringify({ type: 'connect', slot }) + '\n');
    socket.write(JSON.stringify({ type: 'input', slot, state: p.state }) + '\n');
  }

  socket.on('close', () => {
    bridgeSockets.delete(socket);
    broadcastToHosts({ type: 'meta', meta: getServerMeta() });
  });
  socket.on('error', () => {
    bridgeSockets.delete(socket);
  });
});

const httpServer = http.createServer((req, res) => {
  const reqUrl = new URL(req.url || '/', `http://${req.headers.host || 'localhost'}`);
  let pathname = reqUrl.pathname;

  if (pathname === '/api/info') {
    res.writeHead(200, { 'Content-Type': 'application/json; charset=utf-8', 'Cache-Control': 'no-store' });
    res.end(JSON.stringify({ meta: getServerMeta(), players: serializePlayers() }));
    return;
  }

  if (pathname === '/api/qr.svg') {
    const customTarget = reqUrl.searchParams.get('url');
    const target = customTarget || getServerMeta().controllerUrl;
    try {
      const svg = generateQRSvg(target, { fg: '#111111', bg: '#FFFFFF', quietZone: 3 });
      res.writeHead(200, { 'Content-Type': 'image/svg+xml', 'Cache-Control': 'no-store' });
      res.end(svg);
    } catch (err) {
      res.writeHead(400, { 'Content-Type': 'text/plain' });
      res.end(err.message);
    }
    return;
  }

  if (pathname === '/api/teco-config' && req.method === 'POST') {
    let body = '';
    req.on('data', (c) => { body += c; });
    req.on('end', () => {
      try {
        const cfg = JSON.parse(body);
        tecoManager.configure(cfg);
        broadcastToHosts({ type: 'meta', meta: getServerMeta() });
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ ok: true, status: tecoManager.getStatus() }));
      } catch (err) {
        res.writeHead(400, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ ok: false, error: err.message }));
      }
    });
    return;
  }

  if (pathname === '/' || pathname === '') pathname = '/index.html';
  if (pathname === '/host' || pathname === '/host/') pathname = '/host.html';

  const safePath = path.normalize(pathname).replace(/^(\.\.[/\\])+/, '');
  const fullPath = path.join(PUBLIC_DIR, safePath);

  if (!fullPath.startsWith(PUBLIC_DIR) || !fs.existsSync(fullPath) || fs.statSync(fullPath).isDirectory()) {
    res.writeHead(404, { 'Content-Type': 'text/plain; charset=utf-8' });
    res.end('Not found');
    return;
  }

  const ext = path.extname(fullPath).toLowerCase();
  const mime = MIME_TYPES[ext] || 'application/octet-stream';
  const cacheHeader = safePath === '/sw.js' ? 'no-cache' : 'public, max-age=2592000';

  res.writeHead(200, {
    'Content-Type': mime,
    'Cache-Control': cacheHeader,
  });
  fs.createReadStream(fullPath).pipe(res);
});

const wss = new MiniWebSocketServer(httpServer, { path: '/ws' });

function findPlayerSlotByWs(targetWs) {
  for (const [slot, p] of players.entries()) {
    if (p.ws === targetWs) return slot;
  }
  return null;
}

wss.on('connection', (ws, req) => {
  const url = new URL(req.url || '/ws', 'http://localhost');
  const role = url.searchParams.get('role') || 'player';

  if (role === 'host') {
    hostClients.add(ws);
    ws.send(JSON.stringify({
      type: 'init',
      meta: getServerMeta(),
      players: serializePlayers(),
    }));

    ws.on('message', (raw) => {
      try {
        const msg = JSON.parse(raw);
        if (msg.type === 'kick' && players.has(msg.slot)) {
          const p = players.get(msg.slot);
          tecoManager.sendInput(msg.slot, emptyState());
          try { p.ws.send(JSON.stringify({ type: 'kicked' })); } catch {}
          p.ws.close(1000);
        } else if (msg.type === 'mute' && players.has(msg.slot)) {
          const p = players.get(msg.slot);
          p.muted = Boolean(msg.muted);
          tecoManager.sendInput(msg.slot, p.muted ? emptyState() : p.state);
          forwardToVirtualBridge({ type: 'input', slot: msg.slot, state: p.muted ? emptyState() : p.state });
          broadcastToHosts({ type: 'players', players: serializePlayers() });
        } else if (msg.type === 'reassign') {
          const from = Number(msg.from);
          const to = Number(msg.to);
          if (from === to || from < 1 || from > MAX_PLAYERS || to < 1 || to > MAX_PLAYERS) return;
          if (!players.has(from)) return;

          if (players.has(to)) {
            // Live swap: keep existing Teco slots alive and swap phone records between them
            const pa = players.get(from);
            const pb = players.get(to);
            pa.slot = to;
            pb.slot = from;
            players.set(to, pa);
            players.set(from, pb);

            const stA = tecoManager.clients.get(to)?.getStatus();
            const stB = tecoManager.clients.get(from)?.getStatus();
            tecoManager.sendInput(to, pa.muted ? emptyState() : pa.state);
            tecoManager.sendInput(from, pb.muted ? emptyState() : pb.state);
            try { pa.ws.send(JSON.stringify({ type: 'assigned', slot: to, picoConnected: Boolean(stA?.connected) })); } catch {}
            try { pb.ws.send(JSON.stringify({ type: 'assigned', slot: from, picoConnected: Boolean(stB?.connected) })); } catch {}
          } else {
            // Move to empty slot
            const pa = players.get(from);
            players.delete(from);
            tecoManager.sendInput(from, emptyState());
            tecoManager.disconnectSlot(from);
            forwardToVirtualBridge({ type: 'disconnect', slot: from });

            pa.slot = to;
            players.set(to, pa);
            const tecoClient = tecoManager.connectSlot(to);
            forwardToVirtualBridge({ type: 'connect', slot: to });
            try {
              pa.ws.send(JSON.stringify({
                type: 'assigned',
                slot: to,
                picoConnected: Boolean(tecoClient?.phase === 'READY'),
              }));
            } catch {}
          }
          broadcastToHosts({ type: 'players', players: serializePlayers() });
          broadcastToHosts({ type: 'meta', meta: getServerMeta() });
        }
      } catch {}
    });

    ws.on('close', () => hostClients.delete(ws));
    return;
  }

  // Player controller connection
  ws.on('message', (raw) => {
    let msg;
    try { msg = JSON.parse(raw); } catch { return; }

    if (msg.type === 'hello') {
      const existing = findPlayerSlotByWs(ws);
      const slot = existing || findFreeSlot(Number(msg.preferredSlot));
      if (!slot) {
        ws.send(JSON.stringify({ type: 'full', maxPlayers: MAX_PLAYERS }));
        ws.close(1000);
        return;
      }

      if (!existing) {
        const record = {
          slot,
          id: msg.clientId || `p${slot}`,
          inputSource: msg.inputSource || 'touch',
          deviceLabel: String(msg.deviceLabel || 'Web').slice(0, 32),
          muted: false,
          picoConnected: false,
          state: emptyState(),
          connectedAt: Date.now(),
          ws,
        };
        players.set(slot, record);

        // Start native TecoGamePad client session directly to PICO PARK (UDP 61515 + TCP 61516)!
        const tecoClient = tecoManager.connectSlot(slot);

        ws.send(JSON.stringify({
          type: 'assigned',
          slot,
          picoConnected: Boolean(tecoClient?.phase === 'READY'),
        }));
        forwardToVirtualBridge({ type: 'connect', slot });
        broadcastToHosts({ type: 'players', players: serializePlayers() });
      }
      return;
    }

    const playerSlot = findPlayerSlotByWs(ws);
    if (!playerSlot || !players.has(playerSlot)) return;
    const p = players.get(playerSlot);

    if (msg.type === 'input') {
      const st = {
        up: Boolean(msg.s?.up),
        down: Boolean(msg.s?.down),
        left: Boolean(msg.s?.left),
        right: Boolean(msg.s?.right),
        a: Boolean(msg.s?.a),
        b: Boolean(msg.s?.b),
        start: Boolean(msg.s?.start),
      };
      p.state = st;
      if (msg.src) p.inputSource = String(msg.src);

      if (!p.muted) {
        // Forward natively to PICO PARK via exact TecoGamePad protocol (UDP 61515, 3x redundant)
        tecoManager.sendInput(playerSlot, st);
        forwardToVirtualBridge({ type: 'input', slot: playerSlot, state: st });
      }

      broadcastToHosts({
        type: 'input',
        slot: playerSlot,
        src: p.inputSource,
        state: st,
      });
    }
  });

  ws.on('close', () => {
    const playerSlot = findPlayerSlotByWs(ws);
    if (playerSlot && players.get(playerSlot)?.ws === ws) {
      tecoManager.sendInput(playerSlot, emptyState());
      players.delete(playerSlot);
      tecoManager.disconnectSlot(playerSlot);
      forwardToVirtualBridge({ type: 'disconnect', slot: playerSlot });
      broadcastToHosts({ type: 'players', players: serializePlayers() });
    }
  });
});

export function startServer(port = PORT, bridgePort = BRIDGE_TCP_PORT, tecoOpts = null) {
  activePort = port;
  activeBridgePort = bridgePort;
  if (tecoOpts) {
    tecoManager.configure(tecoOpts);
  }
  return new Promise((resolve) => {
    bridgeTcpServer.listen(bridgePort, '127.0.0.1', () => {
      httpServer.listen(port, '0.0.0.0', () => {
        const meta = getServerMeta();
        console.log('\n=======================================================');
        console.log('  TecoGamePad Web — Native PICO PARK Protocol Bridge');
        console.log('=======================================================');
        console.log(`  Host QR Page   : ${meta.hostUrl}`);
        console.log(`  Gamepad URL    : ${meta.controllerUrl}`);
        if (meta.addresses.length > 1) {
          for (const a of meta.addresses) {
            console.log(`    - http://${a.address}:${port}/ (${a.name})`);
          }
        }
        console.log(`  Native Teco    : UDP ${meta.tecoNative.udpHostPort} + TCP ${meta.tecoNative.tcpHostPort} (Auto-Discovery)`);
        console.log('=======================================================\n');
        resolve({ httpServer, bridgeTcpServer, tecoManager, meta });
      });
    });
  });
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  startServer();
}
