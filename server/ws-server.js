import crypto from 'node:crypto';
import { EventEmitter } from 'node:events';

const WS_MAGIC = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11';

/**
 * Minimal, zero-dependency RFC 6455 WebSocket server built on Node.js http upgrade.
 * Optimized for ultra-low-latency LAN gamepad input frames (TCP_NODELAY enabled).
 */
export class MiniWebSocketServer extends EventEmitter {
  constructor(httpServer, { path = '/ws' } = {}) {
    super();
    this.path = path;
    this.clients = new Set();

    httpServer.on('upgrade', (req, socket, head) => {
      const urlPath = (req.url || '').split('?')[0];
      if (urlPath !== this.path) {
        socket.write('HTTP/1.1 404 Not Found\r\n\r\n');
        socket.destroy();
        return;
      }

      const key = req.headers['sec-websocket-key'];
      if (!key) {
        socket.write('HTTP/1.1 400 Bad Request\r\n\r\n');
        socket.destroy();
        return;
      }

      const accept = crypto
        .createHash('sha1')
        .update(key + WS_MAGIC)
        .digest('base64');

      const headers = [
        'HTTP/1.1 101 Switching Protocols',
        'Upgrade: websocket',
        'Connection: Upgrade',
        `Sec-WebSocket-Accept: ${accept}`,
        '\r\n',
      ];

      socket.setNoDelay(true);
      socket.setKeepAlive(true, 10000);
      socket.write(headers.join('\r\n'));

      const client = new MiniWebSocketClient(socket, req);
      this.clients.add(client);

      client.on('close', () => {
        this.clients.delete(client);
      });

      this.emit('connection', client, req);

      if (head && head.length > 0) {
        client._onData(head);
      }
    });
  }

  broadcast(data) {
    const str = typeof data === 'string' ? data : JSON.stringify(data);
    for (const client of this.clients) {
      if (client.readyState === 1) {
        client.send(str);
      }
    }
  }
}

class MiniWebSocketClient extends EventEmitter {
  constructor(socket, req) {
    super();
    this.socket = socket;
    this.req = req;
    this.remoteAddress = socket.remoteAddress || 'unknown';
    this.readyState = 1; // OPEN
    this._buffer = Buffer.alloc(0);
    this._fragments = [];
    this._fragmentOpcode = null;

    socket.on('data', (chunk) => this._onData(chunk));
    socket.on('close', () => this._cleanup());
    socket.on('end', () => this._cleanup());
    socket.on('error', (err) => {
      this.emit('error', err);
      this._cleanup();
    });
  }

  _cleanup() {
    if (this.readyState === 3) return;
    this.readyState = 3; // CLOSED
    this.emit('close');
  }

  send(data) {
    if (this.readyState !== 1 || this.socket.destroyed) return;
    const payload = Buffer.isBuffer(data) ? data : Buffer.from(String(data), 'utf8');
    const opcode = Buffer.isBuffer(data) ? 0x02 : 0x01;
    this._sendFrame(opcode, payload);
  }

  ping(payload = Buffer.alloc(0)) {
    if (this.readyState !== 1 || this.socket.destroyed) return;
    this._sendFrame(0x09, payload);
  }

  close(code = 1000) {
    if (this.readyState !== 1) return;
    this.readyState = 2; // CLOSING
    const buf = Buffer.alloc(2);
    buf.writeUInt16BE(code, 0);
    this._sendFrame(0x08, buf);
    this.socket.end();
  }

  _sendFrame(opcode, payload) {
    const len = payload.length;
    let header;

    if (len < 126) {
      header = Buffer.alloc(2);
      header[0] = 0x80 | opcode;
      header[1] = len;
    } else if (len < 65536) {
      header = Buffer.alloc(4);
      header[0] = 0x80 | opcode;
      header[1] = 126;
      header.writeUInt16BE(len, 2);
    } else {
      header = Buffer.alloc(10);
      header[0] = 0x80 | opcode;
      header[1] = 127;
      header.writeBigUInt64BE(BigInt(len), 2);
    }

    try {
      this.socket.write(Buffer.concat([header, payload]));
    } catch {
      this._cleanup();
    }
  }

  _onData(chunk) {
    this._buffer = Buffer.concat([this._buffer, chunk]);

    while (this._buffer.length >= 2) {
      const byte0 = this._buffer[0];
      const byte1 = this._buffer[1];
      const fin = (byte0 & 0x80) !== 0;
      const opcode = byte0 & 0x0f;
      const masked = (byte1 & 0x80) !== 0;
      let payloadLen = byte1 & 0x7f;
      let offset = 2;

      if (payloadLen === 126) {
        if (this._buffer.length < 4) return;
        payloadLen = this._buffer.readUInt16BE(2);
        offset = 4;
      } else if (payloadLen === 127) {
        if (this._buffer.length < 10) return;
        const bigLen = this._buffer.readBigUInt64BE(2);
        if (bigLen > 1024n * 1024n) {
          this.close(1009);
          return;
        }
        payloadLen = Number(bigLen);
        offset = 10;
      }

      const maskLen = masked ? 4 : 0;
      if (this._buffer.length < offset + maskLen + payloadLen) return;

      let maskKey = null;
      if (masked) {
        maskKey = this._buffer.subarray(offset, offset + 4);
        offset += 4;
      }

      const payload = Buffer.from(this._buffer.subarray(offset, offset + payloadLen));
      this._buffer = this._buffer.subarray(offset + payloadLen);

      if (masked && maskKey) {
        for (let i = 0; i < payload.length; i++) {
          payload[i] ^= maskKey[i & 3];
        }
      }

      if (opcode === 0x08) {
        this.close(1000);
        return;
      }
      if (opcode === 0x09) {
        this._sendFrame(0x0a, payload); // Pong
        continue;
      }
      if (opcode === 0x0a) {
        this.emit('pong', payload);
        continue;
      }

      if (opcode === 0x01 || opcode === 0x02) {
        if (fin) {
          this.emit('message', opcode === 0x01 ? payload.toString('utf8') : payload);
        } else {
          this._fragmentOpcode = opcode;
          this._fragments = [payload];
        }
      } else if (opcode === 0x00 && this._fragmentOpcode !== null) {
        this._fragments.push(payload);
        if (fin) {
          const full = Buffer.concat(this._fragments);
          const op = this._fragmentOpcode;
          this._fragments = [];
          this._fragmentOpcode = null;
          this.emit('message', op === 0x01 ? full.toString('utf8') : full);
        }
      }
    }
  }
}
