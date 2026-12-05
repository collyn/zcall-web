// Native Messaging port to zcall-web, shared by the call windows (media.js) and
// the background (message store sync). Media and data cross it base64 / JSON.
(() => {
'use strict';

const HOST_NAME = 'zalo_web_call';
const HELLO_TIMEOUT_MS = 5000;
const OP_TIMEOUT_MS = 10000;

const b64 = {
  encode(u8) {
    if (u8.toBase64) return u8.toBase64();
    let s = '';
    for (let i = 0; i < u8.length; i += 0x8000) s += String.fromCharCode.apply(null, u8.subarray(i, i + 0x8000));
    return btoa(s);
  },
  decode(str) {
    if (Uint8Array.fromBase64) return Uint8Array.fromBase64(str);
    const s = atob(str);
    const u8 = new Uint8Array(s.length);
    for (let i = 0; i < s.length; i++) u8[i] = s.charCodeAt(i);
    return u8;
  },
};

const tryClose = (x) => { try { x.close(); } catch (_) { /* already closed */ } };

// ---- zcall-web ----------------------------------------------------------------
class Service {
  constructor(ext, log) {
    this.ext = ext;
    this.log = log;
    this.waiters = [];
    this.closed = false;
    this.lastStats = null;
    this.onAudio = null;
    this.onVideo = null;
    this.onKeyFrame = null;
    this.onPeerMedia = null;
    this.onEvent = null;
    this.onClose = null;
  }

  async connect() {
    let ready = false;
    this.port = this.ext.runtime.connectNative(HOST_NAME);
    this.port.onMessage.addListener((m) => this._msg(m));
    this.port.onDisconnect.addListener((p) => {
      const why = (this.ext.runtime.lastError && this.ext.runtime.lastError.message) || (p && p.error && p.error.message) || '';
      this.closed = true;
      if (ready) {
        if (this.onClose) this.onClose(why);
        return;
      }
      const w = this.waiters.find((x) => x.op === 'hello');
      if (w) {
        w.reject(new Error(/not found|no such/i.test(why)
          ? 'Chưa cài zcall-web cho trình duyệt này (chạy: zcall-web --install)'
          : `Không khởi chạy được zcall-web${why ? `: ${why}` : ''}`));
      }
    });
    this.port.postMessage({ op: 'hello' });
    const hello = await this.wait('hello', HELLO_TIMEOUT_MS);
    ready = true;
    this.log('zcall-web', hello.version);
  }

  _msg(m) {
    switch (m.op) {
      case 'audio': if (this.onAudio) this.onAudio(b64.decode(m.d), m.ssrc ?? 0, m.level); return;
      case 'video': if (this.onVideo) this.onVideo({ ssrc: m.ssrc ?? 0, key: !!m.key, ts: m.ts >>> 0, data: b64.decode(m.d) }); return;
      case 'keyframe': if (this.onKeyFrame) this.onKeyFrame(m.why, m.for || 'camera'); return;
      case 'roster': case 'memberLeft': case 'removed': case 'plan':
        if (this.onEvent) this.onEvent(m);
        return;
      case 'peerMedia': if (this.onPeerMedia) this.onPeerMedia(m.server); return;
      case 'stats': this.lastStats = m.stats; this.log('stats', m.stats); return;
      case 'diag': this.log('diag', m.d); return;
      default:
    }
    const i = this.waiters.findIndex((w) => w.op === m.op || (m.op === 'error' && m.for === w.op));
    if (i < 0) { this.log('zcall-web', m); return; }
    const [w] = this.waiters.splice(i, 1);
    if (m.op === 'error') w.reject(new Error(m.error)); else w.resolve(m);
  }

  wait(op, ms = OP_TIMEOUT_MS) {
    return new Promise((resolve, reject) => {
      const w = { op, resolve, reject };
      this.waiters.push(w);
      setTimeout(() => {
        const i = this.waiters.indexOf(w);
        if (i >= 0) { this.waiters.splice(i, 1); reject(new Error(`zcall-web: hết giờ chờ ${op}`)); }
      }, ms);
    });
  }

  send(msg) {
    if (this.port && !this.closed) this.port.postMessage(msg);
  }

  op(op, body, waitFor, ms) {
    this.send({ op, ...body });
    return waitFor ? this.wait(waitFor, ms) : Promise.resolve(null);
  }

  close() {
    this.closed = true;
    try { this.port.disconnect(); } catch (_) { /* already gone */ }
  }
}

// Pictures from message / call data are only loaded from Zalo's own CDNs (same list as the
// host's media downloads, and the img-src of the CSP): a sender cannot make the extension
// fetch from their server and learn your IP or when you opened something.
const ZALO_HOSTS = ['.zadn.vn', '.zdn.vn', '.zalo.me', '.zaloapp.com', '.dlmd.me', '.dlfl.vn'];
function zaloImage(u) {
  if (typeof u !== 'string') return null;
  let url;
  try { url = new URL(u); } catch (_) { return null; }
  if (url.protocol !== 'https:' || url.port || url.username || url.password) return null;
  return ZALO_HOSTS.some((s) => url.hostname.endsWith(s)) ? url.href : null;
}

globalThis.ZwcNative = { Service, b64, tryClose, zaloImage };
})();
