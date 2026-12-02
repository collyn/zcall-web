// chat.zalo.me, isolated world: bridges page-hook.js and the extension, adds the
// call buttons to the conversation header and makes "Call back" call from here.
(() => {
  'use strict';
  // Injected both by the manifest and, after a reload of the extension, by background.js.
  if (globalThis.__zwcContent) return;
  globalThis.__zwcContent = true;
  const TAG = 'ZWC';
  const API_TIMEOUT_MS = 15000;
  const api = globalThis.browser || globalThis.chrome;
  // false once this copy's extension was reloaded away: then it must stay out of the way
  const alive = () => { try { return !!api.runtime.id; } catch (_) { return false; } };
  // Our buttons carry this copy's generation; any other (an orphaned earlier copy's,
  // whose handlers no longer work) is replaced.
  const GEN = String(Date.now());
  const ours = (el) => el.dataset.zwcGen === GEN;

  // ---- bridge ------------------------------------------------------------------
  const pending = new Map();
  let seq = 0;

  window.addEventListener('message', (ev) => {
    const m = ev.data;
    if (ev.source !== window || !m || m[TAG] !== 'page' || !alive()) return;
    if (m.type === 'apiResult') {
      const done = pending.get(m.id);
      if (done) { pending.delete(m.id); done(m.res); }
    } else if (m.type === 'voip') {
      api.runtime.sendMessage(m).catch(() => {});
    }
  });

  // A request to page-hook.js; resolves with its {ok, ...} answer.
  function askPage(msg) {
    return new Promise((resolve) => {
      const id = ++seq;
      pending.set(id, resolve);
      window.postMessage({ [TAG]: 'content', id, ...msg }, location.origin);
      setTimeout(() => { if (pending.delete(id)) resolve({ ok: false, error: 'timeout' }); }, API_TIMEOUT_MS);
    });
  }

  api.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
    if (!msg) return false;
    if (msg.type === 'api') {
      askPage({ type: 'api', path: msg.path, params: msg.params, withImei: msg.withImei }).then(sendResponse);
    } else if (msg.type === 'storeExport') {
      askPage({ type: 'storeExport', kind: msg.kind, since: msg.since, offset: msg.offset, fetchProfiles: msg.fetchProfiles }).then(sendResponse);
    } else {
      return false;
    }
    return true;
  });

  // ---- current conversation ------------------------------------------------------
  // #header avatars: one numeric data-ava-uid in a 1-1 conversation, the members' in a group.
  function headerIds() {
    const header = document.getElementById('header');
    return header ? new Set([...header.querySelectorAll('[data-ava-uid]')].map((e) => e.getAttribute('data-ava-uid'))) : new Set();
  }
  function currentPeer() {
    const ids = headerIds();
    const [id] = ids;
    return ids.size === 1 && /^\d{5,25}$/.test(id) ? id : null;
  }
  const inGroup = () => headerIds().size > 1;
  const canCall = () => !!currentPeer() || inGroup();

  function peerInfo() {
    const header = document.getElementById('header');
    const img = header && header.querySelector('img[data-ava-uid]');
    const title = header && header.querySelector('.threadChat');
    const name = title ? (title.innerText || '').split('\n').map((s) => s.trim()).find(Boolean) || '' : '';
    return { name, avatar: img && /^https:\/\//.test(img.src) ? img.src : '' };
  }

  function toast(text) {
    let t = document.getElementById('zwc-toast');
    if (!t) {
      t = document.createElement('div');
      t.id = 'zwc-toast';
      t.setAttribute('role', 'status');
      t.style.cssText = 'position:fixed;left:50%;bottom:24px;transform:translateX(-50%);z-index:99999;'
        + 'background:#1b1f24;color:#fff;padding:10px 16px;border-radius:8px;font:14px system-ui,sans-serif;'
        + 'box-shadow:0 4px 16px rgba(0,0,0,.25);transition:opacity .2s';
      document.body.appendChild(t);
    }
    t.textContent = text;
    t.style.opacity = '1';
    clearTimeout(t.hideTimer);
    t.hideTimer = setTimeout(() => { t.style.opacity = '0'; }, 3500);
  }

  async function startCall(video) {
    const uid = currentPeer();
    let msg;
    if (uid) {
      msg = { type: 'startCall', uid, video, ...peerInfo() };
    } else {
      const r = await askPage({ type: 'groupInfo' });
      if (!r.ok) { toast(`Không gọi nhóm được: ${r.error}`); return; }
      msg = { type: 'startGroupCall', video, group: r.data };
    }
    api.runtime.sendMessage(msg)
      .then((r) => { if (r && r.busy) toast('Đang có một cuộc gọi'); })
      .catch(() => toast('Extension không phản hồi — thử tải lại trang'));
  }

  // ---- "Gọi lại" / "Call back" on call messages ------------------------------
  // Zalo web answers it with an "only on Zalo PC" box, opened on press already,
  // so the whole gesture is taken over from pointerdown and the call starts on click.
  const CALL_BACK_RE = /^(gọi lại|call back)( video)?$/i;
  const CALL_WORD_RE = /cuộc gọi|nhỡ|h(ủy|uỷ)|\bcall\b|missed|cancel/i;
  const MAX_BUTTON = { w: 400, h: 80 };
  const MAX_BUBBLE_TEXT = 120;
  const textOf = (el) => (el.innerText || '').trim();

  // The button: the target or a near parent whose whole text is "Gọi lại" / "Call back".
  function callBackButton(target) {
    let el = target instanceof Element ? target : null;
    if (!el || el.closest('#header, [contenteditable="true"], .zwc-call, input, textarea')) return null;
    for (let i = 0; el && i < 4; i++, el = el.parentElement) {
      if (CALL_BACK_RE.test(textOf(el))) {
        const r = el.getBoundingClientRect();
        return r.width <= MAX_BUTTON.w && r.height <= MAX_BUTTON.h ? el : null;
      }
    }
    return null;
  }

  // Voice or video, from the largest parent that is still only this call message.
  function callMessageOf(target) {
    const btn = callBackButton(target);
    if (!btn) return null;
    let bubble = null;
    for (let el = btn.parentElement, i = 0; el && i < 8; el = el.parentElement, i++) {
      const t = textOf(el);
      if (t.length > MAX_BUBBLE_TEXT || t.split('\n').filter((l) => CALL_BACK_RE.test(l.trim())).length > 1) break;
      bubble = el;
    }
    const text = bubble ? textOf(bubble) : '';
    return CALL_WORD_RE.test(text) ? { video: /video/i.test(text) } : null;
  }

  let armed = null;
  const swallow = (ev) => { ev.preventDefault(); ev.stopImmediatePropagation(); };
  const isPrimary = (ev) => ev.isTrusted && ev.button === 0;

  for (const type of ['pointerdown', 'mousedown']) {
    window.addEventListener(type, (ev) => {
      if (!isPrimary(ev) || !alive()) return;
      if (type === 'pointerdown' || !armed) {
        const m = callMessageOf(ev.target);
        armed = m && canCall() ? { ...m, at: Date.now() } : null;
      }
      if (armed) swallow(ev);
    }, true);
  }
  for (const type of ['pointerup', 'mouseup']) {
    window.addEventListener(type, (ev) => { if (armed && ev.isTrusted && alive()) swallow(ev); }, true);
  }
  window.addEventListener('click', (ev) => {
    if (!isPrimary(ev) || !alive()) return;
    const m = armed && Date.now() - armed.at < 1500 ? armed : canCall() && callMessageOf(ev.target);
    armed = null;
    if (!m) return;
    swallow(ev);
    startCall(m.video);
  }, true);

  // ---- header buttons --------------------------------------------------------------
  const BUTTONS = {
    history: { label: 'Lịch sử đã lưu', svg: '<path d="M3 12a9 9 0 1 0 3-6.7L3 8"/><path d="M3 3v5h5M12 7v5l3 2"/>' },
    voice: { label: 'Gọi thoại', svg: '<path d="M5 3h3l2 5-2.5 1.5a11 11 0 0 0 5 5L14 12l5 2v3a2 2 0 0 1-2 2A16 16 0 0 1 3 5a2 2 0 0 1 2-2z"/>' },
    video: { label: 'Gọi video', svg: '<rect x="2" y="6" width="13" height="12" rx="2"/><path d="M15 10l6-3v10l-6-3z"/>' },
  };

  // ---- the local archive (history.html) ---------------------------------------------
  // before: show what is older than this moment (ms), e.g. Zalo's "use Zalo PC" cut-off.
  async function openHistory(before = null) {
    const r = await askPage({ type: 'currentConv' });
    if (!r.ok || !r.data) { toast('Mở một cuộc trò chuyện trước'); return; }
    api.runtime.sendMessage({ type: 'openHistory', convId: r.data, before })
      .catch(() => toast('Extension không phản hồi — thử tải lại trang'));
  }

  // Zalo web stops at "Sử dụng ứng dụng Zalo PC để tìm tin nhắn trước ngày dd/mm/yyyy"
  // (English: "… Zalo PC … before …"): offer the archive right there.
  const PC_ONLY_RE = /Zalo PC[^]*?(\d{1,2})\/(\d{1,2})\/(\d{4})/;
  function syncHistoryLink() {
    const found = document.evaluate("//*[contains(text(), 'Zalo PC')]", document.body, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
    for (let i = 0; i < found.snapshotLength; i++) {
      const el = found.snapshotItem(i);
      const m = PC_ONLY_RE.exec(el.textContent || '');
      if (!m || el.closest('#header') || el.dataset.zwcHistory === GEN) continue;
      const stale = el.nextElementSibling;
      if (stale && stale.classList.contains('zwc-history-link')) stale.remove();
      el.dataset.zwcHistory = GEN;
      const before = new Date(Number(m[3]), Number(m[2]) - 1, Number(m[1])).getTime();
      const link = document.createElement('button');
      link.type = 'button';
      link.className = 'zwc-history-link';
      link.dataset.zwcGen = GEN;
      link.textContent = 'Xem tin cũ hơn trong kho';
      link.style.cssText = 'display:block;margin:6px auto 0;padding:4px 12px;border:1px solid currentColor;border-radius:999px;'
        + 'background:transparent;color:#0068ff;font:inherit;cursor:pointer';
      link.onclick = (ev) => { ev.stopPropagation(); openHistory(before); };
      el.after(link);
    }
  }

  function makeButton(kind) {
    const { label, svg } = BUTTONS[kind];
    const b = document.createElement('div');
    b.className = 'z--btn--v2 btn-tertiary-neutral medium --rounded icon-only zwc-call';
    b.dataset.zwcGen = GEN;
    b.title = label;
    b.tabIndex = 0;
    b.setAttribute('role', 'button');
    b.setAttribute('aria-label', label);
    b.style.cssText = 'display:inline-flex;align-items:center;justify-content:center;cursor:pointer';
    b.innerHTML = `<svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${svg}</svg>`;
    // Only a real click / key press: a script in the page must not be able to start a call.
    const go = (ev) => {
      swallow(ev);
      if (!ev.isTrusted || !alive()) return;
      if (kind === 'history') openHistory(); else startCall(kind === 'video');
    };
    b.addEventListener('click', go, true);
    b.addEventListener('keydown', (ev) => { if (ev.key === 'Enter' || ev.key === ' ') go(ev); });
    return b;
  }

  function syncButtons() {
    const box = document.getElementById('headerBtns');
    if (!box) return;
    for (const old of box.querySelectorAll('.zwc-call')) if (!ours(old)) old.remove();
    if (!box.querySelector('.zwc-call')) box.prepend(makeButton('history'), makeButton('voice'), makeButton('video'));
    const display = canCall() ? 'inline-flex' : 'none';
    for (const b of box.querySelectorAll('.zwc-call')) b.style.display = display;
  }

  let scheduled = false;
  const schedule = () => {
    if (scheduled || !alive()) return;
    scheduled = true;
    requestAnimationFrame(() => { scheduled = false; syncButtons(); syncHistoryLink(); });
  };
  const observe = () => {
    new MutationObserver(schedule).observe(document.body, { childList: true, subtree: true, attributes: true, attributeFilter: ['data-ava-uid'] });
    schedule();
  };
  if (document.body) observe();
  else document.addEventListener('DOMContentLoaded', observe, { once: true });
})();
