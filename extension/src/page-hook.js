// chat.zalo.me, MAIN world, document_start. Talks to content.js by postMessage (tag ZWC).
//  - forwards Zalo's `act_type: "voip"` control events, which arrive as JSON text
//    (HTTP polling) or as objects posted by the socket worker;
//  - calls /api/voicecall/* with the page's session (its encodeAES and client id);
//  - reads the open group (members, limits) for a group call;
//  - exports Zalo web's message store (IndexedDB, read-only) for the local archive.
// DevTools: `__zwc.diag()`.
(() => {
  'use strict';
  const TAG = 'ZWC';
  const API_PATH_RE = /^\/api\/voicecall\/[a-z0-9/]+$/;
  const jsonParse = JSON.parse;
  const post = (msg) => window.postMessage({ [TAG]: 'page', ...msg }, location.origin);

  const diag = {
    injectedAt: new Date().toISOString(), voipEvents: 0, voipVia: {}, lastVoip: [],
    workerMessages: 0, modulesError: null,
  };
  window.__zwc = { diag: () => ({ ...diag, modulesFound: !!mods }) };

  // ---- voip events -----------------------------------------------------------------
  const seen = new Set();

  function forward(content, via) {
    let data = content.data;
    if (typeof data === 'string') {
      try { data = jsonParse(data); } catch (_) { /* keep the string */ }
    }
    const d = data && typeof data === 'object' ? data : {};
    const key = `${content.act}:${d.callId ?? d.id}:${d.ts}`;
    if (seen.has(key)) return;
    if (seen.size > 500) seen.clear();
    seen.add(key);
    diag.voipEvents++;
    diag.voipVia[via] = (diag.voipVia[via] || 0) + 1;
    diag.lastVoip = [...diag.lastVoip.slice(-9), `${new Date().toISOString().slice(11, 19)} ${content.act} ${d.callId}`];
    post({ type: 'voip', event: { act: content.act, data } });
  }

  function scan(v, via) {
    const controls = (v && v.data && v.data.controls) || (v && v.controls);
    if (Array.isArray(controls)) {
      for (const c of controls) {
        if (c && c.content && c.content.act_type === 'voip') forward(c.content, via);
      }
    } else if (v && v.act_type === 'voip' && v.act) {
      forward(v, via);
    }
  }

  // Bounded search of a worker message for a control list or a voip event.
  function walk(v, depth) {
    if (!v || depth > 6) return;
    if (typeof v === 'string') {
      if (v.length > 20 && v.includes('voip') && (v[0] === '{' || v[0] === '[')) {
        try { walk(jsonParse(v), depth + 1); } catch (_) { /* not JSON */ }
      }
      return;
    }
    if (typeof v !== 'object' || ArrayBuffer.isView(v) || v instanceof ArrayBuffer) return;
    if (Array.isArray(v)) {
      for (let i = 0; i < v.length && i < 200; i++) walk(v[i], depth + 1);
      return;
    }
    if (Array.isArray(v.controls) || (v.act_type === 'voip' && v.act)) { scan(v, 'worker'); return; }
    if (v.content && v.content.act_type === 'voip' && v.content.act) { forward(v.content, 'worker'); return; }
    let n = 0;
    for (const k in v) {
      if (++n > 50) break;
      walk(v[k], depth + 1);
    }
  }

  function tap(ev) {
    diag.workerMessages++;
    try { walk(ev.data, 0); } catch (_) { /* never break the page */ }
  }

  if (typeof window.Worker === 'function') {
    window.Worker = class extends window.Worker {
      constructor(...a) { super(...a); this.addEventListener('message', tap); }
    };
  }
  if (typeof window.SharedWorker === 'function') {
    window.SharedWorker = class extends window.SharedWorker {
      constructor(...a) { super(...a); this.port.addEventListener('message', tap); }
    };
  }
  JSON.parse = function (text) {
    const v = jsonParse.apply(this, arguments);
    if (typeof text === 'string' && text.length > 20 && text.includes('voip')) {
      try { scan(v, 'json'); } catch (_) { /* never break the page */ }
    }
    return v;
  };

  // ---- Zalo modules (webpack) ----------------------------------------------------
  let mods = null;

  function modules() {
    if (mods) return mods;
    const jp = window.webpackJsonp;
    if (!jp) throw new Error('Zalo chưa tải xong (không thấy webpackJsonp)');
    let req;
    const id = `zwc${Date.now()}`;
    jp.push([[id], { [id]: (m, e, r) => { req = r; } }, [[id]]]);
    if (!req || !req.c) throw new Error('không lấy được webpack require');
    const exportsList = Object.values(req.c).map((m) => m && m.exports).filter(Boolean);
    const pick = (pred) => {
      for (const e of exportsList) {
        let candidates;
        try { candidates = [e, e.default, ...Object.values(e)]; } catch (_) { candidates = [e, e.default]; }
        for (const x of candidates) {
          try { if (x && pred(x)) return x; } catch (_) { /* throwing getter */ }
        }
      }
      return null;
    };
    const has = (x, name) => name in x;
    const U = pick((x) => typeof x.encodeAES === 'function' && typeof x.decodeAES === 'function');
    const CID = pick((x) => typeof x.getZaloClientID === 'function');
    const CFG = pick((x) => typeof x === 'object' && 'apiVersion' in x && 'apiType' in x && 'apiVoiceCallDomain' in x);
    const DOM = pick((x) => typeof x.getVoiceCallDomain === 'function');
    if (!U || !CID || !CFG) throw new Error('không tìm thấy module của Zalo (encodeAES/clientId/config)');
    // for group calls; found by name, module ids change with every Zalo build
    const GROUPS = pick((x) => typeof x.getGroupByIdSync === 'function');
    const CONV = pick((x) => has(x, 'activeConversationId') || has(x, 'currentConvId'));
    const LIMITS = pick((x) => typeof x === 'object' && has(x, 'group_call_max_users'));
    const PROFILES = pick((x) => PROFILE_GETTERS.some((n) => typeof x[n] === 'function'));
    const PROFILE_CACHE = pick((x) => typeof x.getProfileByIdFromCache === 'function');
    // any user, friend or not, plain (may ask Zalo's server)
    const PROFILE_FETCH = pick((x) => typeof x.getProfileByIds === 'function');
    const PROFILE_FULL = pick((x) => typeof x.getFullProfile === 'function' && typeof x.getMiniProfile === 'function');
    // asks Zalo's server (what the chat uses for people it has no profile of)
    const PROFILE_SERVER = pick((x) => typeof x.fetchFriendsByIdsV2 === 'function');
    // Zalo web keeps message text encrypted in IndexedDB; its DB layer decrypts on read
    const holder = pick((x) => x.messageDBHandler && typeof x.messageDBHandler.getMessageByMsgId === 'function');
    const MSGDB = holder && holder.messageDBHandler;
    mods = { U, CID, CFG, DOM, GROUPS, CONV, LIMITS, PROFILES, PROFILE_CACHE, PROFILE_FETCH, PROFILE_FULL, PROFILE_SERVER, MSGDB };
    return mods;
  }

  // ---- the open group conversation -----------------------------------------------
  const MAX_MEMBERS = 200;
  const PROFILE_GETTERS = ['getProfileFriendByIdSync', 'getProfileSync', 'getUserByIdSync', 'getUserInfoSync', 'getProfileByIdSync'];

  function profileRecord(P, id) {
    if (!P) return null;
    for (const n of PROFILE_GETTERS) {
      try {
        const u = typeof P[n] === 'function' && P[n](id);
        if (u) return u;
      } catch (_) { /* try the next getter */ }
    }
    return null;
  }

  function profileOf(P, id) {
    const u = profileRecord(P, id);
    return u ? { name: u.displayName || u.zaloName || u.name || '', avatar: u.avatar || '' } : {};
  }

  // "g<id>" for a group, the peer's id for a 1-1 conversation, '' when none is open.
  function currentConvId() {
    const { CONV } = modules();
    return String((CONV && (CONV.activeConversationId || CONV.currentConvId)) || '');
  }

  async function ownUid() {
    const db = (await indexedDB.databases()).map((d) => d.name).find((n) => /^zdb_\d+$/.test(n || ''));
    return db ? db.slice(4) : '';
  }

  // {groupId (without "g"), name, avatar, maxUsers, me, members: [{id, name, avatar}]} of the open group.
  async function groupInfo() {
    const { GROUPS, CONV, LIMITS, PROFILES } = modules();
    if (!GROUPS || !CONV) throw new Error('không tìm thấy dữ liệu nhóm của Zalo');
    const gid = currentConvId();
    if (!/^g\d+$/.test(gid)) throw new Error('cuộc trò chuyện đang mở không phải nhóm');
    const grp = GROUPS.getGroupByIdSync(gid);
    if (!grp) throw new Error('chưa tải được thông tin nhóm');
    const me = await ownUid();
    const top = new Map((grp.topMember || []).map((t) => [String(t.id || t.userId || ''), t]));
    const members = (grp.memberIds || []).slice(0, MAX_MEMBERS).map(String).filter((id) => id !== me).map((id) => {
      const p = profileOf(PROFILES, id);
      const t = top.get(id) || {};
      return { id, name: p.name || t.displayName || t.name || '', avatar: p.avatar || t.avatar || '' };
    });
    return {
      groupId: gid.slice(1), name: grp.displayName || '', avatar: grp.avatar || '', me,
      maxUsers: Number(LIMITS && LIMITS.group_call_max_users) || 8, total: Number(grp.totalMember) || members.length + 1, members,
    };
  }

  // ---- voicecall API -------------------------------------------------------------
  function decode(U, x) {
    if (typeof x !== 'string') return x;
    const t = U.decodeAES(x);
    try { return jsonParse(t); } catch (_) { return t; }
  }

  async function voicecall(path, params, withImei) {
    if (!API_PATH_RE.test(path)) throw new Error('path không hợp lệ');
    const { U, CID, CFG, DOM } = modules();
    const p = withImei ? { ...params, imei: CID.getZaloClientID() } : { ...params };
    let domain = CFG.apiVoiceCallDomain;
    try { domain = (DOM && DOM.getVoiceCallDomain()) || domain; } catch (_) { /* default domain */ }
    const url = `${domain}${path}?zpw_ver=${CFG.apiVersion}&zpw_type=${CFG.apiType}`
      + `&params=${encodeURIComponent(U.encodeAES(JSON.stringify(p)))}`;
    const j = await (await fetch(url, { credentials: 'include' })).json();
    let data = decode(U, j.data);
    // voicecall answers wrap {error_code, data} once more
    if (data && typeof data === 'object' && 'error_code' in data && 'data' in data) {
      if (data.error_code !== 0) return { ok: false, error_code: data.error_code, error_message: data.error_message };
      data = decode(U, data.data);
    }
    return { ok: j.error_code === 0, error_code: j.error_code, error_message: j.error_message, data };
  }

  // ---- Zalo web's own message store (IndexedDB), read-only, for the local archive ----
  // Only these stores leave the page; never e2ee_* (private keys) or tokens.
  const EXPORTS = {
    message: { db: 'zdb', store: 'message', since: 'sendDttm' },
    conversation: { db: 'zdb', store: 'conversation' },
    // one record per id: a second store's fields merged in (by userId)
    user: { db: 'zdb', store: 'friend', merge: 'friends_info' },
    group: { db: 'zdb', store: 'group', merge: 'group_info' },
    reaction: { db: 'r_db', store: 'reaction' },
    quote: { db: 'msginfo', store: 'MsgUrgency' },
    member: { as: 'user', members: true }, // group members' profiles, see groupMembers()
    // media_<uid> stores are not exported: their URLs are encrypted (sync.js takes media from messages)
  };
  const EXPORT_PAGE = 1000;
  const DECRYPT_PARALLEL = 16;
  const DECRYPT_TIMEOUT_MS = 3000;
  const looksEncrypted = (v) => typeof v === 'string' && /^[A-Za-z0-9+/=]{16,}$/.test(v);

  const withTimeout = (p, ms) => Promise.race([p, new Promise((resolve) => setTimeout(resolve, ms))]);

  // The decrypted record through Zalo's own DB layer, or the stored one marked `encrypted`.
  async function decryptMessage(H, r, account) {
    if (!looksEncrypted(r.message)) return r;
    const sender = r.uidFrom || r.fromUid;
    const convs = [...new Set([r.userId, r.toUid === account ? sender : r.toUid, r.toUid, sender].filter(Boolean))];
    for (const conv of convs) {
      try {
        const d = await withTimeout(H.getMessageByMsgId(r.msgId, conv), DECRYPT_TIMEOUT_MS);
        if (d && typeof d === 'object' && !looksEncrypted(d.message)) return { ...r, ...jsonParse(JSON.stringify(d)), userId: r.userId || conv };
      } catch (_) { /* try the next conversation id */ }
    }
    return { ...r, encrypted: true };
  }

  // Names and avatars are encrypted in IndexedDB too: take them from Zalo's profile / group layer.
  // Profiles of any users (group members who are not friends too), plain, keyed by id.
  const PROFILE_BATCH = 100;
  const PROFILE_FETCH_TIMEOUT_MS = 8000;
  // getProfileByIds in batches (Zalo's caches), then the server in batches
  // (fetchFriendsByIdsV2 -> changed_profiles), then one by one getFullProfile /
  // getMiniProfile for whoever is still missing.
  const PROFILE_ONE_BY_ONE_MAX = 300;
  const named = (p) => p && !looksEncrypted(p.displayName || p.zaloName || '') && (p.displayName || p.zaloName);
  const SERVER_BATCH = 50;
  // changed_profiles: a map {uid: profile} or a list, possibly one level down in `data`
  const profileList = (r) => {
    const c = r && (r.changed_profiles || (r.data && r.data.changed_profiles));
    return Array.isArray(c) ? c : c && typeof c === 'object' ? Object.entries(c).map(([k, p]) => ({ userId: k, ...p })) : [];
  };
  async function profilesByIds(ids) {
    const { PROFILE_FETCH, PROFILE_FULL, PROFILE_SERVER } = modules();
    const out = new Map();
    const tally = { asked: ids.length, batch: 0, server: 0, full: 0, mini: 0 };
    if (PROFILE_FETCH) {
      for (let i = 0; i < ids.length; i += PROFILE_BATCH) {
        let got;
        try { got = await withTimeout(PROFILE_FETCH.getProfileByIds(ids.slice(i, i + PROFILE_BATCH)), PROFILE_FETCH_TIMEOUT_MS); } catch (_) { continue; }
        const list = Array.isArray(got) ? got : got && typeof got === 'object' ? Object.values(got) : [];
        for (const p of list) if (p && p.userId && named(p)) { out.set(String(p.userId), jsonParse(JSON.stringify(p))); tally.batch++; }
      }
    }
    const missing = ids.filter((id) => !out.has(id));
    for (let i = 0; PROFILE_SERVER && i < missing.length; i += SERVER_BATCH) {
      let got;
      try { got = await withTimeout(PROFILE_SERVER.fetchFriendsByIdsV2(missing.slice(i, i + SERVER_BATCH)), PROFILE_FETCH_TIMEOUT_MS); } catch (_) { continue; }
      for (const p of profileList(got)) {
        const id = String(p.userId || p.uid || '').replace(/_\d+$/, '');
        if (id && named(p)) { out.set(id, { ...jsonParse(JSON.stringify(p)), userId: id }); tally.server++; }
      }
    }
    const rest = ids.filter((id) => !out.has(id)).slice(0, PROFILE_ONE_BY_ONE_MAX);
    for (const id of PROFILE_FULL ? rest : []) {
      try {
        const p = await withTimeout(PROFILE_FULL.getFullProfile(id), DECRYPT_TIMEOUT_MS);
        if (named(p)) { out.set(id, jsonParse(JSON.stringify(p))); tally.full++; continue; }
        const mini = await withTimeout(PROFILE_FULL.getMiniProfile(id), DECRYPT_TIMEOUT_MS);
        const name = mini && (mini.dName || mini.zName || mini.aliasName);
        if (name && !looksEncrypted(name)) {
          out.set(id, { userId: id, displayName: mini.dName || name, zaloName: mini.zName || '', avatar: mini.avatar || '' });
          tally.mini++;
        }
      } catch (_) { /* next */ }
    }
    diag.lastProfileFetch = tally;
    return out;
  }


  // Members of every group who are not friends (friends come with the `user` export),
  // as user records: names and avatars for the viewer.
  const MAX_MEMBERS_PER_SYNC = 2000;
  async function groupMembers(account) {
    const db = await openDb(`zdb_${account}`);
    let groups;
    let friends;
    try { [groups, friends] = await Promise.all([readAll(db, 'group'), readAll(db, 'friend')]); } finally { db.close(); }
    const known = new Set([account, ...friends.map((f) => String(f.userId))]);
    const ids = new Set();
    for (const g of groups) for (const id of g.memberIds || []) if (!known.has(String(id))) ids.add(String(id));
    return [...(await profilesByIds([...ids].slice(0, MAX_MEMBERS_PER_SYNC))).values()];
  }

  const PEOPLE_FIELDS = ['displayName', 'zaloName', 'username', 'avatar', 'bgavatar', 'desc', 'status'];

  // The plain (decrypted) fields of a profile-like object.
  function plainFields(p) {
    const out = {};
    for (const k of PEOPLE_FIELDS) if (p && typeof p[k] === 'string' && !looksEncrypted(p[k])) out[k] = p[k];
    return out;
  }

  // Local sources first (friend profiles, the profile cache, the group store); whoever
  // still has no plain name is fetched with getProfileByIds (it can ask Zalo's server).
  async function decryptPeople(kind, records, fetchProfiles) {
    const { PROFILES, PROFILE_CACHE, GROUPS } = modules();
    const local = (r) => {
      try {
        if (kind === 'group') return GROUPS && GROUPS.getGroupByIdSync(r.userId);
        return profileRecord(PROFILES, r.userId) || (PROFILE_CACHE && PROFILE_CACHE.getProfileByIdFromCache(r.userId));
      } catch (_) { return null; }
    };
    const out = records.map((r) => {
      const p = local(r);
      const pick = plainFields(p);
      // a group without its own picture shows its members' (Zalo draws a mosaic): take the first
      if (kind === 'group' && !pick.avatar && p && Array.isArray(p.topMember)) {
        const face = p.topMember.map((t) => t && t.avatar).find((a) => typeof a === 'string' && /^https:\/\//.test(a));
        if (face) pick.avatar = face;
      }
      return { ...r, ...pick };
    });
    if (kind !== 'user' || !fetchProfiles) return out;
    const unnamed = out.filter((r) => !r.displayName || looksEncrypted(r.displayName)).map((r) => String(r.userId));
    const fetched = await profilesByIds(unnamed);
    return out.map((r) => (fetched.has(String(r.userId)) ? { ...r, ...plainFields(fetched.get(String(r.userId))) } : r));
  }


  async function decryptAll(records, account) {
    const H = modules().MSGDB;
    if (!H) return records.map((r) => (looksEncrypted(r.message) ? { ...r, encrypted: true } : r));
    const out = new Array(records.length);
    let next = 0;
    const worker = async () => {
      while (next < records.length) {
        const i = next++;
        out[i] = await decryptMessage(H, records[i], account);
      }
    };
    await Promise.all(Array.from({ length: DECRYPT_PARALLEL }, worker));
    return out;
  }

  function readAll(db, store) {
    if (!db.objectStoreNames.contains(store)) return Promise.resolve([]);
    return new Promise((resolve, reject) => {
      const q = db.transaction(store, 'readonly').objectStore(store).getAll();
      q.onsuccess = () => resolve(q.result);
      q.onerror = () => reject(q.error);
    });
  }

  function openDb(name) {
    return new Promise((resolve, reject) => {
      const r = indexedDB.open(name);
      r.onupgradeneeded = () => { r.transaction.abort(); reject(new Error(`${name}: no such store`)); };
      r.onsuccess = () => resolve(r.result);
      r.onerror = () => reject(r.error);
    });
  }

  // Records of one export kind newer than `since` (ms), page by page, as plain JSON.
  // fetchProfiles: also ask Zalo for names it has only encrypted (see decryptPeople)
  async function storeExport({ kind, since = 0, offset = 0, fetchProfiles = false }) {
    const spec = EXPORTS[kind];
    if (!spec) throw new Error(`unknown export ${kind}`);
    const account = await ownUid();
    if (!account) throw new Error('chưa đăng nhập Zalo');
    if (spec.members) {
      const all = offset ? [] : await groupMembers(account);
      return { account, kind, as: spec.as, records: all, total: all.length };
    }
    const db = await openDb(`${spec.db}_${account}`);
    try {
      let all = await readAll(db, spec.store);
      if (spec.merge) {
        const byId = new Map(all.map((r) => [r.userId, r]));
        for (const extra of await readAll(db, spec.merge)) byId.set(extra.userId, { ...extra, ...byId.get(extra.userId) });
        all = [...byId.values()];
      }
      const fresh = spec.since ? all.filter((r) => Number(r[spec.since]) > since) : all;
      // plain JSON: drops Blobs and other values that cannot leave the page
      let records = fresh.slice(offset, offset + EXPORT_PAGE).map((r) => jsonParse(JSON.stringify(r)));
      if (kind === 'message') records = await decryptAll(records, account);
      else if (kind === 'user' || kind === 'group') records = await decryptPeople(kind, records, fetchProfiles);
      return { account, kind, as: spec.as || kind, records, total: fresh.length };
    } finally {
      db.close();
    }
  }

  window.addEventListener('message', async (ev) => {
    const m = ev.data;
    if (ev.source !== window || !m || m[TAG] !== 'content') return;
    let res;
    try {
      if (m.type === 'api') res = await voicecall(m.path, m.params || {}, !!m.withImei);
      else if (m.type === 'groupInfo') res = { ok: true, data: await groupInfo() };
      else if (m.type === 'currentConv') res = { ok: true, data: currentConvId() };
      else if (m.type === 'storeExport') res = { ok: true, data: await storeExport(m) };
      else return;
    } catch (e) {
      res = { ok: false, error: String((e && e.message) || e) };
    }
    post({ type: 'apiResult', id: m.id, res });
  });

})();
