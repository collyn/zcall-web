// Call window: one 1-1 call, voice or video. Signalling goes through the
// chat.zalo.me tab (background -> page-hook.js), media through zcall-web (media.js).
'use strict';
const { Service, Audio, Video } = globalThis.ZwcMedia;
const { ext, $, log, status, setPhase, setToggle, jsonCpp, parseMaybeJson, newCallId, zalo, startTimer, ICON_CLOSE } = globalThis.ZwcUi;

const q = new URLSearchParams(location.search);

const CODEC = '[{"dynamicFptime":0,"frmPtime":20,"name":"opus/16000/1","payload":112}]\n';
const CALL_SETUP_TIMEOUT_MS = 15000; // no ring_ring
const RING_TIMEOUT_MS = 45000;
const PEER_MEDIA_GRACE_MS = 1200;
const CLOSE_AFTER_MS = { byUs: 800, byPeer: 3000 };
// logendcall status (what writes the call message into the conversation)
const LOG = { CONNECTED: 50, NOT_CONNECTED: 103, DECLINED: 160 };

const call = {
  role: null, state: 'idle', video: false, callId: 0, peerId: '', sessId: '', startedAt: 0,
  svc: null, audio: null, vid: null, timers: [], incoming: null,
};

// ---- UI ------------------------------------------------------------------------
const timer = (fn, ms) => { call.timers.push(setTimeout(fn, ms)); };

function setPeer(name, avatar) {
  if (name) {
    $('title').textContent = name;
    $('peerLabel').textContent = name;
    document.title = `Zalo Call - ${name}`;
    $('initial').textContent = name.trim().charAt(0).toUpperCase();
  }
  avatar = ZwcNative.zaloImage(avatar);
  if (avatar) {
    $('avatar').src = avatar;
    $('avatar').hidden = false;
    $('initial').hidden = true;
    $('backdrop').style.backgroundImage = `url("${encodeURI(avatar)}")`;
  }
}

// A voice call has no camera: its pill stays, greyed out, as in Zalo PC.
function setVideoMode(on) {
  call.video = on;
  document.body.classList.toggle('video', on);
  for (const b of document.querySelectorAll('#cam, .chev[data-kind="videoinput"]')) b.disabled = !on;
  updateShareButton();
}

// ---- protocol helpers --------------------------------------------------------
function extendData(server, publicAddr, extra = {}) {
  const p2p = [];
  if (publicAddr && publicAddr.includes('|')) {
    const [ip, port] = publicAddr.split('|');
    p2p.push({ ip, port: Number(port), type: 1 });
  }
  return jsonCpp({
    callType: call.video ? 1 : 0, fecTP: 0, gccAudio: 1, gccEarlyCall: 0, gccMode: 1, gccSVLR: 1, maxFT: 60, newZrtc: 1,
    p2p, packetMode: 2, platform: 2, sP2P: 0,
    serverAddr: [{ rtcp: server.rtcpaddr, rtcpIPv6: server.rtcpIPv6 || '', rtp: server.rtpaddr, rtpIPv6: server.rtpIPv6 || '', tpType: 0 }],
    spTcp: 1, srtcp: 0, srtpMode: 1, supportCallBusy: 1, supportHevcDecode: 0, tpType: 0,
    video: { codec: [{ name: 'h264', payload: 97 }] },
    ...extra,
  });
}

// What the call setup says about media encryption, for the log: names and
// lengths only, never a key.
function srtpInfo(cfg) {
  const c = parseMaybeJson(cfg) || {};
  return { srtpMode: c.srtpMode, srtpKey: typeof c.srtpKey === 'string' ? c.srtpKey.length : 0, keys: Object.keys(c).join(',') };
}
const srtpKeyOf = (cfg) => { const k = (parseMaybeJson(cfg) || {}).srtpKey; return typeof k === 'string' && k.length >= 30 ? k : undefined; };
function peerInfo(ext) {
  const e = parseMaybeJson(ext) || {};
  return { platform: e.platform, srtpMode: e.srtpMode, srtcp: e.srtcp, packetMode: e.packetMode, newZrtc: e.newZrtc, callType: e.callType };
}

// ---- Zalo API ------------------------------------------------------------------
const cancelCall = () => zalo('/api/voicecall/cancel', { callerId: call.peerId, callId: call.callId, callType: call.video ? 1 : 0, status: 0 });
const endCall = () => zalo('/api/voicecall/endcall', { uidTo: call.peerId, callId: call.callId, status: 3 });
// isOnCam 1 = camera on; isOnMic 1 = muted; -1 = unchanged
const sendConf = (isOnCam, isOnMic) => zalo('/api/voicecall/conf', { calleeId: call.peerId, callId: call.callId, isOnCam, isOnMic, data: '' }, false);

function logEndCall(status, duration) {
  const st = call.svc.lastStats || {};
  const params = {
    call_id: call.callId, partner_id: call.peerId, status, duration, role: call.role === 'caller',
    logdata: JSON.stringify({
      Codec: ['opus/16000/1', '20'], NewZRTC: 1, RxTotalPkt: st.rxAudio || 0, SrtpMode: 1,
      TxTotalPkt: st.txAudio || 0, sysInfo: 'zalo-web-call',
    }),
  };
  ext.runtime.sendMessage({ type: 'logEndCall', params })
    .then((r) => log('/api/voicecall/logendcall', r && r.ok ? 'ok' : `lỗi ${(r && (r.error_message || r.error)) || ''}`)).catch(() => {});
}

// ---- media ------------------------------------------------------------------------
async function openMedia({ camera }) {
  call.svc = new Service(ext, log);
  await call.svc.connect();
  call.svc.onPeerMedia = onPeerMedia;
  call.svc.onClose = (why) => finish(`Mất kết nối zcall-web${why ? ` (${why})` : ''}`);
  call.audio = new Audio(call.svc, log);
  await call.audio.start();
  if (!call.video) return;
  call.vid = new Video(call.svc, log, {
    remote: $('remote'),
    self: $('self'),
    onRemote: (on) => document.body.classList.toggle('has-remote', on),
  });
  call.vid.onScreenEnded = () => toggleScreen(); // stopped from the browser's own bar
  if (camera) await startCamera();
}

async function startCamera() {
  const before = $('status').textContent;
  status('Đang bật camera…');
  try {
    await call.vid.startCamera();
    document.body.classList.add('cam-on');
    setToggle('cam', false, 'Bật camera', 'Tắt camera');
    status(before);
  } catch (e) {
    log('camera', String(e));
    status('Không mở được camera');
  }
}

function stopCamera() {
  call.vid.stopCamera();
  document.body.classList.remove('cam-on');
  setToggle('cam', true, 'Bật camera', 'Tắt camera');
}

// ---- screen share: the screen replaces the camera; the phone is told with 12064 ----
const shareScreen = (on) => zalo('/api/voicecall/requestsharescreen', { uidTo: call.peerId, callId: call.callId, status: on ? 1 : 0 }, false);

function showSharing(on) {
  document.body.classList.toggle('sharing', on);
  document.body.classList.toggle('cam-on', call.vid.cameraOn);
  setToggle('share', on, 'Dừng chia sẻ', 'Chia sẻ màn hình');
  setToggle('cam', !call.vid.cameraOn || on, 'Bật camera', 'Tắt camera');
  for (const b of document.querySelectorAll('#cam, .chev[data-kind="videoinput"]')) b.disabled = on;
}

let shareBusy = false;
async function toggleScreen() {
  if (!call.vid || call.state !== 'connected' || shareBusy) return;
  shareBusy = true;
  try {
    if (call.vid.sharing) {
      await call.vid.stopScreen();
      showSharing(false);
      shareScreen(false);
      sendConf(call.vid.cameraOn ? 1 : 0, -1);
    } else {
      await call.vid.startScreen();
      showSharing(true);
      shareScreen(true);
      sendConf(1, -1);
    }
  } catch (e) {
    if (e.name !== 'NotAllowedError') { log('screen', String(e)); status('Không chia sẻ được màn hình'); }
  } finally {
    shareBusy = false;
  }
}

// ---- call state -------------------------------------------------------------------
// Sharing needs a connected video call (a voice call has no video stream).
function updateShareButton() {
  const ok = call.video && call.state === 'connected';
  $('share').disabled = !ok;
  if (!call.vid || !call.vid.sharing) {
    $('share').title = ok ? 'Chia sẻ màn hình' : call.video ? 'Chia sẻ màn hình (khi đã kết nối)' : 'Chỉ chia sẻ được trong cuộc gọi video';
  }
}

function connected() {
  call.state = 'connected';
  call.startedAt = Date.now();
  call.audio.sending = true;
  if (call.vid) {
    call.vid.sending = true;
    sendConf(call.vid.cameraOn ? 1 : 0, -1);
  }
  status('Đang trong cuộc gọi');
  setPhase('connected');
  updateShareButton();
  startTimer(call.startedAt, () => call.state === 'connected');
}

// logStatus: defaults to CONNECTED after a connected call, NOT_CONNECTED for a
// caller's call that never connected, nothing for a missed incoming call.
async function finish(text, logStatus, byUs = false) {
  if (call.state === 'ended') return;
  const was = call.state;
  call.state = 'ended';
  call.timers.forEach(clearTimeout);
  const duration = was === 'connected' ? Math.round((Date.now() - call.startedAt) / 1000) : 0;
  const logSt = logStatus !== undefined ? logStatus
    : was === 'connected' ? LOG.CONNECTED
      : call.role === 'caller' && call.sessId ? LOG.NOT_CONNECTED : null;

  status(text || 'Đã kết thúc');
  setPhase('ended');
  $('hangup').innerHTML = ICON_CLOSE;
  $('hangup').title = 'Đóng';
  $('hangup').setAttribute('aria-label', 'Đóng');
  document.body.classList.remove('has-remote', 'cam-on');
  log('ended', was);

  if (logSt !== null && call.callId && call.peerId && call.svc) logEndCall(logSt, duration);
  if (call.audio) call.audio.stop();
  if (call.vid) call.vid.stop();
  if (call.svc) {
    await call.svc.op('stop', {}, 'stopped', 1500).catch(() => {});
    call.svc.close();
  }
  if (call.role === 'callee') ext.storage.session.remove(`incoming:${call.callId}`).catch(() => {});
  setTimeout(() => { if (!$('debug').open) window.close(); }, byUs ? CLOSE_AFTER_MS.byUs : CLOSE_AFTER_MS.byPeer);
}

async function hangup() {
  if (call.state === 'ended' || call.state === 'idle') { window.close(); return; }
  if (call.role === 'callee' && call.state === 'incoming') { await reject(); return; }
  if (call.state === 'connected') endCall(); else cancelCall();
  await finish(undefined, undefined, true);
}

// ---- outgoing ---------------------------------------------------------------------
async function outgoing(uid) {
  call.role = 'caller';
  call.peerId = String(uid);
  call.callId = newCallId();
  setVideoMode(q.get('video') === '1');
  setPeer(q.get('name') || `UID ${uid}`, q.get('avatar'));
  setPhase('outgoing');
  status('Đang kết nối…');
  await openMedia({ camera: true });

  status('Đang gọi…');
  call.state = 'calling';
  const r = await zalo('/api/voicecall/requestcall', { calleeId: call.peerId, callId: call.callId, codec: '[]\n', typeRequest: call.video ? 3 : 1 });
  const d = r.data || {};
  if (!r.ok || d.status || !Array.isArray(d.servers) || !d.servers.length) {
    await finish(`Zalo không cho gọi (${r.error_code ?? r.error ?? d.status})`);
    return;
  }
  call.sessId = d.sessId;
  log('zrtc_config', srtpInfo(d.zrtc_config));
  const prepared = await call.svc.op('prepare', {
    role: 'caller', callId: call.callId, localUid: Number(d.fromId), peerUid: Number(d.toId),
    sessId: d.sessId, servers: d.servers.map((s) => s.rtpaddr), srtpKey: srtpKeyOf(d.zrtc_config),
  }, 'prepared');
  if (!prepared.ok) {
    cancelCall();
    await finish('Không tới được máy chủ relay của Zalo (UDP bị chặn?)');
    return;
  }
  log('relay', prepared.best.server, `${prepared.best.rttMs} ms`, `${prepared.answered}/${d.servers.length}`);
  const server = d.servers.find((s) => s.rtpaddr === prepared.best.server) || d.servers[0];
  const req = await zalo('/api/voicecall/request', {
    calleeId: call.peerId, rtcpAddress: server.rtcpaddr, rtpAddress: server.rtpaddr, codec: CODEC,
    session: d.sessId, callId: call.callId, extendData: extendData(server, prepared.best.publicAddr), subCommand: 3,
  });
  if (!req.ok) { await finish('Zalo từ chối yêu cầu gọi'); return; }
  timer(() => { if (call.state === 'calling') { cancelCall(); finish('Không liên lạc được'); } }, CALL_SETUP_TIMEOUT_MS);
}

async function callerStart(server) {
  if (call.state !== 'calling' && call.state !== 'ringing') return;
  call.state = 'starting';
  status('Đang kết nối…');
  try {
    const s = await call.svc.op('start', { server }, 'started');
    log('media on', s.server);
  } catch (e) {
    endCall();
    await finish(String(e.message || e));
    return;
  }
  zalo('/api/voicecall/answerack', { calleeId: call.peerId, callId: call.callId, status: 0 });
  connected();
}

// The peer sends audio only after answering: start on it if `answer` got lost.
function onPeerMedia(server) {
  log('peer media from', server);
  if (call.role !== 'caller') return;
  timer(() => {
    if (call.state === 'calling' || call.state === 'ringing') {
      log('no answer event: starting on the peer media');
      callerStart(server);
    }
  }, PEER_MEDIA_GRACE_MS);
}

function onCallerEvent(act, d) {
  if (act === 'ring_ring' && call.state === 'calling') {
    call.state = 'ringing';
    status('Đang đổ chuông…');
    timer(() => { if (call.state === 'ringing') { cancelCall(); finish('Không trả lời'); } }, RING_TIMEOUT_MS);
  } else if (act === 'answer') {
    const p = parseMaybeJson(d.params);
    const st = Number(d.status || p.status || 0);
    if (st !== 0) finish(st === 3 ? 'Người nhận từ chối' : 'Người nhận không nghe được', LOG.DECLINED);
    else {
      log('answer from', peerInfo(p.extendData));
      callerStart(p.rtpSerIp || null);
    }
  }
}

// ---- incoming ---------------------------------------------------------------------
async function incoming(callId) {
  const key = `incoming:${callId}`;
  const d = (await ext.storage.session.get(key))[key];
  if (!d) { status('Không còn thông tin cuộc gọi'); return; }
  const p = parseMaybeJson(d.params);
  call.incoming = d;
  call.role = 'callee';
  call.state = 'incoming';
  call.callId = Number(d.callId);
  call.peerId = String(d.uidN);
  call.sessId = d.session || p.sessId;
  setVideoMode(parseMaybeJson(p.extendData).callType === 1);
  call.zrtcConfig = p.zrtc_config ?? d.zrtc_config;
  log('request from', peerInfo(p.extendData), 'zrtc_config', srtpInfo(call.zrtcConfig));
  setPeer(p.Dname || 'Cuộc gọi đến', p.avatar);
  setPhase('incoming');
  status(call.video ? 'Cuộc gọi video đến' : 'Cuộc gọi thoại đến');
  zalo('/api/voicecall/ringring', { callerId: call.peerId, callId: call.callId, status: 0 });
  timer(() => { if (call.state === 'incoming') finish('Cuộc gọi nhỡ'); }, RING_TIMEOUT_MS);
}

function answerWith(status, more = {}) {
  return zalo('/api/voicecall/answer', {
    callerId: call.peerId, callId: call.callId, status, session_id: call.sessId,
    codec: '[]\n', extendData: '{}\n', rtcpAddress: '', rtpAddress: '', ...more,
  }, false);
}

async function accept(withCamera) {
  if (call.state !== 'incoming') return;
  const d = call.incoming;
  call.state = 'connecting';
  setPhase('outgoing');
  status('Đang kết nối…');
  try {
    await openMedia({ camera: withCamera });
  } catch (e) {
    await answerWith(3);
    await finish(String(e.message || e));
    return;
  }
  const prepared = await call.svc.op('prepare', {
    role: 'callee', callId: call.callId, localUid: Number(d.uidTo), peerUid: Number(d.uidFrom),
    sessId: call.sessId, servers: [d.rtpAddress], srtpKey: srtpKeyOf(call.zrtcConfig),
  }, 'prepared').catch((e) => ({ ok: false, error: e.message }));
  if (!prepared.ok) log('callee InitZRTP', prepared);
  const server = { rtpaddr: d.rtpAddress, rtcpaddr: d.rtcpAddress };
  await answerWith(0, {
    codec: CODEC, rtcpAddress: d.rtcpAddress, rtpAddress: d.rtpAddress, subCommand: 3,
    extendData: extendData(server, prepared.best && prepared.best.publicAddr, { numServers: 0, select2side: 1, supportCallBusy: 0 }),
  });
  try {
    await call.svc.op('start', { server: d.rtpAddress }, 'started');
  } catch (e) {
    endCall();
    await finish(String(e.message || e));
    return;
  }
  connected();
}

async function reject() {
  await answerWith(3);
  await finish('Đã từ chối', LOG.DECLINED, true);
}

// ---- events from Zalo ---------------------------------------------------------
function onPeerToggle(act, d) {
  const p = parseMaybeJson(d.params);
  const value = Number(p.type !== undefined ? p.type : p.status);
  if (act === 'mute_audio') {
    $('peerMuted').hidden = value !== 1;
  } else if (value === 0) {
    document.body.classList.remove('has-remote');
  } else if (call.vid) {
    call.vid.remote.rearm();
    call.svc.send({ op: 'pli' });
  }
}

ext.runtime.onMessage.addListener((msg) => {
  if (!msg || msg.type !== 'voipEvent' || call.state === 'ended') return;
  const { act } = msg.event;
  const d = msg.event.data || {};
  if (String(d.callId ?? d.id ?? '') !== String(call.callId)) return;
  log('event', act);
  if (['end_call', 'cancel', 'reject', 'busy'].includes(act)) {
    finish(act === 'busy' ? 'Máy bận' : call.state === 'incoming' ? 'Cuộc gọi nhỡ' : 'Bên kia đã kết thúc');
  } else if (act === 'onoff_camera' || act === 'mute_audio') {
    onPeerToggle(act, d);
  } else if (call.role === 'caller') {
    onCallerEvent(act, d);
  } else if (act === 'answer' && call.state === 'incoming') {
    finish('Đã nghe trên thiết bị khác');
  }
});

// ---- controls -----------------------------------------------------------------
$('hangup').onclick = hangup;
$('accept').onclick = () => accept(true);
$('acceptAudio').onclick = () => accept(false);

$('mute').onclick = () => {
  if (!call.audio) return;
  call.audio.muted = !call.audio.muted;
  setToggle('mute', call.audio.muted, 'Bật mic', 'Tắt mic');
  if (call.state === 'connected') sendConf(-1, call.audio.muted ? 1 : 0);
};

$('cam').onclick = async () => {
  if (!call.vid || $('cam').disabled) return;
  $('cam').disabled = true;
  try {
    if (call.vid.cameraOn) stopCamera(); else await startCamera();
    if (call.state === 'connected') sendConf(call.vid.cameraOn ? 1 : 0, -1);
  } finally {
    $('cam').disabled = false;
  }
};

$('share').onclick = toggleScreen;

globalThis.ZwcUi.initDeviceMenu((kind) => (kind === 'audioinput' ? call.audio : call.vid));
globalThis.ZwcUi.initFullscreen();

window.addEventListener('beforeunload', () => {
  if (call.state !== 'ended' && call.state !== 'idle') hangup();
});

(async () => {
  try {
    if (q.get('incoming')) await incoming(q.get('incoming'));
    else if (q.get('outgoing')) await outgoing(q.get('outgoing'));
    else status('Thiếu tham số cuộc gọi');
  } catch (e) {
    log('error', String((e && e.stack) || e));
    if (call.role === 'caller' && call.callId && call.state !== 'idle') cancelCall();
    finish(String(e.message || e));
  }
})();
