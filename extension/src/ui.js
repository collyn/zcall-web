// Shared by the popup and the options page.
(() => {
'use strict';
const ext = globalThis.browser || globalThis.chrome;
const HOST_NAME = 'zalo_web_call';
const HELLO_TIMEOUT_MS = 4000;

// Start zcall-web, say hello, close it: {ok, version} or {ok: false, error}.
function checkHost() {
  return new Promise((resolve) => {
    let port;
    try { port = ext.runtime.connectNative(HOST_NAME); } catch (e) { resolve({ ok: false, error: String(e.message || e) }); return; }
    let settled = false;
    const done = (r) => {
      if (settled) return;
      settled = true;
      try { port.disconnect(); } catch (_) { /* already gone */ }
      resolve(r);
    };
    port.onMessage.addListener((m) => { if (m.op === 'hello') done({ ok: true, version: m.version }); });
    port.onDisconnect.addListener((p) => {
      const why = (ext.runtime.lastError && ext.runtime.lastError.message) || (p && p.error && p.error.message) || 'đã thoát';
      done({ ok: false, error: why });
    });
    port.postMessage({ op: 'hello' });
    setTimeout(() => done({ ok: false, error: 'không trả lời' }), HELLO_TIMEOUT_MS);
  });
}

// The local archive, through the background (sync.js).
const store = (action, extra = {}) => ext.runtime.sendMessage({ type: 'store', action, ...extra });
const storeHost = (op, body) => store('host', { op, body });

const fmtBytes = (n) => (n > 1e9 ? `${(n / 1e9).toFixed(1)} GB` : n > 1e6 ? `${(n / 1e6).toFixed(1)} MB` : `${Math.round((n || 0) / 1e3)} KB`);
const fmtCount = (n) => Number(n || 0).toLocaleString('vi-VN');
const fmtWhen = (ms) => {
  const d = new Date(ms);
  return d.toDateString() === new Date().toDateString()
    ? d.toLocaleTimeString('vi-VN', { hour: '2-digit', minute: '2-digit' })
    : d.toLocaleString('vi-VN', { day: '2-digit', month: '2-digit', hour: '2-digit', minute: '2-digit' });
};

// One line about the last sync.
function describeSync(st) {
  if (!st) return 'Chưa đồng bộ lần nào';
  if (!st.ok) return `${fmtWhen(st.at)} · lỗi: ${st.error}`;
  const parts = [`${fmtCount(st.counts.inserted)} mới`];
  if (st.counts.encrypted) parts.push(`${st.counts.encrypted} chưa giải mã`);
  if (st.media.downloaded) parts.push(`tải ${st.media.downloaded} ảnh/file`);
  if (st.media.remaining) parts.push(`còn ${st.media.remaining}`);
  return `${fmtWhen(st.at)} · ${parts.join(' · ')}`;
}

function setPill(el, state, text) {
  el.className = `pill${state === 'ok' ? ' ok' : state === 'bad' ? ' bad' : ''}`;
  el.textContent = text;
}

const openHistory = () => ext.tabs.create({ url: ext.runtime.getURL('src/history.html') });

globalThis.ZwcExtUi = { ext, checkHost, store, storeHost, fmtBytes, fmtCount, fmtWhen, describeSync, setPill, openHistory };
})();
