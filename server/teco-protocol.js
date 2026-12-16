import dgram from 'node:dgram';
import net from 'node:net';
import os from 'node:os';
import { EventEmitter } from 'node:events';

/**
 * Native TecoGamePad Protocol Implementation (decoded from TecoGamePad v1.02).
 *
 * Exact wire specification:
 *  - UDP_HOST_PORT  = 61515 (0xF04B)  — discovery Ping/reply & input packets
 *  - TCP_HOST_PORT  = 61516 (0xF04C)  — persistent session connection per gamepad
 *  - FORCE_SEND_SEC = 1.0s            — periodic keepalive resend interval
 *  - PACKET_TAG     = 0xABCD          — little-endian uint16 (CD AB)
 *
 *  1) Discovery Ping (16 bytes, PacketCommon):
 *     [0..3]   uint32 size     = 16 (0x10)
 *     [4..5]   uint16 bitArray = 0
 *     [6..7]   uint16 tag      = 0xABCD
 *     [8..9]   uint16 main     = 0 (PACKET_MAIN_COMMON)
 *     [10]     uint8  sub      = 0 (PACKET_SUB_PING)
 *     [11]     uint8  mask     = 0
 *     [12..13] int16  id       = 0
 *     [14..15] uint16 hash     = 0
 *
 *  2) Input Packet (20 bytes, PacketInput1):
 *     [0..3]   uint32 size     = 20 (0x14)
 *     [4..5]   uint16 bitArray = 0
 *     [6..7]   uint16 tag      = 0xABCD
 *     [8..9]   uint16 main     = 1 (VC_PACKET_MAIN)
 *     [10]     uint8  sub      = 0 (VC_PACKET_SUB_INPUT1)
 *     [11]     uint8  mask     = 0
 *     [12..13] uint16 id       = m_time (sequence counter, increments on button change)
 *     [14..15] uint16 hash     = 0
 *     [16..19] uint32 key      = button bitmask:
 *                                UP=0x01, DOWN=0x02, LEFT=0x04, RIGHT=0x08,
 *                                START=0x10, SELECT=0x20, A=0x40, B=0x80,
 *                                X=0x100, Y=0x200, L1=0x400, R1=0x800, L2=0x1000, R2=0x2000
 *     Sent 3x consecutively over UDP on every state change (and every 1.0s keepalive).
 */

export const TECO_UDP_HOST_PORT = 61515;
export const TECO_TCP_HOST_PORT = 61516;
export const TECO_PACKET_TAG = 0xabcd;
export const TECO_PACKET_MAIN_COMMON = 0;
export const TECO_PACKET_SUB_PING = 0;
export const TECO_VC_PACKET_MAIN = 1;
export const TECO_VC_PACKET_SUB_INPUT1 = 0;
export const TECO_FORCE_SEND_MS = 1000;
export const TECO_REDUNDANT_SENDS = 3;

export const PAD_BUTTON_BITS = {
  up: 1 << 0,      // 0x0001
  down: 1 << 1,    // 0x0002
  left: 1 << 2,    // 0x0004
  right: 1 << 3,   // 0x0008
  start: 1 << 4,   // 0x0010
  select: 1 << 5,  // 0x0020
  a: 1 << 6,       // 0x0040
  b: 1 << 7,       // 0x0080
  x: 1 << 8,       // 0x0100
  y: 1 << 9,       // 0x0200
  l1: 1 << 10,     // 0x0400
  r1: 1 << 11,     // 0x0800
  l2: 1 << 12,     // 0x1000
  r2: 1 << 13,     // 0x2000
};

export function encodePingPacket() {
  const buf = Buffer.alloc(16, 0);
  buf.writeUInt32LE(16, 0);
  buf.writeUInt16LE(0, 4);
  buf.writeUInt16LE(TECO_PACKET_TAG, 6);
  buf.writeUInt16LE(TECO_PACKET_MAIN_COMMON, 8);
  buf.writeUInt8(TECO_PACKET_SUB_PING, 10);
  buf.writeUInt8(0, 11);
  buf.writeInt16LE(0, 12);
  buf.writeUInt16LE(0, 14);
  return buf;
}

export function encodeKeyMask(state) {
  let key = 0;
  if (state.up) key |= PAD_BUTTON_BITS.up;
  if (state.down) key |= PAD_BUTTON_BITS.down;
  if (state.left) key |= PAD_BUTTON_BITS.left;
  if (state.right) key |= PAD_BUTTON_BITS.right;
  if (state.start) key |= PAD_BUTTON_BITS.start;
  if (state.select) key |= PAD_BUTTON_BITS.select;
  if (state.a) key |= PAD_BUTTON_BITS.a;
  if (state.b) key |= PAD_BUTTON_BITS.b;
  return key >>> 0;
}

export function encodeInputPacket(seqTime, keyMask) {
  const buf = Buffer.alloc(20, 0);
  buf.writeUInt32LE(20, 0);
  buf.writeUInt16LE(0, 4);
  buf.writeUInt16LE(TECO_PACKET_TAG, 6);
  buf.writeUInt16LE(TECO_VC_PACKET_MAIN, 8);
  buf.writeUInt8(TECO_VC_PACKET_SUB_INPUT1, 10);
  buf.writeUInt8(0, 11);
  buf.writeUInt16LE(seqTime & 0xffff, 12);
  buf.writeUInt16LE(0, 14);
  buf.writeUInt32LE(keyMask >>> 0, 16);
  return buf;
}

function getBroadcastTargets() {
  const targets = new Set(['127.0.0.1', '255.255.255.255']);
  const nets = os.networkInterfaces();
  for (const list of Object.values(nets)) {
    for (const info of list || []) {
      if (info.family === 'IPv4' && !info.internal && info.address && info.netmask) {
        const ipParts = info.address.split('.').map(Number);
        const maskParts = info.netmask.split('.').map(Number);
        const bcast = ipParts.map((v, i) => (v | (~maskParts[i] & 0xff))).join('.');
        targets.add(bcast);
        targets.add(info.address);
      }
    }
  }
  return Array.from(targets);
}

/**
 * Represents ONE virtual native TecoGamePad client (mirrors Unity InputClient.cs).
 * Each player slot gets its own TCP session (port 61516) and UDP sender (port 61515).
 * When PICO PARK runs on the same PC, slot N binds loopback 127.0.0.N (on Windows/Linux)
 * so PICO PARK sees 8 distinct client IPs cleanly.
 */
export class TecoNativeClient extends EventEmitter {
  constructor(slot, options = {}) {
    super();
    this.slot = slot;
    this.udpHostPort = options.udpHostPort ?? TECO_UDP_HOST_PORT;
    this.tcpHostPort = options.tcpHostPort ?? TECO_TCP_HOST_PORT;
    this.explicitHost = options.targetHost || null;

    this.phase = 'INIT'; // 'INIT' | 'DISCOVERING' | 'CONNECTING_TCP' | 'READY'
    this.hostAddress = null;
    this.hostUdpPort = this.udpHostPort;
    this.localBindAddress = null;

    this.udpDiscovery = null;
    this.udpSender = null;
    this.tcpSocket = null;

    this.seqTime = 0;
    this.currentKey = 0;
    this.packetsSent = 0;
    this.lastError = null;
    this.closed = false;

    this._pingTimer = null;
    this._keepaliveTimer = null;
    this._retryTimer = null;
  }

  start() {
    if (this.closed) return;
    this._resetSockets();
    this.phase = 'DISCOVERING';
    this.emit('status', this.getStatus());
    this._startDiscovery();
  }

  stop() {
    this.closed = true;
    this._resetSockets();
    this.phase = 'CLOSED';
  }

  _resetSockets() {
    if (this._pingTimer) { clearInterval(this._pingTimer); this._pingTimer = null; }
    if (this._keepaliveTimer) { clearInterval(this._keepaliveTimer); this._keepaliveTimer = null; }
    if (this._retryTimer) { clearTimeout(this._retryTimer); this._retryTimer = null; }

    if (this.udpDiscovery) {
      try { this.udpDiscovery.close(); } catch {}
      this.udpDiscovery = null;
    }
    if (this.udpSender) {
      try { this.udpSender.close(); } catch {}
      this.udpSender = null;
    }
    if (this.tcpSocket) {
      try { this.tcpSocket.destroy(); } catch {}
      this.tcpSocket = null;
    }
  }

  _scheduleRestart(delayMs = 1500) {
    if (this.closed) return;
    this._resetSockets();
    this.phase = 'DISCOVERING';
    this.emit('status', this.getStatus());
    this._retryTimer = setTimeout(() => this.start(), delayMs);
  }

  _startDiscovery() {
    if (this.closed) return;

    const sock = dgram.createSocket({ type: 'udp4', reuseAddr: true });
    this.udpDiscovery = sock;

    sock.on('error', (err) => {
      this.lastError = err.message;
    });

    sock.on('message', (_msg, rinfo) => {
      if (this.phase !== 'DISCOVERING' || this.closed) return;
      this.hostAddress = rinfo.address;
      this.hostUdpPort = rinfo.port || this.udpHostPort;
      if (this._pingTimer) {
        clearInterval(this._pingTimer);
        this._pingTimer = null;
      }
      this._connectTcpAndUdp();
    });

    sock.bind(0, () => {
      if (this.closed) return;
      try { sock.setBroadcast(true); } catch {}
      const ping = encodePingPacket();
      const sendPings = () => {
        if (this.phase !== 'DISCOVERING' || !this.udpDiscovery) return;
        const targets = this.explicitHost ? [this.explicitHost] : getBroadcastTargets();
        for (const target of targets) {
          try {
            sock.send(ping, this.udpHostPort, target);
          } catch {}
        }
      };
      sendPings();
      this._pingTimer = setInterval(sendPings, 500);
    });
  }

  _connectTcpAndUdp() {
    if (this.closed || !this.hostAddress) return;
    this.phase = 'CONNECTING_TCP';
    this.emit('status', this.getStatus());

    // When PICO PARK is local (127.0.0.1), bind slot N to 127.0.0.N so all 8 web players
    // appear to PICO PARK with unique source IP addresses (gracefully falls back if unsupported).
    const wantLoopbackAlias = this.hostAddress === '127.0.0.1' && this.slot >= 1 && this.slot <= 8;
    const preferredLocalIp = wantLoopbackAlias ? `127.0.0.${this.slot}` : undefined;

    const openTcp = (localAddress) => {
      if (this.closed) return;
      const tcpOpts = { host: this.hostAddress, port: this.tcpHostPort };
      if (localAddress) tcpOpts.localAddress = localAddress;

      const tcp = net.createConnection(tcpOpts);
      this.tcpSocket = tcp;
      tcp.setNoDelay(true);
      tcp.setKeepAlive(true, 5000);

      let connected = false;

      tcp.on('connect', () => {
        connected = true;
        const tcpLocal = tcp.localAddress && !tcp.localAddress.includes(':') ? tcp.localAddress : undefined;
        this.localBindAddress = tcpLocal || localAddress || null;
        this._openUdpSender(this.localBindAddress);
      });

      tcp.on('error', (err) => {
        this.lastError = err.message;
        // Fallback without loopback alias (e.g. macOS without 127.0.0.2 alias)
        if (!connected && localAddress) {
          try { tcp.destroy(); } catch {}
          openTcp(undefined);
          return;
        }
        this._scheduleRestart(1500);
      });

      tcp.on('close', () => {
        if (connected && !this.closed) {
          this._scheduleRestart(1500);
        }
      });

      // Match InputClient 10s connect timeout
      setTimeout(() => {
        if (!connected && this.tcpSocket === tcp && !this.closed) {
          try { tcp.destroy(); } catch {}
          this._scheduleRestart(1500);
        }
      }, 10000);
    };

    openTcp(preferredLocalIp);
  }

  _openUdpSender(localAddress) {
    if (this.closed) return;
    const sender = dgram.createSocket({ type: 'udp4', reuseAddr: true });
    this.udpSender = sender;

    sender.on('error', (err) => {
      this.lastError = err.message;
    });

    const onReady = () => {
      if (this.closed) return;
      this.phase = 'READY';
      this.lastError = null;
      this.emit('status', this.getStatus());

      // Send initial neutral state + start 1.0s FORCE_SEND_SEC keepalive loop
      this._transmitInput(this.currentKey, false);
      this._keepaliveTimer = setInterval(() => {
        if (this.phase === 'READY') {
          this._transmitInput(this.currentKey, false);
        }
      }, TECO_FORCE_SEND_MS);
    };

    if (localAddress) {
      sender.bind({ address: localAddress, port: 0 }, onReady);
    } else {
      sender.bind(0, onReady);
    }
  }

  updateState(state) {
    const nextKey = encodeKeyMask(state);
    if (nextKey === this.currentKey) return false;
    this.currentKey = nextKey;
    if (this.phase !== 'READY') return false;
    return this._transmitInput(nextKey, true);
  }

  _transmitInput(keyMask, incrementSeq) {
    if (this.phase !== 'READY' || !this.udpSender || !this.hostAddress) return false;
    if (incrementSeq) {
      this.seqTime = (this.seqTime + 1) & 0xffff;
    }
    const packet = encodeInputPacket(this.seqTime, keyMask);

    // Mirror original TecoGamePad triple-send over UDP for zero dropped button edges
    for (let i = 0; i < TECO_REDUNDANT_SENDS; i++) {
      this.udpSender.send(packet, this.hostUdpPort, this.hostAddress, (err) => {
        if (err) this.lastError = err.message;
      });
      if (this.hostUdpPort !== this.udpHostPort) {
        this.udpSender.send(packet, this.udpHostPort, this.hostAddress, (err) => {
          if (err) this.lastError = err.message;
        });
      }
      this.packetsSent++;
    }
    return true;
  }

  getStatus() {
    return {
      slot: this.slot,
      phase: this.phase,
      connected: this.phase === 'READY',
      hostAddress: this.hostAddress,
      hostUdpPort: this.hostUdpPort,
      tcpHostPort: this.tcpHostPort,
      localAddress: this.localBindAddress,
      packetsSent: this.packetsSent,
      lastError: this.lastError,
    };
  }
}

/**
 * Manages native TecoGamePad protocol sessions for up to 8 web players simultaneously.
 */
export class TecoProtocolManager extends EventEmitter {
  constructor(options = {}) {
    super();
    this.options = {
      enabled: options.enabled ?? true,
      targetHost: options.targetHost || null,
      udpHostPort: options.udpHostPort ?? TECO_UDP_HOST_PORT,
      tcpHostPort: options.tcpHostPort ?? TECO_TCP_HOST_PORT,
    };
    this.clients = new Map(); // slot -> TecoNativeClient
  }

  configure(newOpts = {}) {
    this.options = { ...this.options, ...newOpts };
    for (const [slot, client] of this.clients.entries()) {
      client.stop();
      if (this.options.enabled) {
        const fresh = this._createClient(slot);
        this.clients.set(slot, fresh);
        fresh.start();
      }
    }
    if (!this.options.enabled) {
      this.clients.clear();
    }
  }

  _createClient(slot) {
    const client = new TecoNativeClient(slot, this.options);
    client.on('status', (st) => this.emit('slotStatus', st));
    return client;
  }

  connectSlot(slot) {
    if (!this.options.enabled) return null;
    this.disconnectSlot(slot);
    const client = this._createClient(slot);
    this.clients.set(slot, client);
    client.start();
    return client;
  }

  disconnectSlot(slot) {
    const existing = this.clients.get(slot);
    if (existing) {
      existing.stop();
      this.clients.delete(slot);
    }
  }

  sendInput(slot, state) {
    const client = this.clients.get(slot);
    if (!client) return false;
    return client.updateState(state);
  }

  stopAll() {
    for (const client of this.clients.values()) {
      client.stop();
    }
    this.clients.clear();
  }

  getStatus() {
    const slots = {};
    let readyCount = 0;
    let discoveredHost = null;
    for (const [slot, client] of this.clients.entries()) {
      const st = client.getStatus();
      slots[slot] = st;
      if (st.connected) readyCount++;
      if (st.hostAddress && !discoveredHost) discoveredHost = st.hostAddress;
    }
    return {
      enabled: this.options.enabled,
      udpHostPort: this.options.udpHostPort,
      tcpHostPort: this.options.tcpHostPort,
      targetHost: this.options.targetHost,
      discoveredHost,
      readyCount,
      slots,
    };
  }
}
