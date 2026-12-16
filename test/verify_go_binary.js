import assert from 'node:assert/strict';
import net from 'node:net';
import dgram from 'node:dgram';
import { spawn } from 'node:child_process';

const BIN = './dist/TecoWebBridge-linux';
const TEST_PORT = 18775;

async function main() {
  // 1. Mock PICO PARK UDP + TCP Server
  const pings = [];
  const inputs = [];
  const tcpPeers = new Set();

  const mockTcp = net.createServer((sock) => {
    tcpPeers.add(sock.remoteAddress);
    sock.on('error', () => {});
  });
  const tcpPort = await new Promise((r) => mockTcp.listen(0, '127.0.0.1', () => r(mockTcp.address().port)));

  const mockUdp = dgram.createSocket('udp4');
  mockUdp.on('message', (msg, rinfo) => {
    const size = msg.readUInt32LE(0);
    const tag = msg.readUInt16LE(6);
    const mainCmd = msg.readUInt16LE(8);
    const subCmd = msg.readUInt8(10);
    if (size === 16 && tag === 0xabcd && mainCmd === 0 && subCmd === 0) {
      pings.push(msg.toString('hex'));
      mockUdp.send(msg, rinfo.port, rinfo.address);
    } else if (size === 20 && tag === 0xabcd && mainCmd === 1 && subCmd === 0) {
      inputs.push({ from: rinfo.address, seq: msg.readUInt16LE(12), key: msg.readUInt32LE(16) });
    }
  });
  const udpPort = await new Promise((r) => mockUdp.bind(0, '127.0.0.1', () => r(mockUdp.address().port)));

  // 2. Spawn standalone compiled Go binary
  const proc = spawn(BIN, [
    '-port', String(TEST_PORT),
    '-teco-udp', String(udpPort),
    '-teco-tcp', String(tcpPort),
    '-pico-host', '127.0.0.1',
    '-no-open',
  ], { stdio: ['ignore', 'pipe', 'pipe'] });

  let ready = false;
  for (let i = 0; i < 30; i++) {
    try {
      const res = await fetch(`http://127.0.0.1:${TEST_PORT}/api/info`);
      if (res.status === 200) { ready = true; break; }
    } catch {}
    await new Promise((r) => setTimeout(r, 100));
  }
  assert.ok(ready, 'Go TecoWebBridge binary failed to start');

  try {
    // Verify embedded HTML + offline QR SVG
    const html = await (await fetch(`http://127.0.0.1:${TEST_PORT}/`)).text();
    assert.ok(html.includes('id="dpadGrid"') && html.includes('id="btnStart"'));
    const qr = await (await fetch(`http://127.0.0.1:${TEST_PORT}/api/qr.svg?url=http://192.168.1.5:8765/`)).text();
    assert.ok(qr.startsWith('<svg') && qr.includes('M'));

    // Connect 2 web players
    const connectPlayer = (id) => new Promise((resolve, reject) => {
      const ws = new WebSocket(`ws://127.0.0.1:${TEST_PORT}/ws?role=player`);
      let slot = 0;
      ws.addEventListener('open', () => ws.send(JSON.stringify({ type: 'hello', clientId: id, deviceLabel: 'Phone' })));
      ws.addEventListener('message', (e) => {
        const m = JSON.parse(e.data);
        if (m.type === 'assigned') slot = m.slot;
        if (m.type === 'pico_status' && m.connected) resolve({ ws, slot });
      });
      ws.addEventListener('error', reject);
    });

    const [p1, p2] = await Promise.all([connectPlayer('go-p1'), connectPlayer('go-p2')]);
    await new Promise((r) => setTimeout(r, 50));
    assert.equal(p1.slot, 1);
    assert.equal(p2.slot, 2);
    assert.equal(pings[0], '100000000000cdab0000000000000000');
    assert.ok(tcpPeers.size >= 2, `Expected 2 unique loopback TCP peers, got: ${[...tcpPeers]}`);

    p1.ws.send(JSON.stringify({ type: 'input', src: 'touch', s: { up: false, down: false, left: false, right: true, a: true, b: false, start: false } }));
    p2.ws.send(JSON.stringify({ type: 'input', src: 'keyboard', s: { up: false, down: false, left: false, right: false, a: false, b: true, start: true } }));

    await new Promise((r) => setTimeout(r, 150));

    const p1In = inputs.filter((x) => x.key === 0x48);
    const p2In = inputs.filter((x) => x.key === 0x90);
    assert.equal(p1In.length, 3);
    assert.equal(p1In[0].seq, 1);
    assert.equal(p2In.length, 3);
    assert.equal(p2In[0].seq, 1);
    assert.notEqual(p1In[0].from, p2In[0].from);

    p1.ws.close();
    p2.ws.close();
    console.log('✅ Standalone Go TecoWebBridge binary verified end-to-end!');
    console.log(`   - Ping hex : ${pings[0]}`);
    console.log(`   - TCP peers: ${[...tcpPeers].join(', ')}`);
    console.log(`   - P1 input : key=0x48 seq=1 (x3) from ${p1In[0].from}`);
    console.log(`   - P2 input : key=0x90 seq=1 (x3) from ${p2In[0].from}`);
  } finally {
    proc.kill('SIGTERM');
    mockUdp.close();
    mockTcp.close();
  }
}

main().catch((err) => {
  console.error('❌ Go binary verification failed:', err);
  process.exit(1);
});
