// AudioWorklet processors: capture (mic -> 20 ms Float32 frames to the page)
// and playback (jitter buffer fed by the page).

class Capture extends AudioWorkletProcessor {
  constructor(options) {
    super();
    this.frame = options.processorOptions.frameSamples;
    this.buf = new Float32Array(this.frame);
    this.n = 0;
  }

  process(inputs) {
    const ch = inputs[0] && inputs[0][0];
    if (!ch) return true;
    for (let i = 0; i < ch.length; i++) {
      this.buf[this.n++] = ch[i];
      if (this.n === this.frame) {
        this.port.postMessage(this.buf, [this.buf.buffer]);
        this.buf = new Float32Array(this.frame);
        this.n = 0;
      }
    }
    return true;
  }
}

class Playback extends AudioWorkletProcessor {
  constructor() {
    super();
    this.size = sampleRate * 2; // 2 s ring
    this.ring = new Float32Array(this.size);
    this.r = 0;
    this.w = 0;
    this.started = false;
    this.target = Math.round(sampleRate * 0.06); // start after 60 ms buffered
    this.port.onmessage = (e) => this.push(e.data);
  }

  avail() { return (this.w - this.r + this.size) % this.size; }

  push(samples) {
    for (let i = 0; i < samples.length; i++) {
      this.ring[this.w] = samples[i];
      this.w = (this.w + 1) % this.size;
      if (this.w === this.r) this.r = (this.r + 1) % this.size; // overrun: drop oldest
    }
    // too much latency: skip ahead
    if (this.avail() > sampleRate * 0.3) this.r = (this.w - this.target + this.size) % this.size;
  }

  process(_inputs, outputs) {
    const out = outputs[0][0];
    if (!this.started && this.avail() >= this.target) this.started = true;
    for (let i = 0; i < out.length; i++) {
      if (this.started && this.avail() > 0) {
        out[i] = this.ring[this.r];
        this.r = (this.r + 1) % this.size;
      } else {
        out[i] = 0;
        this.started = false;
      }
    }
    for (let c = 1; c < outputs[0].length; c++) outputs[0][c].set(out);
    return true;
  }
}

registerProcessor('zwc-capture', Capture);
registerProcessor('zwc-playback', Playback);
