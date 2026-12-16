import assert from 'node:assert/strict';
import net from 'node:net';
import dgram from 'node:dgram';
import { startServer } from '../server/index.js';
import { PAD_BUTTON_BITS, TECO_PACKET_TAG } from '../server/teco-protocol.js';

const TEST_HTTP_PORT = 18765;
const TEST_BRIDGE_PORT = 18766;

async function runTests() {
  // 0. Spin up a Mock PICO PARK Server (UDP Ping/Input + TCP Session Listener)
  const receivedPings = [];
  const receivedInputs = [];
  const tcpPeers = new Set();

  const mockPicoTcp = net.createServer((sock) => {
    tcpPeers.add(sock.remoteAddress);
    sock.on('error', () => {});
  });
  const mockTcpPort = await new Promise((resolve) => {
    mockPicoTcp.listen(0, '127.0.0.1', () => resolve(mockPicoTcp.address().port));
  });

  const mockPicoUdp = dgram.createSocket('udp4');
  mockPicoUdp.on('message', (msg, rinfo) => {
    const size = msg.readUInt32LE(0);
    const tag = msg.readUInt16LE(6);
    const main = msg.readUInt16LE(8);
    const sub = msg.readUInt8(10);

    if (size === 16 && tag === TECO_PACKET_TAG && main === 0 && sub === 0) {
      receivedPings.push({ from: rinfo.address, port: rinfo.port, hex: msg.toString('hex') });
      // Reply to Ping just like PICO PARK so InputClient discovers host endpoint
      mockPicoUdp.send(msg, rinfo.port, rinfo.address);
    } else if (size === 20 && tag === TECO_PACKET_TAG && main === 1 && sub === 0) {
      const seq = msg.readUInt16LE(12);
      const key = msg.readUInt32LE(16);
      receivedInputs.push({ from: rinfo.address, port: rinfo.port, seq, key, raw: msg });
    }
  });
  const mockUdpPort = await new Promise((resolve) => {
    mockPicoUdp.bind(0, '127.0.0.1', () => resolve(mockPicoUdp.address().port));
  });

  const { httpServer, bridgeTcpServer, tecoManager } = await startServer(
    TEST_HTTP_PORT,
    TEST_BRIDGE_PORT,
    {
      enabled: true,
      targetHost: '127.0.0.1',
      udpHostPort: mockUdpPort,
      tcpHostPort: mockTcpPort,
    }
  );

  try {
    // 1. Verify plain original TecoGamePad HTML + offline QR SVG
    const homeRes = await fetch(`http://127.0.0.1:${TEST_HTTP_PORT}/`);
    assert.equal(homeRes.status, 200);
    const homeHtml = await homeRes.text();
    assert.ok(
      homeHtml.includes('id="dpadGrid"') &&
      homeHtml.includes('id="btnA"') &&
      homeHtml.includes('id="btnB"') &&
      homeHtml.includes('id="btnStart"')
    );

    const qrRes = await fetch(`http://127.0.0.1:${TEST_HTTP_PORT}/api/qr.svg?url=${encodeURIComponent('http://192.168.1.42:8765/')}`);
    assert.equal(qrRes.status, 200);
    const qrSvg = await qrRes.text();
    assert.ok(qrSvg.startsWith('<svg') && qrSvg.includes('<path d="M'));

    // 2. Connect 2 simultaneous Web Players (P1 + P2) and wait for native PICO PARK handshake
    const connectPlayer = (clientId, deviceLabel) => new Promise((resolve, reject) => {
      const ws = new WebSocket(`ws://127.0.0.1:${TEST_HTTP_PORT}/ws?role=player`);
      let slot = null;
      ws.addEventListener('open', () => {
        ws.send(JSON.stringify({ type: 'hello', clientId, inputSource: 'touch', deviceLabel }));
      });
      ws.addEventListener('message', (ev) => {
        const m = JSON.parse(ev.data);
        if (m.type === 'assigned') slot = m.slot;
        if (m.type === 'pico_status' && m.connected) {
          resolve({ ws, slot });
        }
      });
      ws.addEventListener('error', reject);
    });

    const [p1, p2] = await Promise.all([
      connectPlayer('web-p1', 'Android'),
      connectPlayer('web-p2', 'iPhone'),
    ]);

    assert.equal(p1.slot, 1);
    assert.equal(p2.slot, 2);

    // Verify 16-byte Ping discovery packets matched exact byte layout
    assert.ok(receivedPings.length >= 2, 'Both players must send 16-byte 0xABCD Ping');
    assert.equal(receivedPings[0].hex, '100000000000cdab0000000000000000');

    // Verify both players opened distinct TCP sessions (127.0.0.1 & 127.0.0.2 on Linux/Windows)
    assert.ok(tcpPeers.size >= 2, `Expected 2 unique loopback peers, got: ${[...tcpPeers].join(', ')}`);

    // 3. Send inputs from P1 (RIGHT + A) and P2 (START + B)
    p1.ws.send(JSON.stringify({
      type: 'input',
      src: 'keyboard',
      s: { up: false, down: false, left: false, right: true, a: true, b: false, start: false },
    }));
    p2.ws.send(JSON.stringify({
      type: 'input',
      src: 'gamepad',
      s: { up: false, down: false, left: false, right: false, a: false, b: true, start: true },
    }));

    await new Promise((r) => setTimeout(r, 150));

    const expectedP1Key = PAD_BUTTON_BITS.right | PAD_BUTTON_BITS.a; // 0x08 | 0x40 = 0x48
    const expectedP2Key = PAD_BUTTON_BITS.start | PAD_BUTTON_BITS.b; // 0x10 | 0x80 = 0x90

    const p1Packets = receivedInputs.filter((pkt) => pkt.key === expectedP1Key);
    const p2Packets = receivedInputs.filter((pkt) => pkt.key === expectedP2Key);

    assert.equal(p1Packets.length, 3, 'P1 input must be triple-sent (3 redundant UDP packets)');
    assert.equal(p1Packets[0].seq, 1, 'P1 m_time sequence counter must increment to 1');
    assert.equal(p2Packets.length, 3, 'P2 input must be triple-sent (3 redundant UDP packets)');
    assert.equal(p2Packets[0].seq, 1, 'P2 m_time sequence counter must increment to 1');
    assert.notEqual(p1Packets[0].from, p2Packets[0].from, 'P1 and P2 must originate from distinct client IPs');

    p1.ws.close();
    p2.ws.close();
    console.log('✅ Native TecoGamePad protocol verified byte-for-byte across 2 simultaneous web players!');
    console.log(`   - Ping hex : ${receivedPings[0].hex}`);
    console.log(`   - TCP peers: ${[...tcpPeers].join(', ')}`);
    console.log(`   - P1 input : key=0x${p1Packets[0].key.toString(16)} seq=${p1Packets[0].seq} (x${p1Packets.length}) from ${p1Packets[0].from}`);
    console.log(`   - P2 input : key=0x${p2Packets[0].key.toString(16)} seq=${p2Packets[0].seq} (x${p2Packets.length}) from ${p2Packets[0].from}`);
  } finally {
    tecoManager.stopAll();
    mockPicoUdp.close();
    mockPicoTcp.close();
    httpServer.close();
    bridgeTcpServer.close();
    process.exit(0);
  }
}

runTests().catch((err) => {
  console.error('❌ Test failed:', err);
  process.exit(1);
});
