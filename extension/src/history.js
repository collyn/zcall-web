// History viewer for the local archive (zcall-web's store): conversations, messages
// newest at the bottom with paging, search, and downloaded pictures.
'use strict';
const ext = globalThis.browser || globalThis.chrome;
const { Service } = globalThis.ZwcNative;
const $ = (id) => document.getElementById(id);
// ?conv=<conversation id>&before=<ms>: opened from Zalo web (header button, "use Zalo PC" cut-off)
const params = new URLSearchParams(location.search);

const PAGE = 100;
const MAX_PAGES_TO_HIT = 20; // how far back a search result is looked for
const SEARCH_DELAY_MS = 300;
const HOST_TIMEOUT_MS = 60000;
const MSG_TYPE = { TEXT: 1, PHOTO: 2, STICKER: 4, LINK: 6, VIDEO: 18, FILE: 19, LABEL: 20, LINKS: 21, INSTANT: 53 };
const STICKER_URL = (id) => `https://zalo-api.zadn.vn/api/emoticon/sticker/webpc?eid=${encodeURIComponent(id)}&size=130`;
// Zalo keeps some names encrypted (people it has no profile for): not worth showing.
const looksEncrypted = (v) => /^[A-Za-z0-9+/=]{16,}$/.test(v);

const state = { svc: null, account: '', convs: [], names: new Map(), faces: new Map(), conv: null, oldest: null, media: new Map() };

const call = (op, body = {}) => state.svc.op(op, { account: state.account, ...body }, op, HOST_TIMEOUT_MS);
const https = (u) => (typeof u === 'string' && /^https:\/\//.test(u) ? u : null);
const { zaloImage } = globalThis.ZwcNative;
const el = (tag, props = {}, ...kids) => {
  const e = Object.assign(document.createElement(tag), props);
  e.append(...kids.filter((k) => k != null));
  return e;
};
const dayOf = (ts) => new Date(ts).toLocaleDateString();
const timeOf = (ts) => new Date(ts).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });

function avatar(name, url) {
  const src = zaloImage(url);
  if (src) return el('img', { className: 'ava', src, alt: '' });
  return el('span', { className: 'ava', textContent: (name || '?').trim().charAt(0).toUpperCase() });
}

// Zalo records our own messages with sender "0".
const isMine = (uid) => uid === '0' || uid === state.account;
// A conversation's name: the stored one when readable, else the sender's display name.
const readableName = (v) => (typeof v === 'string' && v.trim() && !looksEncrypted(v) ? v : null);
const convName = (c) => readableName(c.name) || readableName(c.dName) || (c.isGroup ? 'Nhóm' : null);
const nameOf = (uid) => (isMine(uid) ? 'Bạn' : state.names.get(uid) || `…${String(uid || '').slice(-4)}`);
// Identifier-like strings ("sendBubbleMessage") are not for people to read.
const readable = (v) => (typeof v === 'string' && v.trim() && !/^[A-Za-z]\w*$/.test(v.trim()) ? v.trim() : '');

// ---- conversations --------------------------------------------------------------
async function loadAccounts() {
  const cfg = await state.svc.op('storeConfig', {}, 'storeConfig', HOST_TIMEOUT_MS);
  const accounts = cfg.accounts || [];
  if (!accounts.length) { $('sideStatus').textContent = 'Chưa có dữ liệu. Bật "Lưu tin nhắn" trong trang Tuỳ chọn.'; return; }
  for (const a of accounts) $('account').append(el('option', { value: a.uid, textContent: `Tài khoản …${a.uid.slice(-4)} (${a.messages} tin)` }));
  $('account').hidden = accounts.length < 2;
  await openAccount(accounts[0].uid);
  const conv = params.get('conv');
  if (!conv) return;
  const c = state.convs.find((x) => x.convId === conv);
  const before = Number(params.get('before')) || null;
  if (c && c.count) await openConv(c, null, before);
  else $('convTitle').textContent = 'Kho chưa có tin nào của cuộc trò chuyện này';
}

async function openAccount(uid) {
  state.account = uid;
  const r = await call('storeConversations');
  state.convs = r.conversations || [];
  // every stored user (group members too); 1-1 conversation names on top
  const users = await call('storeUsers').catch(() => ({ users: [] }));
  const people = (users.users || []).filter((u) => !looksEncrypted(u.name));
  state.names = new Map(people.map((u) => [u.uid, u.name]));
  state.faces = new Map(people.filter((u) => zaloImage(u.avatar)).map((u) => [u.uid, zaloImage(u.avatar)]));
  for (const c of state.convs) if (!c.isGroup && convName(c)) state.names.set(c.convId, convName(c));
  renderConvs();
  $('sideStatus').textContent = `${state.convs.length} cuộc trò chuyện`;
}

function renderConvs() {
  $('convs').replaceChildren(...state.convs.filter((c) => c.count).map((c) => {
    const li = el('li', { tabIndex: 0 },
      avatar(convName(c), c.avatar),
      el('span', { className: 'name', textContent: convName(c) || nameOf(c.convId) }),
      el('span', { className: 'sub', textContent: `${c.count} tin · ${c.lastTs ? dayOf(c.lastTs) : ''}` }));
    li.dataset.conv = c.convId;
    li.onclick = () => openConv(c);
    li.onkeydown = (e) => { if (e.key === 'Enter') openConv(c); };
    return li;
  }));
}

// ---- messages -------------------------------------------------------------------
async function openConv(c, highlight = null, before = null) {
  state.conv = c;
  state.oldest = before;
  for (const li of $('convs').children) li.setAttribute('aria-current', String(li.dataset.conv === c.convId));
  $('convTitle').textContent = convName(c) || nameOf(c.convId);
  $('convMeta').textContent = before ? `tin trước ${dayOf(before)} · ${c.count} tin đã lưu` : `${c.count} tin nhắn đã lưu`;
  $('list').replaceChildren();
  let found = await loadOlder(highlight);
  if (before && !$('list').children.length) {
    // the archive only has what Zalo web received; offer what there is
    const all = el('button', { className: 'older', textContent: 'Xem các tin đã lưu' });
    all.onclick = () => openConv(c);
    $('list').append(el('li', { className: 'day', textContent: `Kho chưa có tin nào trước ${dayOf(before)}` }), el('li', {}, all));
    return;
  }
  if (!highlight) $('messages').scrollTop = $('messages').scrollHeight;
  for (let i = 1; highlight && !found && !$('older').hidden && i < MAX_PAGES_TO_HIT; i++) found = await loadOlder(highlight);
}

async function loadOlder(highlight = null) {
  const box = $('messages');
  const before = box.scrollHeight - box.scrollTop;
  const r = await call('storeQuery', { convId: state.conv.convId, before: state.oldest, limit: PAGE });
  const msgs = r.messages || [];
  if (msgs.length) state.oldest = msgs[msgs.length - 1].sendTs;
  const items = [];
  let lastDay = null;
  for (const m of msgs.slice().reverse()) {
    const d = dayOf(m.sendTs);
    if (d !== lastDay) { items.push(el('li', { className: 'day', textContent: d })); lastDay = d; }
    items.push(renderMessage(m, m.msgId === highlight));
  }
  $('list').prepend(...items);
  $('older').hidden = msgs.length < PAGE;
  box.scrollTop = box.scrollHeight - before;
  return msgs.some((m) => m.msgId === highlight);
}

function renderMessage(m, hit) {
  const mine = isMine(m.fromUid);
  // group messages carry the sender's display name; remember it for search results too
  const dName = m.raw && typeof m.raw.dName === 'string' ? m.raw.dName.trim() : '';
  if (dName && !mine && !state.names.has(m.fromUid)) state.names.set(m.fromUid, dName);
  const li = el('li', { className: `msg${mine ? ' mine' : ''}${hit ? ' hit' : ''}` });
  if (state.conv.isGroup && !mine) {
    const face = state.faces.get(m.fromUid);
    li.append(el('div', { className: 'who' }, face ? el('img', { className: 'face', src: face, alt: '' }) : null, nameOf(m.fromUid)));
  }
  li.append(contentOf(m), el('div', { className: 'time', textContent: timeOf(m.sendTs) }));
  if (hit) setTimeout(() => li.scrollIntoView({ block: 'center' }), 0);
  return li;
}

// The visible part of a message by type; `raw.message` is the decrypted content.
function contentOf(m) {
  const c = m.raw && typeof m.raw === 'object' ? m.raw.message : null;
  const card = c && typeof c === 'object' ? c : {};
  const type = Number(m.msgType);
  if (m.raw && m.raw.encrypted) return el('span', { className: 'note', textContent: '[chưa giải mã được]' });
  if (type === MSG_TYPE.PHOTO) return photo(m, zaloImage(card.thumbUrl) || zaloImage(card.normalUrl), card.title);
  if (type === MSG_TYPE.STICKER && card.id) {
    const img = el('img', { className: 'sticker', src: STICKER_URL(card.id), alt: '[Sticker]', loading: 'lazy' });
    img.onerror = () => img.replaceWith(el('span', { className: 'note', textContent: '[Sticker]' }));
    return img;
  }
  if (type === MSG_TYPE.LABEL && typeof c === 'string') return el('span', { className: 'note', textContent: c });
  if (type === MSG_TYPE.LINKS && Array.isArray(c)) {
    return el('span', {}, ...c.map((it) => el('div', {}, link(it && it.href, readable(it && it.title) || (it && it.href) || 'Liên kết', null))));
  }
  if (type === MSG_TYPE.INSTANT) return el('span', { className: 'note', textContent: readable(card.customMsg) || '[Thẻ tương tác]' });
  if (type === MSG_TYPE.FILE) return link(card.href, `📎 ${card.title || 'File'}`, m.media && m.media.local ? 'đã lưu' : null);
  if (type === MSG_TYPE.VIDEO) return link(card.oriUrl, `🎬 ${card.title || 'Video'}`, m.media && m.media.local ? 'đã lưu' : null);
  if (card.action === 'recommened.misscall' || card.action === 'recommened.calltime') return callNote(card);
  if (https(card.href)) return link(card.href, readable(card.title) || card.href, readable(card.description));
  if (c && typeof c === 'object') {
    const words = readable(card.title) || readable(card.description);
    return words ? el('span', { textContent: words }) : el('span', { className: 'note', textContent: '[tin hệ thống]' });
  }
  const text = typeof c === 'string' ? c : m.text;
  return text ? el('span', { textContent: text }) : el('span', { className: 'note', textContent: '[tin hệ thống]' });
}

// A call bubble: missed, or how long it lasted (params.duration, in seconds).
function callNote(card) {
  if (card.action === 'recommened.misscall') return el('span', { className: 'call', textContent: '📞 Cuộc gọi nhỡ' });
  let secs = 0;
  try { secs = Number(JSON.parse(card.params || '{}').duration) || 0; } catch (_) { /* no duration */ }
  const len = secs ? ` · ${Math.floor(secs / 60)}:${String(secs % 60).padStart(2, '0')}` : '';
  return el('span', { className: 'call', textContent: `📞 Cuộc gọi${len}` });
}

function link(href, label, note) {
  const url = https(href);
  const a = url ? el('a', { href: url, target: '_blank', rel: 'noopener noreferrer', textContent: label }) : el('span', { textContent: label });
  return el('span', {}, a, note ? el('div', { className: 'sub', textContent: note }) : null);
}

// A picture: the downloaded copy when there is one, else Zalo's (it may have expired).
function photo(m, remote, caption) {
  const img = el('img', { className: 'photo', alt: caption || 'Ảnh', loading: 'lazy' });
  const wrap = el('span', {}, img, caption ? el('div', { textContent: caption }) : null);
  if (m.media && m.media.local) {
    localPicture(m.media.mediaId).then((url) => { img.src = url || remote || ''; });
  } else if (remote) {
    img.src = remote;
  }
  img.onerror = () => img.replaceWith(el('span', { className: 'note', textContent: '[ảnh không còn]' }));
  return wrap;
}

async function localPicture(mediaId) {
  if (state.media.has(mediaId)) return state.media.get(mediaId);
  try {
    const r = await call('storeMediaData', { mediaId });
    const url = r.d ? `data:${r.mime};base64,${r.d}` : null;
    state.media.set(mediaId, url);
    return url;
  } catch (_) {
    return null;
  }
}

// ---- search -------------------------------------------------------------------------
let searchTimer = null;
async function search(q) {
  if (!q) { $('results').hidden = true; $('convs').hidden = false; return; }
  const r = await call('storeSearch', { q, limit: 100 });
  const byConv = new Map(state.convs.map((c) => [c.convId, c]));
  $('results').replaceChildren(...(r.messages || []).map((m) => {
    const c = byConv.get(m.convId) || { convId: m.convId, isGroup: String(m.convId).startsWith('g'), count: 0 };
    const li = el('li', { tabIndex: 0 },
      el('span', { className: 'name', textContent: convName(c) || nameOf(m.convId) }),
      el('span', { className: 'sub', textContent: `${dayOf(m.sendTs)} · ${m.text || ''}` }));
    li.onclick = () => openConv(c, m.msgId);
    return li;
  }));
  $('results').hidden = false;
  $('convs').hidden = true;
  $('sideStatus').textContent = `${(r.messages || []).length} kết quả`;
}

$('search').oninput = () => {
  clearTimeout(searchTimer);
  searchTimer = setTimeout(() => search($('search').value.trim()).catch((e) => { $('sideStatus').textContent = String(e.message || e); }), SEARCH_DELAY_MS);
};
$('older').onclick = () => loadOlder();
$('account').onchange = () => openAccount($('account').value);

(async () => {
  try {
    state.svc = new Service(ext, () => {});
    await state.svc.connect();
    await loadAccounts();
  } catch (e) {
    $('sideStatus').textContent = `Không mở được kho: ${e.message || e}`;
  }
})();
