// Relays between the chat.zalo.me tab (content.js) and the call window.
'use strict';
// Chrome runs this as a service worker; Firefox loads native.js and sync.js first (manifest).
if (typeof importScripts === 'function') importScripts('native.js', 'sync.js');
const api = globalThis.browser || globalThis.chrome;

const EXT_ORIGIN = api.runtime.getURL('');
const UID_RE = /^\d{5,25}$/;
const API_PATH_RE = /^\/api\/voicecall\/[a-z0-9/]+$/;
// Polling can replay an old "request" after a reload; Zalo itself drops them after 60 s.
const MAX_EVENT_AGE_MS = 120000;
// Zalo PC's sizes: a portrait window for voice, a landscape one for video.
const WINDOW_SIZE = { voice: { width: 460, height: 740 }, video: { width: 970, height: 580 } };
const LOG_RETRY_MS = [0, 1000, 2000, 3000];

let zaloTab = null;
let callWindow = null;

async function findZaloTab() {
  if (zaloTab !== null) {
    try { await api.tabs.get(zaloTab); return zaloTab; } catch (_) { zaloTab = null; }
  }
  const tabs = await api.tabs.query({ url: 'https://chat.zalo.me/*' });
  zaloTab = tabs.length ? tabs[0].id : null;
  return zaloTab;
}

async function zaloApi(path, params, withImei = true) {
  const tab = await findZaloTab();
  if (tab === null) return { ok: false, error: 'Không thấy tab chat.zalo.me đang mở' };
  return globalThis.ZwcSync.sendToTab(tab, { type: 'api', path, params, withImei })
    .catch((e) => ({ ok: false, error: String((e && e.message) || e) }));
}

// Sent from here so it survives the call window closing.
async function logEndCall(params) {
  let r;
  for (const wait of LOG_RETRY_MS) {
    if (wait) await new Promise((res) => setTimeout(res, wait));
    r = await zaloApi('/api/voicecall/logendcall', params);
    if (r && r.ok) break;
  }
  return r;
}

// One call window at a time, like Messenger.
// page: 'call' (1-1) or 'group'.
async function openCallWindow(query, video, page = 'call') {
  if (callWindow !== null) {
    try {
      await api.windows.update(callWindow, { focused: true, drawAttention: true });
      return { ok: false, busy: true };
    } catch (_) { callWindow = null; }
  }
  const url = api.runtime.getURL(`src/${page}.html?${new URLSearchParams(query)}`);
  const size = video ? WINDOW_SIZE.video : WINDOW_SIZE.voice;
  const w = await api.windows.create({ url, type: 'popup', ...size, focused: true });
  callWindow = w.id;
  return { ok: true };
}

// Incoming call data holds the session key: keep it only while a window may need it.
async function dropIncoming() {
  const keys = Object.keys(await api.storage.session.get(null)).filter((k) => k.startsWith('incoming:') || k.startsWith('group:'));
  if (keys.length) await api.storage.session.remove(keys);
}

// Reloaded or updated: the tabs already open still have the old, orphaned content script.
api.runtime.onInstalled.addListener(async () => {
  for (const tab of await api.tabs.query({ url: 'https://chat.zalo.me/*' })) {
    globalThis.ZwcSync.injectContent(tab.id).catch(() => {});
  }
});

api.windows.onRemoved.addListener((id) => {
  if (id !== callWindow) return;
  callWindow = null;
  dropIncoming().catch(() => {});
});

function parseMaybeJson(s) {
  if (s && typeof s === 'object') return s;
  try { return JSON.parse(s); } catch (_) { return {}; }
}

const isVideoRequest = (d) => parseMaybeJson(parseMaybeJson(d.params).extendData).callType === 1;

const isFresh = (d) => !Number(d.ts) || Math.abs(Date.now() - Number(d.ts)) <= MAX_EVENT_AGE_MS;

function onVoip(ev) {
  if (!ev || typeof ev.act !== 'string') return;
  const d = ev.data;
  if (ev.act === 'request') {
    if (!d || !/^\d{1,10}$/.test(String(d.callId)) || !isFresh(d)) return;
    api.storage.session.set({ [`incoming:${d.callId}`]: d })
      .then(() => openCallWindow({ incoming: d.callId }, isVideoRequest(d)));
  } else if (ev.act === 'group_request') {
    const id = d && (d.id ?? d.callId);
    if (!/^\d{1,10}$/.test(String(id)) || !isFresh(d)) return;
    api.storage.session.set({ [`group:${id}`]: d })
      .then(() => openCallWindow({ incoming: id }, true, 'group'));
  } else {
    api.runtime.sendMessage({ type: 'voipEvent', event: ev }).catch(() => {});
  }
}

function startCall(msg) {
  const query = { outgoing: msg.uid, video: msg.video ? '1' : '0' };
  if (msg.name) query.name = String(msg.name).slice(0, 80);
  if (msg.avatar && /^https:\/\//.test(msg.avatar)) query.avatar = msg.avatar;
  return openCallWindow(query, !!msg.video);
}

// The open group, as page-hook.js read it: keep only well-formed fields.
function cleanGroup(gr) {
  if (!gr || !/^\d{1,25}$/.test(String(gr.groupId))) return null;
  const https = (u) => (typeof u === 'string' && /^https:\/\//.test(u) ? u : '');
  const members = (Array.isArray(gr.members) ? gr.members : []).slice(0, 200)
    .filter((m) => m && UID_RE.test(String(m.id)))
    .map((m) => ({ id: String(m.id), name: String(m.name || '').slice(0, 80), avatar: https(m.avatar) }));
  if (!members.length) return null;
  return {
    groupId: String(gr.groupId), name: String(gr.name || '').slice(0, 80), avatar: https(gr.avatar),
    maxUsers: Math.min(Math.max(Number(gr.maxUsers) || 8, 2), 50), members,
  };
}

async function startGroupCall(msg) {
  const group = cleanGroup(msg.group);
  if (!group) return { ok: false, error: 'thông tin nhóm không hợp lệ' };
  const key = `out${Date.now()}`;
  await api.storage.session.set({ [`group:${key}`]: { ...group, video: !!msg.video } });
  return openCallWindow({ outgoing: key }, true, 'group');
}

api.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (!msg || !msg.type || sender.id !== api.runtime.id) return false;
  const fromZalo = !!sender.tab && ((sender.tab.url || sender.url || '').startsWith('https://chat.zalo.me/'));
  const fromExtension = (sender.url || '').startsWith(EXT_ORIGIN);
  if (fromZalo) zaloTab = sender.tab.id;

  const refuse = () => { sendResponse({ ok: false, error: 'refused' }); return false; };
  const reply = (promise) => { promise.then(sendResponse); return true; };

  switch (msg.type) {
    case 'voip':
      if (fromZalo) onVoip(msg.event);
      return false;
    case 'zaloApi':
      if (!fromExtension || !API_PATH_RE.test(String(msg.path))) return refuse();
      return reply(zaloApi(msg.path, msg.params, msg.withImei));
    case 'logEndCall':
      if (!fromExtension || !msg.params || typeof msg.params !== 'object') return refuse();
      return reply(logEndCall(msg.params));
    case 'startCall':
      if (!(fromZalo || fromExtension) || !UID_RE.test(String(msg.uid))) return refuse();
      return reply(startCall(msg));
    case 'openHistory': {
      if (!(fromZalo || fromExtension) || !/^g?\d{1,25}$/.test(String(msg.convId))) return refuse();
      const query = new URLSearchParams({ conv: msg.convId });
      if (Number.isFinite(msg.before) && msg.before > 0) query.set('before', String(Math.floor(msg.before)));
      return reply(api.tabs.create({ url: api.runtime.getURL(`src/history.html?${query}`) }).then(() => ({ ok: true })));
    }
    case 'startGroupCall':
      if (!fromZalo) return refuse();
      return reply(startGroupCall(msg));
    case 'store': // the local archive, from the options page
      if (!fromExtension) return refuse();
      return reply(globalThis.ZwcSync.handle(msg));
    default:
      return false;
  }
});
