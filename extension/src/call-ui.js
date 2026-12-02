// Shared by the 1-1 (call.js) and group (group.js) call windows.
(() => {
'use strict';
const ext = globalThis.browser || globalThis.chrome;
const $ = (id) => document.getElementById(id);

function log(...a) {
  const line = a.map((x) => (typeof x === 'string' ? x : JSON.stringify(x))).join(' ');
  $('log').textContent += `${new Date().toISOString().slice(11, 23)} ${line}\n`;
}

const status = (text) => { $('status').textContent = text; };
const setPhase = (phase) => { document.body.dataset.phase = phase; };

function setToggle(id, pressed, titleOn, titleOff) {
  $(id).setAttribute('aria-pressed', String(pressed));
  $(id).title = pressed ? titleOn : titleOff;
}

// JsonCpp style, as Zalo's clients send it: sorted keys, trailing newline.
function jsonCpp(v) {
  const sort = (x) => (Array.isArray(x) ? x.map(sort)
    : x && typeof x === 'object' ? Object.fromEntries(Object.keys(x).sort().map((k) => [k, sort(x[k])])) : x);
  return `${JSON.stringify(sort(v))}\n`;
}

function parseMaybeJson(s) {
  if (s && typeof s === 'object') return s;
  try { return JSON.parse(s); } catch (_) { return {}; }
}

// The server rejects callIds above 2^31 - 1.
const newCallId = () => 1000000000 + Math.floor(Math.random() * (0x7fffffff - 1000000000));

// Zalo's voicecall API, through the chat.zalo.me tab.
async function zalo(path, params, withImei = true) {
  const res = (await ext.runtime.sendMessage({ type: 'zaloApi', path, params, withImei })) || { ok: false, error: 'no answer' };
  // a failed answer is logged by its error only: the full one may carry the session key
  log(path, res.ok ? 'ok' : `lỗi ${res.error_code ?? ''} ${res.error_message || res.error || ''}`.trim());
  return res;
}

// mm:ss in #timer while running() holds.
function startTimer(startedAt, running) {
  $('timer').hidden = false;
  const tick = () => {
    if (!running()) return;
    const s = Math.floor((Date.now() - startedAt) / 1000);
    $('timer').textContent = `${String(Math.floor(s / 60)).padStart(2, '0')}:${String(s % 60).padStart(2, '0')}`;
    setTimeout(tick, 500);
  };
  tick();
}

// The ^ of the camera / mic pills: a menu of devices. targetOf(kind) returns
// the object with `deviceId` and `setDevice(id)` for 'audioinput' / 'videoinput'.
function initDeviceMenu(targetOf) {
  const menu = $('menu');
  const close = () => { menu.hidden = true; menu.replaceChildren(); };

  async function open(chev) {
    const kind = chev.dataset.kind;
    const target = targetOf(kind);
    const devices = (await navigator.mediaDevices.enumerateDevices()).filter((d) => d.kind === kind && d.deviceId);
    const current = target ? target.deviceId : null;
    menu.replaceChildren();
    if (!devices.length) {
      const p = document.createElement('p');
      p.className = 'empty';
      p.textContent = 'Không có thiết bị';
      menu.append(p);
    }
    for (const [i, d] of devices.entries()) {
      const b = document.createElement('button');
      b.setAttribute('role', 'menuitemradio');
      b.setAttribute('aria-checked', String(d.deviceId === current));
      b.textContent = d.label || `${kind === 'audioinput' ? 'Micro' : 'Camera'} ${i + 1}`;
      b.onclick = async () => {
        close();
        if (!target || d.deviceId === current) return;
        try { await target.setDevice(d.deviceId); } catch (e) { log('device', String(e)); status('Không đổi được thiết bị'); }
      };
      menu.append(b);
    }
    menu.hidden = false;
    const r = chev.closest('.pill').getBoundingClientRect();
    menu.style.left = `${Math.min(Math.max(8, r.left), window.innerWidth - menu.offsetWidth - 8)}px`;
    menu.style.bottom = `${window.innerHeight - r.top + 8}px`;
    menu.querySelector('button')?.focus();
  }

  for (const chev of document.querySelectorAll('.chev')) {
    chev.onclick = (ev) => {
      ev.stopPropagation();
      if (!menu.hidden) close(); else open(chev).catch((e) => log('devices', String(e)));
    };
  }
  document.addEventListener('click', (ev) => { if (!menu.hidden && !menu.contains(ev.target)) close(); });
  document.addEventListener('keydown', (ev) => { if (ev.key === 'Escape') close(); });
}

function initFullscreen() {
  $('fullscreen').onclick = () => {
    if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
    else document.documentElement.requestFullscreen().catch(() => {});
  };
}

globalThis.ZwcUi = {
  ext, $, log, status, setPhase, setToggle, jsonCpp, parseMaybeJson, newCallId, zalo, startTimer, initDeviceMenu, initFullscreen,
  ICON_CLOSE: '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M6 6l12 12M18 6L6 18"/></svg>',
};
})();
