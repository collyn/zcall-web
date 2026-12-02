// Local archive (background): copies Zalo web's own message store, read by
// page-hook.js, into zcall-web's store in a folder the user picks (options page).
// Opt-in; runs every SYNC_EVERY_MIN minutes while enabled, and on demand.
(() => {
'use strict';
const api = globalThis.browser || globalThis.chrome;
const { Service } = globalThis.ZwcNative;

const ALARM = 'zwc-store-sync';
const SYNC_EVERY_MIN = 2;
// Order matters a little: names first, so a viewer can label conversations early.
const KINDS = ['conversation', 'user', 'group', 'message', 'quote', 'reaction'];
// Zalo web's media stores keep their URLs encrypted; the decrypted messages carry them:
// msgType -> [media kind, URL of the file to keep]
const MEDIA_OF = {
  2: ['image', (m) => m.oriUrl || m.hdUrl || m.normalUrl],
  18: ['video', (m) => m.oriUrl],
  19: ['file', (m) => m.href],
  6: ['link', (m) => m.thumb], // the preview picture; the page itself stays a link
};
const SINCE_MARGIN_MS = 10 * 60 * 1000; // re-send a little of what is already stored
const PUT_MAX_BYTES = 4 * 1024 * 1024; // zcall-web takes up to 8 MB per message
const MEDIA_BATCH = 20;
const MEDIA_BUDGET_MS = 180000;
const HOST_TIMEOUT_MS = 120000;
// Group members' profiles may be fetched from Zalo's server: by hand, else every few hours.
const MEMBERS_EVERY_MS = 6 * 60 * 60 * 1000;
// Bumped when page-hook exports records differently: the next sync re-sends everything.
// v2: message text decrypted through Zalo's DB layer (v1 stored it encrypted).
// v3: media taken from the decrypted messages.
const EXPORT_VERSION = 3;
// zcall-web ops the options page may call directly
const HOST_OPS = new Set(['storeConfig', 'storeSetDir', 'storeBackup', 'storeRestore', 'storeCursor']);

let running = null;

async function withHost(fn) {
  const svc = new Service(api, () => {});
  await svc.connect();
  try { return await fn(svc); } finally { svc.close(); }
}

const call = (svc, op, body, ms = HOST_TIMEOUT_MS) => svc.op(op, body, op, ms);

// After the extension is reloaded or updated, the content script already in an open
// chat.zalo.me tab is orphaned ("Receiving end does not exist"): put a fresh one in and
// try once more. page-hook.js lives in the page itself and keeps running.
const ORPHANED = /Receiving end does not exist|Could not establish connection/i;

async function injectContent(tabId) {
  await api.scripting.executeScript({ target: { tabId }, files: ['src/content.js'] });
}

async function sendToTab(tabId, msg) {
  try {
    return await api.tabs.sendMessage(tabId, msg);
  } catch (e) {
    if (!ORPHANED.test(String((e && e.message) || e))) throw e;
    await injectContent(tabId);
    return api.tabs.sendMessage(tabId, msg);
  }
}

async function zaloTab() {
  const tabs = await api.tabs.query({ url: 'https://chat.zalo.me/*' });
  if (!tabs.length) throw new Error('Không thấy tab chat.zalo.me đang mở');
  return tabs[0].id;
}

// Media rows for the downloadable parts of decrypted messages, grouped by kind.
function mediaOf(messages) {
  const byKind = {};
  for (const r of messages) {
    const rule = MEDIA_OF[Number(r.msgType)];
    const m = r.message;
    if (!rule || !m || typeof m !== 'object') continue;
    const [kind, url] = rule;
    const src = url(m);
    if (typeof src !== 'string' || !src.startsWith('https://')) continue;
    (byKind[kind] = byKind[kind] || []).push({
      mediaId: `${r.msgId}`, convId: r.userId, cliMsgId: r.msgId, fromUid: r.uidFrom || r.fromUid,
      sendDttm: r.sendDttm, src, title: m.title, description: m.description,
    });
  }
  return byKind;
}

function* chunks(records) {
  let batch = [];
  let bytes = 0;
  for (const r of records) {
    const n = JSON.stringify(r).length;
    if (batch.length && bytes + n > PUT_MAX_BYTES) { yield batch; batch = []; bytes = 0; }
    batch.push(r);
    bytes += n;
  }
  if (batch.length) yield batch;
}

// full: re-send every record, not only those newer than the store's cursor. Zalo web can
// receive old history later (its "sync messages" from the phone), which a cursor would skip.
async function syncOnce(full = false) {
  const tab = await zaloTab();
  let fetchProfiles = false;
  const exportPage = async (kind, since, offset) => {
    const r = await sendToTab(tab, { type: 'storeExport', kind, since, offset, fetchProfiles });
    if (!r || !r.ok) throw new Error((r && r.error) || 'trang Zalo không trả lời');
    return r.data;
  };
  return withHost(async (svc) => {
    const { account } = await exportPage('conversation', 0, Number.MAX_SAFE_INTEGER);
    const { storeExportVersion } = await api.storage.local.get('storeExportVersion');
    const fresh = storeExportVersion !== EXPORT_VERSION;
    const cursor = full || fresh ? { message: 0 } : await call(svc, 'storeCursor', { account });
    const counts = { inserted: 0, updated: 0, unchanged: 0, rejected: 0, encrypted: 0 };
    const { storeMembersAt = 0 } = await api.storage.local.get('storeMembersAt');
    const withMembers = full || Date.now() - storeMembersAt > MEMBERS_EVERY_MS;
    fetchProfiles = withMembers;
    const put = async (kind, records, mediaKind) => {
      for (const batch of chunks(records)) {
        const r = await call(svc, 'storePut', { account, kind, mediaKind, records: batch });
        for (const k of ['inserted', 'updated', 'unchanged', 'rejected']) counts[k] += r[k] || 0;
      }
    };
    for (const kind of withMembers ? [...KINDS, 'member'] : KINDS) {
      const since = kind === 'message' && cursor.message ? Math.max(0, cursor.message - SINCE_MARGIN_MS) : 0;
      for (let offset = 0; ;) {
        const page = await exportPage(kind, since, offset);
        await put(page.as, page.records);
        if (kind === 'message') {
          counts.encrypted += page.records.filter((r) => r.encrypted).length;
          for (const [mediaKind, rows] of Object.entries(mediaOf(page.records))) await put('media', rows, mediaKind);
        }
        offset += page.records.length;
        if (!page.records.length || offset >= page.total) break;
      }
    }
    if (fresh) await api.storage.local.set({ storeExportVersion: EXPORT_VERSION });
    if (withMembers) await api.storage.local.set({ storeMembersAt: Date.now() });
    let media = { downloaded: 0, failed: 0, remaining: 0 };
    const started = Date.now();
    for (;;) {
      const m = await call(svc, 'storeFetchMedia', { account, limit: MEDIA_BATCH });
      media = { downloaded: media.downloaded + m.downloaded, failed: media.failed + m.failed, remaining: m.remaining };
      if (!m.remaining || !(m.downloaded + m.failed) || Date.now() - started > MEDIA_BUDGET_MS) break;
    }
    return { account, counts, media };
  });
}

async function sync(full = false) {
  if (running) return running;
  running = (async () => {
    const status = { at: Date.now(), full };
    try {
      Object.assign(status, { ok: true }, await syncOnce(full));
    } catch (e) {
      Object.assign(status, { ok: false, error: String((e && e.message) || e) });
    }
    await api.storage.local.set({ storeStatus: status });
    return status;
  })().finally(() => { running = null; });
  return running;
}

async function setEnabled(on) {
  await api.storage.local.set({ storeEnabled: !!on });
  if (on) {
    api.alarms.create(ALARM, { periodInMinutes: SYNC_EVERY_MIN, delayInMinutes: 0.1 });
  } else {
    await api.alarms.clear(ALARM);
  }
}

api.alarms.onAlarm.addListener(async (a) => {
  if (a.name !== ALARM) return;
  const { storeEnabled } = await api.storage.local.get('storeEnabled');
  if (storeEnabled) sync();
});

// Requests from the options page: {type: 'store', action: 'sync' | 'enable' | 'host', ...}.
async function handle(msg) {
  switch (msg.action) {
    case 'sync': return sync(true); // by hand: everything

    case 'enable': await setEnabled(msg.on); return { ok: true };
    case 'status': return (await api.storage.local.get(['storeEnabled', 'storeStatus']));
    case 'host':
      if (!HOST_OPS.has(msg.op)) return { ok: false, error: 'refused' };
      return withHost((svc) => call(svc, msg.op, msg.body || {}))
        .then((r) => ({ ok: true, ...r }), (e) => ({ ok: false, error: String((e && e.message) || e) }));
    default: return { ok: false, error: 'unknown action' };
  }
}

globalThis.ZwcSync = { handle, sendToTab, injectContent };
})();
