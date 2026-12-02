// Media of the call windows (Service, the port to zcall-web, is in native.js).
//   Audio    mic -> Opus (WebCodecs) -> zcall-web -> Opus -> speaker
//   Video    camera -> H.264 Annex-B -> zcall-web -> H.264 -> <canvas>
// Media crosses the port base64 encoded inside JSON.
(() => {
'use strict';

const { Service, b64, tryClose } = globalThis.ZwcNative;

// ---- audio ----------------------------------------------------------------------
const OPUS_RATE = 48000;
const FRAME_US = 20000;
const MIC = { echoCancellation: true, noiseSuppression: true, autoGainControl: true, channelCount: 1 };
const deviceOf = (stream) => {
  const t = stream && stream.getTracks()[0];
  return t && t.getSettings ? t.getSettings().deviceId || null : null;
};

// -dBov of a frame (RFC 6464 audio level): 0 loudest, 127 silence.
function levelOf(samples) {
  let sum = 0;
  for (let i = 0; i < samples.length; i++) sum += samples[i] * samples[i];
  const rms = Math.sqrt(sum / samples.length);
  return rms > 0 ? Math.min(127, Math.max(0, Math.round(-20 * Math.log10(rms)))) : 127;
}

class Audio {
  constructor(svc, log) {
    this.svc = svc;
    this.log = log;
    this.muted = false;
    this.sending = false;
    this.streams = new Map(); // ssrc (0 in a 1-1 call) -> { dec, play, ts }
    this.levels = [];
  }

  async start() {
    this.stream = await navigator.mediaDevices.getUserMedia({ audio: MIC });
    const track = this.stream.getAudioTracks()[0];
    this.log('mic', track ? track.label : '?');
    try { this.ctx = new AudioContext({ sampleRate: OPUS_RATE, latencyHint: 'interactive' }); } catch (_) { this.ctx = new AudioContext(); }
    await this.ctx.audioWorklet.addModule('audio-worklet.js');
    let src;
    try {
      src = this.ctx.createMediaStreamSource(this.stream);
    } catch (_) {
      // Firefox refuses a source at another rate than the context
      await this.ctx.close();
      this.ctx = new AudioContext();
      await this.ctx.audioWorklet.addModule('audio-worklet.js');
      src = this.ctx.createMediaStreamSource(this.stream);
    }
    const rate = this.ctx.sampleRate;
    const frame = Math.round(rate * FRAME_US / 1e6);

    const encCfg = { codec: 'opus', sampleRate: rate, numberOfChannels: 1, bitrate: 24000, opus: { frameDuration: FRAME_US, complexity: 5, application: 'voip' } };
    if (!(await AudioEncoder.isConfigSupported(encCfg)).supported) throw new Error(`Trình duyệt không mã hoá được Opus ở ${rate} Hz`);
    this.enc = new AudioEncoder({
      output: (chunk) => {
        if (!this.sending) return;
        const b = new Uint8Array(chunk.byteLength);
        chunk.copyTo(b);
        this.svc.send({ op: 'audio', d: b64.encode(b), level: this.levels.shift() ?? 127 });
      },
      error: (e) => this.log('audio encoder', String(e)),
    });
    this.enc.configure(encCfg);

    // the capture node must reach the destination to run: through a silent gain
    const cap = new AudioWorkletNode(this.ctx, 'zwc-capture', { processorOptions: { frameSamples: frame } });
    const sink = this.ctx.createGain();
    sink.gain.value = 0;
    src.connect(cap).connect(sink).connect(this.ctx.destination);
    this.src = src;
    this.cap = cap;
    let ts = 0;
    cap.port.onmessage = (e) => {
      if (this.enc.state !== 'configured') return;
      const data = this.muted ? new Float32Array(frame) : e.data;
      this.levels.push(levelOf(data));
      if (this.levels.length > 50) this.levels.shift();
      const ad = new AudioData({ format: 'f32-planar', sampleRate: rate, numberOfFrames: frame, numberOfChannels: 1, timestamp: ts, data });
      this.enc.encode(ad);
      ad.close();
      ts += FRAME_US;
    };

    this.svc.onAudio = (opus, ssrc) => this.decode(opus, ssrc);
    await this.ctx.resume();
  }

  get deviceId() { return deviceOf(this.stream); }

  async setDevice(deviceId) {
    const stream = await navigator.mediaDevices.getUserMedia({ audio: { ...MIC, deviceId: { exact: deviceId } } });
    const src = this.ctx.createMediaStreamSource(stream);
    this.src.disconnect();
    src.connect(this.cap);
    this.stream.getTracks().forEach((t) => t.stop());
    this.stream = stream;
    this.src = src;
    this.log('mic', stream.getAudioTracks()[0].label);
  }

  _stream(ssrc) {
    let s = this.streams.get(ssrc);
    if (s) return s;
    const play = new AudioWorkletNode(this.ctx, 'zwc-playback', { outputChannelCount: [1] });
    play.connect(this.ctx.destination);
    const dec = new AudioDecoder({ output: (ad) => this._play(ad, play), error: (e) => this.log('audio decoder', ssrc, String(e)) });
    dec.configure({ codec: 'opus', sampleRate: OPUS_RATE, numberOfChannels: 1 });
    s = { dec, play, ts: 0 };
    this.streams.set(ssrc, s);
    return s;
  }

  decode(opus, ssrc) {
    const s = this._stream(ssrc);
    if (s.dec.state !== 'configured') return;
    s.dec.decode(new EncodedAudioChunk({ type: 'key', timestamp: s.ts, data: opus }));
    s.ts += FRAME_US;
  }

  _play(ad, play) {
    const n = ad.numberOfFrames;
    const from = ad.sampleRate;
    let f = new Float32Array(n);
    ad.copyTo(f, { planeIndex: 0, format: 'f32-planar' });
    ad.close();
    const to = this.ctx.sampleRate;
    if (from !== to) f = resample(f, from, to);
    play.port.postMessage(f, [f.buffer]);
  }

  // A member left: free its decoder and playback node.
  drop(ssrc) {
    const s = this.streams.get(ssrc);
    if (!s) return;
    tryClose(s.dec);
    s.play.disconnect();
    this.streams.delete(ssrc);
  }

  stop() {
    this.sending = false;
    if (this.stream) this.stream.getTracks().forEach((t) => t.stop());
    for (const ssrc of [...this.streams.keys()]) this.drop(ssrc);
    for (const x of [this.enc, this.ctx]) if (x) tryClose(x);
  }
}

function resample(f, from, to) {
  const n = f.length;
  const out = new Float32Array(Math.round(n * to / from));
  for (let i = 0; i < out.length; i++) {
    const x = i * from / to;
    const i0 = Math.floor(x);
    const i1 = Math.min(i0 + 1, n - 1);
    out[i] = f[i0] + (f[i1] - f[i0]) * (x - i0);
  }
  return out;
}

// ---- video ----------------------------------------------------------------------
const VIDEO_FPS = 24;
const VIDEO_BITRATE = 900_000;
// A shared screen: fewer frames, more bits, at most 720p.
const SCREEN = { fps: 15, bitrate: 1_500_000, maxW: 1280, maxH: 720 };
const KEY_EVERY_MS = 10000; // besides the peer's PLIs
const MAX_DECODE_QUEUE = 10;
// Constrained Baseline first: every phone decodes it.
const H264_CODECS = ['avc1.42e01f', 'avc1.42001f', 'avc1.4d401f', 'avc1.640028'];
const CAMERA = { width: { ideal: 640 }, height: { ideal: 480 }, frameRate: { ideal: VIDEO_FPS } };
// A camera that was just released can still be busy for a moment.
const CAMERA_RETRY_ERRORS = ['NotReadableError', 'AbortError', 'TrackStartError'];
const CAMERA_RETRIES = 3;

// avc1.PPCCLL from the SPS of an Annex-B key frame.
function avcCodecString(u8) {
  for (let i = 0; i + 7 < u8.length; i++) {
    if (u8[i] === 0 && u8[i + 1] === 0 && u8[i + 2] === 1 && (u8[i + 3] & 0x1f) === 7) {
      return `avc1.${[u8[i + 4], u8[i + 5], u8[i + 6]].map((b) => b.toString(16).padStart(2, '0')).join('')}`;
    }
  }
  return null;
}

// One received stream: decoder -> <canvas>. `ssrc` names it in a group call
// (its PLIs go to that member); onPicture() fires on the first frame after rearm().
class RemoteVideo {
  constructor(svc, log, canvas, { ssrc = null, onPicture = null } = {}) {
    this.svc = svc;
    this.log = log;
    this.canvas = canvas;
    this.ssrc = ssrc;
    this.onPicture = onPicture;
    this.dec = null;
    this.waitKey = true;
    this.lastFrameAt = 0;
  }

  push({ key, ts, data }) {
    if (this.waitKey && !key) return;
    if (!this.dec) {
      const codec = avcCodecString(data);
      if (!codec) return; // key frame without SPS: wait for the next one
      this.dec = new VideoDecoder({
        output: (frame) => this._draw(frame),
        error: (e) => { this.log('video decoder', String(e)); this.reset(); },
      });
      this.dec.configure({ codec, optimizeForLatency: true });
      this.log('video decoder', this.ssrc ?? '', codec);
    }
    this.waitKey = false;
    if (this.dec.decodeQueueSize > MAX_DECODE_QUEUE) { this.reset(); return; }
    try {
      this.dec.decode(new EncodedVideoChunk({ type: key ? 'key' : 'delta', timestamp: Math.round(ts / 90 * 1000), data }));
    } catch (e) {
      this.log('decode', String(e));
      this.reset();
    }
  }

  reset() {
    if (this.dec) tryClose(this.dec);
    this.dec = null;
    this.waitKey = true;
    this.svc.send(this.ssrc === null ? { op: 'pli' } : { op: 'pli', ssrc: this.ssrc });
  }

  rearm() { this.lastFrameAt = 0; }

  _draw(frame) {
    const c = this.canvas;
    if (c.width !== frame.displayWidth || c.height !== frame.displayHeight) {
      c.width = frame.displayWidth;
      c.height = frame.displayHeight;
    }
    if (!this.ctx2d) this.ctx2d = c.getContext('2d');
    this.ctx2d.drawImage(frame, 0, 0, c.width, c.height);
    frame.close();
    if (!this.lastFrameAt && this.onPicture) this.onPicture();
    this.lastFrameAt = performance.now();
  }

  close() {
    if (this.dec) tryClose(this.dec);
    this.dec = null;
  }
}

// Our camera (or screen) -> H.264 -> zcall-web.
//   self: muted <video> preview. 1-1: remote <canvas> + onRemote(true) on the peer's first picture.
//   Group: plan = {width, height, fps, kbps, keyMs} from zcall-web; sendOp 'shareVideo' for the share peer.
class Video {
  constructor(svc, log, { self, remote = null, onRemote = null, sendOp = 'video', plan = null }) {
    this.svc = svc;
    this.log = log;
    this.self = self;
    this.sendOp = sendOp;
    this.plan = plan;
    this.sending = false;
    this.cameraOn = false;
    this.loopGen = 0;
    this.forceKey = true;
    this.lastKeyAt = 0;
    this.lastEncAt = 0;
    this.wantDevice = null;
    this.sharing = false;
    this.onScreenEnded = null;
    this.remote = null;
    if (remote) {
      this.remote = new RemoteVideo(svc, log, remote, { onPicture: () => onRemote && onRemote(true) });
      svc.onVideo = (f) => this.remote.push(f);
      svc.onKeyFrame = (why) => this.keyFrame(why);
    }
  }

  keyFrame(why) {
    this.log('key frame asked:', why);
    this.forceKey = true;
  }

  setPlan(plan) {
    this.plan = plan;
    this.forceKey = true;
  }

  get fps() { return this.plan ? this.plan.fps : this.sharing ? SCREEN.fps : VIDEO_FPS; }

  // ---- camera, encoder
  async startCamera() {
    if (this.cameraOn || this.sharing) return;
    for (let i = 0; ; i++) {
      try {
        const video = this.wantDevice ? { ...CAMERA, deviceId: { exact: this.wantDevice } } : CAMERA;
        this.stream = await navigator.mediaDevices.getUserMedia({ video });
        break;
      } catch (e) {
        if (i >= CAMERA_RETRIES || !CAMERA_RETRY_ERRORS.includes(e.name)) throw e;
        this.log('camera busy, retry', e.name);
        await new Promise((r) => setTimeout(r, 400 * (i + 1)));
      }
    }
    await this._show(this.stream);
  }

  get deviceId() { return this.cameraOn && !this.sharing ? deviceOf(this.stream) : this.wantDevice; }

  // ---- screen: replaces the camera in the same stream
  async startScreen() {
    if (this.sharing) return;
    const screen = await navigator.mediaDevices.getDisplayMedia({ video: { frameRate: { ideal: SCREEN.fps } }, audio: false });
    this.camWasOn = this.cameraOn;
    if (this.cameraOn) this.stopCamera();
    this.sharing = true;
    this.stream = screen;
    screen.getVideoTracks()[0].onended = () => { if (this.sharing && this.onScreenEnded) this.onScreenEnded(); };
    await this._show(screen);
  }

  async stopScreen() {
    if (!this.sharing) return;
    this.sharing = false;
    this.cameraOn = false;
    this.stream.getTracks().forEach((t) => t.stop());
    this.self.srcObject = null;
    if (this.camWasOn) await this.startCamera();
  }

  async _show(stream) {
    this.self.srcObject = stream;
    await this.self.play().catch(() => {});
    this.cameraOn = true;
    this.forceKey = true;
    this._loop(++this.loopGen);
  }

  async setDevice(deviceId) {
    this.wantDevice = deviceId;
    if (!this.cameraOn || this.sharing) return;
    this.stopCamera();
    await this.startCamera();
  }

  stopCamera() {
    this.cameraOn = false;
    if (this.stream) this.stream.getTracks().forEach((t) => t.stop());
    this.self.srcObject = null;
  }

  async _configureEncoder(width, height) {
    const base = {
      width, height, latencyMode: 'realtime', avc: { format: 'annexb' },
      bitrate: this.plan ? this.plan.kbps * 1000 : this.sharing ? SCREEN.bitrate : VIDEO_BITRATE, framerate: this.fps,
    };
    for (const codec of H264_CODECS) {
      const cfg = { ...base, codec };
      if (!(await VideoEncoder.isConfigSupported(cfg)).supported) continue;
      if (!this.enc) {
        this.enc = new VideoEncoder({
          output: (chunk) => this._onChunk(chunk),
          error: (e) => { this.log('video encoder', String(e)); this.enc = null; },
        });
      }
      this.enc.configure(cfg);
      this.encSize = this._sizeKey(width, height);
      this.forceKey = true;
      this.log('video encoder', codec, this.encSize);
      return true;
    }
    this.log('no H.264 encoder in this browser');
    return false;
  }

  _onChunk(chunk) {
    if (!this.sending) return;
    const b = new Uint8Array(chunk.byteLength);
    chunk.copyTo(b);
    this.svc.send({ op: this.sendOp, key: chunk.type === 'key', d: b64.encode(b) });
  }

  // One loop per camera stream: `gen` stops the loop of an earlier one.
  _loop(gen) {
    const v = this.self;
    const next = (fn) => (v.requestVideoFrameCallback ? v.requestVideoFrameCallback(fn) : setTimeout(fn, 1000 / this.fps));
    const step = async () => {
      if (!this.cameraOn || gen !== this.loopGen) return;
      try { await this._encodeOne(); } catch (e) { this.log('capture', String(e)); }
      next(step);
    };
    next(step);
  }

  _sizeKey(w, h) { return `${w}x${h}${this.sharing ? ':screen' : ''}${this.plan ? `:${this.plan.kbps}` : ''}`; }

  // Even dimensions: the plan's size, or the source's (a screen scaled to fit SCREEN.maxW x maxH).
  _frameSize(v) {
    if (this.plan && !this.sharing) return { w: this.plan.width & ~1, h: this.plan.height & ~1 };
    let w = v.videoWidth;
    let h = v.videoHeight;
    if (this.sharing) {
      const k = Math.min(1, SCREEN.maxW / w, SCREEN.maxH / h);
      w = Math.round(w * k);
      h = Math.round(h * k);
    }
    return { w: w & ~1, h: h & ~1 };
  }

  _frameOf(v, w, h, timestamp) {
    if (w === (v.videoWidth & ~1) && h === (v.videoHeight & ~1)) {
      return new VideoFrame(v, { timestamp, visibleRect: { x: 0, y: 0, width: w, height: h } });
    }
    if (!this.scaler || this.scaler.width !== w || this.scaler.height !== h) {
      this.scaler = new OffscreenCanvas(w, h);
      this.scalerCtx = this.scaler.getContext('2d');
    }
    // crop the middle to the target's aspect, then scale
    const k = Math.min(v.videoWidth / w, v.videoHeight / h);
    const sw = w * k;
    const sh = h * k;
    this.scalerCtx.drawImage(v, (v.videoWidth - sw) / 2, (v.videoHeight - sh) / 2, sw, sh, 0, 0, w, h);
    return new VideoFrame(this.scaler, { timestamp });
  }

  async _encodeOne() {
    const v = this.self;
    if (!this.sending || !v.videoWidth) return;
    const now = performance.now();
    if (now - this.lastEncAt < 1000 / this.fps - 2) return;
    const { w, h } = this._frameSize(v);
    if (!this.enc || this.encSize !== this._sizeKey(w, h)) {
      if (this.configuring) return;
      this.configuring = true;
      const ok = await this._configureEncoder(w, h).finally(() => { this.configuring = false; });
      if (!ok) { this.sending = false; return; }
    }
    if (this.enc.state !== 'configured' || this.enc.encodeQueueSize > 2) return;
    this.lastEncAt = now;
    const key = this.forceKey || now - this.lastKeyAt > ((this.plan && this.plan.keyMs) || KEY_EVERY_MS);
    const frame = this._frameOf(v, w, h, Math.round(now * 1000));
    this.enc.encode(frame, { keyFrame: key });
    frame.close();
    if (key) { this.forceKey = false; this.lastKeyAt = now; }
  }

  stop() {
    this.sending = false;
    this.stopCamera();
    if (this.enc) tryClose(this.enc);
    if (this.remote) this.remote.close();
  }
}

globalThis.ZwcMedia = { Service, Audio, Video, RemoteVideo };
})();
