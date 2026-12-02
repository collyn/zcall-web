// Group call window, calling a group or called by one. Signalling: /api/voicecall/group/*
// (no imei), events `group_*`; media: zcall-web in group mode (SFU).
// Zalo ids (19 digits) stay strings: they do not fit a JS number. Media UIDs (9 digits) are numbers.
'use strict';
const { Service, Audio, Video, RemoteVideo } = globalThis.ZwcMedia;
const { ext, $, log, status, setPhase, setToggle, jsonCpp, parseMaybeJson, newCallId, zalo, startTimer, ICON_CLOSE } = globalThis.ZwcUi;

const q = new URLSearchParams(location.search);

const RING_TIMEOUT_MS = 45000;
const NO_ANSWER_MS = 60000; // we called and nobody joined
const PING_DEFAULT_MS = { caller: 9000, callee: 10000 };
const MEDIA_IDLE_MS = 10000; // a failing 12097 ends the call only after this long without media
const GREET_AGAIN_MS = 2000;
const SPEAKING_LEVEL = 50; // -dBov
const SPEAKING_HOLD_MS = 600;
const CLOSE_AFTER_MS = { byUs: 800, byPeer: 3000 };
const IN_CALL = 3;

const g = {
  state: 'idle', role: 'callee', callId: 0, hostCall: 0, groupId: 0, localUid: 0, callType: 0, session: '', servers: [], zrtc: {},
  pingMs: PING_DEFAULT_MS.callee, joinedAt: 0, answered: false, invited: new Map(), uidToZalo: new Map(), lastMediaAt: 0, svc: null, audio: null, cam: null,
  share: null, shareId: 0, members: new Map(), greeted: new Set(), timers: [],
};
const timer = (fn, ms) => { g.timers.push(setTimeout(fn, ms)); };

// ---- signalling ---------------------------------------------------------------------
const api = (name, params) => zalo(`/api/voicecall/group/${name}`, params, false);
const ids = () => ({ callId: g.callId, hostCall: g.hostCall });
const ourState = () => ({
  callId: g.callId, hostCall: g.hostCall, userId: g.localUid, callstate: IN_CALL,
  audiostate: g.audio && g.audio.muted ? 1 : 0, videostate: g.cam && g.cam.cameraOn ? 0 : 1,
});

const ringring = () => api('ringring', { ...ids(), data: jsonCpp({ callType: 1, extraData: '', status: 1 }) });
const answer = (status) => api('answer', { ...ids(), data: jsonCpp({ callType: g.callType, codec: '', extendData: '', groupId: g.groupId, status }) });
const broadcast = () => api('broadcast', ourState());
const shareSignal = (on) => api('sharescreen', {
  userId: g.localUid, callId: g.callId, hostCall: g.hostCall, status: on ? 1 : 0,
  audiostate: ourState().audiostate, videostate: ourState().videostate, data: jsonCpp({ shareScreenId: g.shareId }),
});

async function ping() {
  if (g.state !== 'connected') return;
  const r = await api('ping', ourState());
  const err = Number(findField(r.data, 'error') ?? 0);
  // -3 "List incall empty" is normal while it still rings
  if (err && err !== -3 && Date.now() - g.lastMediaAt > MEDIA_IDLE_MS) finish('Mất kết nối với cuộc gọi', { signal: true });
  else timer(ping, g.pingMs);
}

function sayGoodbye() {
  const duration = Math.round((Date.now() - g.joinedAt) / 1000);
  const st = (g.svc && g.svc.lastStats) || {};
  api('endcall', { ...ids(), data: jsonCpp({ callType: g.callType, duration, extraData: '', groupId: g.groupId, status: 0 }) });
  api('finish', {
    callId: g.callId, callType: g.callType, duration, hostCall: g.hostCall, joinTime: g.joinedAt, status: 50,
    data: JSON.stringify({ Codec: ['opus/16000/1', '20'], RxTotalPkt: st.rxAudio || 0, TxTotalPkt: st.txAudio || 0, sysInfo: 'zalo-web-call' }),
  });
}

// A field anywhere in an answer: at the top, or inside its `data` / `params` JSON strings.
function findField(v, key, depth = 0) {
  const o = parseMaybeJson(v);
  if (!o || typeof o !== 'object' || depth > 3) return undefined;
  if (o[key] !== undefined) return o[key];
  return findField(o.data, key, depth + 1) ?? findField(o.params, key, depth + 1);
}

// 12097's interval: seconds below 1000, else ms.
function intervalMs(v, fallback) {
  const n = Number(v);
  if (!n) return fallback;
  return n < 1000 ? n * 1000 : n;
}

// ---- members and tiles ------------------------------------------------------------
function initialOf(name) { return (name || '?').trim().charAt(0).toUpperCase(); }

function makeTile(name, avatar) {
  const tile = $('tileTpl').content.firstElementChild.cloneNode(true);
  tile.querySelector('.tname').textContent = name || 'Thành viên';
  tile.querySelector('.tinitial').textContent = initialOf(name);
  const img = tile.querySelector('.tava img');
  avatar = ZwcNative.zaloImage(avatar);
  if (avatar) {
    img.src = avatar;
    img.hidden = false;
    tile.querySelector('.tinitial').hidden = true;
  }
  return tile;
}

function layoutGrid() {
  const n = Math.max(1, $('grid').children.length);
  const cols = Math.ceil(Math.sqrt(n));
  $('grid').style.setProperty('--cols', String(cols));
  $('grid').style.setProperty('--rows', String(Math.ceil(n / cols)));
}

const STATE_TEXT = { calling: 'Đang gọi…', ringing: 'Đang đổ chuông…', joining: 'Đang vào', incall: '' };

function member(uid) {
  let m = g.members.get(uid);
  if (m) return m;
  m = { uid, name: '', avatar: '', state: 'calling', muted: false, camOff: true, tile: null, video: null };
  // someone we invited: take over the tile shown for their Zalo id
  // (by the toId <-> noise pairing; else it replaces any one, named only if we invited one person)
  const mapped = g.uidToZalo.get(uid);
  const zid = g.invited.has(mapped) ? mapped : g.invited.keys().next().value;
  const inv = zid && g.invited.get(zid);
  if (inv) {
    if (zid === mapped || g.invited.size === 1) { m.name = inv.name; m.avatar = inv.avatar; }
    inv.tile.remove();
    g.invited.delete(zid);
  }
  g.members.set(uid, m);
  return m;
}

function render(m) {
  if (m.state === 'left') return;
  if (!m.tile) {
    m.tile = makeTile(m.name, m.avatar);
    m.tile.dataset.uid = String(m.uid);
    $('grid').append(m.tile);
    tileObserver.observe(m.tile);
    layoutGrid();
  }
  m.tile.querySelector('.tstate').textContent = STATE_TEXT[m.state] ?? '';
  m.tile.querySelector('.tmuted').hidden = !m.muted;
  if (m.camOff) m.tile.classList.remove('has-video');
}

function setMember(uid, patch) {
  if (!uid || uid === g.localUid || uid === g.shareId) return null;
  const m = member(uid);
  const wasIn = m.state === 'incall';
  if (patch.state === 'ringing' && m.state === 'incall') delete patch.state;
  if (patch.camOff === false && m.camOff && m.video) m.video.rearm(); // show the picture again when it comes
  Object.assign(m, patch);
  render(m);
  if (m.state === 'incall' && !wasIn) {
    g.answered = true;
    greet(uid);
  }
  return m;
}

// A newcomer does not know our mic / camera state: say it now and once more 2 s later.
function greet(uid) {
  if (g.state !== 'connected' || g.greeted.has(uid)) return;
  g.greeted.add(uid);
  broadcast();
  timer(broadcast, GREET_AGAIN_MS);
}

function memberLeft(uid) {
  const m = g.members.get(uid);
  if (!m || m.state === 'left') return;
  m.state = 'left';
  if (m.tile) { tileObserver.unobserve(m.tile); m.tile.remove(); m.tile = null; layoutGrid(); }
  if (m.video) { m.video.close(); m.video = null; }
  if (g.audio) g.audio.drop(uid);
  checkAlone();
}

// Nobody else in the call any more (after someone was).
function checkAlone() {
  if (g.state !== 'connected' || !g.answered) return;
  if (![...g.members.values()].some((m) => m.state === 'incall')) finish('Mọi người đã rời cuộc gọi', { signal: true });
}

// Which quality the SFU should send each member: by its tile's width.
const tileObserver = new ResizeObserver((entries) => {
  if (!g.svc) return;
  for (const e of entries) {
    const ssrc = Number(e.target.dataset.uid);
    if (ssrc) g.svc.send({ op: 'tile', ssrc, width: Math.round(e.contentRect.width * devicePixelRatio) });
  }
});

const speakingTimers = new Map();
function onLevel(uid, level) {
  const m = g.members.get(uid);
  if (!m || !m.tile || level == null || level > SPEAKING_LEVEL) return;
  m.tile.classList.add('speaking');
  clearTimeout(speakingTimers.get(uid));
  speakingTimers.set(uid, setTimeout(() => m.tile && m.tile.classList.remove('speaking'), SPEAKING_HOLD_MS));
}

function onMemberVideo(f) {
  g.lastMediaAt = Date.now();
  const m = setMember(f.ssrc, { state: 'incall' });
  if (!m || !m.tile) return;
  if (!m.video) {
    m.video = new RemoteVideo(g.svc, log, m.tile.querySelector('canvas'), {
      ssrc: f.ssrc, onPicture: () => { m.camOff = false; m.tile && m.tile.classList.add('has-video'); },
    });
  }
  m.video.push(f);
}

// ---- host events ------------------------------------------------------------------
function onHostEvent(m) {
  switch (m.op) {
    case 'plan':
      log('video plan', `${m.width}x${m.height}@${m.fps}`, `${m.kbps} kbps`);
      g.cam.setPlan({ width: m.width, height: m.height, fps: m.fps, kbps: m.kbps, keyMs: m.keyMs });
      g.shareKbps = m.shareKbps;
      break;
    case 'roster': {
      const inRoom = new Set(m.uids);
      for (const uid of inRoom) setMember(uid, { state: 'incall' });
      for (const mm of g.members.values()) if (mm.state === 'incall' && !inRoom.has(mm.uid)) memberLeft(mm.uid);
      checkAlone();
      break;
    }
    case 'memberLeft': memberLeft(m.uid); break;
    case 'removed': finish(m.reason === 2 ? 'Bạn đã bị mời ra khỏi cuộc gọi' : 'Trưởng nhóm đã kết thúc cuộc gọi', { signal: true }); break;
    default:
  }
}

// ---- media --------------------------------------------------------------------------
async function openMedia(camera) {
  g.svc = new Service(ext, log);
  await g.svc.connect();
  g.svc.onClose = (why) => finish(`Mất kết nối zcall-web${why ? ` (${why})` : ''}`);
  g.svc.onEvent = onHostEvent;
  g.audio = new Audio(g.svc, log);
  await g.audio.start();
  g.svc.onAudio = (opus, ssrc, level) => {
    g.lastMediaAt = Date.now();
    if (!setMember(ssrc, { state: 'incall' })) return;
    g.audio.decode(opus, ssrc);
    onLevel(ssrc, level);
  };
  g.svc.onVideo = onMemberVideo;
  g.svc.onKeyFrame = (why, which) => (which === 'share' ? g.share : g.cam)?.keyFrame(why);
  g.cam = new Video(g.svc, log, { self: selfTile().querySelector('video') });
  if (camera) await toggleCamera(true);
}

function selfTile() {
  let t = $('grid').querySelector('.tile.self');
  if (t) return t;
  t = makeTile('Bạn', '');
  t.classList.add('self');
  t.prepend(Object.assign(document.createElement('video'), { muted: true, playsInline: true, autoplay: true }));
  $('grid').prepend(t);
  layoutGrid();
  return t;
}

async function toggleCamera(on) {
  try {
    if (on) await g.cam.startCamera(); else g.cam.stopCamera();
  } catch (e) {
    log('camera', String(e));
    status('Không mở được camera');
  }
  const camOn = g.cam.cameraOn;
  selfTile().classList.toggle('cam-on', camOn);
  setToggle('cam', !camOn, 'Bật camera', 'Tắt camera');
  if (g.state === 'connected') {
    g.svc.send({ op: 'camera', on: camOn });
    broadcast();
  }
}

// Our screen goes on its own peer (UID = shareScreenId from 12044).
let shareBusy = false;
async function toggleShare() {
  if (g.state !== 'connected' || shareBusy) return;
  shareBusy = true;
  try {
    if (g.share) {
      g.share.stop();
      g.share = null;
      g.svc.send({ op: 'shareStop' });
      shareSignal(false);
    } else {
      if (!g.shareId) {
        const r = await shareSignal(true);
        g.shareId = Number(findField(r.data, 'shareScreenId')) || 0;
        if (!g.shareId) throw new Error('máy chủ không cấp shareScreenId');
      }
      const share = new Video(g.svc, log, { self: $('shareSrc'), sendOp: 'shareVideo' });
      share.onScreenEnded = () => { if (g.share === share) toggleShare(); };
      await share.startScreen();
      const started = await g.svc.op('shareStart', { shareId: g.shareId }, 'shareStarted');
      if (!started.ok) { share.stop(); throw new Error('máy chủ không nhận luồng chia sẻ'); }
      share.sending = true;
      g.share = share;
      shareSignal(true);
    }
    setToggle('share', !!g.share, 'Dừng chia sẻ', 'Chia sẻ màn hình');
  } catch (e) {
    if (e.name !== 'NotAllowedError') { log('screen', String(e)); status('Không chia sẻ được màn hình'); }
  } finally {
    shareBusy = false;
  }
}

// ---- calling a group ----------------------------------------------------------------
let outgoingGroup = null;

async function outgoing(key) {
  const d = (await ext.storage.session.get(`group:${key}`))[`group:${key}`];
  if (!d) { status('Không còn thông tin nhóm'); setPhase('ended'); return; }
  outgoingGroup = d;
  g.role = 'caller';
  g.callType = d.video ? 1 : 0;
  g.pingMs = PING_DEFAULT_MS.caller;
  ext.storage.session.remove(`group:${key}`).catch(() => {});
  setHeader(d.name || 'Nhóm', d.avatar);
  showPicker(d);
}

function setHeader(name, avatar) {
  $('title').textContent = name;
  document.title = `Zalo Call - ${name}`;
  $('initial').textContent = initialOf(name);
  avatar = ZwcNative.zaloImage(avatar);
  if (avatar) { $('avatar').src = avatar; $('avatar').hidden = false; $('initial').hidden = true; }
}

// Whom to call: at most maxUsers - 1 others (Zalo PC's member picker).
function showPicker(d) {
  const max = d.maxUsers - 1;
  setPhase('picking');
  status(`Gọi ${d.video ? 'video' : 'thoại'} nhóm`);
  $('picker').hidden = false;
  $('pickHint').textContent = `Chọn tối đa ${max} người`;
  const list = $('pickList');
  for (const [i, m] of d.members.entries()) {
    const li = document.createElement('li');
    const label = document.createElement('label');
    const box = Object.assign(document.createElement('input'), { type: 'checkbox', value: m.id, checked: i < max });
    let face;
    if (ZwcNative.zaloImage(m.avatar)) face = Object.assign(document.createElement('img'), { src: ZwcNative.zaloImage(m.avatar), alt: '' });
    else face = Object.assign(document.createElement('span'), { className: 'pinitial', textContent: initialOf(m.name) });
    label.append(box, face, document.createTextNode(m.name || `Thành viên …${m.id.slice(-4)}`));
    li.append(label);
    list.append(li);
  }
  const boxes = () => [...list.querySelectorAll('input')];
  const update = () => {
    const n = boxes().filter((b) => b.checked).length;
    for (const b of boxes()) b.disabled = !b.checked && n >= max;
    $('pickStart').disabled = n === 0;
  };
  list.onchange = update;
  update();
  $('pickStart').onclick = () => {
    const chosen = boxes().filter((b) => b.checked).map((b) => d.members.find((m) => m.id === b.value));
    $('picker').hidden = true;
    callGroup(d, chosen).catch((e) => { log('error', String((e && e.stack) || e)); finish(String(e.message || e)); });
  };
}

// requestcall -> InitZRTP as host -> request (+ partners) -> broadcast, ping.
async function callGroup(d, chosen) {
  const zids = chosen.map((m) => m.id);
  g.callId = newCallId();
  g.state = 'calling';
  setPhase('outgoing');
  status('Đang gọi nhóm…');
  for (const m of chosen) {
    const tile = makeTile(m.name || `…${m.id.slice(-4)}`, m.avatar);
    tile.querySelector('.tstate').textContent = STATE_TEXT.calling;
    $('grid').append(tile);
    g.invited.set(m.id, { ...m, tile });
  }
  layoutGrid();
  await openMedia(d.video);

  const r = await api('requestcall', {
    groupId: d.groupId, callId: g.callId, typeRequest: 1,
    data: jsonCpp({ extraData: '', groupAvatar: d.avatar, groupId: d.groupId, groupName: d.name, maxUsers: d.maxUsers, noiseId: jsonCpp(zids) }),
    partners: jsonCpp(zids),
  });
  const f = (k) => findField(r.data, k);
  const setting = parseMaybeJson(f('callSetting'));
  g.hostCall = Number(f('hostCall')) || 0;
  g.localUid = g.hostCall;
  g.callId = Number(f('callId')) || g.callId;
  const gid = Number(f('groupId')) || 0;
  g.groupId = gid < 0x7fffffff ? gid : 0;
  g.session = setting.session || '';
  g.servers = (setting.servers || []).map((s) => s.rtpaddr || s.rtp || s.rtpAddress).filter(Boolean);
  g.zrtc = parseMaybeJson(setting.zrtcConfig);
  g.pingMs = intervalMs(f('interval'), PING_DEFAULT_MS.caller);
  if (!r.ok || Number(f('status') || 0) !== 0 || !g.hostCall || !g.session || !g.servers.length) {
    await finish(`Zalo không cho gọi nhóm (${f('msg') || r.error_message || r.error || f('status')})`);
    return;
  }
  mapInvited(f('toId'), f('noise'));

  const prepared = await g.svc.op('prepare', {
    group: true, role: 'caller', callId: g.callId, localUid: g.localUid, hostCall: g.hostCall,
    sessId: g.session, servers: g.servers, zrtcConfig: g.zrtc,
  }, 'prepared');
  if (!prepared.ok) { await finish('Máy chủ cuộc gọi nhóm từ chối'); return; }
  log('sfu', prepared.best.server, `${prepared.best.rttMs} ms`, prepared.layout || '');
  if (prepared.encrypted === false) { $('plainWarn').hidden = false; log('media', 'không mã hoá (không có srtpKey)'); }
  await g.svc.op('start', { server: prepared.best.server }, 'started');
  connected();

  const srv = (setting.servers || []).find((s) => (s.rtpaddr || s.rtp || s.rtpAddress) === prepared.best.server) || {};
  const req = await api('request', {
    callId: g.callId, callType: g.callType,
    data: jsonCpp({
      codec: '', data: jsonCpp({ groupAvatar: d.avatar, groupName: d.name, hostCall: g.hostCall, maxUsers: d.maxUsers, noiseId: zids }),
      extendData: '', rtcpAddress: srv.rtcpaddr || '', rtcpAddressIPv6: srv.rtcpaddrIPv6 || srv.rtcpIPv6 || '',
      rtpAddress: srv.rtpaddr || prepared.best.server, rtpAddressIPv6: srv.rtpaddrIPv6 || srv.rtpIPv6 || '',
    }),
    session: g.session, partners: jsonCpp(zids), groupId: d.groupId,
  });
  mapInvited(findField(req.data, 'toId'));
  broadcast();
  timer(ping, g.pingMs);
  timer(() => { if (!g.answered) { cancelCall(); finish('Không ai tham gia'); } }, NO_ANSWER_MS);
}

// The media UIDs being rung, paired with the Zalo ids we invited when the lists line up.
function mapInvited(toId, noise) {
  const uids = (Array.isArray(toId) ? toId : parseMaybeJson(toId)) || [];
  const zids = Array.isArray(noise) ? noise : [];
  if (zids.length === uids.length) uids.forEach((u, i) => g.uidToZalo.set(Number(u), String(zids[i])));
  for (const u of uids) setMember(Number(u), { state: 'calling' });
}

const cancelCall = () => api('cancel', { ...ids(), data: jsonCpp({ callType: g.callType, duration: 0, extraData: '', groupId: g.groupId }) });

// ---- called by a group ------------------------------------------------------------
async function incoming(id) {
  const key = `group:${id}`;
  const d = (await ext.storage.session.get(key))[key];
  if (!d) { status('Không còn thông tin cuộc gọi'); setPhase('ended'); return; }
  const setting = parseMaybeJson(d.callSetting);
  g.callId = Number(d.id ?? d.callId);
  g.hostCall = Number(d.hostCall);
  g.groupId = Number(d.groupId) || 0;
  g.localUid = Number(d.receiverId);
  g.callType = Number(d.callType) === 1 ? 1 : 0;
  g.session = setting.session || d.session || '';
  g.servers = (setting.servers || []).map((s) => s.rtpaddr || s.rtp || s.rtpAddress).filter(Boolean);
  g.zrtc = parseMaybeJson(setting.zrtcConfig);
  g.pingMs = intervalMs(d.interval, PING_DEFAULT_MS.callee);
  g.state = 'incoming';

  setHeader(d.groupName || 'Gọi nhóm', d.groupAvatar);
  status(`${d.Dname || 'Ai đó'} mời bạn vào cuộc gọi ${g.callType ? 'video' : 'thoại'} nhóm`);
  setPhase('incoming');

  for (const p of parseMaybeJson(d.partnerInfo) || []) {
    setMember(Number(p.userId), {
      name: p.name, avatar: p.avatar, state: Number(p.callState) === IN_CALL ? 'incall' : 'ringing',
      muted: Number(p.audioState) === 1, camOff: Number(p.videoState) === 1,
    });
  }
  if (!g.session || !g.servers.length || !g.localUid) {
    status('Không tham gia được cuộc gọi này (thiếu thông tin máy chủ)');
    return;
  }
  ringring();
  timer(() => { if (g.state === 'incoming') finish('Cuộc gọi nhỡ'); }, RING_TIMEOUT_MS);
}

async function accept(withCamera) {
  if (g.state !== 'incoming') return;
  g.state = 'connecting';
  setPhase('outgoing');
  status('Đang vào cuộc gọi…');
  try {
    await openMedia(withCamera);
    const prepared = await g.svc.op('prepare', {
      group: true, role: 'callee', callId: g.callId, localUid: g.localUid, hostCall: g.hostCall,
      sessId: g.session, servers: g.servers, zrtcConfig: g.zrtc,
    }, 'prepared');
    if (!prepared.ok) throw new Error('Máy chủ cuộc gọi nhóm từ chối');
    log('sfu', prepared.best.server, `${prepared.best.rttMs} ms`, prepared.layout || '');
  if (prepared.encrypted === false) { $('plainWarn').hidden = false; log('media', 'không mã hoá (không có srtpKey)'); }
    await g.svc.op('start', { server: prepared.best.server }, 'started');
  } catch (e) {
    answer(3);
    finish(String(e.message || e));
    return;
  }
  connected();
  answer(0);
  broadcast();
  timer(ping, g.pingMs);
}

function connected() {
  g.state = 'connected';
  g.joinedAt = Date.now();
  g.lastMediaAt = Date.now();
  g.audio.sending = true;
  g.cam.sending = true;
  g.svc.send({ op: 'camera', on: g.cam.cameraOn }); // the ZaviPing "sending video" byte
  setPhase('connected');
  $('share').disabled = false;
  startTimer(g.joinedAt, () => g.state === 'connected');
  for (const m of g.members.values()) if (m.state === 'incall') greet(m.uid);
}

// signal: tell the server we left (12438 + 12446); only for a call we were in.
async function finish(text, { signal = false, byUs = false } = {}) {
  if (g.state === 'ended') return;
  const was = g.state;
  g.state = 'ended';
  g.timers.forEach(clearTimeout);
  status(text || 'Đã rời cuộc gọi');
  setPhase('ended');
  $('hangup').innerHTML = ICON_CLOSE;
  $('hangup').title = 'Đóng';
  log('ended', was);
  if (signal && was === 'connected') sayGoodbye();
  if (g.share) g.share.stop();
  if (g.cam) g.cam.stop();
  if (g.audio) g.audio.stop();
  for (const m of g.members.values()) if (m.video) m.video.close();
  if (g.svc) {
    await g.svc.op('stop', {}, 'stopped', 1500).catch(() => {});
    g.svc.close();
  }
  ext.storage.session.remove(`group:${g.callId}`).catch(() => {});
  setTimeout(() => { if (!$('debug').open) window.close(); }, byUs ? CLOSE_AFTER_MS.byUs : CLOSE_AFTER_MS.byPeer);
}

async function hangup() {
  if (g.state === 'ended' || g.state === 'idle') { window.close(); return; }
  if (g.state === 'incoming') {
    await answer(3);
    finish('Đã từ chối', { byUs: true });
  } else if (g.role === 'caller' && !g.answered) {
    if (g.hostCall) cancelCall();
    finish('Đã huỷ cuộc gọi', { byUs: true });
  } else {
    finish(undefined, { signal: true, byUs: true });
  }
}

// ---- events from Zalo --------------------------------------------------------
ext.runtime.onMessage.addListener((msg) => {
  if (!msg || msg.type !== 'voipEvent' || g.state === 'ended') return;
  const { act } = msg.event;
  const d = msg.event.data || {};
  if (!act.startsWith('group_') || String(d.id ?? d.callId ?? '') !== String(g.callId)) return;
  const who = Number(d.userId || d.fromId) || 0;
  log('event', act, who);
  switch (act) {
    case 'group_broadcast':
      setMember(who, {
        state: Number(d.callState) === IN_CALL ? 'incall' : 'ringing',
        muted: Number(d.audioState) === 1, camOff: Number(d.videoState) === 1,
      });
      break;
    case 'group_answer':
      if (g.state === 'incoming' && (!who || who === g.localUid)) finish('Đã tham gia trên thiết bị khác');
      else setMember(who, { state: 'incall' });
      break;
    case 'group_ring_ring':
      setMember(who, { state: 'ringing' });
      break;
    case 'group_end_call':
    case 'group_cancel':
      if (g.state === 'incoming' && (!who || who === g.hostCall || who === g.localUid)) finish('Cuộc gọi đã kết thúc');
      else if (who === g.localUid) finish('Đã rời cuộc gọi trên thiết bị khác');
      else memberLeft(who);
      break;
    default:
  }
});

// ---- controls -----------------------------------------------------------------------
$('hangup').onclick = hangup;
$('accept').onclick = () => accept(true);
$('acceptAudio').onclick = () => accept(false);
$('share').onclick = toggleShare;
$('mute').onclick = () => {
  if (!g.audio) return;
  g.audio.muted = !g.audio.muted;
  setToggle('mute', g.audio.muted, 'Bật mic', 'Tắt mic');
  if (g.state === 'connected') broadcast();
};
$('cam').onclick = async () => {
  if (!g.cam || $('cam').disabled) return;
  $('cam').disabled = true;
  try { await toggleCamera(!g.cam.cameraOn); } finally { $('cam').disabled = false; }
};
globalThis.ZwcUi.initDeviceMenu((kind) => (kind === 'audioinput' ? g.audio : g.cam));
globalThis.ZwcUi.initFullscreen();
window.addEventListener('beforeunload', () => { if (g.state !== 'ended' && g.state !== 'idle') hangup(); });

(async () => {
  try {
    if (q.get('incoming')) await incoming(q.get('incoming'));
    else if (q.get('outgoing')) await outgoing(q.get('outgoing'));
    else status('Thiếu tham số cuộc gọi');
  } catch (e) {
    log('error', String((e && e.stack) || e));
    finish(String(e.message || e));
  }
})();
