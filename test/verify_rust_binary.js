import assert from 'node:assert/strict';
import net from 'node:net';
import dgram from 'node:dgram';
import { spawn } from 'node:child_process';

const BIN = './dist/TecoWebBridge-rust-linux';
const TEST_PORT = 18785;

async function main() {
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

  const proc = spawn(BIN, [
    '--port', String(TEST_PORT),
    '--teco-udp', String(udpPort),
    '--teco-tcp', String(tcpPort),
    '--pico-host', '127.0.0.1',
    '--no-open',
  ], { stdio: ['ignore', 'pipe', 'pipe'] });

  let ready = false;
  for (let i = 0; i < 30; i++) {
    try {
      const res = await fetch(`http://127.0.0.1:${TEST_PORT}/api/info`);
      if (res.status === 200) { ready = true; break; }
    } catch {}
    await new Promise((r) => setTimeout(r, 100));
  }
  assert.ok(ready, 'Rust TecoWebBridge binary failed to start');

  try {
    const html = await (await fetch(`http://127.0.0.1:${TEST_PORT}/`)).text();
    assert.ok(html.includes('id="dpadGrid"') && html.includes('id="btnStart"'));
    const qr = await (await fetch(`http://127.0.0.1:${TEST_PORT}/api/qr.svg?url=http://192.168.1.5:8765/`)).text();
    assert.ok(qr.startsWith('<svg') && qr.includes('M'));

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

    const [p1, p2] = await Promise.all([connectPlayer('rs-p1'), connectPlayer('rs-p2')]);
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

    // Connect Host WebSocket to test Live Swap, Mute, Move-to-empty, and Kick
    const hostWs = await new Promise((resolve, reject) => {
      const ws = new WebSocket(`ws://127.0.0.1:${TEST_PORT}/ws?role=host`);
      ws.addEventListener('open', () => resolve(ws));
      ws.addEventListener('error', reject);
    });

    const p1Events = [];
    const p2Events = [];
    p1.ws.addEventListener('message', (e) => p1Events.push(JSON.parse(e.data)));
    p2.ws.addEventListener('message', (e) => p2Events.push(JSON.parse(e.data)));

    // 1. Live Swap P1 <-> P2 (without dropping PICO PARK TCP sessions!)
    inputs.length = 0;
    hostWs.send(JSON.stringify({ type: 'reassign', from: 1, to: 2 }));
    await new Promise((r) => setTimeout(r, 80));
    assert.ok(p1Events.some((m) => m.type === 'assigned' && m.slot === 2 && m.picoConnected === true), 'Expected P1 live-swapped to slot 2');
    assert.ok(p2Events.some((m) => m.type === 'assigned' && m.slot === 1 && m.picoConnected === true), 'Expected P2 live-swapped to slot 1');

    // After swap, P1 (rs-p1) now sends through slot 2 (127.0.0.2)!
    inputs.length = 0;
    p1.ws.send(JSON.stringify({ type: 'input', src: 'touch', s: { up: true, down: false, left: false, right: false, a: false, b: false, start: false } }));
    await new Promise((r) => setTimeout(r, 80));
    const swappedP1 = inputs.filter((x) => x.key === 0x01);
    assert.equal(swappedP1.length, 3);
    assert.equal(swappedP1[0].from, '127.0.0.2', 'Swapped P1 should now transmit from slot 2 loopback IP 127.0.0.2');

    // 2. Mute slot 2 -> releases held keys (0x00) and blocks new presses
    inputs.length = 0;
    hostWs.send(JSON.stringify({ type: 'mute', slot: 2, muted: true }));
    await new Promise((r) => setTimeout(r, 60));
    assert.ok(inputs.some((x) => x.from === '127.0.0.2' && x.key === 0), 'Muting should immediately release held keys');
    inputs.length = 0;
    p1.ws.send(JSON.stringify({ type: 'input', src: 'touch', s: { up: false, down: true, left: false, right: false, a: false, b: false, start: false } }));
    await new Promise((r) => setTimeout(r, 60));
    assert.equal(inputs.filter((x) => x.from === '127.0.0.2' && x.key === 0x02).length, 0, 'Muted slot must not send button presses');

    // Unmute slot 2 -> resumes forwarding
    hostWs.send(JSON.stringify({ type: 'mute', slot: 2, muted: false }));
    await new Promise((r) => setTimeout(r, 60));
    assert.ok(inputs.some((x) => x.from === '127.0.0.2' && x.key === 0x02), 'Unmuting should sync active state immediately');

    // 3. Move slot 2 -> empty slot 4 (must connect P3 placeholder first, then P4 in strict sequential order!)
    hostWs.send(JSON.stringify({ type: 'reassign', from: 2, to: 4 }));
    await new Promise((r) => setTimeout(r, 450));
    assert.ok(p1Events.some((m) => m.type === 'assigned' && m.slot === 4), 'Expected P1 moved to slot 4');
    assert.ok(tcpPeers.has('127.0.0.3'), `Expected silent placeholder TCP peer 127.0.0.3, got: ${[...tcpPeers]}`);
    assert.ok(tcpPeers.has('127.0.0.4'), `Expected TCP peer 127.0.0.4 after move, got: ${[...tcpPeers]}`);
    const order = [...tcpPeers];
    assert.ok(order.indexOf('127.0.0.1') < order.indexOf('127.0.0.2'), `Expected .1 before .2, got: ${order}`);
    assert.ok(order.indexOf('127.0.0.2') < order.indexOf('127.0.0.3'), `Expected .2 before .3, got: ${order}`);
    assert.ok(order.indexOf('127.0.0.3') < order.indexOf('127.0.0.4'), `Expected .3 before .4, got: ${order}`);

    // 4. Laptop Reserve P1-P2 -> auto-bumps p2 (currently on slot 1) to slot 3!
    hostWs.send(JSON.stringify({ type: 'reserve', count: 2 }));
    await new Promise((r) => setTimeout(r, 120));
    assert.ok(p2Events.some((m) => m.type === 'assigned' && m.slot === 3), 'Expected P2 auto-bumped from slot 1 to slot 3 when Laptop reserves P1-P2');

    // 5. Kick slot 3 (p2)
    hostWs.send(JSON.stringify({ type: 'kick', slot: 3 }));
    await new Promise((r) => setTimeout(r, 80));
    assert.ok(p2Events.some((m) => m.type === 'kicked'), 'Expected kicked notification for slot 3');

    hostWs.close();
    p1.ws.close();
    p2.ws.close();
    console.log('✅ Standalone Rust TecoWebBridge binary verified end-to-end (incl. Sequential Placeholders, Laptop Reserve, Live Swap, Mute, Kick)!');
    console.log(`   - Ping hex : ${pings[0]}`);
    console.log(`   - TCP order: ${order.join(' -> ')}`);
    console.log(`   - P1 input : key=0x48 seq=1 (x3) from ${p1In[0].from}`);
    console.log(`   - P2 input : key=0x90 seq=1 (x3) from ${p2In[0].from}`);
    console.log('   - Host ops : Live Swap P1<->P2, Mute/Unmute, Move P2->P4 (with P3 placeholder), Reserve P1-P2 (auto-bump), Kick verified!');
  } finally {
    proc.kill('SIGTERM');
    mockUdp.close();
    mockTcp.close();
  }
}

main().catch((err) => {
  console.error('❌ Rust binary verification failed:', err);
  process.exit(1);
});
